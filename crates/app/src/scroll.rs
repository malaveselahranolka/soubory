//! Scrolling: the overlay scroll bars of every scrollable area, the wheel (with a short glide for
//! whole notches), and the timer that keeps a rubber band or a held track scrolling. A bar takes no
//! room: it appears while its area scrolls or the pointer comes near, thin until the pointer is on
//! it. Windows' "Vždy zobrazovat posuvníky" keeps the bars on screen.
use crate::app::{App, Drag, Hit, View};
use crate::geom::Rect;
use crate::gfx::Canvas;
use crate::layout::{self, COL_W, row_h};
use crate::theme::{Color, Mode, Theme};
use std::time::{Duration, Instant};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

/// Hides the bars again once nothing scrolls.
pub const TIMER_BARS: usize = 0xC1;
/// Runs while a rubber band is held past the edge or a bar's track is held down.
pub const TIMER_HOLD: usize = 0xC2;

/// What a scroll bar moves.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Area {
    /// The current list (in the gallery its strip, sideways).
    Main,
    /// Sideways: a list wider than the window, or the row of columns.
    Across,
    /// Column view: column k beside the active one.
    Pane(usize),
    Side,
    Preview,
    /// The inside of the file in the preview pane or in Quick Look, and the same sideways.
    Doc,
    DocAcross,
}

pub struct Bar {
    pub area: Area,
    pub vertical: bool,
    /// The strip along the edge that answers the pointer.
    pub track: Rect,
    /// Length of the content and of what is visible of it.
    pub len: f32,
    pub view: f32,
    pub pos: f32,
}

/// Strip width, and the thumb's widths at rest and under the pointer.
pub const STRIP: f32 = 12.0;
const THIN: f32 = 3.0;
const WIDE: f32 = 7.0;
const THUMB_MIN: f32 = 32.0;
/// How near the pointer brings a bar out.
const NEAR: f32 = 36.0;
const SHOWN: Duration = Duration::from_millis(1200);
const FADE: Duration = Duration::from_millis(180);

impl Bar {
    pub fn max(&self) -> f32 {
        (self.len - self.view).max(0.0)
    }
    fn track_len(&self) -> f32 {
        if self.vertical { self.track.h } else { self.track.w }
    }
    fn thumb_len(&self) -> f32 {
        let t = self.track_len();
        (t * self.view / self.len.max(1.0)).max(THUMB_MIN).min(t)
    }
    /// The thumb's stretch of the track, across the strip's full width.
    pub fn thumb(&self) -> Rect {
        let l = self.thumb_len();
        let at = (self.track_len() - l) * if self.max() > 0.0 { (self.pos / self.max()).clamp(0.0, 1.0) } else { 0.0 };
        if self.vertical {
            Rect::new(self.track.x, self.track.y + at, self.track.w, l)
        } else {
            Rect::new(self.track.x + at, self.track.y, l, self.track.h)
        }
    }
    /// Content position with the thumb's start at `p` (window coordinate along the bar).
    pub fn pos_at(&self, p: f32) -> f32 {
        let start = if self.vertical { self.track.y } else { self.track.x };
        let room = self.track_len() - self.thumb_len();
        if room <= 0.0 { 0.0 } else { ((p - start) / room).clamp(0.0, 1.0) * self.max() }
    }
}

#[derive(Default)]
pub struct State {
    /// Areas that moved lately, and the place each was painted at last.
    moved: Vec<(Area, Instant)>,
    last: Vec<(Area, f32)>,
    near: Option<Area>,
    pub mouse: (f32, f32),
    glide: Option<Glide>,
    /// Ctrl+wheel below a whole step (precision touchpads).
    zoom: f32,
    /// The user wants the bars always there; asked again now and then.
    always: Option<(Instant, bool)>,
    /// `--render --bars`: every bar as after scrolling.
    pub forced: bool,
    fading: bool,
}

/// A wheel notch on its way: eases to `goal`. `at` is what it set last; when something else moved
/// the area meanwhile (a key, a new folder), the glide ends there.
struct Glide {
    area: Area,
    goal: f32,
    from: f32,
    at: f32,
    start: Instant,
}
const GLIDE: Duration = Duration::from_millis(120);

