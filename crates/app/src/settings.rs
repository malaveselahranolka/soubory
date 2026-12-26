//! Nastavení (Ctrl+,): the options in one sheet over the window. Every change applies at once in
//! all windows and is saved (prefs::change); there is no OK button. One table per page ([`rows`])
//! drives painting, the mouse, the keyboard and UI Automation.
use crate::app::{App, Hit, Loc};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::phosphor::Weight;
use crate::prefs::change;
use crate::theme::{Clarity, Color, Look, Mode, Shade, Style, Theme};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

pub struct Settings {
    page: usize,
    /// The page list, or the control with the keyboard focus on the page.
    focus: Option<usize>,
    scroll: f32,
    /// Read from the registry when the sheet opens and after each change.
    default: bool,
    autostart: bool,
}

pub const PAGES: [&str; 5] = ["Obecné", "Vzhled", "Soubory", "Postranní panel", "O aplikaci"];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Opt {
    Start,
    OpenIn,
    Click,
    Default,
    Autostart,
    Look,
    Shade,
    Clarity,
    Rows,
    Up,
    Windows,
    Hidden,
    Protected,
    Ext,
    FoldersFirst,
    AskDelete,
    Boxes,
    Icons,
    Colors,
    Title,
    Tree,
    Follow,
    Side(usize),
    Info,
    Releases,
    Project,
    Notices,
    Log,
}

enum Ctl {
    /// The two looks as small pictures of the window.
    Looks(usize),
    /// A segmented switch and the picked segment.
    Pick(&'static [&'static str], usize),
    /// A button that opens a menu, showing the current value.
    Menu(String),
    Toggle(bool),
    Button(&'static str),
    Text(String),
}

struct Row {
    opt: Opt,
    title: String,
    note: &'static str,
    ctl: Ctl,
}

const LOOKS: [(&str, &str); 2] = [("Klasický", "Klidné okno s plnou kartou souborů"), ("Skleněný", "Průsvitné panely, plocha za nimi")];

fn rows(app: &App, s: &Settings) -> Vec<Row> {
    let p = &app.prefs;
    let row = |opt, title: &str, note, ctl| Row { opt, title: title.into(), note, ctl };
    match s.page {
        0 => vec![
            row(Opt::Start, "Nové okno začíná v", "Když okno neotevíráte z konkrétní složky.", Ctl::Menu(start_name(&p.start))),
            row(Opt::OpenIn, "Složky z jiných aplikací", "Odkazy na složky, stažené soubory a podobně.", Ctl::Pick(&["Nové okno", "Nová karta"], p.open_in_tab as usize)),
            row(Opt::Click, "Otevírat položky", "", Ctl::Pick(&["Dvojklikem", "Jedním kliknutím"], p.single_click as usize)),
            row(
                Opt::Default,
                "Výchozí správce souborů",
                if s.default { "Složky, disky, Win+E, Tento počítač, Koš a Síť se otevírají v Souborech." } else { "Složky, disky a Win+E zatím otevírá Průzkumník." },
                Ctl::Button(if s.default { "Vrátit Průzkumníka" } else { "Nastavit jako výchozí" }),
            ),
            row(Opt::Autostart, "Spouštět po přihlášení", "Soubory čekají na pozadí, okna se pak otevírají hned.", Ctl::Toggle(s.autostart)),
        ],
        1 => {
            let mut v = vec![
                row(Opt::Look, "Vzhled okna", "", Ctl::Looks(p.style.look as usize)),
                row(Opt::Shade, "Režim", "", Ctl::Pick(&["Podle Windows", "Světlý", "Tmavý"], p.style.shade as usize)),
            ];
            if p.style.look == Look::Glass {
                v.push(row(Opt::Clarity, "Průhlednost skla", "Kolik plochy je za panely vidět. Text zůstává čitelný vždy.", Ctl::Pick(&["Klidná", "Vyvážená", "Čirá"], p.style.clarity as usize)));
                if !crate::glass::transparency_allowed() {
                    v.push(row(Opt::Windows, "Plocha není za sklem vidět", "Ve Windows jsou vypnuté efekty průhlednosti, nebo pracujete přes vzdálenou plochu.", Ctl::Button("Otevřít nastavení Windows")));
                }
            }
            v.push(row(Opt::Rows, "Výška řádků", "V zobrazeních Seznam, Názvy a Sloupce.", Ctl::Pick(&["Nízká", "Běžná", "Vysoká"], p.rows as usize)));
            v.push(row(Opt::Up, "Tlačítko Nahoru v liště", "Vedle šipek Zpět a Vpřed otevře nadřazenou složku.", Ctl::Toggle(p.up_btn)));
            v.push(row(Opt::Title, "Úplná cesta v názvu okna", "Na hlavním panelu a při přepínání oken.", Ctl::Toggle(p.path_title)));
            v
        }
        2 => vec![
            row(Opt::Ext, "Zobrazovat přípony souborů", "Například .docx nebo .jpg na konci názvu.", Ctl::Toggle(p.show_ext)),
            row(Opt::Hidden, "Zobrazovat skryté soubory", "", Ctl::Toggle(p.show_hidden)),
            row(Opt::Protected, "Zobrazovat i chráněné soubory systému", "Jen spolu se skrytými. Windows je potřebuje ke své práci.", Ctl::Toggle(p.show_protected)),
            row(Opt::FoldersFirst, "Složky vždy před soubory", "", Ctl::Toggle(p.folders_first)),
            row(Opt::AskDelete, "Ptát se před přesunem do koše", "Před trvalým odstraněním se program zeptá vždy.", Ctl::Toggle(p.ask_delete)),
            row(Opt::Boxes, "Zaškrtávací políčka položek", "", Ctl::Toggle(p.boxes)),
            row(Opt::Icons, "Vždy ikony, nikdy miniatury", "", Ctl::Toggle(p.icons_only)),
            row(Opt::Colors, "Barevné názvy komprimovaných a šifrovaných souborů", "Komprimované modře, šifrované zeleně.", Ctl::Toggle(p.ntfs_colors)),
        ],
        3 => std::iter::once(row(Opt::Tree, "Rozbalovací složky v postranním panelu", "Šipka u složky nebo disku ukáže složky uvnitř.", Ctl::Toggle(p.side_tree)))
            .chain(p.side_tree.then(|| row(Opt::Follow, "Rozbalit k otevřené složce", "Strom se sám otevře až ke složce, ve které jste.", Ctl::Toggle(p.side_follow))))
            .chain(crate::sidebar::OPTIONAL.iter().enumerate().map(|(k, (key, name))| row(Opt::Side(k), name, "", Ctl::Toggle(!p.side_hidden.iter().any(|h| h == key)))))
            .collect(),
        _ => vec![
            row(Opt::Info, "Verze", "", Ctl::Text(option_env!("FM_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")).into())),
            row(Opt::Releases, "Nové verze", "Soubory samy nic nezjišťují ani nestahují.", Ctl::Button("Zobrazit vydání")),
            row(Opt::Project, "Stránka projektu", "Zdrojový kód a místo, kde nahlásit chybu.", Ctl::Button("Otevřít v prohlížeči")),
            row(Opt::Info, "Licence", "Svobodný software: můžete ho používat, zkoumat, upravovat i šířit.", Ctl::Text("GNU GPL 3".into())),
            row(Opt::Notices, "Použité cizí knihovny", "Jejich autoři a licence.", Ctl::Button("Zobrazit seznam")),
            row(Opt::Log, "Záznam chyb", "Hodí se, když něco nefunguje. Zůstává jen v tomto počítači.", Ctl::Button("Zobrazit ve složce")),
        ],
    }
}

