//! Design tokens (docs/DESIGN.md). Every colour the app paints comes from here.
use crate::highlight::Class;
use windows::Win32::{
    Graphics::Direct2D::Common::D2D1_COLOR_F,
    Graphics::Gdi::*,
    System::Registry::*,
    UI::{Accessibility::*, WindowsAndMessaging::*},
};

pub type Color = D2D1_COLOR_F;

pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}
pub const fn rgb(hex: u32) -> Color {
    rgba((hex >> 16) as u8, (hex >> 8) as u8, hex as u8, 1.0)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Light,
    Dark,
    HighContrast,
}

/// The two designs the user picks from (Nastavení → Vzhled).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Look {
    /// Mica chrome and an opaque content card.
    #[default]
    Classic,
    /// Floating glass panels over the blurred desktop (glass.rs).
    Glass,
}

/// Light or dark: Windows' own setting, or fixed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Shade {
    #[default]
    System,
    Light,
    Dark,
}

/// What the user chose for the app's appearance.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Style {
    pub look: Look,
    pub shade: Shade,
    /// How much of the desktop shows through the glass.
    pub clarity: Clarity,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Clarity {
    Calm,
    #[default]
    Balanced,
    Clear,
}

/// Surfaces of the glass look. All translucent; [`Theme::card`] and [`Theme::chrome`] hold the
/// opaque colour they come closest to, for what cannot be see-through (text fields).
#[derive(Clone, Debug)]
pub struct Glass {
    /// Over the whole window, under the panels.
    pub wash: Color,
    /// The sidebar panel.
    pub panel: Color,
    /// The content panel: dense enough for text over anything.
    pub sheet: Color,
    /// Menus' and dialogs' tint, over the blurred window.
    pub pop: Color,
    /// Toolbar capsules and buttons.
    pub control: Color,
    /// The search field: its text is small, so the ground carries more of the contrast.
    pub field: Color,
    /// A hairline around light capsules, which over a bright desktop are white on white.
    pub seam: Color,
    /// The rim's light: at its brightest corner, along the sides, at the far corner.
    pub rim: [Color; 3],
    /// Added at a panel's top edge, fading out downwards.
    pub sheen: Color,
    pub shadow: f32,
    /// The painted ground where Windows gives no backdrop: top left to bottom right.
    pub ground: [Color; 2],
}

/// Finder's seven tag colours, in Finder's order.
pub const TAGS: [(u32, &str); 7] = [
    (0xFF453A, "Červená"),
    (0xFF9F0A, "Oranžová"),
    (0xFFD60A, "Žlutá"),
    (0x32D74B, "Zelená"),
    (0x0A84FF, "Modrá"),
    (0xBF5AF2, "Fialová"),
    (0x8E8E93, "Šedá"),
];

#[derive(Clone, Debug)]
pub struct Theme {
    pub mode: Mode,
    /// Chrome (toolbar + sidebar) when Mica is not drawn behind it.
    pub chrome: Color,
    pub card: Color,
    pub ink: Color,
    pub ink2: Color,
    pub ink3: Color,
    pub ink4: Color,
    pub edge: Color,
    pub hover: Color,
    pub press: Color,
    pub pill: Color,
    /// Solid accent fill behind white `on_accent` text (selection capsule).
    pub accent: Color,
    pub on_accent: Color,
    /// Accent for glyphs and indicators on the chrome.
    pub accent_glyph: Color,
    pub sel_inactive: Color,
    pub field: Color,
    pub focus: Color,
    pub danger: Color,
    pub stripe: Color,
    /// The glass look's surfaces; None in the classic look.
    pub glass: Option<Glass>,
}

impl Theme {
    /// The theme for the user's choice. High contrast always wins: it has its own colours.
    pub fn of(s: Style) -> Theme {
        if high_contrast() {
            return Self::high_contrast();
        }
        let accent = accent_palette();
        let dark = match s.shade {
            Shade::System => apps_use_dark(),
            Shade::Light => false,
            Shade::Dark => true,
        };
        let t = if dark { Self::dark(&accent) } else { Self::light(&accent) };
        match s.look {
            Look::Classic => t,
            Look::Glass => t.glassy(s.clarity),
        }
    }

