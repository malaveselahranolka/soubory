//! The frame of a crop: what the mouse and the keys do with it, counted in pixels of the whole
//! picture however small it is shown, and its drawing.
use crate::geom::Rect;
use crate::gfx::Canvas;
use crate::theme::Color;
use windows::Win32::Graphics::Imaging::WICRect;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

/// No side gets shorter, unless that of the picture is.
const MIN: i32 = 16;
/// An edge is taken hold of from so far on both sides...
const REACH: f32 = 12.0;
/// ... and a new frame begins only after so much.
const START: f32 = 4.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Frame {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

/// What lies under the pointer.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hold {
    /// Left or right (-1, 1), top or bottom, 0 for neither: both are a corner.
    Edge(i32, i32),
    Inside,
    Outside,
}

struct Grab {
    hold: Hold,
    /// The frame then, and the pointer in pixels of the picture and in the window.
    from: Frame,
    at: (f32, f32),
    down: (f32, f32),
}

pub struct Crop {
    /// The size of the picture.
    of: (i32, i32),
    pub part: Frame,
    grab: Option<Grab>,
    /// It is being written.
    pub saving: bool,
}

/// One of the edges from `lo` to `hi` goes along by `d`.
fn stretched((lo, hi): (i32, i32), which: i32, d: i32, end: i32) -> (i32, i32) {
    let min = MIN.min(end);
    match which {
        -1 => ((lo + d).clamp(0, hi - min), hi),
        1 => (lo, (hi + d).clamp(lo + min, end)),
        _ => (lo, hi),
    }
}

/// From where the button went down to where the pointer is now.
fn spanned(a: f32, b: f32, end: i32) -> (i32, i32) {
    let min = MIN.min(end);
    let (a, b) = (a.round() as i32, b.round() as i32);
    let (lo, hi) = if b >= a { (a, b.max(a + min)) } else { (b.min(a - min), a) };
    let lo = lo.clamp(0, end - min);
    (lo, hi.clamp(lo + min, end))
}

impl Crop {
    pub fn new((w, h): (u32, u32)) -> Crop {
        let of = (w as i32, h as i32);
        Crop { of, part: Frame { l: 0, t: 0, r: of.0, b: of.1 }, grab: None, saving: false }
    }

    pub fn is_of(&self, (w, h): (u32, u32)) -> bool {
        self.of == (w as i32, h as i32)
    }

    pub fn all(&mut self) {
        self.part = Frame { l: 0, t: 0, r: self.of.0, b: self.of.1 };
    }

    pub fn whole(&self) -> bool {
        self.part == Frame { l: 0, t: 0, r: self.of.0, b: self.of.1 }
    }

    pub fn wic(&self) -> WICRect {
        let f = self.part;
        WICRect { X: f.l, Y: f.t, Width: f.r - f.l, Height: f.b - f.t }
    }

    /// For the bar: „Výřez 1 240 × 980 px“.
    pub fn title(&self) -> String {
        let n = |v: i32| crate::search::thousands(v as usize);
        format!("Výřez {} × {} px", n(self.part.r - self.part.l), n(self.part.b - self.part.t))
    }

    /// For screen readers: „1240 × 980 px, od 120, 80“.
    pub fn value(&self) -> String {
        let f = self.part;
        format!("{} × {} px, od {}, {}", f.r - f.l, f.b - f.t, f.l, f.t)
    }

    /// Where the frame lies in the window; the picture is `on`.
    pub fn rect(&self, on: Rect) -> Rect {
        let f = self.part;
        let x = |v: i32| on.x + v as f32 * on.w / self.of.0 as f32;
        let y = |v: i32| on.y + v as f32 * on.h / self.of.1 as f32;
        Rect::new(x(f.l), y(f.t), x(f.r) - x(f.l), y(f.b) - y(f.t))
    }

    fn px(&self, on: Rect, x: f32, y: f32) -> (f32, f32) {
        ((x - on.x) * self.of.0 as f32 / on.w, (y - on.y) * self.of.1 as f32 / on.h)
    }

    pub fn hold(&self, on: Rect, x: f32, y: f32) -> Hold {
        let f = self.rect(on);
        // None: beside the frame. (Of a small one a middle is left to move it by.)
        let side = |v: f32, lo: f32, hi: f32| {
            let inner = REACH.min((hi - lo) / 4.0);
            match (v - lo, v - hi) {
                (a, b) if a < -REACH || b > REACH => None,
                (a, b) if a <= inner && a.abs() <= b.abs() => Some(-1),
                (_, b) if b >= -inner => Some(1),
                _ => Some(0),
            }
        };
        match (side(x, f.x, f.r()), side(y, f.y, f.b())) {
            // The whole picture cannot be moved: there a new frame begins too.
            (Some(0), Some(0)) if !self.whole() => Hold::Inside,
            (Some(0), Some(0)) | (None, _) | (_, None) => Hold::Outside,
            (Some(a), Some(b)) => Hold::Edge(a, b),
        }
    }

