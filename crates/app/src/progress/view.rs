//! The strip in the bottom bar and the panel it opens: where they are and how they look.
use super::*;
use crate::app::{App, Focus, Hit};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::paint::{glass_button, over, with_alpha};
use crate::panes;
use crate::theme::{Color, Mode, Theme};

/// A bar narrower than this has room for a short strip only.
const NARROW: f32 = 700.0;
const GAP: f32 = 8.0;

/// The bar and the longest text, so that changing numbers never move anything.
pub(super) fn strip_parts(app: &App, s: Rect) -> (f32, f32) {
    let (bar, longest) = if s.w < NARROW { (40.0, "Windows") } else { (72.0, "100 %, zbývá asi 20 h 50 min") };
    (bar, app.gfx().map_or(0.0, |g| g.measure(longest, Font::Caption).ceil() + 1.0))
}

/// The strip's width in the bottom bar `s`: 0 while nothing runs, and in a bar that does not end at
/// the window's bottom right corner (there is one strip per window).
pub fn strip_w(app: &App, s: Rect) -> f32 {
    if s.r() < app.lay.card.r() - 0.5 || !any() {
        return 0.0;
    }
    let (bar, text) = strip_parts(app, s);
    bar + text + 3.0 * GAP
}

/// The strip as a button. It belongs to the window: with two panes it is in the bar of the right
/// one, whichever of them is in use.
pub fn strip_rect(app: &App) -> Option<Rect> {
    let r = crate::paint::slots_of(app, panes::last(app)).strip;
    (r.w > 0.0).then(|| r.inset(0.0, 3.0))
}

/// Paused, asking or simply working: never by the colour alone, the text says it too.
fn ink(t: &Theme, now: Now) -> Color {
    match now {
        Now::Asking => t.danger,
        Now::Paused | Now::Waiting => t.ink3,
        _ => t.accent_glyph,
    }
}

fn bar(c: &mut Canvas, t: &Theme, r: Rect, part: Option<f32>, now: Now) {
    let r = r.snap(c.scale);
    if t.mode == Mode::HighContrast {
        let o = r.inset(0.0, -2.0);
        c.round_stroke(o, o.h / 2.0, t.ink, 1.0);
    } else {
        c.round(r, r.h / 2.0, with_alpha(t.ink, 0.10));
    }
    if let Some(p) = part.filter(|p| *p > 0.0) {
        let r = if t.mode == Mode::HighContrast { r.inset(2.0, 0.0) } else { r };
        c.round(Rect::new(r.x, r.y, (r.w * p).max(r.h), r.h), r.h / 2.0, if t.mode == Mode::HighContrast { t.accent } else { ink(t, now) });
    }
}

pub fn paint_strip(app: &App, c: &mut Canvas, t: &Theme) {
    let (Some(r), Some(s)) = (strip_rect(app), strip()) else { return };
    if app.hover == Hit::Progress || app.progress_open {
        c.round(r, t.round(5.0, r.h), if app.pressed == Hit::Progress { t.press } else { t.hover });
    }
    let foot = panes::lay(app, panes::last(app)).status;
    let (w, _) = strip_parts(app, foot);
    bar(c, t, Rect::new(r.x + GAP, r.cy() - 2.0, w, 4.0), s.part, s.now);
    let text = if foot.w < NARROW { &s.short } else { &s.text };
    c.text(text, Rect::new(r.x + 2.0 * GAP + w, r.y, r.r() - r.x - 2.0 * GAP - w, r.h), Font::Caption, if s.now == Now::Asking { t.danger } else { t.ink2 }, Align::Start);
}

// ---- the panel ----------------------------------------------------------------------------------------

const WIDTH: f32 = 380.0;
const PAD: f32 = 16.0;
const MOST: usize = 5;
/// Title, folder and buttons, bar, detail.
const ROW: f32 = 98.0;
const MORE: f32 = 30.0;
const BUTTON_H: f32 = 24.0;

