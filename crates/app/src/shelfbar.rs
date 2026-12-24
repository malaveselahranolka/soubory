//! The slim bar at the very bottom of every window while the shelf (shelf.rs) holds something: how
//! many things and which, „Kopírovat sem“ and „Přesunout sem“, a menu, and emptying it. A click on
//! its body opens „Polička“. In a narrow window the names go first, then the two buttons.
use crate::app::{App, Hit};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::paint::g;
use crate::shelf;
use crate::shell::items_text;
use crate::theme::{Mode, Theme};
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    /// All that is left of the buttons.
    Body,
    Copy,
    Move,
    More,
    Clear,
}

/// Names shorter than this say nothing.
const NAMES_MIN: f32 = 90.0;

/// Whether the window has the bar.
pub fn wanted(app: &App) -> bool {
    app.pick.is_none() && shelf::count() > 0
}

/// „Polička: 7 položek“; the bar and what a screen reader says when their number changes.
pub fn count_text() -> String {
    match shelf::count() {
        0 => "Polička je prázdná".into(),
        n => format!("Polička: {}", items_text(n)),
    }
}

/// That and „faktura.pdf, smlouva.docx a další 5“.
fn texts() -> (String, String) {
    let paths = shelf::paths();
    let n = paths.len();
    // Never „a další 1“.
    let k = if n <= 3 { n } else { 2 };
    let names: Vec<String> = paths[..k].iter().map(|p| crate::fsys::display_name(p)).collect();
    let rest = if n > k { format!(" a další {}", n - k) } else { String::new() };
    (count_text(), names.join(", ") + &rest)
}

/// Both together, for screen readers.
pub fn full_text() -> String {
    let (head, names) = texts();
    format!("{head}, {names}")
}

pub fn label(p: Part) -> &'static str {
    match p {
        Part::Body => "Zobrazit poličku",
        Part::Copy => "Kopírovat sem",
        Part::Move => "Přesunout sem",
        Part::More => "Další možnosti poličky",
        Part::Clear => "Vyprázdnit poličku",
    }
}

/// Where the shelf's things would go: the folder of the pane in use.
pub fn here(app: &App) -> Option<PathBuf> {
    app.tab().loc.folder().map(PathBuf::from)
}

pub fn enabled(app: &App, p: Part) -> bool {
    !matches!(p, Part::Copy | Part::Move) || here(app).is_some() && !shelf::running()
}

/// The parts on screen, left to right. The two buttons are there or not together.
pub fn parts(app: &App) -> Vec<(Part, Rect)> {
    let (Some(bar), Some(gfx)) = (app.lay.shelf, app.gfx()) else { return Vec::new() };
    let mid = |r: f32, w: f32, h: f32| Rect::new(r - w, bar.cy() - h / 2.0, w, h);
    // Clear of the glass panel's round corner.
    let clear = mid(bar.r() - 8.0, 28.0, 24.0);
    let more = mid(clear.x, 28.0, 24.0);
    let wide = |p| gfx.measure(label(p), Font::Small) + 24.0;
    let mv = mid(more.x - 8.0, wide(Part::Move), 24.0);
    let cp = mid(mv.x - 8.0, wide(Part::Copy), 24.0);
    let mut v = vec![(Part::Copy, cp), (Part::Move, mv), (Part::More, more), (Part::Clear, clear)];
    if cp.x < bar.x + TEXT_X + gfx.measure(&texts().0, Font::Small) + 16.0 {
        v.drain(..2);
    }
    v.insert(0, (Part::Body, Rect::new(bar.x, bar.y, v[0].1.x - 8.0 - bar.x, bar.h)));
    v
}

/// The text begins here, after the tray.
const TEXT_X: f32 = 38.0;

pub fn rect(app: &App, p: Part) -> Option<Rect> {
    parts(app).into_iter().find(|x| x.0 == p).map(|x| x.1)
}

/// What Tab and the arrows come to: like everywhere, no button that does nothing now.
pub fn stops(app: &App) -> Vec<Hit> {
    parts(app).into_iter().filter(|x| enabled(app, x.0)).map(|x| Hit::Shelf(x.0)).collect()
}

