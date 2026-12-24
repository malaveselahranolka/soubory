//! The strip in the bottom bar: where it is and how it looks.
use super::*;
use crate::app::App;
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::paint::with_alpha;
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

/// The strip as a button.
pub fn strip_rect(app: &App) -> Option<Rect> {
    let r = crate::paint::bar_slots(app).strip;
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
    let (w, _) = strip_parts(app, app.lay.status);
    bar(c, t, Rect::new(r.x + GAP, r.cy() - 2.0, w, 4.0), s.part, s.now);
    let text = if app.lay.status.w < NARROW { &s.short } else { &s.text };
    c.text(text, Rect::new(r.x + 2.0 * GAP + w, r.y, r.r() - r.x - 2.0 * GAP - w, r.h), Font::Caption, if s.now == Now::Asking { t.danger } else { t.ink2 }, Align::Start);
}
