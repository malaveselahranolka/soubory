//! Painting of the whole window, plus the geometry helpers hit-testing shares with it.
use crate::app::{App, Cap, Drag, Focus, Hit, Loc, View};
use crate::columns;
use crate::fsys;
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::layout::{self, Col, INSET, SIDE_ROW};
use crate::placebar::Above;
use crate::sidebar::Row;
use crate::theme::{Color, Mode, Theme};
use windows::Win32::Foundation::POINT;

pub mod g {
    use crate::phosphor::Ico;
    pub const PANE: Ico = Ico::SidebarSimple;
    pub const BACK: Ico = Ico::ArrowLeft;
    pub const FWD: Ico = Ico::ArrowRight;
    pub const UP_DIR: Ico = Ico::ArrowUp;
    pub const MORE: Ico = Ico::DotsThree;
    pub const SEARCH: Ico = Ico::MagnifyingGlass;
    // The caption buttons stay Segoe: they are Windows' own.
    pub const MIN: char = '\u{E921}';
    pub const MAX: char = '\u{E922}';
    pub const RESTORE: char = '\u{E923}';
    pub const CLOSE: char = '\u{E8BB}';
    pub const TAB_CLOSE: Ico = Ico::X;
    pub const UP: Ico = Ico::CaretUp;
    pub const DOWN: Ico = Ico::CaretDown;
    pub const RIGHT: Ico = Ico::CaretRight;
    pub const ADD: Ico = Ico::Plus;
    pub const CLOUD: Ico = Ico::Cloud;
    pub const PINNED: Ico = Ico::Check;
    pub const WARN: Ico = Ico::Warning;
    pub const EMPTY: Ico = Ico::FolderOpen;
    pub const VIEW_ICONS: Ico = Ico::SquaresFour;
    pub const VIEW_LIST: Ico = Ico::ListBullets;
    pub const VIEW_COLUMNS: Ico = Ico::Columns;
    pub const VIEW_GALLERY: Ico = Ico::Slideshow;
}

pub fn with_alpha(c: Color, a: f32) -> Color {
    Color { a: c.a * a, ..c }
}

/// Opaque colour of `top` composited over `bottom`.
/// Finder's tag dots: overlapping circles ending at `right`, each ringed in `bg` (none: a gap, Theme::ring)
/// so they read as separate chips. Returns the width taken.
pub fn tag_dots(c: &mut Canvas, mask: u8, right: f32, cy: f32, bg: Color) -> f32 {
    const D: f32 = 10.0;
    const STEP: f32 = 6.0;
    let n = mask.count_ones();
    if n == 0 {
        return 0.0;
    }
    let w = D + (n - 1) as f32 * STEP;
    let mut x = right - w + D / 2.0;
    let mut left = n;
    for (i, (hex, _)) in crate::theme::TAGS.iter().enumerate() {
        if mask & (1 << i) != 0 {
            left -= 1;
            if bg.a > 0.0 {
                c.circle(x, cy, D / 2.0 + 1.25, bg);
            }
            if bg.a > 0.0 || left == 0 {
                c.circle(x, cy, D / 2.0, crate::theme::rgb(*hex));
            } else {
                c.moon(x, cy, D / 2.0, STEP, D / 2.0 + 1.25, crate::theme::rgb(*hex));
            }
            x += STEP;
        }
    }
    w
}

pub fn over(top: Color, bottom: Color) -> Color {
    Color {
        r: top.r * top.a + bottom.r * (1.0 - top.a),
        g: top.g * top.a + bottom.g * (1.0 - top.a),
        b: top.b * top.a + bottom.b * (1.0 - top.a),
        a: 1.0,
    }
}

pub fn paint(app: &mut App, c: &mut Canvas) {
    crate::sieve::tidy(app);
    let t = app.theme.clone();
    let l = app.lay.clone();
    // Chrome: Mica shows through when it is on, otherwise the opaque token.
    let whole = Rect::new(0.0, 0.0, app.w, app.h);
    if let Some(g) = &t.glass {
        if !app.see_through {
            c.fill_diagonal(whole, g.ground[0], g.ground[1]);
        }
        c.fill(whole, g.wash);
        for r in [Some(l.side_pane).filter(|_| app.sidebar_on), Some(l.card)].into_iter().flatten() {
            c.glow(r, layout::PANE_RADIUS, 14.0, g.shadow);
        }
        if app.sidebar_on {
            c.pane(l.side_pane, layout::PANE_RADIUS, g.panel, g);
        }
        c.pane(l.card, layout::PANE_RADIUS, g.sheet, g);
    } else if !app.mica || t.mode == Mode::HighContrast {
        c.fill(whole, t.chrome);
    }
    toolbar(app, c, &t);
    if app.sidebar_on {
        sidebar(app, c, &t);
    }
    // Content card.
    if t.glass.is_none() {
        let radius = if app.sidebar_on && !app.maximized {
            layout::CARD_RADIUS
        } else {
            0.0
        };
        c.round_corners(l.card, [radius, 0.0, 0.0, 0.0], t.card, Some(t.edge));
    }
    if let Some(tr) = l.tabs {
        tabs(app, c, &t, tr);
    }
    crate::panes::beside(app, |app| paint_pane(app, c, &t));
    paint_pane(app, c, &t);
    crate::overlay::ask(app);
    crate::panes::each_shown(app, crate::media::ask);
    crate::panes::paint(app, c, &t);
    crate::shelfbar::paint(app, c, &t);
    crate::progress::view::paint_strip(app, c, &t);
    crate::pick::paint(app, c, &t);
    crate::progress::view::paint_panel(app, c, &t);
    crate::sieve::paint(app, c, &t);
    crate::focus::draw(app, c, &t);
    crate::suggest::paint(app, c, &t);
    crate::batch::paint(app, c, &t);
    crate::resize::paint(app, c, &t);
    crate::actions::merge::paint(app, c, &t);
    crate::palette::paint(app, c, &t);
    crate::settings::paint(app, c, &t);
    note(app, c, &t);
}

/// The list of a pane and the bars around it, and with the pane in use what is beside them.
fn paint_pane(app: &mut App, c: &mut Canvas, t: &Theme) {
    let l = app.lay.clone();
    let rounded = t.glass.is_some() && c.push_round_clip(l.card, layout::PANE_RADIUS);
    c.push_clip(l.body);
    match app.tab().view {
        View::Icons => icon_view(app, c, t),
        View::Columns => crate::views::paint_columns(app, c, t),
        View::Gallery => crate::views::paint_gallery(app, c, t),
        View::List => list_view(app, c, t),
        View::Tiles => tiles_view(app, c, t),
        View::Names => crate::names::paint(app, c, t),
    }
    band(app, c, t);
    if let Some(r) = crate::win::rename_rect(app) {
        let f = r.inset(-5.0, -3.0);
        c.round(f, 5.0, t.card);
        c.round_stroke(f, 5.0, t.focus, 1.5);
    }
    c.pop_clip();
    if rounded {
        c.pop_round_clip();
    }
    if let Some(h) = l.header {
        header(app, c, t, h);
    }
    if let Some(s) = l.scope {
        scope_bar(app, c, t, s);
    }
    if let Some(p) = l.preview.filter(|_| !app.guest) {
        crate::views::paint_inspector(app, c, t, p);
    }
    drop_highlight(app, c, t);
    crate::scroll::paint(app, c, t);
    status(app, c, t);
}

// ---- toolbar --------------------------------------------------------------------------------------

fn button(app: &App, c: &mut Canvas, t: &Theme, r: Rect, hit: Hit, glyph: crate::phosphor::Ico, enabled: bool) {
    let bg = if !enabled {
        None
    } else if app.pressed == hit && app.hover == hit {
        Some(t.press)
    } else if app.hover == hit {
        Some(t.hover)
    } else {
        None
    };
    if let Some(bg) = bg {
        // Concentric with the capsule a glass button sits in.
        let r = if t.glass.is_some() { r.inset(2.0, 2.0) } else { r };
        c.round(r, t.round(6.0, r.h), bg);
    }
    let ink = if !enabled {
        t.ink4
    } else if app.active {
        t.ink
    } else {
        t.ink2
    };
    c.icon(glyph, crate::phosphor::Weight::Bold, r, 16.0, ink);
}

/// The picked segment, tab or switch knob in the glass look: brighter glass on glass.
pub fn lifted(t: &Theme) -> Color {
    Color { r: 1.0, g: 1.0, b: 1.0, a: if t.is_dark() { 0.15 } else { 0.78 } }
}

/// A control's ground in the glass look: a capsule whose edge shows over anything. Nothing in the
/// classic look.
pub fn capsule(c: &mut Canvas, t: &Theme, r: Rect, tint: Color) {
    let Some(g) = &t.glass else { return };
    c.pane(r, r.h / 2.0, tint, g);
    c.round_stroke(r.snap(c.scale), r.h / 2.0, g.seam, 0.0);
}

/// The picked tab or segment in the glass look.
pub fn raised(c: &mut Canvas, t: &Theme, r: Rect) {
    let Some(g) = &t.glass else { return };
    c.glow(r, r.h / 2.0, 3.0, g.shadow * 2.0);
    capsule(c, t, r, lifted(t));
}

/// The ground of a row of segments in a dialog: recessed, so that the picked one stands out.
pub fn track(c: &mut Canvas, t: &Theme, r: Rect) {
    let Some(g) = &t.glass else { return };
    capsule(c, t, r, if t.is_dark() { g.control } else { t.field });
}

/// A button in a dialog or a bar of the glass look.
pub fn glass_button(c: &mut Canvas, t: &Theme, r: Rect, hot: bool, down: bool) {
    let Some(g) = &t.glass else { return };
    capsule(c, t, r, g.control);
    if hot {
        c.round(r, r.h / 2.0, if down { t.press } else { t.hover });
    }
}

fn toolbar(app: &App, c: &mut Canvas, t: &Theme) {
    let l = &app.lay;
    if let Some(g) = &t.glass {
        // A folded search sits right beside ⋯ and the view button: one capsule for them.
        let right = if l.search_icon { if l.view_btn.w > 0.0 { l.view_btn } else { l.more }.union(&l.search) } else { l.more };
        for r in [l.back.union(if l.up.w > 0.0 { &l.up } else { &l.fwd }), right].into_iter().filter(|r| r.w > 0.0) {
            capsule(c, t, r, g.control);
        }
    }
    button(app, c, t, l.sidebar_btn, Hit::SidebarBtn, g::PANE, true);
    let tab = app.tab();
    button(app, c, t, l.back, Hit::Back, g::BACK, tab.hist.can_back());
    button(app, c, t, l.fwd, Hit::Fwd, g::FWD, tab.hist.can_forward());
    if l.up.w > 0.0 {
        button(app, c, t, l.up, Hit::Up, g::UP_DIR, app.can_up());
    }
    c.text(
        &tab.loc.title(),
        l.title,
        Font::Title,
        // On glass only the full ink is readable over any desktop.
        if app.active || t.glass.is_some() { t.ink } else { t.ink2 },
        Align::Start,
    );

    let glyphs = [g::VIEW_ICONS, g::VIEW_LIST, g::VIEW_COLUMNS, g::VIEW_GALLERY];
    if l.view_btn.w > 0.0 {
        let like = if tab.view == View::Names { View::List } else { tab.view };
        let k = [View::Icons, View::List, View::Columns, View::Gallery].iter().position(|v| *v == like);
        if let (Some(g), false) = (&t.glass, l.search_icon) {
            capsule(c, t, l.view_btn, g.control);
        }
        // Tiles and names have no glyph of their own: the grid's and the list's.
        button(app, c, t, l.view_btn, Hit::ViewMenu, glyphs[k.unwrap_or(0)], true);
    }
    if l.views[0].w > 0.0 {
        view_switcher(app, c, t, glyphs);
    }
    if l.more.w > 0.0 {
        button(app, c, t, l.more, Hit::More, g::MORE, true);
    }
    if l.search_icon {
        button(app, c, t, l.search, Hit::Search, g::SEARCH, true);
    } else {
        search_field(app, c, t);
    }

    // Caption buttons: Windows draws its own (DwmDefWindowProc) under a window with Mica. A ground
    // of the app's own (glass, high contrast) covers those, so lookalikes are drawn, and also
    // offscreen, so screenshots stay whole. Clicks are Windows' in every case.
    for (k, r) in l.caption.iter().enumerate().filter(|_| app.full.is_none() && (app.offscreen || !app.mica)) {
        let cap = [Cap::Min, Cap::Max, Cap::Close][k];
        let hit = Hit::Caption(cap);
        let hot = app.hover == hit;
        let pressed = hot && app.pressed == hit;
        let mut ink = if app.active { t.ink } else { t.ink3 };
        if cap == Cap::Close && hot && t.mode != Mode::HighContrast {
            c.fill(
                *r,
                if pressed {
                    crate::theme::rgb(0x94221A)
                } else {
                    crate::theme::rgb(0xC42B1C)
                },
            );
            ink = crate::theme::rgb(0xFFFFFF);
        } else if pressed {
            c.fill(*r, t.press);
        } else if hot {
            c.fill(*r, t.hover);
        }
        let gl = match cap {
            Cap::Min => g::MIN,
            Cap::Max if app.maximized => g::RESTORE,
            Cap::Max => g::MAX,
            Cap::Close => g::CLOSE,
        };
        c.glyph(gl, *r, 10, ink);
    }
}