    pub fn down(&mut self, on: Rect, x: f32, y: f32) {
        self.grab = Some(Grab { hold: self.hold(on, x, y), from: self.part, at: self.px(on, x, y), down: (x, y) });
    }

    pub fn pressed(&self) -> bool {
        self.grab.is_some()
    }

    /// The button is up, or somebody else took the mouse: the frame stays as it is now.
    pub fn up(&mut self) {
        self.grab = None;
    }

    /// The pointer moved with the button down; `ratio`: a corner keeps the shape of the frame. True when
    /// that changed something.
    pub fn drag(&mut self, on: Rect, x: f32, y: f32, ratio: bool) -> bool {
        let Some(g) = &self.grab else { return false };
        let (was, from, (w, h)) = (self.part, g.from, self.of);
        let p = self.px(on, x, y);
        let (dx, dy) = ((p.0 - g.at.0).round() as i32, (p.1 - g.at.1).round() as i32);
        self.part = match g.hold {
            Hold::Edge(a, b) => {
                let ((l, r), (t, bottom)) = (stretched((from.l, from.r), a, dx, w), stretched((from.t, from.b), b, dy, h));
                let free = Frame { l, t, r, b: bottom };
                if ratio && a != 0 && b != 0 { self.shaped(from, free, a, b) } else { free }
            }
            Hold::Inside => self.moved(from, dx, dy),
            Hold::Outside if (x - g.down.0).abs().max((y - g.down.1).abs()) < START => from,
            Hold::Outside => {
                let within = |v: f32, end: i32| v.clamp(0.0, end as f32);
                let ((l, r), (t, b)) = (spanned(within(g.at.0, w), within(p.0, w), w), spanned(within(g.at.1, h), within(p.1, h), h));
                Frame { l, t, r, b }
            }
        };
        self.part != was
    }

    fn moved(&self, f: Frame, dx: i32, dy: i32) -> Frame {
        let (w, h) = (f.r - f.l, f.b - f.t);
        let (l, t) = ((f.l + dx).clamp(0, self.of.0 - w), (f.t + dy).clamp(0, self.of.1 - h));
        Frame { l, t, r: l + w, b: t + h }
    }

    /// The shape of `from` in about the size of `free`, held by the corner across.
    fn shaped(&self, from: Frame, free: Frame, a: i32, b: i32) -> Frame {
        let size = |f: Frame| ((f.r - f.l) as f32, (f.b - f.t) as f32);
        let ((w0, h0), (w, h)) = (size(from), size(free));
        let room = (if a < 0 { from.r } else { self.of.0 - from.l }, if b < 0 { from.b } else { self.of.1 - from.t });
        let min = (MIN.min(self.of.0), MIN.min(self.of.1));
        let k = (w / w0).max(h / h0).min((room.0 as f32 / w0).min(room.1 as f32 / h0)).max((min.0 as f32 / w0).max(min.1 as f32 / h0));
        let (w, h) = (((w0 * k).round() as i32).clamp(min.0, room.0), ((h0 * k).round() as i32).clamp(min.1, room.1));
        let ((l, r), (t, b)) = (if a < 0 { (from.r - w, from.r) } else { (from.l, from.l + w) }, if b < 0 { (from.b - h, from.b) } else { (from.t, from.t + h) });
        Frame { l, t, r, b }
    }

    /// An arrow: moves the frame, with Shift its right and its bottom edge, with Ctrl ten times as far.
    pub fn arrow(&mut self, vk: VIRTUAL_KEY, ctrl: bool, shift: bool) {
        let by = if ctrl { 10 } else { 1 };
        let (dx, dy) = match vk {
            VK_LEFT => (-by, 0),
            VK_RIGHT => (by, 0),
            VK_UP => (0, -by),
            _ => (0, by),
        };
        let f = self.part;
        self.part = if shift {
            Frame { r: stretched((f.l, f.r), 1, dx, self.of.0).1, b: stretched((f.t, f.b), 1, dy, self.of.1).1, ..f }
        } else {
            self.moved(f, dx, dy)
        };
    }

