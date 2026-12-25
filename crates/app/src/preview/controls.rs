//! What can be pressed, set and scrolled in a preview: one description of it for the mouse, the
//! keyboard, the tooltips and screen readers, in Quick Look and in the preview pane.
use super::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

/// Enlargement by a key or a button, and by a notch of the wheel.
const STEP: f32 = 1.25;
const NOTCH: f32 = 1.1;
/// An arrow scrolls three lines of text.
const ARROW: f32 = 3.0 * 18.0;

/// „Prostý text“: Markdown is shown as it is written, in all previews until fm ends.
static PLAIN: AtomicBool = AtomicBool::new(false);

/// What the button was pressed on.
pub(super) enum Grab {
    Press(Part),
    Slider(Part),
    /// The content under the pointer goes along.
    Pan(f32, f32),
    /// The thumb of a scroll bar, so far from its start.
    Thumb(Area, f32),
}

impl Preview {
    /// What Tab comes to, in its order, with where it is.
    pub fn parts(&self) -> Vec<(Part, Rect)> {
        match (&self.content, &self.player) {
            (Content::Flow(_), _) => {
                let links = self.flow.links_shown().into_iter().filter_map(|(n, r)| Some((Part::Link(n), r.into_iter().reduce(|a, b| a.union(&b))?)));
                self.flow.scrolls().then(|| (Part::Doc, self.flow.area())).into_iter().chain(links).collect()
            }
            (Content::Media, Some(p)) => p.parts(),
            (Content::Media, None) => self.play.map(|r| (Part::Play, r)).into_iter().collect(),
            _ => Vec::new(),
        }
    }

    /// The same with the content also when all of it is in view: there is something to read.
    pub fn all(&self) -> Vec<(Part, Rect)> {
        let mut v = self.parts();
        if matches!(self.content, Content::Flow(_)) && v.first().is_none_or(|p| p.0 != Part::Doc) {
            v.insert(0, (Part::Doc, self.flow.area()));
        }
        v
    }

    /// Which reading of which file this is: numbers of links hold only for one.
    pub fn stamp(&self) -> u64 {
        self.generation
    }

    /// True once for every reading: whoever holds the number of a link lets go of it.
    pub fn fresh(&mut self) -> bool {
        std::mem::replace(&mut self.seen, self.generation) != self.generation
    }

    /// The next file, as far as the numbers of links go.
    #[cfg(test)]
    pub fn forget_file(&mut self) {
        self.generation += 1;
    }

    /// The button is down on something here.
    pub fn pressed(&self) -> bool {
        self.grab.is_some()
    }

    pub fn rect(&self, p: Part) -> Option<Rect> {
        self.parts().into_iter().find(|x| x.0 == p).map(|x| x.1)
    }

    /// The ring around a part. A link may go over two lines.
    pub fn ring(&self, c: &mut Canvas, t: &Theme, p: Part) {
        let r = match p {
            Part::Link(n) => self.flow.links_shown().into_iter().find(|l| l.0 == n).map_or(Vec::new(), |l| l.1.into_iter().map(|r| r.inset(-2.0, -1.0)).collect()),
            Part::Doc => vec![self.flow.area().inset(1.5, 1.5)],
            p => self.rect(p).into_iter().collect(),
        };
        for r in r {
            // (The pane's button that starts a video is round in both looks.)
            let round = if p == Part::Play && self.player.is_none() { r.h / 2.0 } else { t.round(4.0, r.h) };
            c.round_stroke(r, if p == Part::Doc { 3.0 } else { round }, t.focus, 1.5);
        }
    }

    /// What lies under a point.
    pub fn at(&self, x: f32, y: f32) -> Option<Part> {
        if let Some(p) = self.parts().into_iter().find(|p| p.0 != Part::Doc && !matches!(p.0, Part::Link(_)) && p.1.contains(x, y)) {
            return Some(p.0);
        }
        match &self.content {
            Content::Flow(_) if self.flow.area().contains(x, y) => Some(self.flow.link_at(x, y).map_or(Part::Doc, Part::Link)),
            // The picture itself plays and pauses.
            Content::Media if self.player.is_some() && self.picture.contains(x, y) => Some(Part::Play),
            _ => None,
        }
    }