/// View switcher: one segmented control.
fn view_switcher(app: &App, c: &mut Canvas, t: &Theme, glyphs: [crate::phosphor::Ico; 4]) {
    let l = &app.lay;
    let seg = l.views[0].union(&l.views[3]);
    match &t.glass {
        Some(g) => capsule(c, t, seg, g.control),
        None => c.round(seg, 7.0, t.field),
    }
    let cur = match app.tab().view {
        View::Icons => 0,
        View::List => 1,
        View::Columns => 2,
        View::Gallery => 3,
        // Tiles has no segment (Finder's four); it lives in the View menu and Ctrl+5.
        View::Tiles => usize::MAX,
        // Nor have names (Ctrl+6).
        View::Names => usize::MAX,
    };
    for (k, (r, gl)) in l
        .views
        .iter()
        .zip(glyphs)
        .enumerate()
    {
        let inner = r.inset(2.0, 2.0);
        if k == cur && t.glass.is_some() {
            raised(c, t, inner);
        } else if k == cur {
            let fill = if t.is_dark() {
                Color {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 0.12,
                }
            } else {
                t.card
            };
            c.round(inner, 5.0, fill);
            if !t.is_dark() {
                c.round_stroke(inner, 5.0, t.edge, 0.0);
            }
        } else if app.hover == Hit::View(k) {
            c.round(inner, t.round(5.0, inner.h), t.hover);
        }
        c.icon(gl, crate::phosphor::Weight::Bold, *r, 16.0, if k == cur { t.ink } else { t.ink2 });
    }
}

fn search_field(app: &App, c: &mut Canvas, t: &Theme) {
    let l = &app.lay;
    let rad = t.round(6.0, l.search.h);
    match &t.glass {
        // An open field is as solid as the text box in it.
        Some(g) if !crate::win::search_active(app) => capsule(c, t, l.search, g.field),
        _ => c.round(l.search, rad, crate::win::field_ground(t, t.chrome)),
    }
    let edge = if app.focus == Focus::Search {
        t.focus
    } else {
        t.edge
    };
    if t.glass.is_none() || app.focus == Focus::Search {
        c.round_stroke(
            l.search,
            rad,
            edge,
            if app.focus == Focus::Search { 1.5 } else { 0.0 },
        );
    }
    let quiet = if t.glass.is_some() { t.ink2 } else { t.ink3 };
    c.icon(g::SEARCH, crate::phosphor::Weight::Bold, l.search.left(30.0), 14.0, quiet);
    if !crate::win::search_active(app) {
        let (txt, ink) = if app.search_text.is_empty() {
            ("Hledat", quiet)
        } else {
            (app.search_text.as_str(), t.ink)
        };
        c.text(
            txt,
            l.search.cut_left(30.0).cut_right(8.0),
            Font::Body,
            ink,
            Align::Start,
        );
    }
}

// ---- sidebar --------------------------------------------------------------------------------------

/// Sidebar metrics: rows, drives with their fill bar, dividers, the row of tag dots.
const SIDE_TOP: f32 = 2.0;
const SIDE_BOTTOM: f32 = 10.0;
const DRIVE_ROW: f32 = 40.0;
const DIVIDER: f32 = 17.0;
const TAG_HIT: f32 = 24.0;
const TAGS_PAD: f32 = 3.0;

/// Each sidebar row's rect relative to the sidebar's top-left, before scrolling. Tags share rows
/// of dots (24 px targets); the spacer takes the height left over so the Recycle Bin sits at the
/// bottom while everything fits.
/// The drive whose eject sign in the sidebar is at `x` (a click on row `h`).
pub fn eject_at(app: &App, h: Hit, x: f32) -> Option<std::path::PathBuf> {
    let Hit::SideRow(k) = h else { return None };
    match app.side_rows.get(k)? {
        Row::Item { eject: true, loc: Loc::Folder(p), .. } if x >= app.lay.sidebar.x + side_rects(app)[k].r() - 34.0 => Some(p.clone()),
        _ => None,
    }
}

fn side_rects(app: &App) -> Vec<Rect> {
    let w = app.lay.sidebar.w;
    let rows = &app.side_rows;
    let mut out = Vec::with_capacity(rows.len());
    let mut y = SIDE_TOP;
    let mut spacer = None;
    let mut k = 0;
    while k < rows.len() {
        match &rows[k] {
            Row::Tag(_) => {
                let left = INSET + 6.0;
                let mut x = left;
                y += TAGS_PAD;
                while matches!(rows.get(k), Some(Row::Tag(_))) {
                    if x > left && x + TAG_HIT > w - INSET {
                        x = left;
                        y += TAG_HIT;
                    }
                    out.push(Rect::new(x, y, TAG_HIT, TAG_HIT));
                    x += TAG_HIT;
                    k += 1;
                }
                y += TAG_HIT + TAGS_PAD;
                continue;
            }
            Row::Spacer => {
                spacer = Some(k);
                out.push(Rect::new(0.0, y, w, 0.0));
            }
            Row::Divider => {
                out.push(Rect::new(0.0, y, w, DIVIDER));
                y += DIVIDER;
            }
            Row::Item { .. } | Row::Note { .. } => {
                let h = if crate::tree::folded(&rows[k]) {
                    0.0
                } else if matches!(&rows[k], Row::Item { usage: Some(_), .. }) { DRIVE_ROW } else { SIDE_ROW };
                out.push(Rect::new(INSET, y, w - 2.0 * INSET, h));
                y += h;
            }
        }
        k += 1;
    }
    let free = app.lay.sidebar.h - y - SIDE_BOTTOM;
    if let (Some(sp), true) = (spacer, free > 0.0) {
        out[sp].h = free;
        for r in &mut out[sp + 1..] {
            r.y += free;
        }
    }
    out
}

pub fn sidebar_height(app: &App) -> f32 {
    side_rects(app).iter().fold(0.0f32, |m, r| m.max(r.b())) + SIDE_BOTTOM
}

// ---- search scope bar ------------------------------------------------------------------------------

/// The scope pills (search::pills); the filter menu's stands apart, with an arrow. In a narrow bar the
/// folder's name gives way, then the word before them, then all the names.
fn scope_pills(app: &App, bar: Rect, measure: impl Fn(&str) -> f32) -> Vec<(Rect, String, bool)> {
    use crate::search::Pill;
    let own: Vec<_> = crate::search::pills(app).into_iter().filter(|p| p.0 != Pill::Rest).map(|p| (measure(&p.1) + 20.0, p)).collect();
    let wide = |k: usize, here: f32, all: f32| match own[k].1.0 {
        Pill::Filter => own[k].0 + 14.0,
        Pill::Here => own[k].0.min(here).min(all),
        _ => own[k].0.min(all),
    };
    // (With the gaps between them.)
    let over = |x: f32, here: f32, all: f32| x + (0..own.len()).map(|k| wide(k, here, all) + 6.0).sum::<f32>() + 8.0 > bar.r() - 12.0;
    let (mut x, mut here, mut all) = (0.0, 0.0, 320.0);
    for from in [68.0, 16.0] {
        (x, here) = (bar.x + from, 320.0);
        while here > 60.0 && over(x, here, all) {
            here -= 1.0;
        }
        if !over(x, here, all) {
            break;
        }
    }
    while all > 40.0 && over(x, here, all) {
        all -= 1.0;
    }
    let mut v = Vec::new();
    for (k, (_, (pill, label, on))) in own.iter().enumerate() {
        x += if *pill == Pill::Filter { 14.0 } else { 0.0 };
        let r = Rect::new(x, bar.cy() - 12.0, wide(k, here, all), 24.0);
        x = r.r() + 6.0;
        v.push((r, label.clone(), *on));
    }
    v
}

pub fn scope_hit(app: &App, x: f32, y: f32) -> Hit {
    let rects = app.scope_rects.borrow();
    rects
        .iter()
        .position(|r| r.contains(x, y))
        .map(Hit::Scope)
        .unwrap_or(Hit::Empty)
}

/// The ground of pill `k` of the bar above the list; the ink for its label.
pub fn pill(app: &App, c: &mut Canvas, t: &Theme, k: usize, r: Rect, on: bool) -> Color {
    toggle(c, t, r, on, app.hover == Hit::Scope(k))
}

/// The ground of a button that is on or off, and the ink for its label.
pub fn toggle(c: &mut Canvas, t: &Theme, r: Rect, on: bool, hot: bool) -> Color {
    if on && t.glass.is_some() {
        raised(c, t, r);
    } else if on {
        c.round(r, 6.0, if t.mode == Mode::HighContrast { t.accent } else { t.pill });
    } else if hot {
        c.round(r, t.round(6.0, r.h), t.hover);
    }
    if on && t.mode == Mode::HighContrast { t.on_accent } else if on { t.ink } else { t.ink2 }
}

fn scope_bar(app: &App, c: &mut Canvas, t: &Theme, bar: Rect) {
    match crate::placebar::above(app) {
        Some(Above::Search) => {}
        Some(Above::Usage) => return crate::usage::draw(app, c, t, bar),
        Some(Above::Compare) => return crate::compare::draw(app, c, t, bar),
        Some(Above::Duplicates) => return crate::dups::draw(app, c, t, bar),
        Some(Above::Place) | None => return crate::placebar::draw(app, c, t, bar),
    }
    let pills = scope_pills(app, bar, |s| c.measure(s, Font::Small));
    if pills.first().is_none_or(|p| p.0.x > bar.x + 60.0) {
        c.text("Hledat:", Rect::new(bar.x + 16.0, bar.y, 52.0, bar.h), Font::Small, t.ink3, Align::Start);
    }
    let left = pills.last().map_or(bar.x, |p| p.0.r()) + 12.0;
    // The button for what the index does not have, where there is room for it; else the ⋯ menu has it.
    let button = crate::search::elsewhere::button(app.tab()).map(|b| (bar.right(c.measure(b, Font::Small) + 40.0).cut_right(16.0), b)).filter(|b| b.0.x >= left);
    let end = button.map_or(bar.r() - 16.0, |b| b.0.x - 12.0);
    *app.scope_rects.borrow_mut() = pills.iter().map(|p| p.0).chain(button.map(|b| Rect::new(b.0.x, bar.cy() - 12.0, b.0.w, 24.0))).collect();
    if let Some((r, b)) = button {
        crate::placebar::draw_button(app, c, t, Hit::Scope(pills.len()), Rect::new(r.x, bar.cy() - 12.0, r.w, 24.0), b, true);
    }
    for (k, (r, label, on)) in pills.iter().enumerate() {
        let ink = pill(app, c, t, k, *r, *on);
        if k + 1 == pills.len() {
            c.text(label, Rect::new(r.x + 10.0, r.y, r.w - 24.0, r.h), Font::Small, ink, Align::Start);
            c.icon(crate::phosphor::Ico::CaretDown, crate::phosphor::Weight::Bold, Rect::new(r.r() - 20.0, r.y, 12.0, r.h), 9.0, ink);
        } else {
            c.text(label, r.inset(10.0, 0.0), Font::Small, ink, Align::Center);
        }
    }
    if let Some(s) = crate::search::status(app).filter(|_| end - left > 130.0) {
        c.text(&s, Rect::new(left, bar.y, end - left, bar.h), Font::Caption, t.ink3, Align::End);
    }
    c.hline(bar.x, bar.r(), bar.b() - 0.5, t.edge);
}

pub fn side_row_rect(app: &App, k: usize) -> Rect {
    let r = side_rects(app).get(k).copied().unwrap_or_default();
    let s = app.lay.sidebar;
    Rect::new(s.x + r.x, s.y - app.side_scroll + r.y, r.w, r.h)
}

pub fn tab_rect(app: &App, k: usize) -> Option<Rect> {
    app.lay.tabs.and_then(|r| tab_rects(app, r).0.get(k).copied())
}

pub fn crumb_rect(app: &App, k: usize) -> Option<Rect> {
    crumb_layout(app).into_iter().nth(k).map(|c| c.0)
}

/// Where a drag would drop: a tinted ring around the folder, or around the whole view (Finder).
fn drop_highlight(app: &App, c: &mut Canvas, t: &Theme) {
    let Some((r, whole)) = app.drop_hl else { return };
    let ring = if t.mode == Mode::HighContrast { t.focus } else { t.accent_glyph };
    if whole {
        c.push_clip(r);
        c.round_stroke(r.inset(2.0, 2.0), 6.0, ring, 2.0);
        c.pop_clip();
    } else if r.h < 4.0 {
        // Between two favourites.
        c.push_clip(app.lay.sidebar);
        c.round(r, r.h / 2.0, ring);
        c.pop_clip();
    } else {
        // A row partly under the pinned group header is highlighted only below it.
        let b = app.lay.body;
        let clip = b.intersects(&r).then(|| {
            let top = app.pinned_header().map_or(b.y, |(_, p)| p.b());
            Rect::new(b.x, top, b.w, (b.b() - top).max(0.0))
        });
        if let Some(cr) = clip {
            c.push_clip(cr);
        }
        c.round(r, 6.0, Color { a: 0.16, ..ring });
        c.round_stroke(r.inset(0.75, 0.75), 6.0, ring, 1.5);
        if clip.is_some() {
            c.pop_clip();
        }
    }
}