fn start_name(start: &str) -> String {
    let start = if start.is_empty() { "home" } else { start };
    match crate::target::STARTS.iter().find(|s| s.0 == start) {
        // The menu says what is in „Domů“, the button has no room for it.
        Some(s) => s.1.split(" (").next().unwrap_or_default().into(),
        None => std::path::Path::new(start).file_name().map_or_else(|| start.to_string(), |n| n.to_string_lossy().into_owned()),
    }
}

// ---- opening and changing ------------------------------------------------------------------------------------

pub fn open(app: &mut App) {
    // A picker answers one dialog; it follows the settings but does not change them.
    if app.sheet_open() || app.pick.is_some() {
        return;
    }
    // Closes an open rename or path field (their focus loss does it).
    crate::win::focus_window(app);
    app.settings = Some(Settings { page: 0, focus: None, scroll: 0.0, default: false, autostart: false });
    refresh(app);
    app.invalidate();
}

pub fn close(app: &mut App) {
    app.settings = None;
    app.eat_dblclk = true;
    app.invalidate();
}

pub fn show_page(app: &mut App, page: usize) {
    if let Some(s) = app.settings.as_mut() {
        s.page = page.min(PAGES.len() - 1);
        s.focus = None;
        s.scroll = 0.0;
    }
    app.invalidate();
}

fn refresh(app: &mut App) {
    if let Some(s) = app.settings.as_mut() {
        s.default = crate::defaultfm::is_default();
        s.autostart = crate::defaultfm::autostart();
    }
}

/// Uses control `i` of the page; `part` is the segment or picture that was meant, None = the next.
fn set(app: &mut App, i: usize, part: Option<usize>) {
    let Some(s) = &app.settings else { return };
    let list = rows(app, s);
    let Some(row) = list.get(i) else { return };
    let k = match &row.ctl {
        Ctl::Looks(cur) => part.unwrap_or((cur + 1) % LOOKS.len()),
        Ctl::Pick(v, cur) => part.unwrap_or((cur + 1) % v.len()),
        _ => 0,
    };
    let (default, autostart) = (s.default, s.autostart);
    match row.opt {
        Opt::Start => start_menu(app, i),
        Opt::OpenIn => change(app, |p| p.open_in_tab = k == 1),
        Opt::Click => change(app, |p| p.single_click = k == 1),
        Opt::Default => match crate::defaultfm::make_default(!default) {
            Ok(said) => app.note(&said),
            Err(e) => crate::win::alert(app, &e),
        },
        Opt::Autostart => {
            if let Err(e) = crate::defaultfm::set_autostart(!autostart) {
                crate::win::alert(app, &e);
            }
        }
        Opt::Look => change(app, |p| p.style.look = [Look::Classic, Look::Glass][k]),
        Opt::Shade => change(app, |p| p.style.shade = [Shade::System, Shade::Light, Shade::Dark][k]),
        Opt::Clarity => change(app, |p| p.style.clarity = [Clarity::Calm, Clarity::Balanced, Clarity::Clear][k]),
        Opt::Rows => change(app, |p| p.rows = k as u8),
        Opt::Up => change(app, |p| p.up_btn = !p.up_btn),
        Opt::Windows => crate::shell::open_path(app.hwnd, std::path::Path::new("ms-settings:colors")),
        Opt::Hidden => change(app, |p| p.show_hidden = !p.show_hidden),
        Opt::Protected => {
            let ask = "Windows tyto soubory potřebuje ke své práci. Když je změníte nebo smažete, počítač se nemusí spustit.\n\nZobrazovat je i tak?";
            if app.prefs.show_protected || crate::win::confirm(app, ask) {
                change(app, |p| p.show_protected = !p.show_protected)
            }
        }
        Opt::Ext => change(app, |p| p.show_ext = !p.show_ext),
        Opt::FoldersFirst => change(app, |p| p.folders_first = !p.folders_first),
        Opt::AskDelete => change(app, |p| p.ask_delete = !p.ask_delete),
        Opt::Boxes => change(app, |p| p.boxes = !p.boxes),
        Opt::Icons => change(app, |p| p.icons_only = !p.icons_only),
        Opt::Colors => change(app, |p| p.ntfs_colors = !p.ntfs_colors),
        Opt::Title => change(app, |p| p.path_title = !p.path_title),
        Opt::Tree => change(app, |p| p.side_tree = !p.side_tree),
        Opt::Follow => change(app, |p| p.side_follow = !p.side_follow),
        Opt::Side(n) => {
            let key = crate::sidebar::OPTIONAL[n].0;
            change(app, |p| match p.side_hidden.iter().position(|h| h == key) {
                Some(at) => {
                    p.side_hidden.remove(at);
                }
                None => p.side_hidden.push(key.into()),
            })
        }
        Opt::Releases => browse(app, concat!(env!("CARGO_PKG_REPOSITORY"), "/releases")),
        Opt::Project => browse(app, env!("CARGO_PKG_REPOSITORY")),
        Opt::Notices => {
            // The installer puts it beside the program.
            let file = std::env::current_exe().map(|e| e.with_file_name("THIRD-PARTY-NOTICES.txt")).unwrap_or_default();
            if file.exists() {
                crate::shell::open_path(app.hwnd, &file)
            } else {
                browse(app, concat!(env!("CARGO_PKG_REPOSITORY"), "/blob/master/THIRD-PARTY-NOTICES.txt"))
            }
        }
        Opt::Log => {
            close(app);
            let dir = crate::prefs::data_dir();
            app.new_tab(Loc::Folder(dir));
        }
        Opt::Info => {}
    }
    refresh(app);
    app.invalidate();
}