/// The areas that can scroll now.
pub fn bars(app: &App) -> Vec<Bar> {
    let mut v = Vec::new();
    let b = app.lay.body;
    let t = app.tab();
    let right = |r: Rect| r.right(STRIP);
    let mut add = |area, vertical, track: Rect, len: f32, view: f32, pos| {
        if len > view + 0.5 && track.w.min(track.h) > 0.0 && track.w.max(track.h) > THUMB_MIN {
            v.push(Bar { area, vertical, track, len, view, pos });
        }
    };
    match t.view {
        View::Gallery => {
            let s = crate::views::gallery_parts(app).1;
            add(Area::Main, false, s.bottom(STRIP), crate::views::strip_width(app), s.w, t.scroll);
        }
        View::Names => add(Area::Main, false, b.bottom(STRIP), app.content_height(), b.w, t.scroll),
        View::Columns => {
            let across = crate::views::columns_width(app);
            let h = if across > b.w + 0.5 { b.cut_bottom(STRIP) } else { b };
            for k in 0..t.cols_left.len() + 2 {
                let x = crate::views::col_x(app, k);
                // Only columns whose right edge is on screen have room for a bar.
                if x + COL_W > b.r() + 0.5 || x + COL_W < b.x + STRIP {
                    continue;
                }
                let track = right(Rect::new(x, h.y, COL_W - 1.0, h.h));
                if k == t.cols_left.len() {
                    add(Area::Main, true, track, app.content_height(), b.h, t.scroll);
                } else if let Some(p) = crate::views::pane(app, k) {
                    add(Area::Pane(k), true, track, crate::views::column_height(p.entries.len()), b.h, p.scroll);
                }
            }
            add(Area::Across, false, b.bottom(STRIP), across, b.w, t.col_scroll);
        }
        _ => {
            let across = if t.view == View::List { crate::paint::list_width(app) } else { 0.0 };
            let h = if across > b.w + 0.5 { b.cut_bottom(STRIP) } else { b };
            add(Area::Main, true, right(h), app.content_height(), b.h, t.scroll);
            add(Area::Across, false, b.bottom(STRIP), across, b.w, t.scroll_x);
        }
    }
    if app.guest {
        return v;
    }
    if app.sidebar_on {
        let s = app.lay.sidebar;
        // Beside the resize edge, clear of the glass panel's round corner.
        let track = Rect::new(s.r() - 4.0 - STRIP, s.y, STRIP, s.h - if app.theme.glass.is_some() { 10.0 } else { 0.0 });
        add(Area::Side, true, track, crate::paint::sidebar_height(app), s.h, app.side_scroll);
    }
    if let Some(p) = app.lay.preview.map(|p| p.cut_top(app.preview_top)) {
        add(Area::Preview, true, right(p), app.preview_h, p.h, app.preview_scroll);
        v.extend(app.pane.bars());
    }
    v
}

/// The bars of a file's content shown in `area` ([`crate::flow::Flow::place`] and `across`).
pub fn doc_bars(area: Rect, down: (f32, f32, f32), across: (f32, f32, f32)) -> Vec<Bar> {
    let wide = across.1 > across.2 + 0.5;
    let right = if wide { area.cut_bottom(STRIP) } else { area }.right(STRIP);
    let v = [
        Bar { area: Area::Doc, vertical: true, track: right, pos: down.0, len: down.1, view: down.2 },
        Bar { area: Area::DocAcross, vertical: false, track: area.bottom(STRIP), pos: across.0, len: across.1, view: across.2 },
    ];
    v.into_iter().filter(|b| b.max() > 0.5 && b.track_len() > THUMB_MIN).collect()
}

fn bar(app: &App, area: Area) -> Option<Bar> {
    bars(app).into_iter().find(|b| b.area == area)
}

pub fn hit(app: &App, x: f32, y: f32) -> Option<Area> {
    bars(app).into_iter().find(|b| b.track.contains(x, y)).map(|b| b.area)
}

fn pos(app: &App, area: Area) -> f32 {
    let t = app.tab();
    match area {
        Area::Main => t.scroll,
        Area::Across if t.view == View::Columns => t.col_scroll,
        Area::Across => t.scroll_x,
        Area::Pane(k) => crate::views::pane(app, k).map_or(0.0, |p| p.scroll),
        Area::Side => app.side_scroll,
        Area::Preview => app.preview_scroll,
        Area::Doc | Area::DocAcross => bar(app, area).map_or(0.0, |b| b.pos),
    }
}