pub fn side_row_at(app: &App, x: f32, y: f32) -> Option<usize> {
    let s = app.lay.sidebar;
    let (x, y) = (x - s.x, y - s.y + app.side_scroll);
    // Places answer across the sidebar's full width (the strips beside a pill are not the
    // caption); tag dots only within their own targets.
    side_rects(app).iter().zip(&app.side_rows).position(|(r, row)| match row {
        Row::Item { .. } => y >= r.y && y < r.b(),
        Row::Tag(_) => r.contains(x, y),
        Row::Divider | Row::Spacer | Row::Note { .. } => false,
    })
}

fn side_selected(app: &App, row: &Row) -> bool {
    match row {
        Row::Item { loc, .. } => app.tab().loc.shows(loc),
        Row::Tag(i) => app.tab().loc == Loc::Tag(*i),
        Row::Divider | Row::Spacer | Row::Note { .. } => false,
    }
}

/// The selected place: a quiet accent tint (the accent fill in high contrast).
fn side_tint(t: &Theme) -> Color {
    match t.mode {
        Mode::HighContrast => t.accent,
        _ => Color { a: if t.is_dark() { 0.20 } else { 0.14 }, ..t.accent_glyph },
    }
}

/// The selected place's glass. In light the tint lies on brighter glass; in dark that would take
/// the contrast from the accent icon on it.
pub fn place_tint(t: &Theme) -> Color {
    if t.is_dark() { side_tint(t) } else { over_glass(side_tint(t), lifted(t)) }
}

/// How full a drive is, `u` 0..=1; red when nearly full, as in Explorer.
fn drive_bar(c: &mut Canvas, t: &Theme, bar: Rect, u: f32, ink: Color, selected: bool) {
    let (track, fill) = if t.mode == Mode::HighContrast {
        (with_alpha(ink, 0.35), if selected { ink } else { t.accent })
    } else if u >= 0.9 {
        (with_alpha(t.ink, 0.10), crate::theme::rgb(0xD13438))
    } else {
        (with_alpha(t.ink, 0.10), t.accent_glyph)
    };
    c.round(bar, bar.h / 2.0, track);
    c.round(Rect::new(bar.x, bar.y, (bar.w * u).max(bar.h), bar.h), bar.h / 2.0, fill);
}

fn sidebar(app: &App, c: &mut Canvas, t: &Theme) {
    use crate::phosphor::{Ico, Weight};
    let s = app.lay.sidebar;
    let hc = t.mode == Mode::HighContrast;
    c.push_clip(s);
    let top = s.y - app.side_scroll;
    let mut hover_tag = None;
    for (rr, (k, row)) in side_rects(app).into_iter().zip(app.side_rows.iter().enumerate()) {
        let r = Rect::new(s.x + rr.x, top + rr.y, rr.w, rr.h);
        if r.b() < s.y || r.y > s.b() || crate::tree::folded(row) {
            continue;
        }
        let selected = side_selected(app, row);
        let hover = app.hover == Hit::SideRow(k);
        if let (true, Some(g)) = (selected && matches!(row, Row::Item { .. }), &t.glass) {
            c.pane(r, 8.0, place_tint(t), g);
        } else if selected {
            c.round(r, 6.0, side_tint(t));
        } else if hover && matches!(row, Row::Item { .. } | Row::Tag(_)) {
            c.round(r, 6.0, t.hover);
        }
        let ink = if selected && hc { t.on_accent } else { t.ink };
        let inset = crate::tree::indent(row, r.w);
        match row {
            // Glass over some desktops leaves `ink3` too weak for text here.
            Row::Note { text, .. } => c.text(text, Rect::new(r.x + 36.0 + inset, r.y, r.w - 44.0 - inset, r.h), Font::Side, if t.glass.is_some() { t.ink2 } else { t.ink3 }, Align::Start),
            Row::Spacer => {}
            Row::Divider => c.hline(r.x + 16.0, r.r() - 16.0, c.px(r.cy()), t.edge),
            Row::Tag(i) => {
                c.circle(r.cx(), r.cy(), 7.0, Theme::tag(*i));
                if hc {
                    c.circle_stroke(r.cx(), r.cy(), 7.0, ink, 1.0);
                }
                if hover {
                    hover_tag = Some((*i, r));
                }
            }
            Row::Item { label, ico, eject, usage, loc, twig } => {
                if let Some(open) = twig.open {
                    c.icon(if open { Ico::CaretDown } else { Ico::CaretRight }, Weight::Bold, crate::tree::chevron_rect(row, r), 9.0, if selected && hc { ink } else { t.ink3 });
                }
                // A favourite that is not there now. What the tree shows was just listed.
                let away = twig.root.is_none() && matches!(loc, Loc::Folder(p) if crate::fsys::missing(p));
                let ink = if away { with_alpha(ink, 0.5) } else { ink };
                let (weight, ic) = match (selected, hc) {
                    (true, true) => (Weight::Fill, t.on_accent),
                    (true, false) => (Weight::Fill, t.accent_glyph),
                    (false, true) => (Weight::Bold, t.ink),
                    (false, false) => (Weight::Bold, t.ink2),
                };
                c.icon(*ico, weight, Rect::new(r.x + 8.0 + inset, r.y, 20.0, r.h), 18.0, if away { with_alpha(ic, 0.5) } else { ic });
                let mut lr = Rect::new(r.x + 36.0 + inset, r.y, r.w - 44.0 - inset, r.h);
                if *eject {
                    c.icon(Ico::Eject, Weight::Bold, lr.right(20.0), 14.0, if selected && hc { ink } else { t.ink3 });
                    lr = lr.cut_right(26.0);
                }
                let font = if selected { Font::SideStrong } else { Font::Side };
                match usage {
                    Some(u) => {
                        // Name and bar as one centred block: 19 px line, 6 px gap, 3 px bar.
                        c.text(label, Rect::new(lr.x, r.y + 6.0, lr.w, 19.0), font, ink, Align::Start);
                        let bar = Rect::new(lr.x, r.y + 31.0, lr.w, 3.0);
                        drive_bar(c, t, bar, *u, ink, selected);
                    }
                    None => c.text(label, lr, font, ink, Align::Start),
                }
            }
        }
    }
    // The tag's name while its dot is hovered (the dots carry no text).
    if let Some((i, r)) = hover_tag {
        let name = crate::theme::TAGS[i].1;
        let w = c.measure(name, Font::Caption) + 16.0;
        let x = (r.cx() - w / 2.0).clamp(s.x + 4.0, s.r() - w - 4.0);
        let y = if r.b() + 26.0 <= s.b() { r.b() + 2.0 } else { r.y - 26.0 };
        let tip = Rect::new(x, y, w, 24.0);
        c.round(tip, 6.0, t.card);
        c.round_stroke(tip, 6.0, t.edge, 1.0);
        c.text(name, tip, Font::Caption, t.ink, Align::Center);
    }
    c.pop_clip();
    if app.hover == Hit::SideResize || matches!(app.drag, Drag::Sidebar { .. }) {
        c.vline(s.r() - 1.0, s.y, s.b(), t.edge);
    }
}

// ---- tabs -----------------------------------------------------------------------------------------

fn tab_rects(app: &App, r: Rect) -> (Vec<Rect>, Rect) {
    crate::tabs::rects(app, r)
}

pub fn tab_hit(app: &App, x: f32, y: f32) -> Hit {
    let Some(r) = app.lay.tabs else {
        return Hit::None;
    };
    let (rects, plus) = tab_rects(app, r);
    if plus.contains(x, y) {
        return Hit::NewTab;
    }
    if crate::tabs::list_rect(app).is_some_and(|b| b.contains(x, y)) {
        return Hit::TabList;
    }
    for (k, tr) in rects.iter().enumerate() {
        if tr.contains(x, y) {
            if tr.left(28.0).contains(x, y) {
                return Hit::TabClose(k);
            }
            return Hit::Tab(k);
        }
    }
    Hit::Empty
}

fn tabs(app: &App, c: &mut Canvas, t: &Theme, r: Rect) {
    if t.glass.is_some() {
        return glass_tabs(app, c, t, r);
    }
    let strip = over(t.field, t.card);
    let radius = if app.sidebar_on && !app.maximized {
        layout::CARD_RADIUS
    } else {
        0.0
    };
    c.round_corners(r, [radius, 0.0, 0.0, 0.0], strip, None);
    let (rects, plus) = tab_rects(app, r);
    let clipped = crate::tabs::clip(app, c, r);
    for (k, tr) in crate::tabs::shown(app, &rects) {
        let active = k == crate::panes::start(&app.tabs, app.cur);
        if active {
            c.fill(*tr, t.card);
            c.vline(tr.x, tr.y, tr.b(), t.edge);
            c.vline(tr.r(), tr.y, tr.b(), t.edge);
        } else {
            if app.hover == Hit::Tab(k) || app.hover == Hit::TabClose(k) {
                c.fill(*tr, t.hover);
            }
            c.hline(tr.x, tr.r(), tr.b() - 1.0 / c.scale, t.edge);
        }
        let title = crate::panes::title(&app.tabs, k);
        c.text(
            &title,
            crate::tabs::label(*tr, app.hover == Hit::Tab(k) || app.hover == Hit::TabClose(k)),
            if active { Font::Small } else { Font::Small },
            if active { t.ink } else { t.ink2 },
            Align::Center,
        );
        if app.hover == Hit::Tab(k) || app.hover == Hit::TabClose(k) {
            let x = tr.left(28.0).center(18.0, 18.0).offset(6.0, 0.0);
            if app.hover == Hit::TabClose(k) {
                c.round(x, 4.0, t.hover);
            }
            c.icon(g::TAB_CLOSE, crate::phosphor::Weight::Bold, x, 10.0, t.ink2);
        }
    }
    if clipped {
        c.pop_clip();
        crate::tabs::paint_list(app, c, t, r);
    }
    if app.hover == Hit::NewTab {
        c.round(plus.center(26.0, 24.0), 5.0, t.hover);
    }
    c.icon(g::ADD, crate::phosphor::Weight::Bold, plus, 12.0, t.ink2);
    c.hline(plus.x, plus.r(), plus.b() - 1.0 / c.scale, t.edge);
}

/// The capsule drawn for tab `k` in its slot of the glass look's strip.
pub fn tab_capsule(slot: Rect, k: usize) -> Rect {
    let first = k == 0;
    Rect::new(slot.x + if first { 6.0 } else { 2.0 }, slot.y + 5.0, slot.w - if first { 8.0 } else { 4.0 }, slot.h - 7.0)
}

/// The glass look's tabs: capsules on the content panel, the picked one lifted.
fn glass_tabs(app: &App, c: &mut Canvas, t: &Theme, r: Rect) {
    let (rects, plus) = tab_rects(app, r);
    let clipped = crate::tabs::clip(app, c, r);
    for (k, tr) in crate::tabs::shown(app, &rects) {
        let cap = tab_capsule(*tr, k);
        let active = k == crate::panes::start(&app.tabs, app.cur);
        let hot = app.hover == Hit::Tab(k) || app.hover == Hit::TabClose(k);
        if active {
            raised(c, t, cap);
        } else if hot {
            c.round(cap, cap.h / 2.0, t.hover);
        }
        c.text(&crate::panes::title(&app.tabs, k), if tr.w < 180.0 { crate::tabs::label(cap, hot) } else { cap.inset(30.0, 0.0) }, Font::Small, if active { t.ink } else { t.ink2 }, Align::Center);
        if hot {
            let x = tr.left(28.0).center(18.0, 18.0).offset(6.0, 1.5);
            if app.hover == Hit::TabClose(k) {
                c.round(x, 9.0, t.hover);
            }
            c.icon(g::TAB_CLOSE, crate::phosphor::Weight::Bold, x, 10.0, t.ink2);
        }
    }
    if clipped {
        c.pop_clip();
        crate::tabs::paint_list(app, c, t, r);
    }
    let p = plus.center(26.0, 26.0).offset(0.0, 1.5);
    if app.hover == Hit::NewTab {
        c.round(p, 13.0, t.hover);
    }
    c.icon(g::ADD, crate::phosphor::Weight::Bold, p, 12.0, t.ink2);
}

/// `top` laid over `bottom`, both translucent.
fn over_glass(top: Color, bottom: Color) -> Color {
    let a = top.a + bottom.a * (1.0 - top.a);
    let m = |x: f32, y: f32| (x * top.a + y * bottom.a * (1.0 - top.a)) / a;
    Color { r: m(top.r, bottom.r), g: m(top.g, bottom.g), b: m(top.b, bottom.b), a }
}