/// A page in the user's browser.
fn browse(app: &App, url: &str) {
    use windows::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    unsafe {
        ShellExecuteW(Some(app.hwnd), None, &windows::core::HSTRING::from(url), None, None, SW_SHOWNORMAL);
    }
}

fn start_menu(app: &mut App, i: usize) {
    let Some(r) = parts(app).rows.get(i).map(|r| r.ctl) else { return };
    let here = app.tab().loc.folder().map(|p| p.to_string_lossy().into_owned());
    let mut items: Vec<(String, String)> = crate::target::STARTS.iter().map(|s| (s.0.to_string(), s.1.to_string())).collect();
    let cur = if app.prefs.start.is_empty() { "home".to_string() } else { app.prefs.start.clone() };
    if !items.iter().any(|s| s.0 == cur) {
        items.push((cur.clone(), cur.clone()));
    }
    if let Some(h) = here.filter(|h| !items.iter().any(|s| s.0 == *h)) {
        items.push((h, format!("Tato složka: {}", app.tab().loc.title())));
    }
    let labels: Vec<(String, bool)> = items.iter().map(|(k, l)| (l.clone(), *k == cur)).collect();
    if let Some(k) = crate::shell::pick_menu(app, &labels, crate::win::to_screen(app, r.x, r.b() + 2.0)) {
        let v = items[k].0.clone();
        change(app, |p| p.start = v);
    }
}

// ---- geometry ------------------------------------------------------------------------------------------------

const W: f32 = 720.0;
const H: f32 = 500.0;
const PAD: f32 = 20.0;
const NAV_ROW: f32 = 32.0;
const CTL_H: f32 = 28.0;
const LOOK_H: f32 = 148.0;
/// Under a picture: down to the end of the look's name, and the texts' indent past the dot.
const LOOK_NAME: f32 = 26.0;
const LOOK_TEXT: f32 = 24.0;

struct RowParts {
    row: Rect,
    /// The control; a row without one of its own (text) has its value here.
    ctl: Rect,
    /// Segments or pictures.
    parts: Vec<Rect>,
    title: Rect,
    /// Of the pictures: the first one's description, all are as high.
    note: Rect,
}

struct Parts {
    card: Rect,
    close: Rect,
    nav: Vec<Rect>,
    /// The page's scrolling area.
    view: Rect,
    heading: Rect,
    rows: Vec<RowParts>,
    /// Height of the page's content.
    height: f32,
}