    pub fn draw(&self, c: &mut Canvas, on: Rect) {
        let grey = |v: f32, a: f32| Color { r: v, g: v, b: v, a };
        let (white, dark) = (grey(1.0, 1.0), grey(0.0, 0.6));
        let f = self.rect(on).snap(c.scale);
        for r in [
            Rect::new(on.x, on.y, on.w, f.y - on.y),
            Rect::new(on.x, f.b(), on.w, on.b() - f.b()),
            Rect::new(on.x, f.y, f.x - on.x, f.h),
            Rect::new(f.r(), f.y, on.r() - f.r(), f.h),
        ] {
            c.fill(r, dark);
        }
        // In whole pixels of the screen.
        let scale = c.scale;
        let (hair, px) = (1.0 / scale, |v: f32| (v * scale).round() / scale);
        let line = px(1.5);
        c.round_stroke(f.inset(-hair, -hair), 0.0, dark, hair);
        c.round_stroke(f.inset(line, line), 0.0, dark, hair);
        c.round_stroke(f, 0.0, white, line);
        // The handles: an angle on each corner, a bar on each side that has room for it.
        let (long, thick) = (|side: f32| px(18.0f32.min(side / 3.0)), px(4.0));
        let (w, h, out) = (long(f.w), long(f.h), px(1.0));
        let (left, right, top, bottom) = (f.x - out, f.r() + out - thick, f.y - out, f.b() + out - thick);
        let mut bars = Vec::new();
        for y in [top, bottom] {
            bars.extend([Rect::new(left, y, w + out, thick), Rect::new(right + thick - w - out, y, w + out, thick)]);
            if f.w >= 72.0 {
                bars.push(Rect::new(px(f.cx() - w / 2.0), y, w, thick));
            }
        }
        for x in [left, right] {
            bars.extend([Rect::new(x, top, thick, h + out), Rect::new(x, bottom + thick - h - out, thick, h + out)]);
            if f.h >= 72.0 {
                bars.push(Rect::new(x, px(f.cy() - h / 2.0), thick, h));
            }
        }
        for b in &bars {
            c.fill(b.inset(-hair, -hair), grey(0.0, 1.0));
        }
        for b in bars {
            c.fill(b, white);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: Rect = Rect::new(100.0, 50.0, 400.0, 300.0);

    fn f(l: i32, t: i32, r: i32, b: i32) -> Frame {
        Frame { l, t, r, b }
    }

    /// 4000 × 3000, shown ten times smaller, with this frame in it.
    fn crop(part: Frame) -> Crop {
        let mut c = Crop::new((4000, 3000));
        assert!(c.whole() && c.is_of((4000, 3000)) && !c.is_of((3000, 4000)));
        c.part = part;
        c
    }

    /// Pressed at one point of the window and dragged to another.
    fn dragged(c: &mut Crop, from: (f32, f32), to: (f32, f32), ratio: bool) -> Frame {
        c.down(ON, from.0, from.1);
        c.drag(ON, to.0, to.1, ratio);
        c.up();
        assert!(!c.drag(ON, 0.0, 0.0, false));
        c.part
    }

    #[test]
    fn what_the_mouse_holds() {
        let c = crop(f(1000, 1000, 3000, 2000));
        // In the window: from 200, 150 to 400, 250.
        assert_eq!(c.rect(ON), Rect::new(200.0, 150.0, 200.0, 100.0));
        for (x, y, hold) in [
            (200.0, 150.0, Hold::Edge(-1, -1)),
            (189.0, 139.0, Hold::Edge(-1, -1)),
            (411.0, 261.0, Hold::Edge(1, 1)),
            (300.0, 150.0, Hold::Edge(0, -1)),
            (405.0, 200.0, Hold::Edge(1, 0)),
            (300.0, 200.0, Hold::Inside),
            (187.0, 200.0, Hold::Outside),
            (300.0, 263.0, Hold::Outside),
        ] {
            assert_eq!(c.hold(ON, x, y), hold, "{x}, {y}");
        }
        // Nothing is outside of all of it, and there is nowhere to move it to.
        assert_eq!(Crop::new((4000, 3000)).hold(ON, 300.0, 200.0), Hold::Outside);
        // However small the frame is, it can be moved and taken by each corner.
        let c = crop(f(1000, 1000, 1160, 1160));
        let hold = |x, y| c.hold(ON, x, y);
        assert_eq!((hold(208.0, 158.0), hold(200.0, 150.0), hold(216.0, 166.0), hold(216.0, 150.0)), (Hold::Inside, Hold::Edge(-1, -1), Hold::Edge(1, 1), Hold::Edge(1, -1)));
    }

    #[test]
    fn dragging_keeps_the_frame_in_the_picture() {
        let was = f(1000, 1000, 3000, 2000);
        for (from, to, want) in [
            ((400.0, 250.0), (410.0, 230.0), f(1000, 1000, 3100, 1800)),
            // Wherever in its reach the edge is taken, it does not jump.
            ((405.0, 200.0), (406.0, 290.0), f(1000, 1000, 3010, 2000)),
            ((400.0, 250.0), (900.0, 900.0), f(1000, 1000, 4000, 3000)),
            ((400.0, 250.0), (0.0, 0.0), f(1000, 1000, 1016, 1016)),
            ((200.0, 150.0), (900.0, 900.0), f(2984, 1984, 3000, 2000)),
            ((300.0, 200.0), (310.0, 195.0), f(1100, 950, 3100, 1950)),
            ((300.0, 200.0), (-900.0, 900.0), f(0, 2000, 2000, 3000)),
            // A new one, in any direction, and not from a mere press.
            ((120.0, 60.0), (150.0, 80.0), f(200, 100, 500, 300)),
            ((480.0, 340.0), (450.0, 300.0), f(3500, 2500, 3800, 2900)),
            ((120.0, 60.0), (122.0, 57.0), was),
            ((499.5, 349.5), (499.0, 200.0), f(3979, 1500, 3995, 2995)),
            ((20.0, 20.0), (0.0, 30.0), f(0, 0, 16, 16)),
        ] {
            assert_eq!(dragged(&mut crop(was), from, to, false), want, "{from:?} to {to:?}");
        }
    }

    #[test]
    fn a_corner_can_keep_the_shape() {
        let was = f(1000, 1000, 3000, 2000);
        for (from, to, want) in [
            ((400.0, 250.0), (300.0, 250.0), was),
            ((400.0, 250.0), (300.0, 200.0), f(1000, 1000, 2000, 1500)),
            ((400.0, 250.0), (900.0, 900.0), f(1000, 1000, 4000, 2500)),
            ((400.0, 250.0), (0.0, 0.0), f(1000, 1000, 1032, 1016)),
            ((200.0, 150.0), (0.0, 0.0), f(0, 500, 3000, 2000)),
            ((400.0, 150.0), (420.0, 150.0), f(1000, 900, 3200, 2000)),
            // An edge has no shape to keep.
            ((400.0, 200.0), (300.0, 200.0), f(1000, 1000, 2000, 2000)),
        ] {
            assert_eq!(dragged(&mut crop(was), from, to, true), want, "{from:?} to {to:?}");
        }
    }

    #[test]
    fn arrows_go_by_pixels() {
        let mut c = crop(f(5, 1000, 3000, 2990));
        let mut go = |keys: &[(VIRTUAL_KEY, bool, bool)]| {
            keys.iter().for_each(|&(vk, ctrl, shift)| c.arrow(vk, ctrl, shift));
            c.part
        };
        assert_eq!(go(&[(VK_LEFT, false, false), (VK_UP, false, false)]), f(4, 999, 2999, 2989));
        assert_eq!(go(&[(VK_LEFT, true, false), (VK_DOWN, true, false), (VK_DOWN, true, false)]), f(0, 1010, 2995, 3000));
        assert_eq!(go(&[(VK_RIGHT, false, true), (VK_UP, true, true)]), f(0, 1010, 2996, 2990));
        assert_eq!(go(&[(VK_DOWN, true, true), (VK_DOWN, true, true)]), f(0, 1010, 2996, 3000));
        c.part = f(0, 0, 20, 20);
        c.arrow(VK_LEFT, true, true);
        c.arrow(VK_UP, true, true);
        assert_eq!((c.part, c.title(), c.value()), (f(0, 0, 16, 16), "Výřez 16 × 16 px".into(), "16 × 16 px, od 0, 0".into()));
        c.part = f(120, 80, 1360, 1060);
        assert_eq!((c.title(), c.value()), ("Výřez 1\u{a0}240 × 980 px".into(), "1240 × 980 px, od 120, 80".into()));
        c.all();
        assert!(c.whole() && c.wic() == WICRect { X: 0, Y: 0, Width: 4000, Height: 3000 });
    }

    /// Of a line of pixels only the length is cut, and of a dot nothing: neither goes out of bounds.
    #[test]
    fn a_picture_smaller_than_the_smallest_frame() {
        for size in [(1, 1), (16, 16), (9000, 3), (2, 9000)] {
            let mut c = Crop::new(size);
            let on = Rect::new(10.0, 10.0, (size.0 as f32).min(800.0), (size.1 as f32).min(800.0));
            for (a, b) in [((0.0, 0.0), (900.0, 900.0)), ((900.0, 900.0), (0.0, 0.0)), ((10.0, 10.0), (300.0, 300.0)), ((300.0, 12.0), (100.0, 11.0))] {
                for ratio in [false, true] {
                    c.down(on, a.0, a.1);
                    c.drag(on, b.0, b.1, ratio);
                    c.up();
                    for vk in [VK_LEFT, VK_UP, VK_RIGHT, VK_DOWN] {
                        c.arrow(vk, true, ratio);
                    }
                    let Frame { l, t, r, b } = c.part;
                    assert!(l >= 0 && t >= 0 && r <= size.0 as i32 && b <= size.1 as i32 && r - l >= 16.min(size.0 as i32) && b - t >= 16.min(size.1 as i32), "{size:?} {:?}", c.part);
                }
            }
            assert_eq!(c.whole(), size.0 <= 16 && size.1 <= 16);
        }
    }
}