/// A dialog's or menu's surface over the window (batch rename, palette, settings).
pub fn popover(c: &mut Canvas, t: &Theme, r: Rect) {
    if let Some(g) = &t.glass {
        c.glow(r, 16.0, 26.0, g.shadow * 1.6);
        c.frost(r, 16.0, 18.0);
        c.pane(r, 16.0, g.pop, g);
        return;
    }
    for (grow, a) in [(10.0, 0.07), (3.0, 0.12)] {
        c.round(r.inset(-grow, -grow).offset(0.0, grow / 2.0), 12.0 + grow, Color { r: 0.0, g: 0.0, b: 0.0, a });
    }
    c.round(r, 12.0, t.card);
    c.round_stroke(r, 12.0, t.edge, 0.0);
}

// ---- list view --------------------------------------------------------------------------------------

/// The list's rows: at least the view's width, more when its columns need it.
pub fn list_width(app: &App) -> f32 {
    let cols: f32 = layout::columns(0.0, app.lay.body.w, &columns::shown(app)).iter().map(|c| c.2).sum();
    (cols + 2.0 * INSET).max(app.lay.body.w)
}

/// Whether the list is sorted by this column, and then whether it ascends.
pub fn sorted_by(app: &App, col: Col) -> Option<bool> {
    let tab = app.tab();
    (!tab.ranked() && tab.sort == col).then_some(tab.asc)
}

pub fn name_col_width(app: &App) -> f32 {
    columns::rects(app).first().map(|c| c.2).unwrap_or(200.0)
}

fn header(app: &App, c: &mut Canvas, t: &Theme, h: Rect) {
    let tab = app.tab();
    c.hline(h.x, h.r(), h.b() - 1.0 / c.scale, t.edge);
    // Columns wider than the window scroll sideways under the card's edges.
    c.push_clip(h);
    let moving = columns::moving(app);
    for (k, (col, cx, cw)) in columns::rects(app).into_iter().enumerate() {
        let r = Rect::new(cx, h.y, cw, h.h);
        let arrow = Hit::HeaderMenu(col);
        let open = crate::sieve::menu(app).is_some_and(|m| m.col == col);
        if app.hover == Hit::Header(col) || app.hover == arrow || open {
            c.round(r.inset(2.0, 3.0), 5.0, t.hover);
        }
        // The arrow of the filter shows under the pointer, for the keyboard, and as a mark while it holds.
        let holds = crate::sieve::holds(tab, col);
        let near = app.hover == Hit::Header(col) || app.hover == arrow || app.kb && app.focus == crate::app::Focus::Bar(Hit::Header(col));
        let shows = holds || open || near && crate::sieve::offered(tab, col);
        if shows {
            let a = r.right(crate::sieve::ARROW - 2.0).inset(0.0, 3.0).cut_right(2.0);
            if app.hover == arrow {
                c.round(a, 5.0, t.hover);
            }
            if holds { crate::sieve::mark(c, a, t.accent_glyph) } else { c.icon(g::DOWN, crate::phosphor::Weight::Bold, a, 10.0, t.ink2) }
        }
        let room = if col == Col::Name { crate::boxes::indent(app) } else { 0.0 };
        header_cell(c, t, r.cut_left(room), columns::title(&tab.loc, col), col, sorted_by(app, col), moving.is_some_and(|m| m.0 == col), shows);
        if k > 0 {
            c.vline(r.x, r.y + 8.0, r.b() - 8.0, t.edge);
        }
    }
    crate::boxes::draw_head(app, c, t);
    if let Some((col, x, line)) = moving {
        let w = columns::rects(app).iter().find(|c| c.0 == col).map_or(0.0, |c| c.2);
        let r = Rect::new(x, h.y, w, h.h);
        c.round(r.inset(2.0, 3.0), 5.0, over(t.hover, t.card));
        header_cell(c, t, r, columns::title(&tab.loc, col), col, None, false, false);
        c.round(Rect::new(line - 1.0, h.y + 4.0, 2.0, h.h - 8.0), 1.0, t.accent_glyph);
    }
    c.pop_clip();
}

/// A column's title with the arrow of the sorting. One being dragged away is faint. `taken`: the
/// right end is the filter's.
#[allow(clippy::too_many_arguments)]
fn header_cell(c: &mut Canvas, t: &Theme, r: Rect, title: &str, col: Col, sorted: Option<bool>, faint: bool, taken: bool) {
    let right = columns::right_aligned(col);
    let pad = if col == Col::Name { 28.0 } else { 8.0 };
    let tr = Rect::new(r.x + pad, r.y, (r.w - pad - 22.0).max(0.0), r.h);
    let ink = if faint { t.ink3 } else if sorted.is_some() { t.ink } else { t.ink2 };
    c.text(title, tr, Font::Small, ink, if right { Align::End } else { Align::Start });
    if let Some(asc) = sorted {
        let w = c.measure(title, Font::Small).min(tr.w);
        let gx = match (right, taken) {
            (true, false) => tr.r() + 2.0,
            (true, true) => (tr.r() - w - 18.0).max(r.x),
            _ => tr.x + w + 4.0,
        };
        c.icon(if asc { g::UP } else { g::DOWN }, crate::phosphor::Weight::Bold, Rect::new(gx, r.y, 14.0, r.h), 10.0, t.ink2);
    }
}

/// fm's own icon for `e` in the current tab, or None where the shell's icon stays: programs,
/// custom folders, drives, and virtual places other than the Recycle Bin.
pub fn own_icon(app: &mut App, e: &fsys::Entry) -> Option<crate::fileicons::Own> {
    // The Bin's row among what takes up space has the Bin's icon.
    if e.shell.is_some() && matches!(app.tab().loc, Loc::Usage { .. }) {
        return None;
    }
    let virt = virtual_place(app, e);
    let dir = app.tab().dir();
    crate::fileicons::own_in(&mut app.icons, e, &dir, virt)
}

/// The current tab shows a shell place whose items keep the shell's icons (all but the bin).
fn virtual_place(app: &App, e: &fsys::Entry) -> bool {
    match &app.tab().loc {
        Loc::Shell { id, .. } => !crate::shellns::is_recycle_bin(id),
        _ => app.tab().is_drive(e),
    }
}

pub fn ensure_icon(app: &mut App, i: usize) -> i32 {
    let tab = &app.tabs[app.cur];
    if tab.icon_idx[i] != i32::MIN {
        return tab.icon_idx[i];
    }
    let dir = tab.dir();
    let e = tab.entries[i].clone();
    let icon = match &e.full {
        _ if matches!(tab.loc, Loc::Shell { .. } | Loc::Computer | Loc::Usage { .. } | Loc::Home) && e.shell.is_some() => app.icons.index_for_shell(e.shell.as_ref().unwrap(), &e),
        Some(p) if tab.is_drive(&e) => crate::devices::icon(p).map_or_else(|| app.icons.index_for_path(p), crate::icons::settled),
        Some(p) => {
            let parent = p.parent().map(|q| q.to_path_buf()).unwrap_or_default();
            app.icons.index(&parent, &e)
        }
        None => app.icons.index(&dir, &e),
    };
    if icon.settled {
        app.tabs[app.cur].icon_idx[i] = icon.index;
    }
    icon.index
}

/// The thumbnail for an item at `px` DIPs. Items fm draws itself only take a real thumbnail (fm's
/// folders never do); the rest fall back to the shell's large icon.
pub fn thumb(c: &Canvas, path: &std::path::Path, e: &fsys::Entry, own: Option<crate::fileicons::Own>, px: f32) -> Option<(windows::Win32::Graphics::Direct2D::ID2D1Bitmap, f32, f32, bool)> {
    if matches!(own, Some(crate::fileicons::Own::Folder(_))) {
        return None;
    }
    crate::thumbs::image(c, path, e.modified, e.attrs, px, own.is_some())
}

/// `thumb` for an item among others: none with "Vždy ikony, nikdy miniatury", but the icon a
/// program or a shortcut has in itself comes the same way.
pub fn thumb_in_list(app: &App, c: &Canvas, path: &std::path::Path, e: &fsys::Entry, own: Option<crate::fileicons::Own>, px: f32) -> Option<(windows::Win32::Graphics::Direct2D::ID2D1Bitmap, f32, f32, bool)> {
    if app.prefs.icons_only && (e.is_dir || !crate::fileicons::SHELL_EXT.contains(&crate::fileicons::ext_of(e).as_str())) {
        return None;
    }
    thumb(c, path, e, own, px)
}

/// The colour of a name that is not selected.
pub fn name_ink(app: &App, t: &Theme, e: &fsys::Entry) -> Color {
    if app.prefs.ntfs_colors { t.name(e.attrs) } else { t.ink }
}

/// Entry `i`'s icon in `r`: fm's own, or the shell's.
#[allow(clippy::too_many_arguments)]
pub fn item_icon(app: &mut App, c: &mut Canvas, t: &Theme, i: usize, e: &fsys::Entry, own: Option<crate::fileicons::Own>, r: Rect, on: Option<Color>, dim: f32) {
    match own {
        Some(o) => crate::fileicons::draw(c, t, o, e, r, on, dim),
        None => {
            let idx = ensure_icon(app, i);
            app.icons.draw(c, idx, r, dim);
        }
    }
}

/// How a selected item looks.
#[derive(Clone, Copy)]
pub struct Picked {
    pub fill: Color,
    /// Its text.
    pub ink: Color,
    /// The colour a small icon glyph takes: the text's where the fill is the accent, its own (None)
    /// on a quiet one.
    pub glyph: Option<Color>,
    /// A frame instead of the fill.
    pub ring: Option<Color>,
}

/// The one place that decides it, for every view.
pub fn picked(app: &App, t: &Theme) -> Picked {
    let used = app.active && app.focus == Focus::Content && !app.guest;
    if t.mode == Mode::HighContrast && app.guest {
        // Its two fills are the same colour, so only a frame tells the pane that is not in use.
        Picked { fill: with_alpha(t.accent, 0.0), ink: t.ink, glyph: None, ring: Some(t.accent) }
    } else if used || t.mode == Mode::HighContrast {
        Picked { fill: t.accent, ink: t.on_accent, glyph: Some(t.on_accent), ring: None }
    } else {
        quiet(app, t)
    }
}

/// What is selected but not where the keyboard is: a passed column, a pane not in use.
pub fn quiet(app: &App, t: &Theme) -> Picked {
    let ring = (t.mode == Mode::HighContrast && app.guest).then_some(t.accent);
    // Where the quiet fill is the accent, a glyph needs the text's colour on it.
    let glyph = (ring.is_none() && t.sel_inactive == t.accent).then_some(t.ink);
    Picked { fill: if ring.is_some() { with_alpha(t.accent, 0.0) } else { t.sel_inactive }, ink: t.ink, glyph, ring }
}

impl Picked {
    /// The colour behind its text.
    pub fn ground(&self, t: &Theme) -> Color {
        if self.ring.is_some() { t.card } else { self.fill }
    }

    /// The ground of one item: a rounded rect.
    pub fn draw(&self, c: &mut Canvas, r: Rect, radius: f32) {
        c.round(r, radius, self.fill);
        if let Some(x) = self.ring {
            c.round_stroke(r, radius, x, 2.0);
        }
    }
}

fn cell_text(app: &App, path: &std::path::Path, e: &fsys::Entry, col: Col) -> String {
    if col == Col::Size && matches!(app.tab().loc, Loc::Usage { .. }) {
        return crate::usage::size_text(app.tab(), e);
    }
    if let Col::Media(p) = col { crate::media::text(app, path, e, p) } else { columns::text(e, col) }
}