fn parts(app: &App) -> Parts {
    let top = app.lay.toolbar.b();
    let area = Rect::new(0.0, top, app.w, (app.h - top).max(0.0)).inset(16.0, 8.0);
    let card = area.center(W.min(area.w), H.min(area.h));
    let nav_w = if card.w < 620.0 { 148.0 } else { 184.0 };
    let title_h = PAD + 24.0;
    let nav = (0..PAGES.len()).map(|k| Rect::new(card.x + 10.0, card.y + title_h + 12.0 + NAV_ROW * k as f32, nav_w - 10.0, NAV_ROW)).collect();
    let view = Rect::new(card.x + nav_w + 12.0, card.y + 48.0, card.w - nav_w - 12.0, card.h - 48.0 - 10.0);
    let heading = Rect::new(view.x + 12.0, card.y + 12.0, view.w - 60.0, 36.0);
    let mut out = Parts { card, close: Rect::new(card.r() - 44.0, card.y + 12.0, 32.0, 32.0), nav, view, heading, rows: Vec::new(), height: 0.0 };
    let (Some(s), Some(g)) = (&app.settings, app.gfx()) else { return out };
    let (x, w) = (view.x + 12.0, view.w - 12.0 - PAD);
    let mut y = view.y + 4.0;
    for r in rows(app, s) {
        let at = y - s.scroll;
        if let Ctl::Looks(_) = r.ctl {
            let gap = 14.0;
            // Side by side, or one under the other in a small window.
            let side = w >= 320.0;
            let pw = if side { (w - gap) / 2.0 } else { w };
            // A description breaks when it has to; both keep the same room, so that the pictures stay in line,
            // and take it from the pictures: a higher page would scroll by a few pixels.
            let nw = pw - LOOK_TEXT;
            let nh = LOOKS.iter().map(|l| g.measure_wrapped(l.1, Font::Small, nw).ceil() + 2.0).fold(18.0, f32::max);
            let ph = LOOK_H.min(pw * 0.62) - (nh - 18.0);
            let h = ph + LOOK_NAME + nh;
            let (dx, dy) = if side { (pw + gap, 0.0) } else { (0.0, h + gap) };
            let pics = (0..2).map(|k| Rect::new(x + dx * k as f32, at + 6.0 + dy * k as f32, pw, h)).collect();
            let row = Rect::new(x, at, w, h + 18.0 + dy);
            out.rows.push(RowParts { row, ctl: row, parts: pics, title: Rect::default(), note: Rect::new(x + LOOK_TEXT, at + 6.0 + ph + LOOK_NAME, nw, nh) });
            y += row.h;
            continue;
        }
        let widths: Vec<f32> = match &r.ctl {
            Ctl::Pick(v, _) => v.iter().map(|l| g.measure(l, Font::Small).ceil() + 24.0).collect(),
            Ctl::Menu(v) => vec![(g.measure(v, Font::Small).ceil() + 44.0).clamp(140.0, 210.0)],
            Ctl::Toggle(_) => vec![44.0],
            Ctl::Button(l) => vec![g.measure(l, Font::Small).ceil() + 28.0],
            Ctl::Text(v) => vec![g.measure(v, Font::Body).ceil() + 2.0],
            Ctl::Looks(_) => Vec::new(),
        };
        // What does not fit beside its title goes under it; a title beside a switch breaks.
        let title_w = g.measure(&r.title, Font::Body);
        let full: f32 = widths.iter().sum();
        let under = full + 20.0 + title_w > w && !matches!(r.ctl, Ctl::Toggle(_));
        let fit = (w / full).min(1.0);
        let cw = full * fit;
        let tw = if under { w } else { w - cw - 20.0 };
        let th = if title_w > tw { g.measure_wrapped(&r.title, Font::Body, tw).ceil() } else { 18.0 };
        let nh = if r.note.is_empty() { 0.0 } else { g.measure_wrapped(r.note, Font::Small, tw).ceil() + 2.0 };
        let ch = if matches!(r.ctl, Ctl::Toggle(_)) { 22.0 } else { CTL_H };
        let below = if under { ch + 8.0 } else { 0.0 };
        let h = (24.0 + th + nh + below).max(48.0);
        let row = Rect::new(x, at, w, h);
        let ctl = if under { Rect::new(x, row.b() - 12.0 - ch, cw, ch) } else { Rect::new(row.r() - cw, row.cy() - ch / 2.0, cw, ch) };
        let mut px = ctl.x;
        let segs = if matches!(r.ctl, Ctl::Pick(..)) {
            widths.iter().map(|w| { let w = w * fit; px += w; Rect::new(px - w, ctl.y, w, ch) }).collect()
        } else {
            Vec::new()
        };
        let text_y = row.cy() - (th + nh + below) / 2.0;
        out.rows.push(RowParts { row, ctl, parts: segs, title: Rect::new(x, text_y, tw, th), note: Rect::new(x, text_y + th + 1.0, tw, nh) });
        y += h;
    }
    // The last row has its own space below; more of it gave the longest page a scroll bar for nothing.
    out.height = y - view.y;
    out
}

fn max_scroll(p: &Parts) -> f32 {
    (p.height - p.view.h).max(0.0)
}

pub fn wheel(app: &mut App, delta: f32) {
    let max = max_scroll(&parts(app));
    if let Some(s) = app.settings.as_mut() {
        s.scroll = (s.scroll - delta / 120.0 * 60.0).clamp(0.0, max);
    }
    app.invalidate();
}

// Codes in Hit::Settings: the card itself, the close button, a page, a control's part.
const CARD: u16 = 0;
const CLOSE: u16 = 1;
const PAGE: u16 = 10;
const ROW: u16 = 100;
const ROW_PARTS: u16 = 8;

fn code(row: usize, part: usize) -> u16 {
    ROW + row as u16 * ROW_PARTS + part as u16
}

pub fn hit(app: &App, x: f32, y: f32) -> Hit {
    let p = parts(app);
    if !p.card.contains(x, y) {
        return Hit::None;
    }
    if p.close.contains(x, y) {
        return Hit::Settings(CLOSE);
    }
    if let Some(k) = p.nav.iter().position(|r| r.contains(x, y)) {
        return Hit::Settings(PAGE + k as u16);
    }
    if p.view.contains(x, y) {
        for (i, r) in p.rows.iter().enumerate() {
            if r.parts.is_empty() && r.ctl.inset(-4.0, -4.0).contains(x, y) {
                return Hit::Settings(code(i, 0));
            }
            if let Some(k) = r.parts.iter().position(|q| q.contains(x, y)) {
                return Hit::Settings(code(i, k));
            }
        }
    }
    Hit::Settings(CARD)
}

