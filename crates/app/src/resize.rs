//! „Změnit velikost“: a sheet over the file list, as the batch rename, that asks how long the longer
//! side of the selected pictures may be and shows what becomes of the first one.
use crate::actions::{self, Act, Files, count};
use crate::app::{App, Hit};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::shell::ops;
use crate::theme::{Color, Mode as ThemeMode, Theme};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

pub struct Resize {
    pub items: Files,
    /// Which of [`NAMES`]; the last one is what the field says.
    pub picked: usize,
    /// As typed.
    pub side: String,
    pub focus: Control,
    /// The size of the first picture, once it was looked at.
    pub size: Option<(u32, u32)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Control {
    Sizes,
    Side,
    Cancel,
    Ok,
}
pub const TABS: [Control; 4] = [Control::Sizes, Control::Side, Control::Cancel, Control::Ok];

const NAMES: [&str; 4] = ["Malé 1280", "Střední 1920", "Velké 2560", "Vlastní"];
const SIDES: [&str; 3] = ["1280", "1920", "2560"];
const OWN: usize = 3;
pub const LABEL: &str = "Delší strana nejvýš:";
const WRONG: &str = "Zadejte číslo od 16 do 20\u{a0}000.";
pub const C_CANCEL: u8 = 20;
pub const C_OK: u8 = 21;

const W: f32 = 500.0;
const PAD: f32 = 20.0;
const ROW: f32 = 28.0;
const LABEL_W: f32 = 130.0;

/// The number in the field, if one can use it.
fn side(text: &str) -> Option<u32> {
    let digits: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    digits.parse().ok().filter(|n| (16..=20_000).contains(n))
}

impl Resize {
    fn first(&self) -> &std::path::Path {
        &self.items[self.at()].0
    }

    /// The picture the line is about: the first one that need not be downloaded for it.
    fn at(&self) -> usize {
        self.items.iter().position(|f| !f.1).unwrap_or(0)
    }

    /// What becomes of the first picture, behind its name: „: 4032 × 3024 → 1920 × 1440“. Empty until
    /// its size is known.
    fn becomes(&self) -> Result<String, &'static str> {
        let side = side(&self.side).ok_or(WRONG)?;
        let Some(size) = self.size else { return Ok(String::new()) };
        let said = |(w, h): (u32, u32)| format!("{w}\u{a0}×\u{a0}{h}");
        Ok(match crate::picture::smaller(size, side) {
            Some(new) => format!(": {} → {}", said(size), said(new)),
            None => format!(": {}, zůstane beze změny", said(size)),
        })
    }

    /// The line under the field, for screen readers.
    pub fn line(&self) -> String {
        match self.becomes() {
            Err(e) => e.into(),
            Ok(s) if s.is_empty() => s,
            Ok(s) => format!("{}{s}", ops::name(self.first())),
        }
    }

    pub fn title(&self) -> String {
        format!("Změnit velikost: {}", count(self.items.len()))
    }
}

pub struct Parts {
    pub sheet: Rect,
    title: Rect,
    sizes: [Rect; 4],
    label: Rect,
    field: Rect,
    line: Rect,
    cancel: Rect,
    ok: Rect,
}

pub fn parts(app: &App) -> Parts {
    let b = app.lay.body;
    let h = PAD + 22.0 + 12.0 + ROW + 18.0 + ROW + 14.0 + 18.0 + 18.0 + ROW + PAD;
    // Beside a wide sidebar in a small window it goes over that too: it must stay readable.
    let w = W.min(app.w - 16.0);
    let x = (b.cx() - w / 2.0).min(app.w - w - 8.0).max(8.0);
    let sheet = Rect::new(x, (b.y + 10.0).min(app.h - h - 8.0).max(0.0), w, h);
    let inner = sheet.inset(PAD, PAD);
    let mut y = inner.y;
    let title = Rect::new(inner.x, y, inner.w, 22.0);
    y += 22.0 + 12.0;
    let seg_w = (inner.w / 4.0).floor();
    let sizes = [0, 1, 2, 3].map(|k| Rect::new(inner.x + seg_w * k as f32, y, seg_w, ROW));
    y += ROW + 18.0;
    let label = Rect::new(inner.x, y, LABEL_W, ROW);
    let field = Rect::new(label.r() + 10.0, y, 90.0, ROW);
    y += ROW + 14.0;
    let line = Rect::new(inner.x, y, inner.w, 18.0);
    let ok = Rect::new(inner.r() - 130.0, inner.b() - ROW, 130.0, ROW);
    Parts { sheet, title, sizes, label, field, line, cancel: Rect::new(ok.x - 8.0 - 100.0, ok.y, 100.0, ROW), ok }
}

