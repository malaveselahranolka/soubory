//! The list under a text field: recent addresses, folders that complete a typed path, recent
//! searches. Drawn by fm itself so it follows the theme and opens upwards from the path bar;
//! the keyboard stays in the field, which feeds its arrow keys here.
use crate::app::{App, Hit, Loc};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::history::{self, Kind};
use crate::phosphor::{Ico, Weight};
use crate::theme::Theme;
use std::path::PathBuf;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

struct Row {
    text: String,
    ico: Ico,
    /// The last row, which empties the history instead of filling the field.
    clear: bool,
}

pub struct List {
    of: Kind,
    rows: Vec<Row>,
    sel: Option<usize>,
    /// What the user had typed before walking the rows.
    typed: String,
}

/// Subfolders of the folder being typed, listed once per folder; None while on their way.
pub type Children = Option<(PathBuf, Option<Vec<String>>)>;

const ROW: f32 = 28.0;
const PAD: f32 = 6.0;
const MAX: usize = 9;

pub fn close(app: &mut App) {
    if app.suggest.take().is_some() {
        app.invalidate();
    }
}

fn show(app: &mut App, of: Kind, rows: Vec<Row>, typed: &str) {
    if !rows.is_empty() {
        crate::progress::view::close(app);
    }
    app.suggest = (!rows.is_empty()).then(|| List { of, rows, sel: None, typed: typed.to_string() });
    app.invalidate();
}

/// Recent addresses (what was typed, then the folders this window has been in) or searches.
pub fn recent(app: &mut App, of: Kind) {
    let mut v = history::list(of);
    let clear = !v.is_empty();
    if of == Kind::Address {
        for t in &app.tabs {
            for step in t.hist.entries().rev() {
                if let Loc::Folder(p) = &step.loc {
                    v.push(p.to_string_lossy().into_owned());
                }
            }
        }
        let here = crate::address::text_of(app);
        let mut seen = std::collections::HashSet::from([fm_fs::fold(&here)]);
        v.retain(|s| seen.insert(fm_fs::fold(s)));
    }
    v.truncate(MAX);
    let mut rows: Vec<Row> = v.into_iter().map(|text| Row { text, ico: Ico::ClockCounterClockwise, clear: false }).collect();
    if clear {
        rows.push(Row { text: "Vymazat historii".into(), ico: Ico::X, clear: true });
    }
    let typed = crate::win::field_text(app, of);
    show(app, of, rows, &typed);
}

/// The address changed: recent ones that contain it, then folders that begin with it.
pub fn typed(app: &mut App, text: &str) {
    let want = fm_fs::fold(text.trim());
    if want.is_empty() {
        close(app);
        return;
    }
    let mut v: Vec<(String, Ico)> = history::list(Kind::Address)
        .into_iter()
        .filter(|s| fm_fs::fold(s).contains(&want) && fm_fs::fold(s) != want)
        .take(3)
        .map(|s| (s, Ico::ClockCounterClockwise))
        .collect();
    if let Some((dir, part)) = split(&crate::win::expand_env(text.trim())) {
        match &app.children {
            Some((d, names)) if *d == dir => {
                let names = names.as_deref().unwrap_or_default();
                let part = fm_fs::fold(&part);
                let fits = names.iter().filter(|n| fm_fs::fold(n).starts_with(&part)).map(|n| dir.join(n).to_string_lossy().into_owned());
                for p in fits.take(MAX) {
                    if v.len() < MAX && fm_fs::fold(&p) != want && !v.iter().any(|(s, _)| fm_fs::fold(s) == fm_fs::fold(&p)) {
                        v.push((p, Ico::Folder));
                    }
                }
            }
            _ if !crate::fsys::hung(&dir) => {
                app.children = Some((dir.clone(), None));
                let (hidden, asked) = (app.prefs.show_hidden, dir.clone());
                crate::bg::run(
                    app,
                    move || {
                        let mut v = crate::fsys::list_dir(&dir, hidden).unwrap_or_default();
                        v.retain(|e| e.is_dir);
                        crate::fsys::sort(&mut v, crate::fsys::SortKey::Name, true, true);
                        v.into_iter().map(|e| e.name).collect::<Vec<_>>()
                    },
                    move |app, names| {
                        if !matches!(&app.children, Some((d, None)) if *d == asked) {
                            return;
                        }
                        app.children = Some((asked, Some(names)));
                        if crate::win::path_editing(app) && app.suggest.as_ref().is_none_or(|l| l.sel.is_none()) {
                            let now = crate::win::field_text(app, Kind::Address);
                            typed(app, &now);
                        }
                    },
                );
            }
            _ => {}
        }
    }
    let rows = v.into_iter().map(|(text, ico)| Row { text, ico, clear: false }).collect();
    show(app, Kind::Address, rows, text);
}