pub fn click(app: &mut App, c: u16) {
    match c {
        CARD => {}
        CLOSE => close(app),
        c if c < ROW => show_page(app, (c - PAGE) as usize),
        c => {
            let (i, k) = (((c - ROW) / ROW_PARTS) as usize, ((c - ROW) % ROW_PARTS) as usize);
            if let Some(s) = app.settings.as_mut() {
                s.focus = Some(i);
            }
            set(app, i, Some(k));
        }
    }
}

/// Tab and the arrows walk the page list and its controls; Space and Enter use one.
pub fn key(app: &mut App, vk: VIRTUAL_KEY, ctrl: bool, shift: bool) {
    let Some(s) = &app.settings else { return };
    let list = rows(app, s);
    let usable: Vec<usize> = (0..list.len()).filter(|&i| !matches!(list[i].ctl, Ctl::Text(_))).collect();
    let (page, focus) = (s.page, s.focus);
    let at = focus.and_then(|f| usable.iter().position(|&u| u == f));
    app.kb = true;
    let to = |app: &mut App, f: Option<usize>| {
        if let Some(s) = app.settings.as_mut() {
            s.focus = f;
        }
        reveal(app);
    };
    match vk {
        VK_ESCAPE => return close(app),
        VK_OEM_COMMA if ctrl => return close(app),
        VK_TAB if ctrl => {
            let n = PAGES.len();
            show_page(app, if shift { (page + n - 1) % n } else { (page + 1) % n });
        }
        // The page list is one stop, then each control, then around.
        VK_TAB => {
            let f = match (at, shift) {
                (None, false) => usable.first().copied(),
                (None, true) => usable.last().copied(),
                (Some(a), false) => usable.get(a + 1).copied(),
                (Some(a), true) => a.checked_sub(1).map(|b| usable[b]),
            };
            to(app, f);
        }
        VK_UP | VK_DOWN if focus.is_none() => {
            let n = PAGES.len();
            show_page(app, if vk == VK_UP { page.saturating_sub(1) } else { (page + 1).min(n - 1) });
        }
        VK_RIGHT if focus.is_none() => to(app, usable.first().copied()),
        VK_UP => to(app, at.and_then(|a| a.checked_sub(1)).map(|b| usable[b]).or(focus)),
        VK_DOWN => to(app, at.and_then(|a| usable.get(a + 1)).copied().or(focus)),
        VK_LEFT | VK_RIGHT => {
            let right = vk == VK_RIGHT;
            let step = |cur: usize, n: usize| if right { (cur + 1).min(n - 1) } else { cur.saturating_sub(1) };
            match focus.and_then(|f| list.get(f)).map(|r| &r.ctl) {
                Some(Ctl::Looks(c)) => set(app, focus.unwrap(), Some(step(*c, LOOKS.len()))),
                Some(Ctl::Pick(v, c)) => set(app, focus.unwrap(), Some(step(*c, v.len()))),
                Some(Ctl::Toggle(on)) if *on != right => set(app, focus.unwrap(), None),
                _ => {}
            }
        }
        VK_SPACE | VK_RETURN => {
            if let Some(f) = focus {
                set(app, f, None);
            }
        }
        VK_NEXT => wheel(app, -480.0),
        VK_PRIOR => wheel(app, 480.0),
        _ => {}
    }
    app.invalidate();
}

/// Scrolls the focused control into the page's view.
fn reveal(app: &mut App) {
    let p = parts(app);
    let Some(s) = app.settings.as_mut() else { return };
    if let Some(r) = s.focus.and_then(|f| p.rows.get(f)) {
        if r.row.y < p.view.y {
            s.scroll -= p.view.y - r.row.y + 4.0;
        } else if r.row.b() > p.view.b() {
            s.scroll += r.row.b() - p.view.b() + 4.0;
        }
    }
    s.scroll = s.scroll.clamp(0.0, max_scroll(&p));
}

// ---- for screen readers ------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub enum Role {
    /// One of several (pages, segments, pictures): picked or not.
    Radio(bool),
    Check(bool),
    Button,
    Text,
}

/// Every element of the sheet: its code, name, role and place.
pub fn elements(app: &App) -> Vec<(u16, String, Role, Rect)> {
    let Some(s) = &app.settings else { return Vec::new() };
    let p = parts(app);
    let mut v: Vec<(u16, String, Role, Rect)> =
        p.nav.iter().enumerate().map(|(k, r)| (PAGE + k as u16, PAGES[k].to_string(), Role::Radio(k == s.page), *r)).collect();
    for (i, (r, q)) in rows(app, s).iter().zip(&p.rows).enumerate() {
        match &r.ctl {
            Ctl::Looks(c) => v.extend(LOOKS.iter().enumerate().map(|(k, l)| (code(i, k), format!("{}: {}", r.title, l.0), Role::Radio(k == *c), q.parts[k]))),
            Ctl::Pick(l, c) => v.extend(l.iter().enumerate().map(|(k, l)| (code(i, k), format!("{}: {l}", r.title), Role::Radio(k == *c), q.parts[k]))),
            Ctl::Menu(cur) => v.push((code(i, 0), format!("{}: {cur}", r.title), Role::Button, q.ctl)),
            Ctl::Toggle(on) => v.push((code(i, 0), r.title.clone(), Role::Check(*on), q.ctl)),
            Ctl::Button(l) => v.push((code(i, 0), format!("{}: {l}", r.title), Role::Button, q.ctl)),
            Ctl::Text(t) => v.push((code(i, 0), format!("{}: {t}", r.title), Role::Text, q.row)),
        }
    }
    v.push((CLOSE, "Zavřít nastavení".into(), Role::Button, p.close));
    v
}