    /// This theme's glass variant.
    pub fn glassy(self, clarity: Clarity) -> Theme {
        // Alphas as [calm, balanced, clear]; clear is the least that keeps text readable over a
        // white or a black desktop (tested below).
        let k = |v: [f32; 3]| v[clarity as usize];
        let w = |a: f32| rgba(255, 255, 255, a);
        if self.is_dark() {
            let glass = Glass {
                wash: rgba(17, 19, 27, k([0.76, 0.66, 0.58])),
                panel: rgba(38, 41, 54, k([0.62, 0.52, 0.48])),
                sheet: rgba(22, 24, 32, k([0.86, 0.78, 0.70])),
                pop: rgba(34, 36, 47, 0.86),
                control: w(0.085),
                field: rgba(6, 8, 14, 0.26),
                seam: w(0.0),
                rim: [w(0.40), w(0.09), w(0.20)],
                sheen: w(0.055),
                shadow: 0.30,
                ground: [rgb(0x242838), rgb(0x12131A)],
            };
            Theme { card: rgb(0x1D1F29), chrome: rgb(0x262936), stripe: w(0.0), ink3: w(0.60), hover: w(0.075), press: w(0.12), sel_inactive: w(0.13), glass: Some(glass), ..self }
        } else {
            let glass = Glass {
                wash: rgba(232, 238, 248, k([0.72, 0.60, 0.53])),
                panel: w(k([0.62, 0.52, 0.46])),
                sheet: w(k([0.88, 0.82, 0.75])),
                pop: rgba(250, 251, 254, 0.82),
                control: w(0.55),
                field: w(0.55),
                seam: rgba(20, 30, 50, 0.14),
                rim: [w(0.95), w(0.38), w(0.70)],
                sheen: w(0.34),
                shadow: 0.13,
                ground: [rgb(0xE9F0FB), rgb(0xCFDAEC)],
            };
            Theme { card: rgb(0xFAFBFE), chrome: rgb(0xEDF1F8), stripe: w(0.0), sel_inactive: rgba(20, 30, 50, 0.13), danger: rgb(0xA81D12), glass: Some(glass), ..self }
        }
    }

    /// The ring between overlapping tag dots on a surface painted `bg`: on glass there is no such
    /// colour, so a real gap (transparent) stands for it.
    pub fn ring(&self, bg: Color) -> Color {
        if self.glass.is_some() { Color { a: 0.0, ..bg } } else { bg }
    }

    /// Corner radius of a control that is `r` in the classic look and `h` high: a capsule in glass.
    pub fn round(&self, r: f32, h: f32) -> f32 {
        if self.glass.is_some() { h / 2.0 } else { r }
    }

    pub fn light(p: &AccentPalette) -> Theme {
        let fill = pick_fill(p, &[p.base, p.dark1, p.dark2, p.dark3]);
        Theme {
            mode: Mode::Light,
            chrome: rgb(0xEEF0F3),
            card: rgb(0xFFFFFF),
            ink: rgba(0, 0, 0, 0.894),
            ink2: rgba(0, 0, 0, 0.62),
            ink3: rgba(0, 0, 0, 0.58),
            ink4: rgba(0, 0, 0, 0.36),
            edge: rgba(0, 0, 0, 0.08),
            hover: rgba(0, 0, 0, 0.04),
            press: rgba(0, 0, 0, 0.07),
            pill: rgba(0, 0, 0, 0.07),
            accent: fill,
            on_accent: rgb(0xFFFFFF),
            accent_glyph: pick_fill(p, &[p.dark1, p.dark2, p.dark3]),
            sel_inactive: rgb(0xDCDCDC),
            field: rgba(0, 0, 0, 0.05),
            focus: fill,
            danger: rgb(0xC42B1C),
            stripe: rgba(0, 0, 0, 0.022),
            glass: None,
        }
    }

    pub fn dark(p: &AccentPalette) -> Theme {
        let fill = pick_fill(p, &[p.dark1, p.dark2, p.dark3]);
        Theme {
            mode: Mode::Dark,
            chrome: rgb(0x202020),
            card: rgb(0x1C1C1C),
            ink: rgb(0xFFFFFF),
            ink2: rgba(255, 255, 255, 0.786),
            ink3: rgba(255, 255, 255, 0.545),
            ink4: rgba(255, 255, 255, 0.363),
            edge: rgba(255, 255, 255, 0.08),
            hover: rgba(255, 255, 255, 0.06),
            press: rgba(255, 255, 255, 0.09),
            pill: rgba(255, 255, 255, 0.08),
            accent: fill,
            on_accent: rgb(0xFFFFFF),
            accent_glyph: p.light2,
            sel_inactive: rgb(0x3A3A3A),
            field: rgba(255, 255, 255, 0.06),
            focus: p.light2,
            danger: rgb(0xFF99A4),
            stripe: rgba(255, 255, 255, 0.025),
            glass: None,
        }
    }