    /// Its name, and its key in Quick Look.
    pub fn label(&self, p: Part) -> (String, &'static str) {
        let (name, key) = match p {
            Part::Doc => ("Obsah souboru", ""),
            Part::Plain => ("Prostý text", "P"),
            Part::ZoomOut => ("Zmenšit", "Ctrl+-"),
            Part::Fit => ("Přizpůsobit šířce", "Ctrl+0"),
            Part::ZoomIn => ("Zvětšit", "Ctrl++"),
            Part::Open => ("Otevřít", "Enter"),
            Part::TurnLeft => ("Otočit doleva", "Shift+R"),
            Part::TurnRight => ("Otočit doprava", "R"),
            Part::Crop => ("Oříznout", "C"),
            Part::Frame => ("Výřez", ""),
            Part::CropCancel => ("Zrušit", "Esc"),
            Part::CropSave => ("Uložit výřez", "Enter"),
            Part::Link(n) => return (self.flow.link_text(n), ""),
            Part::Play if self.player.is_none() => ("Přehrát", "K"),
            Part::Play | Part::Seek | Part::Mute | Part::Volume => return self.player.as_ref().map(|q| q.label(p)).unwrap_or_default(),
        };
        (name.into(), key)
    }

    /// The key that does the same; the pane has none.
    pub fn shortcut(&self, p: Part) -> &'static str {
        if self.max_px == 0 { "" } else { self.label(p).1 }
    }

    /// What its tooltip says: the address of a link, otherwise its name, with the key where that
    /// works.
    pub fn tip(&self, p: Part) -> Option<String> {
        match (p, self.label(p)) {
            (Part::Doc, _) => None,
            (Part::Link(n), _) => self.flow.link(n).map(str::to_string),
            (_, (name, _)) if self.shortcut(p).is_empty() => Some(name),
            (_, (name, key)) => Some(format!("{name} ({key})")),
        }
    }

    pub fn value(&self, p: Part) -> Value {
        match (p, &self.player) {
            (Part::Plain, _) => Value::Toggle(PLAIN.load(SeqCst)),
            (Part::Play | Part::Seek | Part::Mute | Part::Volume, Some(q)) => q.state(p),
            _ => Value::Button,
        }
    }

    /// `--dev-keys`: how far it is scrolled, the parts, and how far the drawing of pages is.
    pub fn dev(&self) -> String {
        let (pos, len, view) = self.flow.place();
        let parts: Vec<String> = self.parts().iter().map(|(p, r)| format!("{p:?} {:.0},{:.0} {:.0}x{:.0}", r.x, r.y, r.w, r.h)).collect();
        if let Some(p) = &self.player {
            return format!("{} | {}", p.dev(), parts.join("; "));
        }
        format!("at {pos:.0}+{view:.0} of {len:.0}, across {:.0}, {} | {} | {}", self.flow.across().0, self.percent().unwrap_or_default(), parts.join("; "), self.pages.as_ref().map_or("", Pages::state))
    }

    /// The enlargement in percent, where it can be changed.
    pub fn percent(&self) -> Option<String> {
        self.zooms().then(|| format!("{:.0}\u{a0}%", self.flow.scale() * 100.0))
    }

    pub fn zooms(&self) -> bool {
        matches!(self.content, Content::Flow(_)) && self.flow.zooms()
    }

    /// „Prostý text“ has something to change.
    pub fn plain(&self) -> bool {
        crate::markdown::BUILT && matches!(self.content, Content::Flow(_)) && self.entry.as_ref().is_some_and(|e| is_markdown(&e.ext().to_ascii_lowercase()) && e.size <= MARKDOWN as u64)
    }

    pub fn press(&mut self, p: Part) {
        match p {
            Part::Plain => {
                PLAIN.fetch_xor(true, SeqCst);
                // Through the hub: every preview that shows Markdown is read again, also this one.
                if HUB.load(SeqCst) == 0 {
                    self.reread();
                } else {
                    send(Arrived { id: 0, generation: 0, what: What::Plain });
                }
            }
            Part::ZoomOut => self.flow.zoom(1.0 / STEP, None),
            Part::Fit => self.flow.fit(),
            Part::ZoomIn => self.flow.zoom(STEP, None),
            Part::Link(n) => {
                if let Some(a) = self.flow.link(n) {
                    follow_link(a);
                }
            }
            Part::Play if self.player.is_none() => self.play(Duration::ZERO),
            p => {
                if let Some(q) = &mut self.player {
                    q.press(p);
                }
            }
        }
    }

    /// The window goes out of sight.
    pub fn pause(&mut self) {
        if let Some(q) = &mut self.player {
            q.pause();
        }
    }

    /// A video or a sound has its controls, whether it plays now or not.
    pub fn plays(&self) -> bool {
        matches!(self.content, Content::Media) && self.player.is_some()
    }

    pub(super) fn play(&mut self, after: Duration) {
        let Some(job) = self.job(Way::Player) else { return };
        let mut p = Player::new(job, self.window, after);
        p.put(self.place);
        p.cover(self.covered);
        self.player = Some(p);
    }

    /// A slider to `v`; `last`: not dragged on.
    pub fn set(&mut self, p: Part, v: f64, last: bool) {
        if let Value::Range { max, .. } = self.value(p)
            && let Some(q) = &mut self.player
        {
            q.set(p, v.clamp(0.0, max), last);
        }
    }

    fn slide(&mut self, p: Part, x: f32, last: bool) {
        if let (Some(r), Value::Range { max, .. }) = (self.rect(p), self.value(p)) {
            self.set(p, f64::from((x - r.x) / r.w.max(1.0)) * max, last);
        }
    }

    /// The content is wider or higher than the view, and a hand can move it: a page, a sheet.
    fn pans(&self) -> bool {
        let (_, len, view) = self.flow.across();
        self.flow.scrolls() && (self.flow.zooms() || len > view + 0.5)
    }

    /// The button went down here.
    pub fn down(&mut self, x: f32, y: f32) {
        if let Some(b) = self.bars().into_iter().find(|b| b.track.contains(x, y)) {
            let (p, t) = (if b.vertical { y } else { x }, b.thumb());
            let (start, end) = if b.vertical { (t.y, t.b()) } else { (t.x, t.r()) };
            self.grab = if (start..end).contains(&p) {
                Some(Grab::Thumb(b.area, p - start))
            } else {
                // Beside the thumb: a view towards the pointer.
                self.scroll_to(b.area, b.pos + if p < start { -b.view } else { b.view });
                None
            };
            return;
        }
        self.grab = match self.at(x, y) {
            Some(p) if matches!(self.value(p), Value::Range { .. }) => {
                self.slide(p, x, false);
                Some(Grab::Slider(p))
            }
            Some(Part::Doc) => self.pans().then_some(Grab::Pan(x, y)),
            p => p.map(Grab::Press),
        };
    }

    /// The pointer moved with the button down. True when that changed something.
    pub fn drag(&mut self, x: f32, y: f32) -> bool {
        match self.grab {
            Some(Grab::Slider(p)) => self.slide(p, x, false),
            Some(Grab::Pan(from_x, from_y)) => {
                self.flow.by(from_x - x, from_y - y);
                self.grab = Some(Grab::Pan(x, y));
            }
            Some(Grab::Thumb(area, grab)) => {
                if let Some(b) = self.bars().into_iter().find(|b| b.area == area) {
                    self.scroll_to(area, b.pos_at(if b.vertical { y } else { x } - grab));
                }
            }
            Some(Grab::Press(_)) | None => return false,
        }
        true
    }

    /// The button is up again; what it was pressed on counts when it is still under the pointer.
    pub fn up(&mut self, x: f32, y: f32) {
        match self.grab.take() {
            Some(Grab::Press(p)) if self.at(x, y) == Some(p) => self.press(p),
            Some(Grab::Slider(p)) => self.slide(p, x, true),
            _ => {}
        }
    }

    /// The button went up elsewhere, or somebody else took the mouse. A slider stays where it was.
    pub fn let_loose(&mut self) {
        if let Some(Grab::Slider(p)) = self.grab.take()
            && let Value::Range { at, .. } = self.value(p)
        {
            self.set(p, at, true);
        }
    }

    /// The wheel over (x, y): `notches` away from the user, which is so many DIPs to scroll.
    /// False: nothing here takes it.
    pub fn wheel(&mut self, x: f32, y: f32, notches: f32, by: (f32, f32)) -> bool {
        if let Some(p) = self.at(x, y)
            && self.player.as_mut().is_some_and(|q| q.wheel(p, notches))
        {
            return true;
        }
        let flow = matches!(self.content, Content::Flow(_));
        if flow {
            self.flow.by(by.0, by.1);
        }
        flow
    }

    /// Ctrl and the wheel. False where nothing can be enlarged.
    pub fn wheel_zoom(&mut self, x: f32, y: f32, notches: f32) -> bool {
        let can = self.zooms();
        if can {
            self.flow.zoom(NOTCH.powf(notches), Some((x, y)));
        }
        can
    }

    /// A key on the part that has the focus. False: none of its keys.
    pub fn key_on(&mut self, p: Part, vk: VIRTUAL_KEY) -> bool {
        if let Value::Range { at, max, step, .. } = self.value(p) {
            let to = match vk {
                VK_LEFT | VK_DOWN => at - step,
                VK_RIGHT | VK_UP => at + step,
                VK_HOME => 0.0,
                VK_END => max,
                _ => return false,
            };
            self.set(p, to, true);
            return true;
        }
        if p != Part::Doc {
            return false;
        }
        match vk {
            VK_UP => self.flow.by(0.0, -ARROW),
            VK_DOWN => self.flow.by(0.0, ARROW),
            VK_LEFT => self.flow.by(-ARROW, 0.0),
            VK_RIGHT => self.flow.by(ARROW, 0.0),
            VK_HOME => self.flow.to_start(),
            VK_END => self.flow.to_end(),
            _ => return false,
        }
        true
    }

    /// A key of the content, whatever has the focus. False: none of them.
    pub fn key(&mut self, vk: VIRTUAL_KEY, ctrl: bool, shift: bool) -> bool {
        if !ctrl && self.player.as_mut().is_some_and(|q| q.key(vk, shift)) {
            return true;
        }
        if !matches!(self.content, Content::Flow(_)) {
            return false;
        }
        // On a Czech keyboard + is on the 1 key, which has no other use here.
        let zoom = crate::keys::zoom(vk).or(crate::keys::types(vk, '+').then_some(1.0)).filter(|_| ctrl && self.zooms());
        match vk {
            VK_PRIOR | VK_NEXT => self.flow.page(vk == VK_NEXT),
            VK_HOME if ctrl => self.flow.to_start(),
            VK_END if ctrl => self.flow.to_end(),
            VK_0 | VK_NUMPAD0 if ctrl && self.zooms() => self.flow.fit(),
            VK_P if !ctrl && self.plain() => self.press(Part::Plain),
            _ => match zoom {
                Some(z) => self.press(if z > 0.0 { Part::ZoomIn } else { Part::ZoomOut }),
                None => return false,
            },
        }
        true
    }

    /// „Prostý text“ was switched.
    pub(super) fn reread(&mut self) -> bool {
        let mine = self.plain();
        if mine {
            self.reset();
            self.flow = Flow::default();
            self.start();
        }
        mine
    }
}