/// Where the text field goes (the window's EDIT sits inside it).
pub fn edit_rect(app: &App) -> Rect {
    parts(app).field.inset(if app.theme.glass.is_some() { 14.0 } else { 8.0 }, 5.0)
}

/// „Změnit velikost…“ on the selected pictures.
pub fn open(app: &mut App) {
    if app.sheet_open() {
        return;
    }
    let Some(items) = actions::ready(app) else { return };
    let r = Resize { items, picked: 1, side: SIDES[1].into(), focus: Control::Sizes, size: None };
    let (first, far) = r.items[r.at()].clone();
    app.resize = Some(r);
    crate::win::resize_field(app);
    app.invalidate();
    if far {
        return;
    }
    let of = first.clone();
    crate::bg::run(app, move || if actions::only_online(&first) { None } else { crate::picture::size(&first) }, move |app, size| {
        if let Some(r) = app.resize.as_mut().filter(|r| r.first() == of) {
            r.size = size;
            app.invalidate();
        }
    });
}

fn focus(app: &mut App, to: Control) {
    let Some(r) = app.resize.as_mut() else { return };
    r.focus = to;
    app.kb = true;
    crate::win::resize_focus(app);
    app.invalidate();
}

/// Tab and Shift+Tab, from the field or from the other controls.
pub fn tab(app: &mut App, back: bool) {
    let Some(r) = &app.resize else { return };
    let at = TABS.iter().position(|&c| c == r.focus).unwrap_or(0);
    focus(app, TABS[(at + if back { TABS.len() - 1 } else { 1 }) % TABS.len()]);
}

/// The window's keys while the sheet is open and the field has not the focus.
pub fn key(app: &mut App, vk: VIRTUAL_KEY, shift: bool) {
    let Some(r) = &app.resize else { return };
    let (at, picked) = (r.focus, r.picked);
    match (vk, at) {
        (VK_ESCAPE, _) | (VK_RETURN | VK_SPACE, Control::Cancel) => close(app),
        (VK_TAB, _) => tab(app, shift),
        (VK_RETURN, _) | (VK_SPACE, Control::Ok) => apply(app),
        (VK_LEFT | VK_UP, Control::Sizes) => pick(app, picked.saturating_sub(1)),
        (VK_RIGHT | VK_DOWN, Control::Sizes) => pick(app, (picked + 1).min(OWN)),
        _ => return,
    }
    app.kb = true;
}

pub fn close(app: &mut App) {
    app.resize = None;
    crate::win::resize_field(app);
    app.invalidate();
}

fn pick(app: &mut App, k: usize) {
    let Some(r) = app.resize.as_mut() else { return };
    r.picked = k;
    if let Some(s) = SIDES.get(k) {
        r.side = s.to_string();
    }
    crate::win::resize_text(app);
    app.invalidate();
}

/// The field says something else now.
pub fn typed(app: &mut App, text: String) {
    let Some(r) = app.resize.as_mut().filter(|r| r.side != text) else { return };
    (r.side, r.picked) = (text, OWN);
    app.invalidate();
}

pub fn click(app: &mut App, code: u8) {
    match code {
        0..=3 => {
            pick(app, code as usize);
            if code as usize == OWN {
                focus(app, Control::Side);
            }
        }
        C_CANCEL => close(app),
        C_OK => apply(app),
        _ => {}
    }
}

pub fn apply(app: &mut App) {
    let Some(side) = app.resize.as_ref().map(|r| side(&r.side)) else { return };
    let Some(side) = side else { return app.fail(WRONG) };
    let Some(r) = app.resize.take() else { return };
    close(app);
    actions::go(app, Act::Resize(side), r.items);
}

/// The sheet's controls for screen readers: code, name, place, and whether it is the picked one
/// of a set.
pub fn controls(app: &App) -> Vec<(u8, &'static str, Rect, Option<bool>)> {
    let Some(r) = &app.resize else { return Vec::new() };
    let p = parts(app);
    let mut v: Vec<_> = NAMES.iter().enumerate().map(|(k, n)| (k as u8, *n, p.sizes[k], Some(k == r.picked))).collect();
    v.extend([(C_CANCEL, "Zrušit", p.cancel, None), (C_OK, "Změnit velikost", p.ok, None)]);
    v
}

/// The control with the keyboard, for screen readers; None: the field, which says so itself.
pub fn focused(app: &App) -> Option<u8> {
    let r = app.resize.as_ref()?;
    match r.focus {
        Control::Sizes => Some(r.picked as u8),
        Control::Side => None,
        Control::Cancel => Some(C_CANCEL),
        Control::Ok => Some(C_OK),
    }
}