    pub fn high_contrast() -> Theme {
        let sys = |i: SYS_COLOR_INDEX| {
            let c = unsafe { GetSysColor(i) };
            rgba(c as u8, (c >> 8) as u8, (c >> 16) as u8, 1.0)
        };
        let (bg, fg, hl, hl_text, gray) = (
            sys(COLOR_WINDOW),
            sys(COLOR_WINDOWTEXT),
            sys(COLOR_HIGHLIGHT),
            sys(COLOR_HIGHLIGHTTEXT),
            sys(COLOR_GRAYTEXT),
        );
        Theme {
            mode: Mode::HighContrast,
            chrome: sys(COLOR_BTNFACE),
            card: bg,
            ink: fg,
            ink2: fg,
            ink3: fg,
            ink4: gray,
            edge: fg,
            hover: Color { a: 0.25, ..hl },
            press: Color { a: 0.4, ..hl },
            pill: hl,
            accent: hl,
            on_accent: hl_text,
            accent_glyph: fg,
            sel_inactive: hl,
            field: bg,
            focus: fg,
            danger: fg,
            stripe: Color { a: 0.0, ..bg },
            glass: None,
        }
    }

    pub fn is_dark(&self) -> bool {
        self.mode == Mode::Dark
    }

    /// Colour of code in the preview.
    pub fn code(&self, class: Class) -> Color {
        let (light, dark) = match class {
            Class::Keyword => (0x6E40C9, 0xC4A7FF),
            Class::Text => (0x0A6640, 0x7FD4A0),
            Class::Number => (0x9A4A00, 0xF0B070),
            Class::Comment => (0x5F6B7A, 0x9AA4B2),
            Class::Key => (0x0B5CAD, 0x8CC2FF),
            Class::Added => (0x1A6B37, 0x7FD4A0),
            Class::Removed => (0xB3261E, 0xFF9A92),
        };
        // A desktop behind the glass takes from the contrast.
        let glass = if self.glass.is_some() { 0.15 } else { 0.0 };
        match self.mode {
            Mode::Light => crate::paint::over(rgba(0, 0, 0, glass), rgb(light)),
            Mode::Dark => crate::paint::over(rgba(255, 255, 255, glass), rgb(dark)),
            // The user's colours are few and mean something else.
            Mode::HighContrast => self.ink,
        }
    }

    /// A file's name by its attributes, as in Explorer: green when encrypted, blue when compressed.
    pub fn name(&self, attrs: u32) -> Color {
        match attrs {
            a if a & 0x4000 != 0 => self.code(Class::Text),
            a if a & 0x800 != 0 => self.code(Class::Key),
            _ => self.ink,
        }
    }

    pub fn tag(i: usize) -> Color {
        rgb(TAGS[i % TAGS.len()].0)
    }
}

/// Whether the user allows UI animations (Settings → Accessibility → Animation effects).
pub fn animations_enabled() -> bool {
    let mut on = windows::core::BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut on as *mut windows::core::BOOL).cast()),
            Default::default(),
        );
    }
    on.as_bool()
}

/// Windows' accent ramp (Light3..Dark3), from the Explorer AccentPalette value.
#[derive(Clone, Debug)]
pub struct AccentPalette {
    pub light3: Color,
    pub light2: Color,
    pub light1: Color,
    pub base: Color,
    pub dark1: Color,
    pub dark2: Color,
    pub dark3: Color,
}

impl Default for AccentPalette {
    fn default() -> Self {
        // Windows' default blue.
        AccentPalette {
            light3: rgb(0x99EBFF),
            light2: rgb(0x60CDFF),
            light1: rgb(0x0093F9),
            base: rgb(0x0078D4),
            dark1: rgb(0x005A9E),
            dark2: rgb(0x004275),
            dark3: rgb(0x002642),
        }
    }
}

pub fn accent_palette() -> AccentPalette {
    let mut buf = [0u8; 32];
    let mut size = buf.len() as u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            windows::core::w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent"),
            windows::core::w!("AccentPalette"),
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    }
    .is_ok();
    if !ok || size < 28 {
        return AccentPalette::default();
    }
    let c = |i: usize| rgba(buf[i * 4], buf[i * 4 + 1], buf[i * 4 + 2], 1.0);
    AccentPalette {
        light3: c(0),
        light2: c(1),
        light1: c(2),
        base: c(3),
        dark1: c(4),
        dark2: c(5),
        dark3: c(6),
    }
}