fn list_view(app: &mut App, c: &mut Canvas, t: &Theme) {
    let b = app.lay.body;
    let n = app.tab().entries.len();
    if n == 0 {
        empty_state(app, c, t, b);
        return;
    }
    let cols = columns::rects(app);
    let look = picked(app, t);
    let renaming = crate::win::renaming_index(app);
    let geo_groups = app.shown_groups().to_vec();
    // Each group's rows: stripes restart and selections do not merge across a header.
    let span = |i: usize| match geo_groups.get(geo_groups.partition_point(|g| g.start <= i).wrapping_sub(1)) {
        Some(g) => (g.start, g.start + g.len),
        None => (0, n),
    };
    let under_pin = pin_clip(app, c);
    for i in app.visible_items() {
        let r = app.row_rect(i);
        let cap = r.inset(INSET, 0.0);
        let selected = app.tab().sel.is(i);
        let (start, end) = span(i);
        let odd = (i - start) % 2 == 1;
        if selected {
            // Adjacent selected rows merge into one capsule, like Finder.
            let prev = i > start && app.tab().sel.is(i - 1);
            let next = i + 1 < end && app.tab().sel.is(i + 1);
            let rad = 6.0;
            c.round_corners(
                cap,
                [
                    if prev { 0.0 } else { rad },
                    if prev { 0.0 } else { rad },
                    if next { 0.0 } else { rad },
                    if next { 0.0 } else { rad },
                ],
                look.fill,
                look.ring,
            );
        } else if odd {
            c.round(cap, 6.0, t.stripe);
        }
        if app.kb && app.tab().sel.focus == Some(i) && app.focus == Focus::Content && !selected {
            c.round_stroke(cap, 6.0, t.focus, 1.5);
        }
        let e = app.tab().entries[i].clone();
        let (dim, faint) = crate::shell::dim(&e, || app.tab().path_of(i));
        let ink = if selected { look.ink } else { name_ink(app, t, &e) };
        let ink2 = if selected { look.ink } else { t.ink2 };
        let own = own_icon(app, &e);
        let on = look.glyph.filter(|_| selected);
        let path = app.tab().path_of(i);
        for (col, cx, cw) in &cols {
            let cell = Rect::new(*cx, r.y, *cw, r.h);
            match col {
                Col::Name => {
                    crate::boxes::draw(app, c, t, i, selected.then_some(look));
                    let cell = cell.cut_left(crate::boxes::indent(app));
                    let ir = Rect::new(cell.x + 6.0, r.cy() - 8.0, 16.0, 16.0);
                    match own {
                        Some(o) => crate::fileicons::draw(c, t, o, &e, ir, on, dim),
                        None => {
                            let idx = ensure_icon(app, i);
                            app.icons.draw(c, idx, ir, dim);
                        }
                    }
                    crate::overlay::draw(app, c, &path, &e, ir, dim);
                    let mut nr = Rect::new(cell.x + 28.0, r.y, cell.w - 36.0, r.h);
                    let cloud = crate::cloudstate::of(&path, &e);
                    nr = nr.cut_right(crate::cloudstate::marks(c, t, nr, cloud, if selected { look.ink } else { t.ink3 }, on, on.map_or(t.card, |_| look.ground(t))));
                    let mask = crate::tags::mask(&app.tab().path_of(i));
                    if mask != 0 {
                        let bg = if selected {
                            look.ground(t)
                        } else if odd {
                            over(t.stripe, t.card)
                        } else {
                            t.card
                        };
                        // Right after the name (Finder), pulled in when the name is truncated.
                        let w = 10.0 + 6.0 * (mask.count_ones() as f32 - 1.0);
                        let tw = c.measure(e.shown(app.prefs.show_ext), Font::Body);
                        let right = (nr.x + tw + 8.0 + w).min(nr.r() - 2.0);
                        tag_dots(c, mask, right, r.cy(), t.ring(bg));
                        nr = Rect::new(nr.x, nr.y, (right - w - 6.0 - nr.x).max(0.0), nr.h);
                    }
                    if renaming != Some(i) {
                        c.text(e.shown(app.prefs.show_ext), nr, Font::Body, with_alpha(ink, faint), Align::Start);
                    }
                }
                Col::Tags => {
                    let mask = crate::tags::mask(&app.tab().path_of(i));
                    if mask != 0 {
                        let bg = if selected { look.ground(t) } else if odd { over(t.stripe, t.card) } else { t.card };
                        tag_dots(c, mask, cell.x + 18.0 + 6.0 * (mask.count_ones() as f32 - 1.0), r.cy(), t.ring(bg));
                    }
                }
                Col::Location => {
                    let loc = c.fit_path(&columns::location(&e), Font::Body, cell.w - 16.0);
                    c.text(&loc, cell.inset(8.0, 0.0), Font::Body, ink2, Align::Start);
                }
                Col::Share => crate::usage::cell(app, c, t, &e, cell, ink2, selected),
                Col::Compare => crate::compare::cell(app, c, &e, cell, ink, ink2),
                Col::Ticked => crate::dups::tick_box(c, t, cell, crate::dups::ticked(app.tab(), i) == Some(true), look.ink, look.ground(t), on.is_some()),
                Col::Advice => c.text(crate::dups::advice(app.tab(), i), cell.inset(8.0, 0.0), Font::Body, ink2, Align::Start),
                _ if columns::right_aligned(*col) => c.text(&cell_text(app, &path, &e, *col), Rect::new(cell.x, r.y, (cell.w - 22.0).max(0.0), r.h), Font::Body, ink2, Align::End),
                _ => c.text(&cell_text(app, &path, &e, *col), cell.inset(8.0, 0.0), Font::Body, ink2, Align::Start),
            }
        }
    }
    if under_pin {
        c.pop_clip();
    }
    group_headers(app, c, t);
}

/// Items are not painted under the pinned group header (the glass look's sheet is translucent, so
/// covering them would not hide them). Returns whether a clip was pushed.
fn pin_clip(app: &App, c: &mut Canvas) -> bool {
    let Some((_, r)) = app.pinned_header() else { return false };
    let b = app.lay.body;
    c.push_clip(Rect::new(b.x, r.b(), b.w, (b.b() - r.b()).max(0.0)));
    true
}

/// Group by headers, then the one pinned to the top over the rows scrolling under it.
pub fn group_headers(app: &App, c: &mut Canvas, t: &Theme) {
    let groups = app.shown_groups();
    if groups.is_empty() {
        return;
    }
    let b = app.lay.body;
    let pinned = app.pinned_header();
    for (g, gr) in groups.iter().enumerate() {
        let r = app.group_header_rect(g);
        if r.b() <= b.y || r.y >= b.b() || pinned.is_some_and(|(p, _)| p == g) {
            continue;
        }
        group_header(app, c, t, r, g, gr);
    }
    if let Some((g, r)) = pinned {
        group_header(app, c, t, r, g, &groups[g]);
    }
}

/// Room after a header's label for the count and the arrow.
const AFTER_LABEL: f32 = 8.0 + 26.0;

/// Where the header in `r` has its text, and the arrow after it.
pub fn group_parts(app: &App, r: Rect, gr: &crate::groups::Group) -> (Rect, Rect) {
    // Aligned with the items: the list's icon column, or the icon grid's left edge.
    let (left, right) = if app.tab().view.is_grid() {
        let g = app.grid();
        (g.x0 + 8.0, g.x0 + g.cols as f32 * g.tile_w - 8.0)
    } else {
        (r.x + INSET + 6.0, r.r() - INSET)
    };
    let text = Rect::new(left, r.b() - 26.0, (right - left).max(0.0), 22.0);
    let w = |s: &str, f: Font| app.gfx().map_or(0.0, |g| g.measure(s, f));
    let count = w(&gr.len.to_string(), Font::Small);
    let end = text.x + w(&gr.label, Font::BodyStrong).min((text.w - count - AFTER_LABEL).max(0.0)) + 8.0 + count;
    (text, Rect::new(end + 2.0, text.y, 24.0, text.h))
}

fn group_header(app: &App, c: &mut Canvas, t: &Theme, r: Rect, g: usize, gr: &crate::groups::Group) {
    let (text, fold) = group_parts(app, r, gr);
    // A long label (a file's name) leaves room for the rest.
    let label = text.cut_right((c.measure(&gr.len.to_string(), Font::Small) + AFTER_LABEL).min(text.w));
    let w = c.measure(&gr.label, Font::BodyStrong).min(label.w);
    c.text(&gr.label, label, Font::BodyStrong, t.ink, Align::Start);
    c.text(&gr.len.to_string(), Rect::new(text.x + w + 8.0, text.y, 80.0, text.h), Font::Small, t.ink3, Align::Start);
    if app.hover == Hit::GroupFold(g) {
        c.round(fold.inset(1.0, 0.0), 5.0, t.hover);
    }
    c.icon(if gr.closed { g::RIGHT } else { g::DOWN }, crate::phosphor::Weight::Bold, fold, 10.0, t.ink3);
    c.hline(text.x, text.r(), r.b() - 1.0, t.edge);
}

pub fn empty_state(app: &App, c: &mut Canvas, t: &Theme, b: Rect) {
    let tab = app.tab();
    let (glyph, title, hint) = match (&tab.error, &tab.loc) {
        (Some(err), _) => (
            g::WARN,
            err.clone(),
            crate::placebar::hint(app).unwrap_or_else(|| "Zkuste to znovu (F5), nebo se vraťte zpět.".into()),
        ),
        (None, _) if crate::sieve::on(tab) && !crate::sieve::whole(tab).is_empty() => (
            g::SEARCH,
            "Filtru nic neodpovídá".into(),
            "Zrušíte ho klávesou Esc nebo dole v okně.".into(),
        ),
        (None, Loc::Search { text, .. }) if text.is_empty() => (
            g::SEARCH,
            "Začněte psát".into(),
            "Hledá se v názvech souborů na discích. Co chybí, řekne lišta nad seznamem.".into(),
        ),
        (None, _) if !tab.loading && crate::search::on(tab) && crate::search::problem(tab).is_some() => {
            let (title, hint) = crate::search::problem(tab).unwrap_or_default();
            (g::SEARCH, title, hint.into())
        }
        (None, Loc::Search { scope: None, text }) if crate::filters::has_contents(text) => (
            g::SEARCH,
            "Vyberte složku".into(),
            "Obsah souborů se prohledává vždy v jedné složce a jejích podsložkách.".into(),
        ),
        (None, Loc::Search { .. }) if crate::search::walking(tab) => (
            g::SEARCH,
            "Prohledávám…".into(),
            "Co se najde, ukáže se hned.".into(),
        ),
        (None, Loc::Search { .. }) if crate::search::elsewhere::hint(tab).is_some() => (
            g::SEARCH,
            "Zatím nic nenalezeno".into(),
            crate::search::elsewhere::hint(tab).unwrap_or_default(),
        ),
        (None, Loc::Search { scope: None, .. }) if crate::search::indexing().is_some() => (
            g::SEARCH,
            "Zatím nic".into(),
            "Disk se ještě indexuje, výsledky se doplní samy.".into(),
        ),
        (None, Loc::Search { .. }) => (
            g::SEARCH,
            "Nic nenalezeno".into(),
            "Zkuste kratší nebo jiný výraz.".into(),
        ),
        // An empty folder being refreshed still reads as empty.
        (None, _) if tab.loading && tab.loaded_dir.is_none() => {
            let (title, hint) = crate::app::waiting_text(tab);
            (g::SEARCH, title.into(), hint.into())
        }
        (None, _) if crate::search::on(tab) => (
            g::SEARCH,
            "Nic nenalezeno".into(),
            "Zkuste kratší nebo jiný výraz.".into(),
        ),
        (None, Loc::Usage { .. }) => {
            let (title, hint) = crate::usage::empty(tab);
            (g::EMPTY, title.into(), hint.into())
        }
        (None, Loc::Shell { id, .. }) if crate::shellns::is_recycle_bin(id) => (
            g::EMPTY,
            "Koš je prázdný".into(),
            "Smazané položky tu zůstanou, dokud koš nevysypete.".into(),
        ),
        (None, Loc::Shell { id, .. }) if crate::shellns::is_network(id) => (
            g::EMPTY,
            "V síti nebyla nalezena žádná zařízení".into(),
            "Zapněte zjišťování sítě v Nastavení › Síť a internet.".into(),
        ),
        (None, Loc::Shell { .. }) => (
            g::EMPTY,
            "Nic tu není".into(),
            "Zkuste to znovu (F5).".into(),
        ),
        (None, Loc::Tag(_)) => (
            g::EMPTY,
            "Žádné soubory s tímto štítkem".into(),
            "Štítek přidáte z místní nabídky souboru.".into(),
        ),
        (None, Loc::Recents) => (
            g::EMPTY,
            "Zatím žádné nedávné soubory".into(),
            "Objeví se tu soubory, které otevřete.".into(),
        ),
        (None, Loc::Duplicates(_)) => {
            let (title, hint) = crate::dups::empty(tab);
            (g::EMPTY, title.into(), hint)
        }
        (None, Loc::Shelf) => (
            g::EMPTY,
            "Polička je prázdná".into(),
            "Soubory sem přidáte příkazem Odložit na poličku (Ctrl+Shift+O).".into(),
        ),
        (None, Loc::Home) => (g::EMPTY, "Tady zatím nic není".into(), String::new()),
        (None, Loc::Computer) => (
            g::EMPTY,
            "Žádné jednotky".into(),
            "Zkuste to znovu (F5).".into(),
        ),
        _ => (
            g::EMPTY,
            "Složka je prázdná".into(),
            "Novou složku vytvoříte klávesami Ctrl+Shift+N.".into(),
        ),
    };
    let mid = b.center(b.w.min(420.0), 120.0);
    c.icon(glyph, crate::phosphor::Weight::Bold, mid.top(40.0), 28.0, t.ink3);
    c.text(
        &title,
        Rect::new(mid.x, mid.y + 48.0, mid.w, 24.0),
        Font::BodyStrong,
        t.ink2,
        Align::Center,
    );
    // What was not searched may take a few lines.
    if hint.contains('\n') {
        return c.text_wrapped(&hint, Rect::new(mid.x, mid.y + 73.0, mid.w, 80.0), Font::Small, t.ink3, Align::Center);
    }
    c.text(
        &hint,
        Rect::new(mid.x, mid.y + 72.0, mid.w, 20.0),
        Font::Small,
        t.ink3,
        Align::Center,
    );
}

// ---- tiles view ---------------------------------------------------------------------------------------