/// Moves `area` to `v`, within its limits.
pub fn set(app: &mut App, area: Area, v: f32) {
    let max = bar(app, area).map_or(0.0, |b| b.max());
    let v = v.clamp(0.0, max);
    let t = &mut app.tabs[app.cur];
    match area {
        Area::Main => t.scroll = v,
        Area::Across if t.view == View::Columns => t.col_scroll = v,
        Area::Across => t.scroll_x = v,
        Area::Pane(k) => {
            let n = t.cols_left.len();
            let p = if k < n { t.cols_left.get_mut(k) } else { t.col_right.as_mut() };
            if let Some(p) = p {
                p.scroll = v;
            }
        }
        Area::Side => app.side_scroll = v,
        Area::Preview => app.preview_scroll = v,
        Area::Doc | Area::DocAcross => app.pane.scroll_to(area, v),
    }
}

/// The area under the pointer that the wheel moves, up and down or (`across`) sideways.
fn under(app: &App, x: f32, y: f32, across: bool) -> Area {
    let l = &app.lay;
    if app.sidebar_on && l.sidebar.contains(x, y) {
        return Area::Side;
    }
    if l.preview.is_some_and(|p| p.contains(x, y)) {
        return Area::Preview;
    }
    match app.tab().view {
        v if v.sideways() => Area::Main,
        _ if across => Area::Across,
        View::Columns => {
            let k = ((x - l.body.x + app.tab().col_scroll) / COL_W).floor().max(0.0) as usize;
            if crate::views::pane(app, k).is_some() { Area::Pane(k) } else { Area::Main }
        }
        _ => Area::Main,
    }
}

impl App {
    /// Wheel at (x, y): `delta` 120 is one notch away from the user. `across`: a sideways wheel or
    /// swipe (positive to the right), or Shift with the ordinary one.
    pub fn wheel_at(&mut self, x: f32, y: f32, delta: f32, across: bool) {
        let area = under(self, x, y, across);
        let lines = crate::win::wheel_lines() as f32;
        if area == Area::Preview && self.lay.preview.is_some_and(|p| y < p.y + self.preview_top) {
            // The text of the file; a document's own window has the wheel itself.
            let (notches, by) = (delta / 120.0, delta / 120.0 * lines * row_h());
            if self.pane.wheel(x, y, notches, if across { (by, 0.0) } else { (0.0, -by) }) {
                self.invalidate();
            }
            return;
        }
        if across && matches!(area, Area::Side | Area::Preview) {
            return;
        }
        // Tall tiles move by their own measure: three rows of text would be a crawl.
        let line = match self.tab().view {
            View::Icons | View::Tiles if area == Area::Main => (self.grid().tile_h.min(self.lay.body.h) / 3.0).max(row_h()),
            // A notch of the usual three lines is one column.
            View::Names if area == Area::Main => crate::names::column(self) / 3.0,
            _ => row_h(),
        };
        let step = delta / 120.0 * lines * line * if across { 1.0 } else { -1.0 };
        let now = pos(self, area);
        // A whole notch glides; a touchpad's small deltas are motion already and stay 1:1.
        if delta % 120.0 == 0.0 && glides(self) {
            let from = self.bars.glide.take().filter(|g| g.area == area && g.at == now).map_or(now, |g| g.goal);
            let goal = (from + step).clamp(0.0, bar(self, area).map_or(0.0, |b| b.max()));
            self.bars.glide = (goal != now).then(|| Glide { area, goal, from: now, at: now, start: Instant::now() });
        } else {
            self.bars.glide = None;
            set(self, area, now + step);
        }
        self.scrolled(x, y);
    }

    /// After a scroll the rows moved under the pointer: the hover and a rubber band follow.
    fn scrolled(&mut self, x: f32, y: f32) {
        match self.drag {
            Drag::Band { .. } => self.update_band(),
            Drag::None if self.hover != Hit::None => self.hover = self.hit(x, y),
            _ => {}
        }
        self.invalidate();
    }