pub fn card(app: &App) -> Rect {
    parts(app).card
}

/// The element with the keyboard focus.
pub fn focused(app: &App) -> Option<u16> {
    let s = app.settings.as_ref()?;
    let Some(f) = s.focus else { return Some(PAGE + s.page as u16) };
    Some(code(f, match rows(app, s).get(f)?.ctl {
        Ctl::Looks(c) | Ctl::Pick(_, c) => c,
        _ => 0,
    }))
}

// ---- painting ------------------------------------------------------------------------------------------------

pub fn paint(app: &App, c: &mut Canvas, t: &Theme) {
    let Some(s) = &app.settings else { return };
    let p = parts(app);
    let hc = t.mode == Mode::HighContrast;
    if t.glass.is_some() {
        crate::paint::popover(c, t, p.card);
    } else {
        c.glow(p.card, 12.0, 24.0, if t.is_dark() { 0.5 } else { 0.22 });
        c.round(p.card, 12.0, t.card);
        c.round_stroke(p.card, 12.0, t.edge, 0.0);
    }
    let hot = |k: u16| app.hover == Hit::Settings(k);
    let ring = |c: &mut Canvas, r: Rect, rad: f32| c.round_stroke(r.inset(-3.0, -3.0), rad + 3.0, t.focus, 2.0);

    c.text("Nastavení", Rect::new(p.card.x + PAD, p.card.y + 12.0, 160.0, 36.0), Font::Title, t.ink, Align::Start);
    for (k, r) in p.nav.iter().enumerate() {
        let on = k == s.page;
        let pill = r.inset(0.0, 1.0);
        if on {
            c.round(pill, t.round(6.0, 20.0), if hc { t.accent } else { t.pill });
        } else if hot(PAGE + k as u16) {
            c.round(pill, t.round(6.0, 20.0), t.hover);
        }
        if on && app.kb && s.focus.is_none() {
            c.round_stroke(pill.inset(1.0, 1.0), t.round(5.0, 18.0), t.focus, 2.0);
        }
        let ink = if on && hc { t.on_accent } else if on { t.ink } else { t.ink2 };
        c.text(PAGES[k], r.inset(12.0, 0.0), if on { Font::BodyStrong } else { Font::Body }, ink, Align::Start);
    }
    c.vline(p.view.x - 1.0, p.card.y + 16.0, p.card.b() - 16.0, t.edge);
    c.text(PAGES[s.page], p.heading, Font::Heading, t.ink, Align::Start);
    if hot(CLOSE) {
        c.round(p.close, t.round(6.0, p.close.h), if app.pressed == app.hover { t.press } else { t.hover });
    }
    c.icon(crate::paint::g::TAB_CLOSE, Weight::Bold, p.close, 14.0, t.ink2);

    c.push_clip(p.view);
    let list = rows(app, s);
    for (i, (r, q)) in list.iter().zip(&p.rows).enumerate() {
        if q.row.b() < p.view.y || q.row.y > p.view.b() {
            continue;
        }
        let focus = app.kb && s.focus == Some(i);
        if let Ctl::Looks(cur) = r.ctl {
            for (k, b) in q.parts.iter().enumerate() {
                look_card(app, c, t, *b, q.note.h, k, k == cur, focus && k == cur);
            }
            continue;
        }
        if i > 0 {
            c.hline(q.row.x, q.row.r(), q.row.y, t.edge);
        }
        if q.title.h > 18.0 {
            c.text_wrapped(&r.title, q.title, Font::Body, t.ink, Align::Start);
        } else {
            c.text(&r.title, q.title, Font::Body, t.ink, Align::Start);
        }
        if !r.note.is_empty() {
            c.text_wrapped(r.note, q.note, Font::Small, t.ink3, Align::Start);
        }
        let over = hot(code(i, 0));
        match &r.ctl {
            Ctl::Pick(labels, cur) => {
                let rad = t.round(7.0, q.ctl.h);
                if t.glass.is_some() {
                    crate::paint::track(c, t, q.ctl);
                } else {
                    well(c, t, q.ctl, rad);
                }
                for (k, b) in q.parts.iter().enumerate() {
                    let on = k == *cur;
                    let inner = b.inset(2.0, 2.0);
                    let ir = t.round(5.0, inner.h);
                    if on && t.glass.is_some() {
                        crate::paint::raised(c, t, inner);
                    } else if on {
                        c.round(inner, ir, if hc { t.accent } else if t.is_dark() { crate::paint::lifted(t) } else { t.card });
                        c.round_stroke(inner, ir, t.edge, 0.0);
                    } else if hot(code(i, k)) {
                        c.round(inner, ir, t.hover);
                    }
                    let ink = if on && hc { t.on_accent } else if on { t.ink } else { t.ink2 };
                    c.text(labels[k], *b, Font::Small, ink, Align::Center);
                }
                if focus {
                    ring(c, q.ctl, rad);
                }
            }
            Ctl::Menu(label) => {
                let rad = t.round(6.0, q.ctl.h);
                well(c, t, q.ctl, rad);
                if over {
                    c.round(q.ctl, rad, t.hover);
                }
                c.text(label, q.ctl.cut_left(12.0).cut_right(26.0), Font::Small, t.ink, Align::Start);
                c.icon(crate::paint::g::DOWN, Weight::Bold, q.ctl.right(26.0), 10.0, t.ink2);
                if focus {
                    ring(c, q.ctl, rad);
                }
            }
            Ctl::Button(label) => {
                let rad = t.round(6.0, q.ctl.h);
                well(c, t, q.ctl, rad);
                if over {
                    c.round(q.ctl, rad, if app.pressed == app.hover { t.press } else { t.hover });
                }
                c.text(label, q.ctl, Font::Small, t.ink, Align::Center);
                if focus {
                    ring(c, q.ctl, rad);
                }
            }
            Ctl::Toggle(on) => {
                let rad = q.ctl.h / 2.0;
                if *on {
                    c.round(q.ctl, rad, t.accent);
                } else {
                    c.round(q.ctl, rad, if over { t.hover } else { t.field });
                    c.round_stroke(q.ctl.inset(0.5, 0.5), rad - 0.5, t.ink3, 1.0);
                }
                let kx = if *on { q.ctl.r() - rad } else { q.ctl.x + rad };
                c.circle(kx, q.ctl.cy(), if over { 7.5 } else { 7.0 }, if *on { t.on_accent } else { t.ink2 });
                if focus {
                    ring(c, q.ctl, rad);
                }
            }
            Ctl::Text(v) => c.text(v, q.ctl, Font::Body, t.ink2, Align::End),
            Ctl::Looks(_) => {}
        }
    }
    c.pop_clip();
    // More below or above: a thumb at the page's edge.
    let max = max_scroll(&p);
    if max > 0.0 {
        let h = (p.view.h * p.view.h / p.height).max(24.0);
        let y = p.view.y + (p.view.h - h) * s.scroll / max;
        c.round(Rect::new(p.view.r() - 9.0, y, 4.0, h), 2.0, t.ink4);
    }
}