/// First candidate on which white text reaches 4.5:1, else the darkest.
fn pick_fill(_p: &AccentPalette, candidates: &[Color]) -> Color {
    for c in candidates {
        if contrast(*c, rgb(0xFFFFFF)) >= 4.5 {
            return *c;
        }
    }
    *candidates.last().unwrap()
}

pub fn luminance(c: Color) -> f32 {
    let f = |v: f32| {
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b)
}

pub fn contrast(a: Color, b: Color) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

pub fn apps_use_dark() -> bool {
    let mut value = 1u32;
    let mut size = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            windows::core::w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            windows::core::w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    r.is_ok() && value == 0
}

/// Windows' text size (Nastavení > Usnadnění přístupu > Velikost textu): 1 to 2.25.
pub fn text_factor() -> f32 {
    let (mut value, mut size) = (100u32, 4u32);
    // Debug builds: FM_FAKE_TEXT=150.
    if let Some(v) = cfg!(debug_assertions).then(|| std::env::var("FM_FAKE_TEXT").ok()).flatten() {
        value = v.parse().unwrap_or(100);
    } else {
        unsafe {
            let _ = RegGetValueW(
                HKEY_CURRENT_USER,
                windows::core::w!(r"Software\Microsoft\Accessibility"),
                windows::core::w!("TextScaleFactor"),
                RRF_RT_REG_DWORD,
                None,
                Some((&mut value as *mut u32).cast()),
                Some(&mut size),
            );
        }
    }
    (value as f32 / 100.0).clamp(1.0, 2.25)
}