/// A tile's icon square and its name line (the rename field goes there).
pub fn tiles_parts(app: &App, i: usize) -> (Rect, Rect) {
    let r = app.tile_rect(i).inset(4.0, 3.0);
    let icon = Rect::new(r.x + 8.0, r.cy() - 24.0, 48.0, 48.0);
    let x = icon.r() + 10.0;
    // Name, kind and size as one block beside the icon; a folder has only the first two.
    let sized = app.tab().entries.get(i).is_some_and(|e| e.size_known() || drive_of(app, e).is_some());
    let lines = if sized { 3.0 } else { 2.0 };
    (icon, Rect::new(x, r.cy() - 9.0 * lines, (r.r() - 10.0 - x).max(0.0), 18.0))
}

/// A drive in "Tento počítač" or „Domů“ whose room is known.
fn drive_of(app: &App, e: &fsys::Entry) -> Option<(u64, u64)> {
    e.full.as_deref().filter(|_| app.tab().is_drive(e)).and_then(crate::facts::drive)
}

fn tiles_view(app: &mut App, c: &mut Canvas, t: &Theme) {
    let n = app.tab().entries.len();
    if n == 0 {
        empty_state(app, c, t, app.lay.body);
        return;
    }
    let look = picked(app, t);
    let renaming = crate::win::renaming_index(app);
    let under_pin = pin_clip(app, c);
    for i in app.visible_items() {
        let r = app.tile_rect(i).inset(4.0, 3.0);
        let selected = app.tab().sel.is(i);
        if selected {
            look.draw(c, r, 8.0);
        } else if app.kb && app.tab().sel.focus == Some(i) && app.focus == Focus::Content {
            c.round_stroke(r, 8.0, t.focus, 1.5);
        }
        let e = app.tab().entries[i].clone();
        let (dim, faint) = crate::shell::dim(&e, || app.tab().path_of(i));
        let (icon, name) = tiles_parts(app, i);
        let own = own_icon(app, &e);
        let path = app.tab().path_of(i);
        match thumb_in_list(app, c, &path, &e, own, icon.w) {
            Some((bmp, w, h, is_thumb)) => {
                let is_thumb = is_thumb && !e.is_dir && !crate::overlay::is_link(&e);
                let k = (icon.w / w).min(icon.h / h);
                let k = if is_thumb { k } else { k.min(1.0).max(icon.w / w.max(h)) };
                let dst = icon.center(w * k, h * k).snap(c.scale);
                c.bitmap(&bmp, dst, dim);
                if is_thumb {
                    c.round_stroke(dst, 2.0, t.edge, 0.0);
                }
            }
            None => item_icon(app, c, t, i, &e, own, icon, look.glyph.filter(|_| selected), dim),
        }
        crate::overlay::draw(app, c, &path, &e, icon, dim);
        crate::boxes::draw(app, c, t, i, selected.then_some(look));
        let (ink, ink2) = if selected { (look.ink, look.ink) } else { (name_ink(app, t, &e), t.ink2) };
        let mut name_r = name;
        let mask = crate::tags::mask(&path);
        if mask != 0 {
            let w = 10.0 + 6.0 * (mask.count_ones() as f32 - 1.0);
            let tw = c.measure(e.shown(app.prefs.show_ext), Font::Body);
            let right = (name.x + tw + 8.0 + w).min(name.r() - 2.0);
            tag_dots(c, mask, right, name.cy(), t.ring(if selected { look.ground(t) } else { t.card }));
            name_r = Rect::new(name.x, name.y, (right - w - 6.0 - name.x).max(0.0), name.h);
        }
        if renaming != Some(i) {
            c.text(e.shown(app.prefs.show_ext), name_r, Font::Body, with_alpha(ink, faint), Align::Start);
        }
        let line = |k: f32| Rect::new(name.x, name.y + 18.0 * k, name.w, 18.0);
        if let Some((total, free)) = drive_of(app, &e) {
            let bar = Rect::new(name.x, name.y + 24.0, name.w, 4.0);
            if selected && t.mode != Mode::HighContrast {
                c.round(bar.inset(-2.0, -2.0), 4.0, t.card);
            }
            drive_bar(c, t, bar, 1.0 - free as f32 / total as f32, ink, selected);
            c.text(&format!("Volné: {} z {}", fsys::format_size(free), fsys::format_size(total)), line(2.0), Font::Small, ink2, Align::Start);
            continue;
        }
        c.text(&columns::text(&e, Col::Kind), line(1.0), Font::Small, with_alpha(ink2, faint), Align::Start);
        // Files show their size; folders theirs once the index has reported it.
        if e.size_known() {
            c.text(&fsys::format_size(e.size), line(2.0), Font::Small, with_alpha(ink2, faint * 0.8), Align::Start);
        }
    }
    if under_pin {
        c.pop_clip();
    }
    group_headers(app, c, t);
}

// ---- icon view ----------------------------------------------------------------------------------------

pub fn tile_parts(app: &App, i: usize) -> (Rect, Rect) {
    let r = app.tile_rect(i);
    let s = app.icon_size();
    let icon = Rect::new(r.cx() - s / 2.0, r.y + 6.0, s, s);
    let name = Rect::new(r.x + 4.0, icon.b() + 6.0, r.w - 8.0, 34.0);
    (icon, name)
}

pub fn tile_hit(app: &App, i: usize, x: f32, y: f32) -> bool {
    let (icon, name) = tile_parts(app, i);
    icon.inset(-4.0, -4.0).contains(x, y) || name.contains(x, y) || crate::boxes::at(app, i, x, y)
}

fn icon_view(app: &mut App, c: &mut Canvas, t: &Theme) {
    let b = app.lay.body;
    let n = app.tab().entries.len();
    if n == 0 {
        empty_state(app, c, t, b);
        return;
    }
    let look = picked(app, t);
    let renaming = crate::win::renaming_index(app);
    let under_pin = pin_clip(app, c);
    for i in app.visible_items() {
        let (icon, name) = tile_parts(app, i);
        let selected = app.tab().sel.is(i);
        let e = app.tab().entries[i].clone();
        if selected && t.mode == Mode::HighContrast {
            // A faint ground does not show on black: a frame in the system's selection colour.
            c.round_stroke(icon.inset(-6.0, -6.0), 8.0, t.accent, 2.0);
        } else if selected {
            c.round(
                icon.inset(-6.0, -6.0),
                8.0,
                if t.is_dark() {
                    Color {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 0.10,
                    }
                } else {
                    Color {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.08,
                    }
                },
            );
        }
        if app.kb && app.tab().sel.focus == Some(i) && app.focus == Focus::Content && !selected {
            c.round_stroke(icon.inset(-6.0, -6.0), 8.0, t.focus, 1.5);
        }
        let own = own_icon(app, &e);
        let (dim, faint) = crate::shell::dim(&e, || app.tab().path_of(i));
        let path = app.tab().path_of(i);
        match thumb_in_list(app, c, &path, &e, own, icon.w) {
            Some((bmp, w, h, is_thumb)) => {
                let is_thumb = is_thumb && !e.is_dir && !crate::overlay::is_link(&e);
                let k = (icon.w / w).min(icon.h / h);
                let k = if is_thumb { k } else { k.min(1.0).max(icon.w / w.max(h)) };
                let r = Rect::new(icon.cx() - w * k / 2.0, icon.b() - h * k, w * k, h * k).snap(c.scale);
                c.bitmap(&bmp, r, dim);
                if is_thumb {
                    // Photos and pages get a hairline frame, like Finder.
                    c.round_stroke(r, 2.0, t.edge, 0.0);
                }
            }
            None => item_icon(app, c, t, i, &e, own, icon, None, dim),
        }
        crate::overlay::draw(app, c, &path, &e, icon, dim);
        crate::boxes::draw(app, c, t, i, None);
        if renaming == Some(i) {
            continue;
        }
        let tw = c.measure(e.shown(app.prefs.show_ext), Font::Small);
        let one_line = tw <= name.w - 8.0;
        let text_r = if one_line { name.top(18.0) } else { name };
        let mask = crate::tags::mask(&path);
        if mask != 0 {
            // Finder puts the dots just before the name.
            let right = if one_line {
                name.cx() - tw / 2.0 - 5.0
            } else {
                name.x + 12.0 + 6.0 * (mask.count_ones() as f32 - 1.0)
            };
            tag_dots(c, mask, right, name.y + 9.0, t.ring(t.card));
        }
        if selected {
            let bw = (tw + 10.0).min(name.w);
            let cap = if one_line {
                Rect::new(name.cx() - bw / 2.0, name.y, bw, 18.0)
            } else {
                name
            };
            look.draw(c, cap, 5.0);
        }
        let ink = if selected { look.ink } else { name_ink(app, t, &e) };
        if one_line {
            c.text(
                e.shown(app.prefs.show_ext),
                text_r,
                Font::Small,
                with_alpha(ink, faint),
                Align::Center,
            );
            if let Some((_, free)) = drive_of(app, &e) {
                c.text(&format!("{} volných", fsys::format_size(free)), Rect::new(name.x, name.y + 18.0, name.w, 16.0), Font::Caption, t.ink3, Align::Center);
            }
        } else {
            c.text_wrapped(
                e.shown(app.prefs.show_ext),
                text_r.inset(4.0, 1.0),
                Font::Small,
                with_alpha(ink, faint),
                Align::Center,
            );
        }
    }
    if under_pin {
        c.pop_clip();
    }
    group_headers(app, c, t);
}

fn band(app: &App, c: &mut Canvas, t: &Theme) {
    if let Some(band) = app.band_rect() {
        c.fill(band, with_alpha(t.accent, 0.15));
        c.round_stroke(band, 0.0, with_alpha(t.accent, 0.7), 0.0);
    }
}

// ---- status / path bar -------------------------------------------------------------------------------------

/// Who gets which part of the bottom bar, left to right: path, progress strip, count, icon-size
/// slider, the button that closes a pane. What is not there has width 0.
#[derive(Clone, Copy, Debug)]
pub struct BarSlots {
    /// The crumbs start 12 px into the bar and end here; left of their start: no room for them.
    pub path_end: f32,
    pub strip: Rect,
    /// As wide as its text ([`bar_text`] says how wide at most); the text ends at its right edge.
    pub count: Rect,
    pub slider: Rect,
    pub close: Rect,
    /// What the path may take while it is typed: all up to the strip, else to the close button.
    pub edit: Rect,
}

/// The path keeps this much beside a progress strip and an overview's numbers; the count goes first.
pub const PATH_MIN: f32 = 160.0;

/// „…“ with its chevron.
const PATH_MORE: f32 = 34.0;

/// The icon-size slider with the space around it.
const SLIDER_W: f32 = 142.0;

/// The bottom bar's parts. Painting, clicks, Tab and screen readers all take them from here.
pub fn bar_slots(app: &App) -> BarSlots {
    slots_of(app, app.cur)
}

/// The same in the bar of pane `k`, which need not be the one in use.
pub fn slots_of(app: &App, k: usize) -> BarSlots {
    let s = crate::panes::lay(app, k).status;
    let least = if crate::sieve::on(&app.tabs[k]) { crate::sieve::PILL } else { 0.0 };
    slots(s, has_slider(app, k), bar_text(app, k).1, least, crate::progress::view::strip_w(app, s), close_w(app))
}

/// Half a card has no room for it.
fn has_slider(app: &App, k: usize) -> bool {
    app.tabs[k].view == View::Icons && crate::panes::other(app).is_none()
}

/// The bar's text and its width. In a pane too narrow for the path beside it only what comes first
/// in it; so in any overview, whose numbers would otherwise end in the middle of one.
pub fn bar_text(app: &App, k: usize) -> (String, f32) {
    let mut s = status_line(app, k);
    let Some(g) = app.gfx() else { return (s, 0.0) };
    let bar = crate::panes::lay(app, k).status;
    let strip = crate::progress::view::strip_w(app, bar);
    let room = bar.w - close_w(app) - 44.0 - PATH_MIN - if strip > 0.0 { strip + 16.0 } else { 0.0 } - if has_slider(app, k) { SLIDER_W } else { 0.0 };
    let overview = matches!(app.tabs[k].loc, Loc::Usage { .. } | Loc::Duplicates(_));
    // With a filter on it is a button (sieve.rs).
    let room = if crate::sieve::on(&app.tabs[k]) { room - crate::sieve::PILL } else { room };
    let mut w = g.measure(&s, Font::Caption);
    while w > room && (overview || crate::panes::other(app).is_some()) {
        // A comma in a name is not where a part ends.
        let Some(end) = s.rfind(", ").filter(|_| !s.contains('„')) else { break };
        s.truncate(end);
        w = g.measure(&s, Font::Caption);
    }
    if crate::sieve::on(&app.tabs[k]) {
        return (s, w.min(260.0) + crate::sieve::PILL);
    }
    (s, w.min(if overview { room.max(260.0) } else { 260.0 }))
}

/// Width of the button that closes this pane, with the space around it.
pub fn close_w(app: &App) -> f32 {
    if crate::panes::other(app).is_some() { 34.0 } else { 0.0 }
}