/// The folder being typed in and the beginning of the name in it. Only full paths; the names of
/// a server's shares are the shell's to list.
fn split(s: &str) -> Option<(PathBuf, String)> {
    let i = s.rfind(['\\', '/'])?;
    let (dir, part) = s.split_at(i + 1);
    let drive = dir.get(1..2) == Some(":");
    let share = dir.strip_prefix(r"\\").is_some_and(|r| r.split('\\').filter(|p| !p.is_empty()).count() > 1);
    (drive || share).then(|| (PathBuf::from(dir), part.to_string()))
}

/// Arrow keys and Esc while a field has the keyboard. True when the list took the key.
pub fn key(app: &mut App, of: Kind, vk: VIRTUAL_KEY) -> bool {
    if app.suggest.is_none() {
        if vk == VK_F4 || (of == Kind::Address && matches!(vk, VK_DOWN | VK_UP)) {
            recent(app, of);
            return true;
        }
        return false;
    }
    let Some(l) = app.suggest.as_mut() else { return false };
    let n = l.rows.len();
    match vk {
        VK_DOWN | VK_UP => {
            // One stop past either end is the field with what the user typed.
            l.sel = match (l.sel, vk == VK_DOWN) {
                (None, true) => Some(0),
                (None, false) => Some(n - 1),
                (Some(k), true) => (k + 1 < n).then_some(k + 1),
                (Some(k), false) => k.checked_sub(1),
            };
            let text = match l.sel {
                Some(k) if !l.rows[k].clear => l.rows[k].text.clone(),
                _ => l.typed.clone(),
            };
            if of == Kind::Address {
                crate::win::fill_address(app, &text);
            }
            app.invalidate();
        }
        VK_RETURN => match l.sel {
            Some(k) if of == Kind::Search || l.rows[k].clear => pick(app, k),
            _ => {
                close(app);
                return false;
            }
        },
        VK_ESCAPE | VK_F4 => {
            let typed = l.typed.clone();
            close(app);
            if of == Kind::Address {
                crate::win::fill_address(app, &typed);
            }
        }
        _ => return false,
    }
    true
}

/// A click on row `k`, or Enter on it.
pub fn pick(app: &mut App, k: usize) {
    let Some(l) = app.suggest.take() else { return };
    let Some(row) = l.rows.get(k) else { return };
    app.invalidate();
    if row.clear {
        history::clear(l.of);
        return;
    }
    match l.of {
        Kind::Address => crate::win::submit_address(app, &row.text, crate::address::How::Here),
        Kind::Search => crate::win::search_for(app, &row.text),
    }
}

/// The rows for screen readers, and whether each is the picked one.
pub fn labels(app: &App) -> Vec<(String, bool)> {
    app.suggest.as_ref().map_or_else(Vec::new, |l| l.rows.iter().enumerate().map(|(k, r)| (r.text.clone(), l.sel == Some(k))).collect())
}