    /// Ctrl+wheel (and Ctrl+plus / minus): Seznam, Dlaždice, then icons from small to large, as in
    /// Explorer. The item under the pointer stays under it.
    pub fn zoom(&mut self, x: f32, y: f32, delta: f32) {
        const STEP: f32 = 16.0;
        if self.bars.zoom * delta < 0.0 {
            self.bars.zoom = 0.0;
        }
        self.bars.zoom += delta;
        let icons = self.tab().view == View::Icons;
        // Icon sizes answer to a quarter notch, a change of view takes a whole one.
        let unit = if icons { 30.0 } else { 120.0 };
        let steps = (self.bars.zoom / unit).trunc();
        if steps == 0.0 {
            return;
        }
        self.bars.zoom -= steps * unit;
        let up = steps > 0.0;
        let size = self.icon_size();
        let anchor = self.item_at(x, y).or(self.tab().sel.focus.filter(|f| self.visible_items().contains(f))).or_else(|| self.visible_items().first().copied());
        let before = anchor.map(|i| self.item_rect(i).cy());
        let to = match self.tab().view {
            View::Icons if up || size > 32.0 => {
                self.set_icon_size(size + steps * STEP / 4.0);
                View::Icons
            }
            View::Icons => View::Tiles,
            View::Tiles if up => {
                self.set_icon_size(32.0);
                View::Icons
            }
            View::Tiles => View::List,
            View::List | View::Columns | View::Names if up => View::Tiles,
            View::Gallery if !up => View::Icons,
            v => v,
        };
        if to != self.tab().view {
            self.set_view(to);
        } else {
            self.relayout();
        }
        if let (Some(i), Some(was)) = (anchor.filter(|&i| i < self.tab().entries.len()), before) {
            if !self.tab().view.sideways() {
                self.tab_mut().scroll += self.item_rect(i).cy() - was;
                self.clamp_scroll();
            }
        }
        self.invalidate();
    }

    /// A press on a bar: the thumb is taken, the track pages towards the pointer (Shift jumps there).
    pub fn bar_down(&mut self, area: Area, x: f32, y: f32, shift: bool) {
        let Some(b) = bar(self, area) else { return };
        let (p, t) = (if b.vertical { y } else { x }, b.thumb());
        let (start, len) = if b.vertical { (t.y, t.h) } else { (t.x, t.w) };
        self.bars.glide = None;
        if t.contains(x, y) || shift {
            let grab = if t.contains(x, y) { p - start } else { len / 2.0 };
            self.drag = Drag::Scroll { area, grab };
            self.bar_drag(x, y);
        } else {
            self.drag = Drag::Page { area, down: p > start, next: Instant::now() + Duration::from_millis(350) };
            self.page(area, p > start);
            hold(self);
        }
    }

    pub fn bar_drag(&mut self, x: f32, y: f32) {
        let Drag::Scroll { area, grab } = self.drag else { return };
        if let Some(b) = bar(self, area) {
            set(self, area, b.pos_at(if b.vertical { y } else { x } - grab));
            self.invalidate();
        }
    }

    fn page(&mut self, area: Area, down: bool) {
        if let Some(b) = bar(self, area) {
            let d = (b.view - row_h()).max(b.view * 0.5);
            set(self, area, b.pos + if down { d } else { -d });
            self.invalidate();
        }
    }

    /// The pointer moved: a bar near it comes out.
    pub fn bars_near(&mut self, x: f32, y: f32) {
        self.bars.mouse = (x, y);
        let near = bars(self).into_iter().find(|b| if b.vertical { b.track.inset(-NEAR, 0.0) } else { b.track.inset(0.0, -NEAR) }.contains(x, y)).map(|b| b.area);
        if near != self.bars.near {
            // One that goes away fades like after a scroll.
            if let Some(a) = self.bars.near {
                seen(self, a);
            }
            self.bars.near = near;
            self.invalidate();
        }
    }

    pub fn bars_left(&mut self) {
        if let Some(a) = self.bars.near.take() {
            seen(self, a);
        }
    }