struct Panel {
    card: Rect,
    /// Each operation's part of the card.
    rows: Vec<(Rect, Row)>,
    /// "a další 2".
    more: usize,
}

fn panel(app: &App) -> Option<Panel> {
    if !app.progress_open {
        return None;
    }
    let mut all = super::rows();
    if all.is_empty() {
        return None;
    }
    let (area, bottom) = (app.lay.card, app.lay.status.y - GAP);
    let room = bottom - (app.lay.toolbar.b() + GAP);
    let fits = |n: usize| n as f32 * ROW + if all.len() > n { MORE } else { 0.0 } <= room;
    let n = (1..=all.len().min(MOST)).rev().find(|n| fits(*n)).unwrap_or(1);
    let more = all.len() - n;
    all.truncate(n);
    let h = n as f32 * ROW + if more > 0 { MORE } else { 0.0 };
    let w = WIDTH.min(area.w - 2.0 * GAP);
    let card = Rect::new(area.r() - GAP - w, bottom - h, w, h);
    let rows = all.into_iter().enumerate().map(|(k, r)| (Rect::new(card.x, card.y + k as f32 * ROW, w, ROW), r)).collect();
    Some(Panel { card, rows, more })
}

pub fn panel_rect(app: &App) -> Option<Rect> {
    panel(app).map(|p| p.card)
}

/// The rows on show, each with its part of the panel.
pub fn shown_rows(app: &App) -> Vec<(Rect, Row)> {
    panel(app).map(|p| p.rows).unwrap_or_default()
}

#[cfg(test)]
pub(super) fn more(app: &App) -> usize {
    panel(app).map_or(0, |p| p.more)
}

/// The buttons of a row, from the right.
fn buttons(app: &App, r: Rect, row: &Row) -> Vec<(Rect, Do)> {
    let mut x = r.r() - PAD;
    let mut v: Vec<(Rect, Do)> = row
        .buttons
        .iter()
        .rev()
        .map(|&d| {
            let w = app.gfx().map_or(80.0, |g| g.measure(d.label(), Font::Small).ceil()) + 22.0;
            x -= w + 6.0;
            (Rect::new(x + 6.0, r.y + 36.0, w, BUTTON_H), d)
        })
        .collect();
    v.reverse();
    v
}

/// Everything in the panel that can be pressed, in reading order.
pub fn controls(app: &App) -> Vec<Hit> {
    shown_rows(app).iter().flat_map(|(_, row)| row.buttons.iter().map(|d| Hit::ProgressBtn(row.id, *d))).collect()
}

pub fn button_rect(app: &App, id: u64, what: Do) -> Option<Rect> {
    let rows = shown_rows(app);
    let (r, row) = rows.iter().find(|(_, row)| row.id == id)?;
    buttons(app, *r, row).into_iter().find(|b| b.1 == what).map(|b| b.0)
}

/// What of the strip and the panel is here. It lies over the list and lets nothing through.
pub fn hit(app: &App, x: f32, y: f32) -> Option<Hit> {
    if let Some(p) = panel(app).filter(|p| p.card.contains(x, y)) {
        let b = p.rows.iter().find(|(r, _)| r.contains(x, y)).and_then(|(r, row)| buttons(app, *r, row).into_iter().find(|b| b.0.contains(x, y)).map(|b| Hit::ProgressBtn(row.id, b.1)));
        return Some(b.unwrap_or(Hit::ProgressCard));
    }
    strip_rect(app).filter(|r| r.contains(x, y)).map(|_| Hit::Progress)
}