pub fn hit(app: &App, x: f32, y: f32) -> Option<Hit> {
    app.lay.shelf.filter(|b| b.contains(x, y))?;
    Some(Hit::Shelf(parts(app).into_iter().find(|p| p.1.contains(x, y)).map_or(Part::Body, |p| p.0)))
}

pub fn tip(app: &App, p: Part) -> Option<String> {
    match p {
        Part::Body => None,
        Part::Copy | Part::Move if here(app).is_none() => Some(shelf::NO_FOLDER.into()),
        Part::Copy => Some(format!("{} (Ctrl+Shift+V)", label(p))),
        Part::Move => None,
        _ => Some(label(p).into()),
    }
}

pub fn click(app: &mut App, p: Part) {
    match p {
        Part::Body => shelf::show(app),
        Part::Copy | Part::Move if !enabled(app, p) => {}
        Part::Copy => shelf::put_here(app, false),
        Part::Move => shelf::put_here(app, true),
        Part::More => {
            if let Some(r) = rect(app, p) {
                let pt = crate::win::to_screen(app, r.x, r.y - 4.0);
                crate::shell::shelf_menu(app, pt);
            }
        }
        Part::Clear => shelf::empty(app),
    }
}

/// Where the first file can be dropped while there is no bar: in place of the count, as long as
/// files are dragged over the window. Not over the path or the progress of an operation.
pub fn chip(app: &App) -> Option<Rect> {
    if app.guest || app.lay.shelf.is_some() || app.pick.is_some() || !crate::droptarget::offers_shelf(app) || crate::win::path_editing(app) {
        return None;
    }
    let (b, s) = (crate::paint::bar_slots(app), app.lay.status);
    let w = app.gfx()?.measure(shelf::PUT, Font::Caption) + 42.0;
    let r = Rect::new(b.count.r() - w, s.cy() - 11.0, w, 22.0);
    let path = crate::paint::crumb_layout(app).last().map_or(s.x, |c| c.0.r());
    (b.strip.w <= 0.0 && r.x > path + 8.0).then_some(r)
}

pub fn paint_chip(app: &App, c: &mut Canvas, t: &Theme, r: Rect) {
    crate::placebar::draw_button(app, c, t, Hit::Shelf(Part::Body), r, "", true);
    tray(c, Rect::new(r.x + 10.0, r.cy() - 8.0, 16.0, 16.0), t.ink2);
    c.text(shelf::PUT, r.cut_left(30.0), Font::Caption, t.ink, Align::Start);
}

pub fn paint(app: &App, c: &mut Canvas, t: &Theme) {
    let Some(bar) = app.lay.shelf else { return };
    c.hline(bar.x, bar.r(), bar.y, t.edge);
    let hc = t.mode == Mode::HighContrast;
    for (p, r) in parts(app) {
        let h = Hit::Shelf(p);
        match p {
            Part::Body => {
                if app.hover == h {
                    c.round(r.inset(4.0, 4.0).cut_left(4.0), t.round(6.0, r.h - 8.0), lit(t, app.pressed == h));
                }
                let ink = if hc && app.hover == h { t.on_accent } else { t.ink };
                tray(c, Rect::new(bar.x + 14.0, bar.cy() - 8.0, 16.0, 16.0), if ink == t.ink { t.ink2 } else { ink });
                let (head, names) = texts();
                let room = Rect::new(bar.x + TEXT_X, bar.y, r.r() - bar.x - TEXT_X - 8.0, bar.h);
                c.text(&head, room, Font::Small, ink, Align::Start);
                let room = room.cut_left(c.measure(&head, Font::Small) + 12.0);
                if room.w >= NAMES_MIN {
                    c.text(&names, room, Font::Small, if ink == t.ink { t.ink2 } else { ink }, Align::Start);
                }
            }
            Part::Copy | Part::Move => crate::placebar::draw_button(app, c, t, h, r, label(p), enabled(app, p)),
            Part::More | Part::Clear => {
                let hot = app.hover == h;
                if hot {
                    c.round(r, t.round(6.0, r.h), lit(t, app.pressed == h));
                }
                let (ico, px) = if p == Part::More { (g::MORE, 16.0) } else { (g::TAB_CLOSE, 11.0) };
                c.icon(ico, crate::phosphor::Weight::Bold, r, px, if !hot { t.ink2 } else if hc { t.on_accent } else { t.ink });
            }
        }
    }
}