    /// TIMER_HOLD: the rubber band past the edge, or the held track, scrolls on.
    pub fn hold_tick(&mut self) {
        let (x, y) = self.bars.mouse;
        match self.drag {
            Drag::Band { .. } if past_edge(self, x, y) => {
                self.band_scroll(x, y);
                self.update_band();
                self.invalidate();
            }
            Drag::Page { area, down, next } => {
                // Stops where the thumb reaches the pointer, as everywhere in Windows.
                let reached = bar(self, area).is_none_or(|b| {
                    let (t, p) = (b.thumb(), if b.vertical { y } else { x });
                    let (s, e) = if b.vertical { (t.y, t.b()) } else { (t.x, t.r()) };
                    if down { p <= e } else { p >= s }
                });
                if !reached && Instant::now() >= next {
                    self.page(area, down);
                    self.drag = Drag::Page { area, down, next: Instant::now() + Duration::from_millis(60) };
                }
            }
            _ => unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_HOLD);
            },
        }
    }

    /// One step of the band's own scrolling, faster with the distance past the edge.
    fn band_scroll(&mut self, x: f32, y: f32) {
        let past = |p: f32, a: f32, b: f32| if p < a { p - a } else if p > b { p - b } else { 0.0 };
        let b = self.lay.body;
        let speed = |d: f32| (d * 0.3).clamp(-36.0, 36.0) + d.signum() * f32::from(d != 0.0) * 2.0;
        let (dx, dy) = (speed(past(x, b.x, b.r())), speed(past(y, b.y, b.b())));
        let (main, across) = match self.tab().view {
            v if v.sideways() => (dx, 0.0),
            _ => (dy, dx),
        };
        for (area, d) in [(Area::Main, main), (Area::Across, across)] {
            if d != 0.0 {
                set(self, area, pos(self, area) + d);
            }
        }
    }
}

fn past_edge(app: &App, x: f32, y: f32) -> bool {
    let b = app.lay.body;
    x < b.x || x > b.r() || y < b.y || y > b.b()
}

/// Starts the timer behind [`App::hold_tick`] (it stops by itself).
pub fn hold(app: &App) {
    if !app.hwnd.is_invalid() {
        unsafe {
            SetTimer(Some(app.hwnd), TIMER_HOLD, 16, None);
        }
    }
}

/// A band whose pointer left the view needs the timer.
pub fn hold_band(app: &App, x: f32, y: f32) {
    if past_edge(app, x, y) {
        hold(app);
    }
}

fn glides(app: &App) -> bool {
    !app.hwnd.is_invalid() && crate::theme::animations_enabled()
}

/// Advances a glide before a frame is painted. Positions are whole pixels, so the text stays sharp.
pub fn step(app: &mut App) {
    let Some(g) = app.bars.glide.take() else { return };
    if pos(app, g.area) != g.at {
        return;
    }
    let f = (g.start.elapsed().as_secs_f32() / GLIDE.as_secs_f32()).min(1.0);
    let v = if f >= 1.0 { g.goal } else { g.from + (g.goal - g.from) * (1.0 - (1.0 - f).powi(3)) };
    set(app, g.area, if f >= 1.0 { v } else { (v * app.scale).round() / app.scale });
    let at = pos(app, g.area);
    let (x, y) = app.bars.mouse;
    if f < 1.0 {
        app.bars.glide = Some(Glide { at, ..g });
    }
    app.scrolled(x, y);
}

fn seen(app: &mut App, a: Area) {
    app.bars.moved.retain(|m| m.0 != a);
    app.bars.moved.push((a, Instant::now()));
}

/// `Vždy zobrazovat posuvníky` (Settings, Accessibility, Visual effects).
fn always(app: &mut App) -> bool {
    if app.offscreen {
        return false;
    }
    match app.bars.always {
        Some((at, v)) if at.elapsed() < Duration::from_secs(5) => v,
        _ => {
            let v = dynamic_off();
            app.bars.always = Some((Instant::now(), v));
            v
        }
    }
}

fn dynamic_off() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let (mut v, mut n) = (1u32, 4u32);
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, w!("Control Panel\\Accessibility"), w!("DynamicScrollbars"), RRF_RT_REG_DWORD, None, Some((&mut v as *mut u32).cast()), Some(&mut n)) };
    r.is_ok() && v == 0
}