pub fn hit(app: &App, x: f32, y: f32) -> Hit {
    if !parts(app).sheet.contains(x, y) {
        return Hit::None;
    }
    Hit::Resize(controls(app).iter().find(|c| c.2.contains(x, y)).map_or(99, |c| c.0))
}

pub fn paint(app: &App, c: &mut Canvas, t: &Theme) {
    let Some(r) = &app.resize else { return };
    let p = parts(app);
    let glass = t.glass.is_some();
    if glass {
        crate::paint::popover(c, t, p.sheet);
    } else {
        for (grow, a) in [(8.0, 0.06), (3.0, 0.10)] {
            c.round(p.sheet.inset(-grow, -grow).offset(0.0, grow / 2.0), 12.0 + grow, Color { r: 0.0, g: 0.0, b: 0.0, a });
        }
        c.round(p.sheet, 12.0, t.card);
        c.round_stroke(p.sheet, 12.0, t.edge, 0.0);
    }
    c.text(&r.title(), p.title, Font::BodyStrong, t.ink, Align::Start);

    // A control's corners.
    let (r7, r6) = (t.round(7.0, ROW), t.round(6.0, ROW));
    let hot = |h: u8| app.hover == Hit::Resize(h);
    let ring = |c: &mut Canvas, on: Control, at: Rect, rad: f32| {
        if app.kb && r.focus == on {
            c.round_stroke(at.inset(-3.0, -3.0), rad + 3.0, t.focus, 2.0);
        }
    };
    let seg = Rect::new(p.sizes[0].x, p.sizes[0].y, p.sizes[OWN].r() - p.sizes[0].x, ROW);
    if glass { crate::paint::track(c, t, seg) } else { c.round(seg, 7.0, crate::paint::over(t.field, t.card)) }
    if t.mode == ThemeMode::HighContrast {
        c.round_stroke(seg, 7.0, t.edge, 0.0);
    }
    // Too narrow for the words: the numbers say it as well.
    let short = NAMES.iter().any(|n| c.measure(n, Font::Small) > p.sizes[0].w - 12.0);
    for (k, at) in p.sizes.iter().enumerate() {
        let on = k == r.picked;
        if on && glass {
            crate::paint::raised(c, t, at.inset(2.0, 2.0));
        } else if on {
            c.round(at.inset(2.0, 2.0), 5.0, if t.mode == ThemeMode::HighContrast { t.accent } else { t.card });
            c.round_stroke(at.inset(2.0, 2.0), 5.0, t.edge, 0.0);
        } else if hot(k as u8) {
            c.round(at.inset(2.0, 2.0), t.round(5.0, ROW - 4.0), t.hover);
        }
        let ink = if on && t.mode == ThemeMode::HighContrast { t.on_accent } else if on { t.ink } else { t.ink2 };
        c.text(if short { SIDES.get(k).unwrap_or(&NAMES[k]) } else { NAMES[k] }, *at, Font::Small, ink, Align::Center);
    }
    ring(c, Control::Sizes, seg, r7);

    c.text(LABEL, p.label, Font::Body, t.ink2, Align::End);
    // Solid in both looks: the text box in it cannot be see-through.
    c.round(p.field, r6, crate::win::field_ground(t, t.card));
    c.round_stroke(p.field, r6, t.edge, 0.0);
    c.text("px", Rect::new(p.field.r() + 8.0, p.field.y, 40.0, ROW), Font::Body, t.ink2, Align::Start);

    match r.becomes() {
        Err(e) => c.text(e, p.line, Font::Small, t.danger, Align::Start),
        Ok(s) if s.is_empty() => {}
        Ok(s) => {
            let name = ops::name(r.first());
            // A long name is cut, never the sizes.
            let w = p.line.w - c.measure(&s, Font::Small).ceil() - 1.0;
            if c.measure(&name, Font::Small) < w {
                c.text(&format!("{name}{s}"), p.line, Font::Small, t.ink3, Align::Start);
            } else {
                c.text(&name, Rect::new(p.line.x, p.line.y, w, p.line.h), Font::Small, t.ink3, Align::Start);
                c.text(&s, p.line.cut_left(w), Font::Small, t.ink3, Align::Start);
            }
        }
    }

    let down = |h: u8| app.pressed == Hit::Resize(h);
    if glass {
        crate::paint::glass_button(c, t, p.cancel, hot(C_CANCEL), down(C_CANCEL));
    } else {
        c.round(p.cancel, 6.0, if hot(C_CANCEL) { t.hover } else { crate::paint::over(t.field, t.card) });
        c.round_stroke(p.cancel, 6.0, t.edge, 0.0);
    }
    c.text("Zrušit", p.cancel, Font::Body, t.ink, Align::Center);
    c.round(p.ok, r6, t.accent);
    if hot(C_OK) {
        c.round(p.ok, r6, Color { a: if glass && down(C_OK) { 0.22 } else { 0.12 }, ..t.on_accent });
    }
    c.text("Změnit velikost", p.ok, Font::BodyStrong, t.on_accent, Align::Center);
    ring(c, Control::Cancel, p.cancel, r6);
    ring(c, Control::Ok, p.ok, r6);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_number_is_read_as_people_write_it() {
        assert_eq!(["1920", " 1 920 ", "20\u{a0}000", "16"].map(side), [Some(1920), Some(1920), Some(20_000), Some(16)]);
        assert_eq!(["", "15", "20001", "abc", "12,5", "-300", "99999999999"].map(side), [None; 7]);
    }

    fn sheet() -> App {
        let mut app = App::new(crate::app::Loc::Folder(r"C:\x".into()));
        app.offscreen = true;
        let items = vec![(r"C:\x\daleko.heic".into(), true), (r"C:\x\a.jpg".into(), false), (r"C:\x\b.jpg".into(), false)];
        app.resize = Some(Resize { items, picked: 1, side: "1920".into(), focus: Control::Sizes, size: Some((3024, 4032)) });
        app
    }

    /// High contrast has lines where the other looks have tints: without one the parts that are not picked
    /// are loose words.
    #[test]
    fn in_high_contrast_the_sizes_have_a_frame() {
        let app = sheet();
        let (p, t) = (parts(&app), Theme::high_contrast());
        let (w, h) = (app.w as u32, app.h as u32);
        let px = crate::gfx::tests::drawn((w, h), |c| {
            c.fill(Rect::new(0.0, 0.0, w as f32, h as f32), t.card);
            paint(&app, c, &t);
        });
        for r in [p.sizes[OWN]] {
            let at = |y: f32| px[((y as u32 * w + r.cx() as u32) * 4) as usize..][..3].to_vec();
            assert_ne!(at(r.y.round()), at(r.y.round() + 3.0), "{r:?}");
        }
    }

    #[test]
    fn the_sheet_says_what_will_come_of_it() {
        let mut app = sheet();
        let line = |app: &App| app.resize.as_ref().unwrap().line();
        assert_eq!(app.resize.as_ref().unwrap().title(), "Změnit velikost: 3 obrázky");
        assert_eq!(line(&app), "a.jpg: 3024\u{a0}×\u{a0}4032 → 1440\u{a0}×\u{a0}1920");
        let picked = |app: &App| controls(app).into_iter().filter(|c| c.3 == Some(true)).map(|c| c.1).collect::<Vec<_>>();
        assert_eq!(picked(&app), ["Střední 1920"]);
        key(&mut app, VK_LEFT, false);
        key(&mut app, VK_LEFT, false);
        assert_eq!((picked(&app), app.resize.as_ref().unwrap().side.as_str()), (vec!["Malé 1280"], "1280"));
        // The field picks its own row; what the sheet itself wrote there does not.
        typed(&mut app, "1280".into());
        assert_eq!(picked(&app), ["Malé 1280"]);
        typed(&mut app, "5000".into());
        assert_eq!((picked(&app), line(&app)), (vec!["Vlastní"], "a.jpg: 3024\u{a0}×\u{a0}4032, zůstane beze změny".into()));
        typed(&mut app, "5".into());
        assert_eq!(line(&app), WRONG);
        // Nothing starts with that, and the sheet stays.
        key(&mut app, VK_RETURN, false);
        assert!(app.resize.is_some());
        key(&mut app, VK_ESCAPE, false);
        assert!(app.resize.is_none());
    }

    #[test]
    fn all_of_it_is_reached_by_keyboard_and_mouse() {
        let mut app = sheet();
        let mut seen = Vec::new();
        for _ in 0..TABS.len() {
            seen.push(app.resize.as_ref().unwrap().focus);
            key(&mut app, VK_TAB, false);
        }
        assert_eq!((&seen[..], app.resize.as_ref().unwrap().focus), (&TABS[..], Control::Sizes));
        for (w, h) in [(1000.0, 700.0), (420.0, 320.0)] {
            (app.w, app.h) = (w, h);
            app.relayout();
            let all = controls(&app);
            assert_eq!(all.len(), 6);
            for c in all {
                assert_eq!(hit(&app, c.2.cx(), c.2.cy()), Hit::Resize(c.0));
                assert!(c.2.x >= 0.0 && c.2.y >= 0.0 && c.2.r() <= w && c.2.b() <= h, "{c:?} in {w} x {h}");
            }
        }
    }
}