/// The recessed ground of a button or switch.
fn well(c: &mut Canvas, t: &Theme, r: Rect, rad: f32) {
    match &t.glass {
        Some(g) => crate::paint::capsule(c, t, r, g.control),
        None => {
            c.round(r, rad, t.field);
            c.round_stroke(r, rad, t.edge, 0.0);
        }
    }
}

/// One look: a small window in it, its name and description (`note_h` high), and a ring around the one in use.
fn look_card(app: &App, c: &mut Canvas, t: &Theme, r: Rect, note_h: f32, k: usize, on: bool, focus: bool) {
    let pic = r.cut_bottom(LOOK_NAME + note_h);
    let hot = matches!(app.hover, Hit::Settings(_)) && app.hover == Hit::Settings(code(0, k));
    let look = [Look::Classic, Look::Glass][k];
    let th = Theme::of(Style { look, ..app.prefs.style });
    if c.push_round_clip(pic, 10.0) {
        window_picture(c, &th, pic);
        c.pop_round_clip();
    }
    c.round_stroke(pic, 10.0, if on { t.focus } else if hot { t.ink3 } else { t.edge }, if on { 2.0 } else { 1.0 });
    if focus {
        c.round_stroke(pic.inset(-4.0, -4.0), 14.0, t.focus, 2.0);
    }
    let dot = (r.x + 9.0, pic.b() + 18.0);
    if on {
        c.circle(dot.0, dot.1, 7.0, t.accent);
        c.circle(dot.0, dot.1, 3.0, t.on_accent);
    } else {
        c.circle_stroke(dot.0, dot.1, 6.5, t.ink3, 1.0);
    }
    let text = Rect::new(r.x + LOOK_TEXT, pic.b() + 9.0, r.w - LOOK_TEXT, 18.0);
    c.text(LOOKS[k].0, text, Font::BodyStrong, t.ink, Align::Start);
    let note = text.offset(0.0, 18.0);
    if c.g.measure_wrapped(LOOKS[k].1, Font::Small, note.w) > note.h {
        c.text_wrapped(LOOKS[k].1, Rect::new(note.x, note.y + 1.0, note.w, note_h), Font::Small, t.ink3, Align::Start);
    } else {
        c.text(LOOKS[k].1, note, Font::Small, t.ink3, Align::Start);
    }
}