pub(super) fn is_markdown(ext: &str) -> bool {
    matches!(ext, "md" | "markdown")
}

pub(super) fn plain_text() -> bool {
    PLAIN.load(SeqCst)
}

/// A link in the user's browser. What a file says is not trusted twice: only these addresses, in
/// case the reader let another one through.
fn follow_link(address: &str) {
    let low = address.to_ascii_lowercase();
    if !["http://", "https://", "mailto:"].iter().any(|s| low.starts_with(s)) || address.chars().any(|c| c.is_control()) {
        return;
    }
    if cfg!(test) || crate::win::dev_run() {
        return crate::prefs::log(&format!("link: {address}"));
    }
    let address = HSTRING::from(address);
    // The browser may take long to start.
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        ShellExecuteW(None, None, &address, None, None, SW_SHOWNORMAL);
        CoUninitialize();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::{Row, Style, Table};

    /// A preview with this content, painted once into 500 by 400 at (0, 0).
    fn shown(doc: Doc) -> (Preview, impl Fn(&mut Preview)) {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let mut p = Preview::new(HWND::default(), false, 2560);
        p.entry = Some(crate::app::tests::test_entry("a.md"));
        p.made(Content::Flow(doc).into());
        let g = crate::gfx::Gfx::new().unwrap();
        let t = Theme::light(&crate::theme::AccentPalette::default());
        let paint = move |p: &mut Preview| {
            static N: AtomicUsize = AtomicUsize::new(0);
            let f = std::env::temp_dir().join(format!("fm-controls-{}-{}.png", std::process::id(), N.fetch_add(1, SeqCst)));
            g.render_png(&f, 500.0, 400.0, 1.0, |c| {
                p.draw(c, &t, Rect::new(0.0, 0.0, 500.0, 400.0), (24.0, 16.0));
            })
            .unwrap();
            let _ = std::fs::remove_file(f);
        };
        paint(&mut p);
        (p, paint)
    }

    fn para(text: &str, link: Option<u16>) -> Piece {
        let mut p = Para::new(Look::Body, text);
        p.spans.extend(link.map(|n| (text.find('[').unwrap()..text.find(']').unwrap() + 1, Style::Link(n))));
        Piece::Text(p)
    }

    #[test]
    fn a_text_with_links_has_its_stops_and_keys() {
        let mut pieces = vec![para("První [odkaz] v textu", Some(0)), para("a [druhý] odkaz", Some(1))];
        pieces.extend((0..60).map(|i| para(&format!("odstavec {i}"), None)));
        let (mut p, paint) = shown(Doc { pieces, links: vec!["https://example.test/a".into(), "file:///c:/x".into()], ..Default::default() });
        let parts: Vec<Part> = p.parts().into_iter().map(|p| p.0).collect();
        assert_eq!(parts, [Part::Doc, Part::Link(0), Part::Link(1)]);
        assert_eq!((p.label(Part::Link(0)).0.as_str(), p.tip(Part::Link(0)).as_deref(), p.tip(Part::Doc)), ("[odkaz]", Some("https://example.test/a"), None));
        // The pointer on a link, beside it, and outside.
        let r = p.rect(Part::Link(0)).unwrap();
        assert_eq!((p.at(r.cx(), r.cy()), p.at(r.r() + 40.0, r.cy()), p.at(600.0, 10.0)), (Some(Part::Link(0)), Some(Part::Doc), None));
        // Text is not dragged along by a hand; its thumb is.
        p.down(200.0, 200.0);
        assert!(!p.drag(200.0, 100.0));
        p.up(200.0, 100.0);
        let b = p.bars().remove(0);
        p.down(b.track.cx(), b.thumb().cy());
        assert!(p.drag(b.track.cx(), 400.0));
        p.up(0.0, 0.0);
        paint(&mut p);
        let (pos, len, view) = p.flow.place();
        assert!((pos + view - len).abs() < 1.0 && p.rect(Part::Link(0)).is_none());
        // Focused, it takes arrows and its ends; from anywhere a view and Ctrl with an end.
        for (vk, down) in [(VK_HOME, false), (VK_DOWN, true), (VK_UP, false), (VK_END, true)] {
            assert!(p.key_on(Part::Doc, vk));
            paint(&mut p);
            assert_eq!(p.flow.place().0 > 0.0, down, "{vk:?}");
        }
        assert!(p.key(VK_HOME, true, false) && p.key(VK_NEXT, false, false));
        paint(&mut p);
        let (pos, _, view) = p.flow.place();
        assert!((pos - (view - 20.0)).abs() < 1.0, "{pos} {view}");
        // The window's keys, and enlarging where there is nothing to enlarge.
        for (vk, ctrl) in [(VK_SPACE, false), (VK_RETURN, false), (VK_ESCAPE, false), (VK_LEFT, false), (VK_HOME, false), (VK_ADD, true), (VK_0, true)] {
            assert!(!p.key(vk, ctrl, false), "{vk:?}");
        }
        assert!(!p.key_on(Part::Link(0), VK_DOWN) && !p.wheel_zoom(10.0, 10.0, 1.0) && p.percent().is_none());
        assert!(p.wheel(10.0, 10.0, 1.0, (0.0, -54.0)));
    }

    #[test]
    fn pages_are_enlarged_and_moved_by_hand() {
        let (mut p, paint) = shown(Doc { pieces: vec![Piece::Page(600.0, 800.0); 3], ..Default::default() });
        assert_eq!((p.percent().unwrap(), p.status()), ("75\u{a0}%".into(), "strana 1 z 3".into()));
        assert!(p.key(VK_ADD, true, false) && p.wheel_zoom(250.0, 200.0, 2.0));
        paint(&mut p);
        assert_eq!(p.percent().unwrap(), "114\u{a0}%");
        assert_eq!(p.bars().len(), 2);
        let was = (p.flow.across().0, p.flow.place().0);
        p.down(250.0, 200.0);
        assert!(p.drag(240.0, 150.0) && p.drag(230.0, 100.0));
        p.up(230.0, 100.0);
        paint(&mut p);
        assert!((p.flow.across().0 - was.0 - 20.0).abs() < 1.0 && (p.flow.place().0 - was.1 - 100.0).abs() < 1.0);
        assert!(p.key(VK_0, true, false));
        paint(&mut p);
        assert_eq!(p.percent().unwrap(), "75\u{a0}%");
        // A wide sheet is moved too.
        let row = |i: usize| Piece::Row(Row { table: 0, cells: vec![Para::new(Look::Body, i.to_string()); 6], head: i == 0, right: 0 });
        let (mut p, paint) = shown(Doc { pieces: (0..5).map(row).collect(), tables: vec![Table { widths: vec![200.0; 6], fit: false }], ..Default::default() });
        p.down(250.0, 100.0);
        assert!(p.drag(100.0, 100.0));
        paint(&mut p);
        assert!((p.flow.across().0 - 150.0).abs() < 1.0);
    }
}