pub fn rects(app: &App) -> Option<(Rect, Vec<Rect>)> {
    let l = app.suggest.as_ref()?;
    let h = l.rows.len() as f32 * ROW + 2.0 * PAD;
    let card = match l.of {
        Kind::Address => {
            let f = crate::address::field_rect(app);
            Rect::new(f.x, f.y - h - 6.0, f.w.min(640.0), h)
        }
        Kind::Search => {
            let f = app.lay.search;
            let w = f.w.max(300.0);
            Rect::new(f.r() - w, f.b() + 6.0, w, h)
        }
    };
    let rows = (0..l.rows.len()).map(|k| Rect::new(card.x + PAD, card.y + PAD + k as f32 * ROW, card.w - 2.0 * PAD, ROW)).collect();
    Some((card, rows))
}

/// What lies under the pointer while the list is open; None: not the list.
pub fn hit(app: &App, x: f32, y: f32) -> Option<Hit> {
    let (card, rows) = rects(app)?;
    card.contains(x, y).then(|| Hit::Suggest(rows.iter().position(|r| r.contains(x, y)).unwrap_or(usize::MAX)))
}

pub fn paint(app: &App, c: &mut Canvas, t: &Theme) {
    let (Some(l), Some((card, rows))) = (&app.suggest, rects(app)) else { return };
    crate::paint::popover(c, t, card);
    for (k, (row, r)) in l.rows.iter().zip(rows).enumerate() {
        let on = l.sel == Some(k);
        if row.clear && k > 0 {
            c.hline(card.x, card.r(), r.y, t.edge);
        }
        let r = r.inset(0.0, 1.0);
        if on {
            c.round(r, t.round(6.0, 20.0), t.accent);
        } else if app.hover == Hit::Suggest(k) {
            c.round(r, t.round(6.0, 20.0), t.hover);
        }
        let (ink, ink2) = if on { (t.on_accent, t.on_accent) } else { (if row.clear { t.ink2 } else { t.ink }, t.ink3) };
        c.icon(row.ico, Weight::Bold, Rect::new(r.x + 8.0, r.y, 16.0, r.h), 14.0, ink2);
        let text = r.cut_left(32.0).cut_right(10.0);
        let s = if l.of == Kind::Address && !row.clear { c.fit_path(&row.text, Font::Body, text.w) } else { row.text.clone() };
        c.text(&s, text, Font::Body, ink, Align::Start);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_what_is_being_typed() {
        let s = |t: &str| split(t).map(|(d, p)| (d.to_string_lossy().into_owned(), p));
        assert_eq!(s(r"C:\Us"), Some((r"C:\".into(), "Us".into())));
        assert_eq!(s(r"C:\Users\"), Some((r"C:\Users\".into(), "".into())));
        assert_eq!(s(r"\\srv\data\x"), Some((r"\\srv\data\".into(), "x".into())));
        assert_eq!(s(r"\\srv\da"), None);
        assert_eq!(s("cmd /k"), None);
        assert_eq!(s(r"a\b"), None);
    }

    #[test]
    fn arrows_walk_the_rows_and_come_back_to_the_text() {
        let mut app = App::new(Loc::Computer);
        app.offscreen = true;
        for h in [r"C:\b", r"C:\a"] {
            history::add(Kind::Address, h);
        }
        assert!(!key(&mut app, Kind::Search, VK_DOWN));
        assert!(key(&mut app, Kind::Address, VK_F4));
        let sel = |a: &App| a.suggest.as_ref().and_then(|l| l.sel);
        assert_eq!(app.suggest.as_ref().unwrap().rows.len(), 3);
        for want in [Some(0), Some(1), Some(2), None] {
            assert!(key(&mut app, Kind::Address, VK_DOWN));
            assert_eq!(sel(&app), want);
        }
        key(&mut app, Kind::Address, VK_UP);
        assert!(key(&mut app, Kind::Address, VK_RETURN));
        assert!(app.suggest.is_none() && history::list(Kind::Address).is_empty());
    }
}