/// The bars over the painted content.
pub fn paint(app: &mut App, c: &mut Canvas, t: &Theme) {
    let list = bars(app);
    let always = always(app);
    if !app.offscreen {
        for b in &list {
            if app.bars.last.iter().find(|l| l.0 == b.area).is_none_or(|l| l.1 != b.pos) {
                seen(app, b.area);
            }
        }
        app.bars.last = list.iter().map(|b| (b.area, b.pos)).collect();
    }
    app.bars.moved.retain(|m| m.1.elapsed() < SHOWN);
    let animate = !app.offscreen && crate::theme::animations_enabled();
    let (mut fading, mut waiting) = (false, false);
    for b in &list {
        let held = !app.guest && matches!(app.drag, Drag::Scroll { area, .. } | Drag::Page { area, .. } if area == b.area);
        let on_bar = held || (app.hover == Hit::Scroll(b.area) && matches!(app.drag, Drag::None));
        let stay = always || on_bar || app.bars.forced || (app.bars.near == Some(b.area) && matches!(app.drag, Drag::None));
        let left = app.bars.moved.iter().find(|m| m.0 == b.area).map(|m| SHOWN.saturating_sub(m.1.elapsed()));
        let alpha = match left {
            _ if stay => 1.0,
            None => continue,
            Some(l) if animate && l < FADE => {
                fading = true;
                l.as_secs_f32() / FADE.as_secs_f32()
            }
            Some(_) => {
                waiting = true;
                1.0
            }
        };
        draw(c, t, b, on_bar || always, held, alpha);
    }
    if fading {
        app.bars.fading = true;
    }
    if waiting && !app.hwnd.is_invalid() {
        // Back in time for the fade.
        unsafe {
            SetTimer(Some(app.hwnd), TIMER_BARS, (SHOWN - FADE).as_millis() as u32 + 20, None);
        }
    }
}

pub fn draw(c: &mut Canvas, t: &Theme, b: &Bar, wide: bool, held: bool, alpha: f32) {
    let hc = t.mode == Mode::HighContrast;
    let a = |col: Color, k: f32| Color { a: col.a * k * alpha, ..col };
    if wide {
        // A ground of its own: the bar stays readable over a selected row.
        c.fill(b.track, a(t.card, if t.glass.is_some() { 0.6 } else { 1.0 }));
        if hc {
            let (x, y) = (b.track.x, b.track.y);
            if b.vertical { c.vline(x + 0.5, y, b.track.b(), a(t.ink, 1.0)) } else { c.hline(x, b.track.r(), y + 0.5, a(t.ink, 1.0)) }
        } else {
            c.fill(b.track, a(t.field, 1.0));
        }
    }
    let th = b.thumb();
    let w = if wide || hc { WIDE } else { THIN };
    // At rest the thumb hugs the edge; under the pointer it fills the strip's middle.
    let off = if wide { (STRIP - w) / 2.0 } else { 3.0 };
    let r = if b.vertical { Rect::new(th.r() - off - w, th.y + 2.0, w, th.h - 4.0) } else { Rect::new(th.x + 2.0, th.b() - off - w, th.w - 4.0, w) };
    let ink = if hc { t.ink } else if held { t.ink2 } else { t.ink3 };
    let round = |by: f32| if hc { 0.0 } else { w / 2.0 + by };
    if matches!(b.area, Area::Doc | Area::DocAcross) && !wide {
        // Pages are white in every theme: a rim keeps the thumb apart from them.
        c.round(r.inset(-1.5, -1.5), round(1.5), a(t.card, 1.0));
    }
    c.round(r, round(0.0), a(ink, 1.0));
}

/// A glide or a fade is under way: the window paints again right after this frame.
pub fn wants_frame(app: &mut App) -> bool {
    let one = |s: &mut State| std::mem::take(&mut s.fading) || s.glide.is_some();
    one(&mut app.bars) | one(&mut app.side.bars)
}