/// The button itself, clear of the glass panel's round corner.
pub fn close_rect(app: &App) -> Rect {
    let r = bar_slots(app).close;
    if r.w > 0.0 { Rect::new(r.x + 2.0, r.cy() - 11.0, 24.0, 22.0) } else { r }
}

/// `least`: what of the count always stays, the button of a filter.
fn slots(s: Rect, slider: bool, text_w: f32, least: f32, strip_w: f32, close_w: f32) -> BarSlots {
    let close = s.right(close_w);
    let s = s.cut_right(close_w);
    let slider = if slider { s.right(150.0).inset(16.0, 0.0) } else { Rect::default() };
    let slider_w = if slider.w > 0.0 { SLIDER_W } else { 0.0 };
    let right = s.cut_right(12.0).cut_right(slider_w);
    let mut count = right.right(text_w.min((right.w - 8.0).max(0.0)));
    if strip_w <= 0.0 {
        return BarSlots { path_end: s.r() - 12.0 - slider_w - text_w - 20.0, strip: Rect::default(), count, slider, close, edit: s };
    }
    // Beside a strip the count is whole or not there (but for `least`): half a number says nothing.
    if 12.0 + PATH_MIN + 20.0 + strip_w + 16.0 + text_w > right.w {
        count = right.right(least);
    }
    let end = if count.w > 0.0 { count.x - 16.0 } else { right.r() };
    let strip = Rect::new(s.x, s.y, end - s.x, s.h).cut_left(12.0).right(strip_w);
    BarSlots { path_end: strip.x - 20.0, strip, count, slider, close, edit: s.cut_right(s.r() - strip.x) }
}

/// The empty part of the path bar, after the crumbs.
pub fn path_rest(app: &App) -> Rect {
    let s = app.lay.status;
    let x = crumb_layout(app).last().map_or(s.x + 12.0, |c| c.0.r());
    let end = bar_slots(app).path_end.max(x);
    Rect::new(x, s.y, end - x, s.h)
}

/// Every folder on the way to the place on show, and the place itself.
fn crumbs(app: &App) -> Vec<(Loc, String)> {
    match &app.tab().loc {
        Loc::Folder(p) => {
            let mut v = vec![(Loc::Computer, "Tento počítač".to_string())];
            v.extend(
                fsys::crumbs(p)
                    .into_iter()
                    .map(|(p, n)| (Loc::Folder(p), n)),
            );
            v
        }
        Loc::Usage { dir, .. } => {
            let up = fsys::crumbs(dir).into_iter().map(|(dir, n)| (Loc::Usage { dir, files: false }, n));
            std::iter::once((Loc::Computer, "Tento počítač".to_string())).chain(up).collect()
        }
        // The folders lead to themselves; what was searched for stands at the end.
        here @ Loc::Duplicates(root) => {
            let up = fsys::crumbs(root).into_iter().map(|(p, n)| (Loc::Folder(p), n));
            std::iter::once((Loc::Computer, "Tento počítač".to_string())).chain(up).chain([(here.clone(), "Duplicity".to_string())]).collect()
        }
        Loc::Shell { id, name } => crate::shellns::crumbs(id, name),
        other => vec![(other.clone(), other.title())],
    }
}

/// The folders at the beginning of the path that have no room on the bar.
pub fn hidden_crumbs(app: &App) -> Vec<(Loc, String)> {
    let Some(first) = crumb_path(app, 0) else { return Vec::new() };
    crumbs(app).into_iter().take_while(|c| c.0 != first).collect()
}

/// „…“ before the first crumb, when some are left out.
pub fn path_more(app: &App) -> Option<Rect> {
    let (first, x) = (crumb_layout(app).first()?.0, app.lay.status.x + 12.0);
    (first.x > x).then(|| Rect::new(x, first.y, first.x - x, first.h))
}

/// Crumb rectangles and their locations, left to right.
pub fn crumb_layout(app: &App) -> Vec<(Rect, Loc, String)> {
    let s = app.lay.status;
    let mut out = Vec::new();
    let crumbs = crumbs(app);
    let Some(gfx) = app.gfx() else { return out };
    let mut x = s.x + 12.0;
    let max_x = bar_slots(app).path_end;
    // Collapse leading crumbs when the bar is too narrow.
    let widths: Vec<f32> = crumbs
        .iter()
        .map(|(_, n)| gfx.measure(n, Font::Small) + 10.0)
        .collect();
    let total: f32 = widths.iter().map(|w| w + 14.0).sum();
    let mut skip = 0;
    let mut t = total;
    while t > max_x - x && skip + 1 < crumbs.len() {
        // (As long as a folder still has room beside it.)
        if skip == 0 && max_x - x >= PATH_MORE + 24.0 {
            x += PATH_MORE;
        }
        t -= widths[skip] + 14.0;
        skip += 1;
    }
    for (k, ((loc, name), w)) in crumbs.into_iter().zip(widths).enumerate() {
        if k < skip {
            continue;
        }
        if max_x - x < 24.0 {
            break; // too narrow: the status text keeps its place
        }
        let w = w.min(max_x - x);
        out.push((Rect::new(x, s.y + 4.0, w, s.h - 8.0), loc, name));
        x += w + 14.0;
    }
    out
}

pub fn crumb_path(app: &App, k: usize) -> Option<Loc> {
    crumb_layout(app).into_iter().nth(k).map(|c| c.1)
}

pub fn slider_set(app: &mut App, x: f32) {
    let r = bar_slots(app).slider;
    // Another view was picked by keyboard while the slider was held.
    if r.w <= 0.0 {
        return;
    }
    let f = ((x - r.x) / r.w).clamp(0.0, 1.0);
    let size = (32.0 + f * (256.0 - 32.0)).round() / 8.0 * 8.0;
    if size != app.icon_size() {
        app.tab_mut().icon = size;
        app.relayout();
        app.invalidate();
    }
}

pub fn status_hit(app: &App, x: f32, y: f32) -> Hit {
    if bar_slots(app).close.contains(x, y) {
        return Hit::PaneClose(app.tab().right as usize);
    }
    if crate::win::path_editing(app) {
        return Hit::PathBar;
    }
    let slider = bar_slots(app).slider;
    if slider.w > 0.0 && slider.inset(-4.0, 0.0).contains(x, y) {
        return Hit::IconSlider;
    }
    if path_more(app).is_some_and(|r| r.contains(x, y)) {
        return Hit::PathMore;
    }
    if crate::sieve::pill(app).is_some_and(|r| r.contains(x, y)) {
        return Hit::SieveOff;
    }
    let crumbs = crumb_layout(app);
    if let Some(k) = crumbs.iter().position(|(r, ..)| r.contains(x, y)) {
        return Hit::Crumb(k);
    }
    (0..crumbs.len().saturating_sub(1))
        .find(|&k| chevron_rect(crumbs[k].0).contains(x, y))
        .map_or(Hit::PathBar, Hit::CrumbMenu)
}

/// The chevron after a crumb; it opens the folder's subfolders.
pub fn chevron_rect(crumb: Rect) -> Rect {
    Rect::new(crumb.r(), crumb.y, 14.0, crumb.h)
}

/// Screen point under chevron `k` for a menu that opens upward from the path bar.
pub fn chevron_anchor(app: &App, k: usize) -> Option<(f32, f32)> {
    crumb_layout(app).get(k).map(|(r, ..)| {
        let c = chevron_rect(*r);
        (c.x, c.y)
    })
}

fn status(app: &App, c: &mut Canvas, t: &Theme) {
    let s = app.lay.status;
    c.hline(s.x, s.r(), s.y, t.edge);
    let close = close_rect(app);
    if close.w > 0.0 {
        let h = Hit::PaneClose(app.tab().right as usize);
        if app.hover == h {
            c.round(close, t.round(5.0, close.h), if app.pressed == h { t.press } else { t.hover });
        }
        c.icon(g::TAB_CLOSE, crate::phosphor::Weight::Bold, close, 10.0, if app.hover == h { t.ink } else { t.ink3 });
    }
    if crate::address::paint(app, c, t) {
        return;
    }
    if let Some(r) = path_more(app) {
        if app.hover == Hit::PathMore {
            c.round(r, 5.0, t.hover);
        }
        c.icon(g::MORE, crate::phosphor::Weight::Bold, r.cut_right(14.0), 13.0, t.ink2);
        c.icon(g::RIGHT, crate::phosphor::Weight::Bold, chevron_rect(r.cut_right(14.0)), 10.0, t.ink3);
    }
    let crumbs = crumb_layout(app);
    let last = crumbs.len().saturating_sub(1);
    for (k, (r, _, name)) in crumbs.iter().enumerate() {
        if app.hover == Hit::Crumb(k) {
            c.round(*r, 5.0, t.hover);
        }
        c.text(
            name,
            r.inset(5.0, 0.0),
            Font::Small,
            if k == last && !app.guest { t.ink } else { t.ink2 },
            Align::Start,
        );
        if k < last {
            let ch = chevron_rect(*r);
            if app.hover == Hit::CrumbMenu(k) {
                c.round(ch, 4.0, t.hover);
            }
            c.icon(g::RIGHT, crate::phosphor::Weight::Bold, ch, 10.0, t.ink3);
        }
    }
    let BarSlots { count, slider: sr, .. } = bar_slots(app);
    if sr.w > 0.0 {
        let f = (app.icon_size() - 32.0) / (256.0 - 32.0);
        c.round(Rect::new(sr.x, sr.cy() - 2.0, sr.w, 4.0), 2.0, t.field);
        // The field has the colour of the card there: only a line shows how far the slider goes.
        if t.mode == Mode::HighContrast {
            c.round_stroke(Rect::new(sr.x, sr.cy() - 3.0, sr.w, 6.0), 3.0, t.ink, 1.0);
        }
        c.round(
            Rect::new(sr.x, sr.cy() - 2.0, sr.w * f, 4.0),
            2.0,
            t.accent_glyph,
        );
        let kx = sr.x + sr.w * f;
        c.circle(
            kx,
            sr.cy(),
            7.0,
            if t.is_dark() {
                if t.glass.is_some() { over(lifted(t), t.chrome) } else { crate::theme::rgb(0x454545) }
            } else {
                crate::theme::rgb(0xFFFFFF)
            },
        );
        c.circle_stroke(kx, sr.cy(), 7.0, t.edge, 1.0);
        c.circle(kx, sr.cy(), 3.5, t.accent_glyph);
    }
    if let Some(r) = crate::shelfbar::chip(app) {
        crate::shelfbar::paint_chip(app, c, t, r);
    } else if let Some(r) = crate::sieve::pill(app) {
        crate::sieve::paint_pill(app, c, t, r, &bar_text(app, app.cur).0);
    } else if count.w > 0.0 {
        // The box is wider than the text, so that rounding never cuts its end.
        let w = if count.w > 260.0 { count.w + 2.0 } else { 260.0 }.min(count.r() - s.x - 8.0);
        c.text(&bar_text(app, app.cur).0, Rect::new(count.r() - w, s.y, w, s.h), Font::Caption, t.ink3, Align::End);
    }
}

/// A slow lookup under way, or the item count, of pane `k`.
pub fn status_line(app: &App, k: usize) -> String {
    crate::address::waiting(app, k).unwrap_or_else(|| status_text(app, k))
}

/// Where the short message lies: over the bottom of the list, as wide as its text needs.
pub fn note_rect(app: &App) -> Option<Rect> {
    let n = app.status_note.as_ref()?;
    let gfx = app.gfx()?;
    // In the middle of both panes, whichever is in use.
    let b = crate::panes::bodies(app);
    let max = (b.w - 32.0).min(560.0);
    let w = (gfx.measure(&n.text, Font::Small) + 1.0).min(max - 50.0);
    let (_, h) = gfx.text_layout(&n.text, Font::Small, w)?;
    let (w, h) = (w + 50.0, h + 20.0);
    let r = Rect::new(b.cx() - w / 2.0, b.b() - h - 14.0, w, h);
    // Not under the panel of file operations: above it.
    let up = crate::progress::view::panel_rect(app).filter(|p| p.x < r.r() && r.x < p.r() && p.y < r.b()).map_or(0.0, |p| r.b() + 8.0 - p.y);
    Some(r.offset(0.0, -up))
}

/// A result or an error in a small card, above everything in the window.
fn note(app: &App, c: &mut Canvas, t: &Theme) {
    let (Some(r), Some(n)) = (note_rect(app).map(|r| r.snap(c.scale)), app.status_note.as_ref()) else { return };
    if t.glass.is_some() {
        popover(c, t, r);
    } else {
        // Lighter than a sheet: it only passes by.
        if t.mode != Mode::HighContrast {
            c.glow(r.offset(0.0, 2.0), 10.0, 12.0, 0.18);
        }
        c.round(r, 10.0, if t.mode == Mode::Dark { over(t.field, t.card) } else { t.card });
        c.round_stroke(r, 10.0, t.edge, 0.0);
    }
    let (icon, ink) = if n.bad { (g::WARN, t.danger) } else { (g::PINNED, t.ink2) };
    c.icon(icon, crate::phosphor::Weight::Bold, Rect::new(r.x + 14.0, r.y + 10.0, 16.0, 16.0), 15.0, ink);
    if let Some((l, _)) = c.g.text_layout(&n.text, Font::Small, r.w - 50.0) {
        c.draw_layout(&l, r.x + 38.0, r.y + 10.0, t.ink);
    }
}