/// A miniature of the window in theme `t`, on a made-up desktop.
fn window_picture(c: &mut Canvas, t: &Theme, r: Rect) {
    use crate::theme::rgb;
    let dark = t.is_dark();
    if t.mode == Mode::HighContrast {
        c.fill(r, t.chrome);
    } else {
        let (a, b) = if dark { (rgb(0x1B2A4A), rgb(0x3A1F4D)) } else { (rgb(0x9CC4F2), rgb(0xE8C6D9)) };
        c.fill_diagonal(r, a, b);
        c.circle(r.x + r.w * 0.22, r.b() - 6.0, 46.0, if dark { rgb(0x2F6E8C) } else { rgb(0x6FD0C4) });
        c.circle(r.r() - 26.0, r.y + 26.0, 40.0, if dark { rgb(0x7A4A2E) } else { rgb(0xF7C27A) });
    }
    let w = Rect::new(r.x + 18.0, r.y + 16.0, r.w - 36.0, r.h - 32.0);
    let bar = |c: &mut Canvas, x: f32, y: f32, w: f32, ink: Color| c.round(Rect::new(x, y, w, 4.0), 2.0, ink);
    let (side, card) = (Rect::new(w.x + 4.0, w.y + 4.0, w.w * 0.26, w.h - 8.0), Rect::new(w.x + w.w * 0.26 + 8.0, w.y + 18.0, w.w * 0.74 - 12.0, w.h - 22.0));
    let card = if let Some(g) = &t.glass {
        c.glow(w, 8.0, 8.0, g.shadow);
        c.frost(w, 8.0, 7.0);
        c.pane(w, 8.0, g.wash, g);
        c.pane(side, 6.0, g.panel, g);
        c.pane(card, 6.0, g.sheet, g);
        card
    } else {
        let card = Rect::new(w.x + w.w * 0.26 + 6.0, w.y + 18.0, w.w * 0.74 - 6.0, w.h - 18.0);
        c.round(w.offset(0.0, 2.0).inset(-2.0, -2.0), 10.0, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.12 });
        c.round(w, 8.0, t.chrome);
        c.round_corners(card, [5.0, 0.0, 8.0, 0.0], t.card, Some(t.edge));
        card
    };
    for (k, f) in [0.62, 0.8, 0.5, 0.7].iter().enumerate() {
        let y = side.y + 18.0 + k as f32 * 11.0;
        if y + 6.0 < side.b() {
            c.circle(side.x + 9.0, y + 2.0, 2.5, t.accent_glyph);
            bar(c, side.x + 15.0, y, (side.w - 22.0) * f, t.ink4);
        }
    }
    bar(c, card.x + 2.0, w.y + 8.0, 34.0, t.ink2);
    for (k, f) in [0.44, 0.6, 0.36, 0.52, 0.4, 0.58].iter().enumerate() {
        let y = card.y + 9.0 + k as f32 * 12.0;
        if y + 8.0 > card.b() {
            break;
        }
        if k == 1 {
            c.round(Rect::new(card.x + 5.0, y - 4.0, card.w - 10.0, 12.0), 3.0, t.accent);
        }
        let ink = if k == 1 { t.on_accent } else { t.ink3 };
        c.round(Rect::new(card.x + 9.0, y - 1.0, 7.0, 6.0), 1.5, if k == 1 { t.on_accent } else { t.accent_glyph });
        bar(c, card.x + 20.0, y, (card.w - 34.0) * f, ink);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_distinct_and_every_page_has_controls() {
        // Measuring text needs the renderer, and that needs COM.
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        let mut app = App::new(Loc::Computer);
        app.offscreen = true;
        app.settings = Some(Settings { page: 0, focus: None, scroll: 0.0, default: false, autostart: false });
        for page in 0..PAGES.len() {
            app.settings.as_mut().unwrap().page = page;
            let e = elements(&app);
            assert!(e.len() > PAGES.len() + 1, "page {page} is empty");
            let codes: std::collections::HashSet<u16> = e.iter().map(|x| x.0).collect();
            assert_eq!(codes.len(), e.len(), "page {page}");
            // What is drawn is what a click finds.
            for (code, name, role, r) in e {
                if r.b() < parts(&app).view.b() && role != Role::Text {
                    assert_eq!(hit(&app, r.cx(), r.cy()), Hit::Settings(code), "{name}");
                }
            }
        }
    }

    /// A page scrolls when a part of it is out of sight, not for a few pixels of nothing.
    #[test]
    fn no_page_has_a_scroll_bar_for_nothing() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        let mut app = App::new(Loc::Computer);
        app.offscreen = true;
        for look in [Look::Classic, Look::Glass] {
            app.prefs.style.look = look;
            for page in 0..PAGES.len() {
                app.settings = Some(Settings { page, focus: None, scroll: 0.0, default: false, autostart: false });
                // The looks in every width; the texts of the other pages can break into a few pixels too much below 610.
                for w in if page == 1 { 420..=1200 } else { 1120..=1120 } {
                    app.w = w as f32;
                    app.relayout();
                    let p = parts(&app);
                    assert_eq!(p.card.h, H);
                    let over = max_scroll(&p);
                    assert!(over == 0.0 || over > 24.0, "{look:?}, {}, {w}: {over}", PAGES[page]);
                }
            }
        }
    }

    /// The descriptions of both looks are whole in every window, and at the usual size the page is as it was.
    #[test]
    fn the_looks_are_described_in_full() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        let mut app = App::new(Loc::Computer);
        app.offscreen = true;
        app.settings = Some(Settings { page: 1, focus: None, scroll: 0.0, default: false, autostart: false });
        let mut broken = 0;
        for w in (420..=1400).step_by(10) {
            app.w = w as f32;
            app.relayout();
            let p = parts(&app);
            let (q, next) = (&p.rows[0], &p.rows[1]);
            for (k, l) in LOOKS.iter().enumerate() {
                let need = app.gfx().unwrap().measure_wrapped(l.1, Font::Small, q.note.w);
                assert!(need <= q.note.h, "{w}: {need} of {}", q.note.h);
                broken += (need > 18.0) as usize;
                assert!(q.parts[k].b() <= next.row.y, "{w}");
            }
            assert!(q.parts[0].y == q.parts[1].y || q.parts[0].b() < q.parts[1].y, "{w}");
            if w >= 1000 {
                assert_eq!((q.parts[0].h, q.row.h), (LOOK_H + 44.0, LOOK_H + 62.0), "{w}");
            }
        }
        assert!(broken > 0);
    }

    #[test]
    fn keyboard_reaches_and_changes_a_setting() {
        let mut app = App::new(Loc::Computer);
        app.offscreen = true;
        app.settings = Some(Settings { page: 2, focus: None, scroll: 0.0, default: false, autostart: false });
        assert!(app.prefs.show_ext);
        key(&mut app, VK_TAB, false, false);
        key(&mut app, VK_SPACE, false, false);
        assert!(!app.prefs.show_ext);
        key(&mut app, VK_RIGHT, false, false);
        assert!(app.prefs.show_ext);
        key(&mut app, VK_ESCAPE, false, false);
        assert!(app.settings.is_none());
    }

    #[test]
    fn start_places_have_names() {
        assert_eq!(start_name(""), "Domovská složka");
        assert_eq!(start_name("computer"), "Tento počítač");
        assert_eq!(start_name("overview"), "Domů");
        assert_eq!(start_name(r"D:\Práce"), "Práce");
        assert_eq!(start_name(r"D:\"), r"D:\");
    }
}