pub fn high_contrast() -> bool {
    let mut hc = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some((&mut hc as *mut HIGHCONTRASTW).cast()),
            Default::default(),
        )
        .is_ok()
            && (hc.dwFlags.0 & HCF_HIGHCONTRASTON.0) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coloured_names_are_readable_and_yield_to_high_contrast() {
        let p = AccentPalette::default();
        for t in [Theme::light(&p), Theme::dark(&p)] {
            assert_eq!(t.name(0x20), t.ink);
            for attrs in [0x800, 0x4000, 0x4800] {
                for ground in [t.card, crate::paint::over(t.stripe, t.card), crate::paint::over(t.hover, t.card)] {
                    assert!(contrast(t.name(attrs), ground) >= 4.5, "{attrs:x}");
                }
            }
            assert!(t.name(0x4800) == t.name(0x4000) && t.name(0x800) != t.name(0x4000));
        }
        let hc = Theme::high_contrast();
        assert!(hc.name(0x800) == hc.ink && hc.name(0x4000) == hc.ink);
    }

    #[test]
    fn default_accent_fill_meets_contrast() {
        let p = AccentPalette::default();
        assert!(contrast(Theme::light(&p).accent, rgb(0xFFFFFF)) >= 4.5);
        assert!(contrast(Theme::dark(&p).accent, rgb(0xFFFFFF)) >= 4.5);
    }

    #[test]
    fn light_accent_falls_back_to_darker_shade() {
        let mut p = AccentPalette::default();
        p.base = rgb(0xFFD60A); // yellow: white text unreadable
        p.dark1 = rgb(0xB8860B);
        p.dark2 = rgb(0x6B4E00);
        let t = Theme::light(&p);
        assert!(contrast(t.accent, rgb(0xFFFFFF)) >= 4.5);
    }

    #[test]
    fn code_meets_contrast_on_card() {
        let p = AccentPalette::default();
        for base in [Theme::light(&p), Theme::dark(&p)] {
            for t in [base.clone(), base.glassy(Clarity::Clear)] {
                // A block of code in Markdown has its own ground.
                for ground in [t.card, crate::paint::over(t.field, t.card)] {
                    for class in CODE {
                        let c = contrast(t.code(class), ground);
                        assert!(c >= 4.5, "{:?} {class:?} on {ground:?}: {c:.2}", t.mode);
                    }
                }
            }
        }
        let t = Theme::high_contrast();
        assert!(CODE.iter().all(|c| t.code(*c) == t.ink));
    }

    const CODE: [Class; 7] = [Class::Keyword, Class::Text, Class::Number, Class::Comment, Class::Key, Class::Added, Class::Removed];

    /// Every text colour on every glass surface, over a black and over a white desktop, at every
    /// clarity: the glass must never cost legibility.
    #[test]
    fn glass_text_meets_contrast_over_any_desktop() {
        use crate::paint::{lifted, over, place_tint};
        let p = AccentPalette::default();
        let mut bad = Vec::new();
        for base in [Theme::light(&p), Theme::dark(&p)] {
            for clarity in [Clarity::Calm, Clarity::Balanced, Clarity::Clear] {
                let t = base.clone().glassy(clarity);
                let g = t.glass.clone().unwrap();
                for desktop in [rgb(0), rgb(0xFFFFFF), rgb(0x0A84FF), rgb(0xFFD60A)] {
                    let wash = over(g.wash, desktop);
                    let (panel, sheet) = (over(g.panel, wash), over(g.sheet, wash));
                    let name = format!("{:?} {clarity:?} over {desktop:?}", t.mode);
                    let mut check = |place: &str, ground: Color, inks: &[(&str, Color, f32)]| {
                        for (what, ink, min) in inks {
                            let c = contrast(over(*ink, ground), ground);
                            if c < *min {
                                bad.push(format!("{name}: {what} on {place} {c:.2} < {min}"));
                            }
                        }
                    };
                    // Text needs 4.5:1, glyphs 3:1.
                    let picked = |ground: Color| over(lifted(&t), over(g.control, ground));
                    check("the sheet", sheet, &[("ink", t.ink, 7.0), ("ink2", t.ink2, 4.5), ("ink3", t.ink3, 4.5), ("danger", t.danger, 4.5), ("accent", t.accent_glyph, 3.0)]);
                    let code = CODE.map(|c| ("code", t.code(c), 4.5));
                    check("the preview", sheet, &code);
                    check("a block of code", over(t.field, sheet), &code);
                    check("the picked tab", over(lifted(&t), sheet), &[("ink", t.ink, 4.5)]);
                    check("an inactive selection", over(t.sel_inactive, sheet), &[("ink", t.ink, 4.5), ("a file left out", crate::actions::merge::out_ink(&t, true), 4.5)]);
                    check("a button on the sheet", over(g.control, sheet), &[("ink", t.ink, 4.5)]);
                    check("the sidebar", panel, &[("ink", t.ink, 4.5), ("ink2", t.ink2, 4.5), ("ink3", t.ink3, 3.0), ("accent", t.accent_glyph, 3.0)]);
                    check("the picked place", over(place_tint(&t), panel), &[("ink", t.ink, 4.5), ("accent", t.accent_glyph, 3.0)]);
                    check("the toolbar", wash, &[("ink", t.ink, 4.5), ("ink2", t.ink2, 3.0)]);
                    check("a capsule", over(g.control, wash), &[("ink", t.ink, 3.0), ("ink2", t.ink2, 3.0)]);
                    check("the picked view", picked(wash), &[("ink", t.ink, 3.0)]);
                    check("the search field", over(g.field, wash), &[("ink", t.ink, 4.5), ("ink2", t.ink2, 4.5)]);
                    // A dialog lies over whatever the list shows: at worst a photo as bright or as
                    // dark as the desktop here.
                    let pop = over(g.pop, desktop);
                    check("a dialog", pop, &[("ink", t.ink, 7.0), ("ink2", t.ink2, 4.5), ("ink3", t.ink3, 4.5), ("danger", t.danger, 4.5)]);
                    check("a dialog's button", over(g.control, pop), &[("ink", t.ink, 4.5), ("ink2", t.ink2, 4.5)]);
                    check("a dialog's picked segment", picked(pop), &[("ink", t.ink, 4.5)]);
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[test]
    fn text_tokens_meet_contrast_on_card() {
        for t in [
            Theme::light(&AccentPalette::default()),
            Theme::dark(&AccentPalette::default()),
        ] {
            let over = |c: Color| Color {
                r: c.r * c.a + t.card.r * (1.0 - c.a),
                g: c.g * c.a + t.card.g * (1.0 - c.a),
                b: c.b * c.a + t.card.b * (1.0 - c.a),
                a: 1.0,
            };
            assert!(contrast(over(t.ink), t.card) >= 7.0);
            assert!(contrast(over(t.ink2), t.card) >= 4.5);
            assert!(contrast(over(t.ink3), t.card) >= 4.5);
            assert!(contrast(over(t.ink3), t.chrome) >= 4.5);
        }
    }
}