pub fn status_text(app: &App, k: usize) -> String {
    let tab = &app.tabs[k];
    let n = tab.entries.len();
    let sel = tab.sel.count();
    if sel == 0 && matches!(tab.loc, Loc::Duplicates(_)) && tab.find.filter.is_empty() {
        return crate::dups::status(tab);
    }
    // Nothing is known about a place that is still being listed or failed: not even "0 položek".
    if n == 0 && (tab.loading || tab.error.is_some()) {
        return String::new();
    }
    let items = |n: usize| match n {
        1 => "1 položka".to_string(),
        2..=4 => format!("{n} položky"),
        _ => format!("{n} položek"),
    };
    let of = crate::search::cut(tab);
    let base = if sel > 0 {
        let bytes = picked_size(app, k);
        let picked = of.map_or_else(|| format!("Vybráno {sel} z {n}"), |of| format!("Vybráno {} z {of}", crate::search::thousands(sel)));
        if bytes > 0 { format!("{picked}, {}", fsys::format_size(bytes)) } else { picked }
    } else {
        let count = if crate::sieve::on(tab) { crate::sieve::count(tab) } else { of.map_or_else(|| items(n), |of| format!("{} z {of} položek", crate::search::thousands(n))) };
        match tab.loc {
            Loc::Usage { .. } if tab.find.filter.is_empty() => crate::usage::status_line(tab),
            _ => count + if k == app.cur && crate::search::elsewhere::folded(app) == Some(crate::search::elsewhere::READ) { ", ne odevšad" } else { "" },
        }
    };
    let base = match tab.loc.folder().and_then(crate::facts::free_in) {
        Some(free) if sel == 0 && !crate::sieve::on(tab) => format!("{base}, {} volných", fsys::format_size(free)),
        _ => base,
    };
    // Until then it is not in the order of its column.
    if k == app.cur && crate::media::reading(app) { base + ", načítám hodnoty…" } else { base }
}

/// What the selected items take together. Added up once: every frame and every move over the
/// status bar comes here.
pub fn picked_size(app: &App, k: usize) -> u64 {
    let (tab, known) = (&app.tabs[k], if k == app.cur { &app.picked_sum } else { &app.side.picked_sum });
    let (rev, sum) = known.get();
    let bytes = if rev == tab.sel.rev() { sum } else { picked_bytes(tab) };
    known.set((tab.sel.rev(), bytes));
    bytes
}

fn picked_bytes(tab: &crate::app::Tab) -> u64 {
    let picked = tab.sel.indices();
    let full = |i: usize| tab.entries[i].full.as_deref();
    // Search and tag places list full paths: an item inside a selected folder is already
    // counted in that folder's size.
    let dirs: std::collections::HashSet<&std::path::Path> = if matches!(tab.loc, Loc::Search { .. } | Loc::Tag(_) | Loc::Shelf) {
        picked.iter().filter(|&&i| tab.entries[i].is_dir && tab.entries[i].size_known()).filter_map(|&i| full(i)).collect()
    } else {
        Default::default()
    };
    picked
        .iter()
        // Folders count with their indexed size; drives in "Tento počítač" carry capacity.
        .filter(|&&i| !tab.entries[i].is_dir || !tab.is_drive(&tab.entries[i]))
        .filter(|&&i| dirs.is_empty() || !full(i).is_some_and(|p| p.ancestors().skip(1).any(|a| dirs.contains(a))))
        .map(|&i| tab.entries[i].size)
        .sum()
}

pub fn menu_point_for_focus(app: &App) -> POINT {
    let r = app
        .tab()
        .sel
        .focus
        .map(|f| app.item_rect(f))
        .unwrap_or(app.lay.body);
    crate::win::to_screen(app, r.x + 40.0, r.y + r.h.min(26.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pills stay in their bar at every width of a pane, and what there is room for is whole.
    #[test]
    fn the_pills_of_the_search_stay_in_their_bar() {
        let mut app = App::new(Loc::Folder(r"X:\První velmi dlouhý název složky".into()));
        app.offscreen = true;
        crate::search::typed(&mut app, "cil");
        let labels: Vec<String> = crate::search::pills(&app).into_iter().map(|p| p.1).collect();
        assert_eq!(labels.len(), 4);
        for w in 220..1200 {
            let bar = Rect::new(500.0, 0.0, w as f32, 36.0);
            let measure = |s: &str| s.chars().count() as f32 * 6.0;
            let v = scope_pills(&app, bar, measure);
            assert!(v.windows(2).all(|p| p[0].0.r() + 6.0 <= p[1].0.x), "{w}");
            assert!(v.last().unwrap().0.r() <= bar.r() - 11.9 || w < 260, "{w}: {}", v.last().unwrap().0.r());
            // The filter always whole; the others give way one after another.
            let whole: Vec<bool> = v.iter().map(|p| p.0.w >= measure(&p.1) + 20.0).collect();
            assert!(whole[3] && (whole[0] || !whole[1]) && (w < 700 || whole.iter().all(|&x| x)), "{w} {whole:?}");
        }
    }

    /// What is left out of a long path stands behind „…“: all of it, at every width with room for a folder.
    #[test]
    fn a_path_without_its_beginning_says_so() {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let (mut app, d) = crate::panes::tests::real("path-more");
        let deep = d.join(r"Zakázky\Faktury za rok 2026\Prosinec");
        std::fs::create_dir_all(&deep).unwrap();
        app.go(Loc::Folder(deep.clone()));
        let (mut cut, mut whole) = (0, 0);
        for w in (420..3000).step_by(20) {
            app.w = w as f32;
            app.relayout();
            let (shown, hidden, end) = (crumb_layout(&app), hidden_crumbs(&app), bar_slots(&app).path_end);
            let all: Vec<Loc> = hidden.iter().map(|c| c.0.clone()).chain(shown.iter().map(|c| c.1.clone())).collect();
            if shown.is_empty() {
                continue;
            }
            assert_eq!((all.first(), all.last(), all.len()), (Some(&Loc::Computer), Some(&Loc::Folder(deep.clone())), fsys::crumbs(&deep).len() + 1), "{w}");
            assert!(shown.last().unwrap().0.r() <= end + 0.01, "{w}");
            let focus = crate::focus::reaches(&app, Hit::PathMore);
            match path_more(&app) {
                Some(r) => {
                    assert!(!hidden.is_empty() && focus && r.r() <= shown[0].0.x && status_hit(&app, r.cx(), r.cy()) == Hit::PathMore, "{w}");
                    cut += 1;
                }
                // (Without room for it the folder itself comes first.)
                None => {
                    assert!(!focus && (hidden.is_empty() || end - app.lay.status.x < 12.0 + PATH_MORE + 24.0), "{w}");
                    whole += hidden.is_empty() as usize;
                }
            }
        }
        assert!(cut > 5 && whole > 5, "{cut} {whole}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_parts_of_the_bottom_bar_never_overlap() {
        for (bar, slider, text, strip, close) in (260..=1700).flat_map(|w| {
            let on = [false, true].into_iter();
            on.flat_map(move |i| [0.0, 48.5, 171.3, 400.0].into_iter().flat_map(move |t| [0.0, 84.0, 230.0].into_iter().flat_map(move |p| [0.0, 28.0].into_iter().map(move |x| (w as f32, i, t, p, x)))))
        }) {
            let s = Rect::new(208.0, 670.0, bar, 30.0);
            // (A filter's button is there with any text: without one it is not on.)
            let least = if text == 171.3 { crate::sieve::PILL } else { 0.0 };
            let b = slots(s, slider, text, least, strip, close);
            let at = format!("bar {bar}, slider {slider}, text {text}, strip {strip}, close {close}: {b:?}");
            let path = Rect::new(s.x + 12.0, s.y, (b.path_end - s.x - 12.0).max(0.0), s.h);
            let there: Vec<Rect> = [path, b.strip, b.count, b.slider, b.close].into_iter().filter(|r| r.w > 0.0).collect();
            assert!(there.windows(2).all(|p| p[0].r() <= p[1].x + 0.01), "{at}");
            assert!(there.iter().all(|r| r.x >= s.x && r.r() <= s.r() + 0.01), "{at}");
            assert_eq!((b.slider.w > 0.0, b.close.w), (slider, close), "{at}");
            // Typing the path stops before the strip and the button.
            assert!(b.edit.r() <= if b.strip.w > 0.0 { b.strip.x } else { b.close.x } + 0.01, "{at}");
            if strip == 0.0 {
                assert_eq!(b.strip.w, 0.0, "{at}");
            } else {
                // The count goes before the path does, and it goes whole.
                assert!(b.count.w == least || (b.count.w - text).abs() < 0.01 && path.w >= PATH_MIN - 0.01, "{at}");
                assert!(b.strip.w == strip || path.w == 0.0, "{at}");
            }
        }
    }

    #[test]
    fn without_strip_and_button_the_bar_is_what_it_was() {
        for w in 260..=1700 {
            for (x, text) in [(0.0, 0.0), (208.0, 171.3), (216.8, 400.0)] {
                let s = Rect::new(x, 670.0, w as f32, 30.0);
                for icons in [false, true] {
                    let b = slots(s, icons, text, 0.0, 0.0, 0.0);
                    let old = s.right(150.0).inset(16.0, 0.0);
                    let slider_w = if icons { old.w + 24.0 } else { 0.0 };
                    assert_eq!(b.path_end, s.r() - 12.0 - slider_w - text - 20.0);
                    assert_eq!(b.slider, if icons { old } else { Rect::default() });
                    assert!((b.count.r() - (s.r() - 12.0 - slider_w)).abs() < 0.001);
                    assert_eq!(b.edit, s);
                }
            }
        }
    }

    #[test]
    fn the_slider_is_hit_only_in_icons() {
        let mut app = App::new(Loc::Computer);
        app.offscreen = true;
        (app.w, app.h) = (1100.0, 700.0);
        app.relayout();
        let s = app.lay.status;
        let at = |app: &App| status_hit(app, s.r() - 60.0, s.cy()) == Hit::IconSlider;
        assert!(!at(&app));
        app.tab_mut().view = View::Icons;
        assert!(at(&app));
        // Held while the keyboard picks another view: the icon size stays a number.
        app.tab_mut().view = View::List;
        let size = app.icon_size();
        slider_set(&mut app, s.r() - 60.0);
        assert_eq!(app.icon_size(), size);
    }

    #[test]
    fn a_tile_centres_the_lines_it_has() {
        let mut app = App::new(Loc::Recents);
        app.offscreen = true;
        app.tab_mut().view = View::Tiles;
        let (mut dir, file) = (crate::app::tests::test_entry("a"), crate::app::tests::test_entry("b"));
        (dir.is_dir, dir.size) = (true, 0);
        app.tab_mut().entries = vec![dir, file];
        for (i, lines) in [(0, 2.0), (1, 3.0)] {
            let (icon, name) = tiles_parts(&app, i);
            assert_eq!(name.y + 9.0 * lines, icon.cy(), "{i}");
        }
    }

    #[test]
    fn places_and_tags_are_hit_where_they_are_drawn() {
        let mut app = App::new(Loc::Computer);
        for (w, h) in [(208.0, 900.0), (160.0, 900.0), (208.0, 300.0)] {
            app.lay.sidebar = Rect::new(0.0, 52.0, w, h);
            let n = app.side_rows.len();
            for k in 0..n {
                let r = side_row_rect(&app, k);
                let hit = side_row_at(&app, r.cx(), r.cy());
                match app.side_rows[k] {
                    Row::Item { .. } => {
                        assert_eq!(hit, Some(k), "row {k} at {w}x{h}");
                        // Beside the pill is still the place, not the window caption.
                        assert_eq!(side_row_at(&app, 1.0, r.cy()), Some(k));
                        assert_eq!(side_row_at(&app, w - 4.0, r.cy()), Some(k));
                    }
                    Row::Tag(_) => {
                        assert_eq!(hit, Some(k), "tag {k} at {w}x{h}");
                        assert!(r.w >= 24.0 && r.h >= 24.0 && r.r() <= w - INSET + 0.01, "tag {k} target {r:?}");
                    }
                    Row::Divider | Row::Spacer | Row::Note { .. } => assert_ne!(hit, Some(k)),
                }
            }
            let last = side_row_rect(&app, n - 1);
            if let Row::Item { label, .. } = &app.side_rows[n - 1] {
                if label == "Koš" && h > 800.0 {
                    // Everything fits: the bin sits at the bottom, nothing scrolls.
                    assert!((app.lay.sidebar.b() - last.b() - SIDE_BOTTOM).abs() < 0.01);
                    assert!((sidebar_height(&app) - h).abs() < 0.01);
                }
            }
            if h < 400.0 {
                assert!(sidebar_height(&app) > h, "a short sidebar scrolls");
            }
        }
    }
}