pub fn paint_panel(app: &App, c: &mut Canvas, t: &Theme) {
    let Some(p) = panel(app) else { return };
    let hc = t.mode == Mode::HighContrast;
    crate::paint::popover(c, t, p.card.snap(c.scale));
    for (k, (r, row)) in p.rows.iter().enumerate() {
        if k > 0 {
            c.hline(r.x + PAD, r.r() - PAD, r.y, t.edge);
        }
        let inner = r.inset(PAD, 0.0);
        c.text(&row.title, Rect::new(inner.x, r.y + 12.0, inner.w, 20.0), Font::BodyStrong, t.ink, Align::Start);
        let buttons = buttons(app, *r, row);
        let end = buttons.first().map_or(inner.r(), |b| b.0.x - 10.0);
        c.text(&row.place, Rect::new(inner.x, r.y + 36.0, end - inner.x, BUTTON_H), Font::Small, t.ink2, Align::Start);
        for (b, what) in buttons {
            let h = Hit::ProgressBtn(row.id, what);
            let (hot, down) = (app.hover == h, app.pressed == h && app.hover == h);
            if t.glass.is_some() {
                glass_button(c, t, b, hot, down);
            } else {
                c.round(b, 6.0, if hc && hot { t.accent } else { over(if down { t.press } else if hot { t.hover } else { t.field }, t.card) });
                c.round_stroke(b, 6.0, t.edge, 0.0);
            }
            c.text(what.label(), b, Font::Small, if hc && hot { t.on_accent } else { t.ink }, Align::Center);
        }
        bar(c, t, Rect::new(inner.x, r.y + 67.0, inner.w, 4.0), row.part, row.now);
        c.text(&row.detail, Rect::new(inner.x, r.y + 73.0, inner.w, 18.0), Font::Caption, if row.now == Now::Asking { t.danger } else { t.ink2 }, Align::Start);
    }
    if p.more > 0 {
        let r = Rect::new(p.card.x, p.card.b() - MORE, p.card.w, MORE);
        c.hline(r.x + PAD, r.r() - PAD, r.y, t.edge);
        c.text(&format!("a další {}", p.more), r.inset(PAD, 0.0), Font::Small, t.ink2, Align::Start);
    }
}

/// A click on the strip, Enter on it, or the command.
pub fn toggle(app: &mut App) {
    if close(app) || !any() {
        return;
    }
    crate::suggest::close(app);
    app.progress_open = true;
    // By keyboard it goes on at the first button.
    if let Some(h) = controls(app).first().filter(|_| app.kb) {
        crate::focus::to(app, *h);
    }
    app.invalidate();
}

/// True when it was open.
pub fn close(app: &mut App) -> bool {
    if !std::mem::take(&mut app.progress_open) {
        return false;
    }
    if matches!(app.focus, Focus::Bar(Hit::Progress | Hit::ProgressBtn(..))) {
        app.focus = Focus::Content;
    }
    app.invalidate();
    true
}

/// The rows are other ones than before.
pub(super) fn changed(app: &mut App) {
    if !app.progress_open {
        return;
    }
    if !any() {
        close(app);
        return;
    }
    // The button in focus became another one ("Pozastavit", "Pokračovat") or is gone.
    if let Focus::Bar(h @ Hit::ProgressBtn(id, _)) = app.focus {
        let all = controls(app);
        if !all.contains(&h) {
            let same = all.iter().find(|h| matches!(h, Hit::ProgressBtn(i, _) if *i == id)).or(all.first());
            app.focus = Focus::Bar(*same.unwrap_or(&Hit::Progress));
        }
    }
    if matches!(app.hover, Hit::ProgressBtn(..)) {
        app.hover = app.hit(app.bars.mouse.0, app.bars.mouse.1);
    }
    app.invalidate();
}

/// A button of the panel.
pub fn press(app: &mut App, id: u64, what: Do) {
    act(id, what);
    renew();
    changed(app);
    crate::win::for_each_other_app(app.hwnd, changed);
}

/// The strip's tooltip.
pub fn tip() -> Option<String> {
    let v = super::rows();
    let head = match &v[..] {
        [] => return None,
        [r] => format!("{} {}", r.title, r.place).trim_end().to_string(),
        v => format!("{}{}", v.len(), if v.len() < 5 { " operace" } else { " operací" }),
    };
    Some(format!("{head}\nKliknutím zobrazíte průběh"))
}