/// The list's rows answer the pointer up to here from their right end; past it lies the folder:
/// a place to drop, to start a rubber band and for the folder's menu, however full the list is.
pub const GUTTER: f32 = layout::INSET + 16.0;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Loc, Tab};
    use crate::fsys::Entry;
    use std::path::PathBuf;

    /// A window over `n` made-up files: no disk, no HWND.
    pub fn app_with(n: usize, view: View) -> App {
        // The renderer (it measures the names) needs COM.
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        let mut app = App::new(Loc::Folder(PathBuf::from(r"Q:\seznam")));
        app.offscreen = true;
        fill(app.tab_mut(), n);
        app.tab_mut().view = view;
        (app.w, app.h) = (1100.0, 700.0);
        app.relayout();
        app
    }

    fn fill(t: &mut Tab, n: usize) {
        t.loading = false;
        t.entries = (0..n)
            .map(|i| Entry { name: format!("Soubor {i:05}.txt"), is_dir: false, size: 1, modified: 0, created: 0, attrs: 0, full: None, shell: None, origin: None, sized: false, label: None })
            .collect();
        t.icon_idx = vec![i32::MIN; n];
        t.sel = crate::sel::Selection::new(n);
    }

    #[test]
    fn a_bar_only_where_there_is_more() {
        assert!(bar(&app_with(5, View::List), Area::Main).is_none());
        for v in [View::List, View::Icons, View::Tiles, View::Gallery, View::Columns, View::Names] {
            let app = app_with(500, v);
            let b = bar(&app, Area::Main).unwrap_or_else(|| panic!("{v:?}"));
            assert_eq!(b.vertical, !v.sideways());
            assert_eq!(app.hit(b.thumb().cx(), b.thumb().cy()), Hit::Scroll(Area::Main), "{v:?}");
        }
    }

    #[test]
    fn the_thumb_drags_from_end_to_end_and_the_track_pages() {
        for v in [View::List, View::Gallery, View::Names] {
            let mut app = app_with(500, v);
            let b = bar(&app, Area::Main).unwrap();
            let t = b.thumb();
            app.mouse_down(t.cx(), t.cy(), false, false);
            // Far past the end: the last position exactly, and back to the very start.
            app.mouse_move(5000.0, 5000.0);
            assert_eq!(app.tab().scroll, b.max(), "{v:?}");
            app.mouse_move(-5000.0, -5000.0);
            assert_eq!(app.tab().scroll, 0.0);
            app.mouse_up(-5000.0, -5000.0, false, false);
            assert!(matches!(app.drag, Drag::None));
            let end = b.track;
            app.mouse_down(end.r() - 2.0, end.b() - 2.0, false, false);
            assert_eq!(app.tab().scroll, b.view - row_h(), "one page, {v:?}");
            app.mouse_up(end.r() - 2.0, end.b() - 2.0, false, false);
            // Shift jumps to the place.
            app.mouse_down(end.r() - 2.0, end.b() - 2.0, false, true);
            assert_eq!(app.tab().scroll, b.max());
            app.mouse_up(end.r() - 2.0, end.b() - 2.0, false, true);
            assert_eq!(app.tab().sel.count(), 0, "a bar selects nothing");
        }
    }

    #[test]
    fn a_full_list_leaves_room_for_the_folder_itself() {
        let mut app = app_with(500, View::List);
        let b = app.lay.body;
        // The gutter beside the rows, and a free row under the last one.
        assert_eq!(app.hit(b.r() - GUTTER + 2.0, b.y + 40.0), Hit::Empty);
        assert_eq!(app.hit(b.r() - GUTTER - 4.0, b.y + 40.0), Hit::Row(1));
        app.tab_mut().scroll = f32::MAX;
        app.clamp_scroll();
        assert_eq!(app.hit(b.x + 200.0, b.b() - 10.0), Hit::Empty);
        assert_eq!(app.hit(b.x + 200.0, b.b() - row_h() - 10.0), Hit::Row(499));
        // A press beside a name selects the row; a drag from there is a rubber band.
        app.tab_mut().scroll = 0.0;
        let (x, y) = (b.x + 400.0, app.row_rect(3).cy());
        app.mouse_down(x, y, false, false);
        assert_eq!(app.tab().sel.indices(), [3]);
        app.mouse_move(x + 1.0, y + 1.0);
        assert!(matches!(app.drag, Drag::Pending { .. }));
        app.mouse_move(x - 60.0, app.row_rect(6).cy());
        assert!(matches!(app.drag, Drag::Band { .. }));
        assert_eq!(app.tab().sel.indices(), [3, 4, 5, 6]);
        app.mouse_up(x - 60.0, app.row_rect(6).cy(), false, false);
        assert_eq!(app.tab().sel.count(), 4);
        // With Ctrl it adds to what was selected.
        let (x, y) = (b.x + 400.0, app.row_rect(10).cy());
        app.mouse_down(x, y, true, false);
        app.mouse_move(x, app.row_rect(11).cy());
        assert_eq!(app.tab().sel.indices(), [3, 4, 5, 6, 10, 11]);
        app.mouse_up(x, app.row_rect(11).cy(), true, false);
    }

    /// Ctrl or Shift held before the press must not change the selection a drag would carry.
    #[test]
    fn ctrl_and_shift_wait_for_the_release_on_selected_items() {
        let mut app = app_with(20, View::List);
        app.tab_mut().sel.set_many(2..6, &[]);
        let at = |app: &App, i: usize| (app.lay.body.x + 60.0, app.row_rect(i).cy());
        let (x, y) = at(&app, 4);
        app.mouse_down(x, y, true, false);
        assert_eq!(app.tab().sel.indices(), [2, 3, 4, 5], "nothing yet: this may be Ctrl+drag");
        assert!(matches!(app.drag, Drag::Pending { band: None, .. }));
        app.mouse_up(x, y, true, false);
        assert_eq!(app.tab().sel.indices(), [2, 3, 5], "no drag: the toggle");
        let (x, y) = at(&app, 9);
        app.mouse_down(x, y, true, false);
        assert_eq!(app.tab().sel.indices(), [2, 3, 5, 9]);
        assert!(matches!(app.drag, Drag::Pending { band: None, .. }), "Ctrl+drag of what is selected");
        app.mouse_up(x, y, true, false);
        // Shift on a selected item shortens the range on release only.
        let (x, y) = at(&app, 2);
        app.mouse_down(x, y, false, false);
        app.mouse_up(x, y, false, false);
        let (x, y) = at(&app, 7);
        app.mouse_down(x, y, false, true);
        assert_eq!(app.tab().sel.count(), 6);
        app.mouse_up(x, y, false, true);
        let (x, y) = at(&app, 4);
        app.mouse_down(x, y, false, true);
        assert_eq!(app.tab().sel.count(), 6);
        app.mouse_up(x, y, false, true);
        assert_eq!(app.tab().sel.indices(), [2, 3, 4]);
    }

    #[test]
    fn a_band_held_past_the_edge_scrolls_on() {
        let mut app = app_with(500, View::List);
        let b = app.lay.body;
        app.mouse_down(b.r() - GUTTER + 3.0, b.y + 30.0, false, false);
        app.mouse_move(b.x + 100.0, b.b() + 60.0);
        let first = app.tab().sel.count();
        for _ in 0..50 {
            app.hold_tick();
        }
        assert!(app.tab().scroll > 500.0, "{}", app.tab().scroll);
        assert!(app.tab().sel.count() > first + 15);
        assert!(app.tab().sel.is(1), "the start stays selected though it scrolled away");
        app.mouse_up(b.x + 100.0, b.b() + 60.0, false, false);
        assert!(matches!(app.drag, Drag::None));
    }

    #[test]
    fn the_wheel_goes_sideways_and_zooms_through_the_views() {
        let mut app = app_with(500, View::Gallery);
        let b = app.lay.body;
        app.wheel_at(b.cx(), b.cy(), 60.0, true);
        assert_eq!(app.tab().scroll, 0.5 * crate::win::wheel_lines() as f32 * row_h());
        let mut app = app_with(500, View::List);
        let (x, y) = (b.cx(), b.cy());
        let mut seen = vec![app.tab().view];
        for _ in 0..30 {
            app.wheel(x, y, 120.0, true);
            if seen.last() != Some(&app.tab().view) {
                seen.push(app.tab().view);
            }
        }
        assert_eq!((seen, app.icon_size()), (vec![View::List, View::Tiles, View::Icons], 256.0));
        for _ in 0..30 {
            app.wheel(x, y, -120.0, true);
        }
        assert_eq!(app.tab().view, View::List);
        // A pinch comes in small steps; they add up.
        for _ in 0..8 {
            app.wheel(x, y, 15.0, true);
        }
        assert_eq!(app.tab().view, View::Tiles);
    }
}