/// The ground of what the pointer is on.
fn lit(t: &Theme, down: bool) -> crate::theme::Color {
    if t.mode == Mode::HighContrast { t.accent } else if down { t.press } else { t.hover }
}

/// An open tray in the weight of the other glyphs.
fn tray(c: &mut Canvas, r: Rect, ink: crate::theme::Color) {
    let at = |x: f32, y: f32| (r.x + x, r.y + y);
    c.round_stroke(r.inset(1.75, 1.75), 1.5, ink, 1.5);
    for (a, b) in [((2.5, 10.0), (5.2, 10.0)), ((5.2, 10.0), (6.5, 11.5)), ((6.5, 11.5), (9.5, 11.5)), ((9.5, 11.5), (10.8, 10.0)), ((10.8, 10.0), (13.5, 10.0))] {
        c.line(at(a.0, a.1), at(b.0, b.1), ink, 1.5);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Focus, Loc, View};
    use crate::layout::{HEADER_H, SHELF_H, WIN_MIN, row_h};

    fn app(w: f32, h: f32) -> App {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let mut app = App::new(Loc::Folder(std::env::temp_dir().join("fm-shelfbar-none")));
        app.offscreen = true;
        (app.w, app.h) = (w, h);
        app.tab_mut().view = View::List;
        app.relayout();
        app
    }

    fn fill(app: &mut App, names: &[&str]) {
        let v: Vec<PathBuf> = names.iter().map(|n| std::env::temp_dir().join(n)).collect();
        shelf::add(app, v, names.len());
    }

    /// Without anything on the shelf there is no bar, and none in a picker.
    #[test]
    fn the_bar_is_there_with_the_first_item_and_gone_with_the_last() {
        let mut app = app(1100.0, 700.0);
        let (body, status) = (app.lay.body, app.lay.status);
        assert!(app.lay.shelf.is_none() && parts(&app).is_empty() && stops(&app).is_empty());
        fill(&mut app, &["a.txt"]);
        let bar = app.lay.shelf.unwrap();
        assert_eq!((bar.x, bar.w, bar.b(), bar.h), (app.lay.card.x, app.lay.card.w, 700.0, SHELF_H));
        assert_eq!((app.lay.body.b(), app.lay.status.b()), (body.b() - SHELF_H, bar.y));
        app.pick = Some(crate::pick::Picker::offline(Default::default()));
        app.relayout();
        assert!(app.lay.shelf.is_none());
        app.pick = None;
        // A window in the middle of a press gets it afterwards.
        app.relayout();
        app.pressed = Hit::Row(0);
        shelf::empty(&mut app);
        assert!(app.lay.shelf.is_some());
        app.pressed = Hit::None;
        app.flush_deferred();
        assert_eq!((app.lay.shelf, app.lay.body, app.lay.status), (None, body, status));
    }

    #[test]
    fn says_how_many_and_which() {
        let mut app = app(1100.0, 700.0);
        let said = |app: &mut App, n: usize| {
            shelf::add(app, (0..n).map(|i| std::env::temp_dir().join(format!("{i}.pdf"))).collect(), n);
            full_text()
        };
        assert_eq!(said(&mut app, 1), "Polička: 1 položka, 0.pdf");
        assert_eq!(said(&mut app, 3), "Polička: 3 položky, 0.pdf, 1.pdf, 2.pdf");
        assert_eq!(said(&mut app, 4), "Polička: 4 položky, 0.pdf, 1.pdf a další 2");
        assert_eq!(said(&mut app, 7), "Polička: 7 položek, 0.pdf, 1.pdf a další 5");
    }

    /// At every size a window can have, with one or two panes and the preview: nothing overlaps, the
    /// list keeps three rows, and the count is never cut. (Windows' text size makes the smallest
    /// window larger with it, so that it is the same picture.)
    #[test]
    fn fits_every_window() {
        let mut app = app(WIN_MIN.0, WIN_MIN.1);
        fill(&mut app, &["Smlouva o dílo s velmi dlouhým názvem, který se nikam nevejde.pdf", "b", "c", "d", "e"]);
        let head = app.gfx().unwrap().measure(&texts().0, Font::Small);
        let mut folded = false;
        for two in [false, true] {
            if two {
                crate::panes::open(&mut app, Loc::Computer);
            }
            for w in (WIN_MIN.0 as i32..=2400).step_by(7) {
                for (glass, preview, side) in (0..8).map(|k| (k & 1 != 0, k & 2 != 0, k & 4 != 0)) {
                    app.theme = Theme::of(crate::theme::Style { look: if glass { crate::theme::Look::Glass } else { crate::theme::Look::Classic }, ..app.prefs.style });
                    (app.w, app.h, app.preview_on, app.side_pref, app.side_peek) = (w as f32, WIN_MIN.1, preview, side, side);
                    app.relayout();
                    let (l, at) = (app.lay.clone(), format!("{w} two {two} glass {glass} preview {preview} side {side}"));
                    let bar = l.shelf.unwrap();
                    assert!(l.status.b() <= bar.y + 0.01 && l.preview.is_none_or(|p| p.b() <= bar.y) && bar.b() <= app.h, "{at}");
                    assert!(l.body.h >= 3.0 * row_h(), "{at}: {}", l.body.h);
                    let v = parts(&app);
                    for p in v.windows(2) {
                        assert!(p[0].1.r() <= p[1].1.x + 0.01, "{at}: {p:?}");
                    }
                    assert!(v[0].1.x >= bar.x && v[v.len() - 1].1.r() <= bar.r(), "{at}");
                    assert!(v[0].1.w >= TEXT_X + head, "{at}: {:?}", v[0]);
                    folded |= v.len() == 3;
                    assert!(bar.w < 520.0 || v.len() == 5, "{at}");
                    for (p, r) in v {
                        assert_eq!(app.hit(r.cx(), r.cy()), Hit::Shelf(p), "{at}");
                    }
                }
            }
        }
        assert!(folded);
        // With tabs, a bar above the list and headers there is still room for them.
        assert!(WIN_MIN.1 - 52.0 - 32.0 - 36.0 - HEADER_H - 28.0 - SHELF_H - crate::layout::GAP >= 3.0 * row_h());
    }

    /// Tab comes to it, the arrows walk in it, Enter presses, Esc goes back to the list.
    #[test]
    fn by_keyboard() {
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        let mut app = app(1100.0, 700.0);
        fill(&mut app, &["a.txt", "b.txt"]);
        while !matches!(app.focus, Focus::Bar(Hit::Shelf(_))) {
            crate::focus::next(&mut app, false);
        }
        let mut seen = vec![app.focus];
        for _ in 0..5 {
            app.key(VK_RIGHT, false, false, false);
            seen.push(app.focus);
        }
        assert_eq!(seen, [Part::Body, Part::Copy, Part::Move, Part::More, Part::Clear, Part::Clear].map(|p| Focus::Bar(Hit::Shelf(p))));
        app.key(VK_ESCAPE, false, false, false);
        assert_eq!(app.focus, Focus::Content);
        crate::focus::to(&mut app, Hit::Shelf(Part::Body));
        app.key(VK_RETURN, false, false, false);
        assert_eq!(app.tab().loc, Loc::Shelf);
        // No folder here: the two buttons do nothing, are no stops, and say why.
        assert_eq!(stops(&app), [Part::Body, Part::More, Part::Clear].map(Hit::Shelf));
        assert_eq!(tip(&app, Part::Move).as_deref(), Some("Nejdřív otevřete složku, kam se to má dát."));
    }
}
