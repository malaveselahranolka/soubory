//! Command palette (Ctrl+K): every command and every sidebar place, filtered as you type
//! (diacritics-insensitive, `nova sl` finds "Nová složka"), run with Enter or a click.
use crate::app::{App, Hit, Loc};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::shell::cmd;
use crate::theme::Theme;

#[derive(Clone)]
enum Act {
    Own(u32),
    F(fn(&mut App)),
    Go(Loc),
    /// Puts tag i on the picked items, or takes it off.
    Tag(usize),
    /// Shows or hides a column; the list stays open (`columns`).
    Column(crate::fsys::SortKey),
}

#[derive(Clone)]
pub struct Item {
    label: String,
    keys: &'static str,
    act: Act,
}

pub struct Palette {
    all: Vec<Item>,
    /// Indices into `all` that match the query, best first.
    shown: Vec<usize>,
    pub sel: usize,
    top: usize,
}

const W: f32 = 560.0;
const FIELD: f32 = 40.0;
const ROW: f32 = 32.0;
const ROWS: usize = 9;

/// Rows that fit: a small window (or large text) shows fewer.
fn fits(app: &App) -> usize {
    ((app.h - app.lay.body.y - 12.0 - FIELD - 13.0 - 8.0) / ROW).clamp(1.0, ROWS as f32) as usize
}

const COMMANDS: &[(&str, &str, Act)] = &[
    ("Nová složka", "Ctrl+Shift+N", Act::Own(cmd::NEW_FOLDER)),
    ("Nová složka s výběrem", "", Act::F(crate::shell::new_folder_with_selection)),
    ("Nová karta", "Ctrl+T", Act::Own(cmd::NEW_TAB)),
    ("Zavřít kartu", "Ctrl+W", Act::F(|a| a.close_tab(a.cur))),
    ("Znovu otevřít zavřenou kartu", "Ctrl+Shift+T", Act::F(crate::tabs::reopen)),
    ("Nové okno", "Ctrl+N", Act::Own(cmd::NEW_WINDOW)),
    ("Kopírovat", "Ctrl+C", Act::F(|a| crate::shell::verb_on_selection(a, "copy"))),
    ("Vyjmout", "Ctrl+X", Act::F(|a| crate::shell::verb_on_selection(a, "cut"))),
    ("Vložit", "Ctrl+V", Act::F(crate::shell::paste)),
    ("Duplikovat", "Ctrl+D", Act::F(crate::shell::duplicate)),
    ("Kopírovat do druhého panelu", "Ctrl+Shift+K", Act::Own(cmd::PANE_COPY)),
    ("Přesunout do druhého panelu", "Ctrl+Shift+M", Act::Own(cmd::PANE_MOVE)),
    ("Přejmenovat", "F2", Act::F(crate::win::begin_rename)),
    (TO_BIN, "Delete", Act::F(|a| if a.tab().loc == Loc::Shelf { crate::shelf::recycle_selection(a) } else { crate::shell::delete(a, false) })),
    (crate::shelf::PUT, "Ctrl+Shift+O", Act::F(crate::shelf::add_selection)),
    (UNSHELVE, "Delete", Act::F(crate::shelf::remove_selection)),
    ("Zobrazit poličku", "", Act::F(crate::shelf::show)),
    ("Vyprázdnit poličku", "", Act::F(crate::shelf::empty)),
    ("Rychlý náhled", "Mezerník", Act::F(crate::quicklook::toggle)),
    ("Vlastnosti", "Alt+Enter", Act::F(crate::shell::properties)),
    ("Kopírovat cestu", "Ctrl+Shift+C", Act::F(crate::shell::copy_path)),
    ("Vrátit zpět", "Ctrl+Z", Act::F(crate::undo::undo)),
    ("Znovu", "Ctrl+Y", Act::F(crate::undo::redo)),
    ("Vybrat vše", "Ctrl+A", Act::Own(cmd::SELECT_ALL)),
    ("Zrušit výběr", "Esc", Act::F(App::select_none)),
    ("Invertovat výběr", "", Act::F(App::invert_selection)),
    ("Vybrat stejný druh", "", Act::F(App::select_same_kind)),
    ("Zobrazit jako ikony", "Ctrl+1", Act::Own(cmd::VIEW0)),
    ("Zobrazit jako seznam", "Ctrl+2", Act::Own(cmd::VIEW0 + 1)),
    ("Zobrazit ve sloupcích", "Ctrl+3", Act::Own(cmd::VIEW0 + 2)),
    ("Zobrazit jako galerii", "Ctrl+4", Act::Own(cmd::VIEW0 + 3)),
    ("Zobrazit jako dlaždice", "Ctrl+5", Act::Own(cmd::VIEW0 + 4)),
    ("Zobrazit názvy ve sloupcích", "Ctrl+6", Act::Own(crate::shell::C_NAMES)),
    ("Řadit podle názvu", "", Act::Own(cmd::SORT0)),
    ("Řadit podle data změny", "", Act::Own(cmd::SORT0 + 1)),
    ("Řadit podle data vytvoření", "", Act::Own(cmd::SORT0 + 2)),
    ("Řadit podle velikosti", "", Act::Own(cmd::SORT0 + 3)),
    ("Řadit podle druhu", "", Act::Own(cmd::SORT0 + 4)),
    ("Řadit podle přípony", "", Act::Own(cmd::SORT0 + 5)),
    ("Řadit podle štítků", "", Act::Own(cmd::SORT0 + 6)),
    ("Řadit vzestupně", "", Act::F(|a| a.sort_by(a.tab().sort, true))),
    ("Řadit sestupně", "", Act::F(|a| a.sort_by(a.tab().sort, false))),
    ("Složky nahoře", "", Act::Own(crate::shell::C_FOLDERS_FIRST)),
    ("Zaškrtávací políčka položek", "", Act::Own(crate::shell::C_BOXES)),
    ("Seskupit podle názvu", "", Act::Own(cmd::GROUP0 + 1)),
    ("Seskupit podle druhu", "", Act::Own(cmd::GROUP0 + 2)),
    ("Seskupit podle data změny", "", Act::Own(cmd::GROUP0 + 3)),
    ("Seskupit podle data vytvoření", "", Act::Own(cmd::GROUP0 + 4)),
    ("Seskupit podle velikosti", "", Act::Own(cmd::GROUP0 + 5)),
    ("Seskupit podle štítků", "", Act::Own(cmd::GROUP0 + 6)),
    ("Neseskupovat", "", Act::Own(cmd::GROUP0)),
    ("Sbalit všechny skupiny", "", Act::F(|a| a.fold_all(true))),
    ("Rozbalit všechny skupiny", "", Act::F(|a| a.fold_all(false))),
    ("Zobrazit nebo skrýt skryté soubory", "Ctrl+Shift+.", Act::Own(cmd::HIDDEN)),
    ("Náhledový panel", "Alt+P", Act::Own(cmd::PREVIEW)),
    ("Postranní panel", "Ctrl+Shift+S", Act::Own(cmd::SIDEBAR)),
    ("Rozbalit strom k otevřené složce", "Ctrl+Shift+E", Act::F(crate::tree::show_open)),
    ("Dva panely", "Ctrl+Shift+D", Act::Own(cmd::SPLIT)),
    (COMPARE, "Shift+F2", Act::F(crate::compare::start)),
    ("Vybrat rozdíly", "", Act::Own(cmd::COMPARE_PICK)),
    ("Porovnat obsah", "", Act::Own(cmd::COMPARE_CONTENT)),
    (END_COMPARING, "Shift+F2", Act::Own(cmd::COMPARE)),
    ("Celá obrazovka", "F11", Act::F(crate::win::toggle_full)),
    ("Hledat", "Ctrl+F", Act::F(crate::win::focus_search)),
    ("Uložit hledání", "", Act::Own(cmd::SAVE_SEARCH)),
    ("Přejít na složku…", "Ctrl+L", Act::Own(cmd::GOTO)),
    ("Zpět", "Alt+←", Act::F(App::back)),
    ("Vpřed", "Alt+→", Act::F(App::forward)),
    ("Nahoru o úroveň", "Alt+↑", Act::F(App::up)),
    ("Aktualizovat", "F5", Act::Own(cmd::REFRESH)),
    ("Otevřít v Terminálu", "", Act::Own(cmd::TERMINAL)),
    ("Otevřít v Průzkumníkovi", "", Act::F(crate::win::open_in_explorer)),
    ("Nastavení", "Ctrl+,", Act::F(crate::settings::open)),
    ("Ukončit Soubory", "", Act::F(crate::win::quit_all)),
    ("Vlastnosti složky", "", Act::Own(cmd::PROPS)),
    ("Otevřít umístění souboru", "", Act::Own(cmd::REVEAL)),
    (USAGE, "", Act::F(crate::usage::from_palette)),
    (DUPS, "", Act::F(crate::dups::from_palette)),
    ("Který program tuto položku používá…", "", Act::F(crate::shell::ask_selected)),
    ("Sdílet…", "", Act::F(crate::share::share)),
    ("Zabalit do ZIP", "", Act::Own(cmd::PACK)),
    ("Otočit doprava", "", Act::Own(crate::shell::C_TURN_RIGHT)),
    ("Otočit doleva", "", Act::Own(crate::shell::C_TURN_LEFT)),
    ("Oříznout obrázek…", "", Act::Own(crate::shell::C_CROP)),
    ("Změnit velikost obrázků…", "", Act::Own(crate::shell::C_RESIZE)),
    ("Převést na JPG", "", Act::Own(crate::shell::C_TO_JPG)),
    ("Převést na PNG", "", Act::Own(crate::shell::C_TO_PNG)),
    ("Vytvořit PDF", "", Act::Own(crate::shell::C_TO_PDF)),
    ("Sloučit do PDF…", "", Act::Own(crate::shell::C_MERGE)),
    ("Vysypat koš…", "", Act::Own(cmd::EMPTY_BIN)),
    ("Připojit síťovou jednotku…", "", Act::Own(cmd::MAP_DRIVE)),
    ("Odpojit síťovou jednotku…", "", Act::Own(cmd::UNMAP_DRIVE)),
];

const USAGE: &str = "Co zabírá místo";
const COMPARE: &str = "Porovnat panely";
const END_COMPARING: &str = "Ukončit porovnání";
const DUPS: &str = "Najít duplicity";
const TO_BIN: &str = "Přesunout do koše";
const UNSHELVE: &str = "Odebrat z poličky";

/// The commands that do something here: a picker has one pane, measures nothing and searches for none.
fn offered(app: &App, name: &str, act: &Act) -> bool {
    match act {
        Act::Own(cmd::SPLIT) => app.pick.is_none(),
        Act::Own(cmd::PANE_COPY | cmd::PANE_MOVE) => app.pick.is_none() && crate::panes::other(app).is_some(),
        Act::Own(crate::shell::C_TURN_RIGHT..=crate::shell::C_TO_PNG | crate::shell::C_CROP | crate::shell::C_MERGE | crate::shell::C_TO_PDF) => app.pick.is_none(),
        _ if name == UNSHELVE => app.tab().loc == Loc::Shelf,
        _ if name == COMPARE => app.pick.is_none() && app.tab().compare.is_none(),
        Act::Own(cmd::COMPARE | cmd::COMPARE_PICK | cmd::COMPARE_CONTENT) => app.tab().compare.is_some(),
        _ => app.pick.is_none() || ![USAGE, DUPS].contains(&name) && !name.contains("poličk"),
    }
}

/// On the shelf the Delete key takes things off it and puts none in the Bin.
fn keys_of(app: &App, name: &str, keys: &'static str) -> &'static str {
    if name == TO_BIN && app.tab().loc == Loc::Shelf { "" } else { keys }
}

fn items(app: &App) -> Vec<Item> {
    let mut v: Vec<Item> = COMMANDS.iter().filter(|c| offered(app, c.0, &c.2)).map(|(l, k, a)| Item { label: (*l).into(), keys: keys_of(app, l, k), act: a.clone() }).collect();
    if crate::progress::any() {
        v.push(Item { label: "Průběh operací".into(), keys: "", act: Act::Own(crate::shell::C_PROGRESS) });
    }
    if crate::shell::can_tag(app) {
        v.extend(crate::theme::TAGS.iter().enumerate().map(|(i, t)| Item { label: format!("Přidat nebo odebrat štítek: {}", t.1), keys: "", act: Act::Tag(i) }));
    }
    v.push(Item { label: format!("Přejít: {}", Loc::Home.title()), keys: "Alt+Home", act: Act::Go(Loc::Home) });
    for r in app.side_rows.iter().filter(|r| !crate::tree::grown(r)) {
        match r {
            crate::sidebar::Row::Item { loc: Loc::Home, .. } => {}
            crate::sidebar::Row::Item { label, loc, .. } => {
                v.push(Item { label: format!("Přejít: {label}"), keys: "", act: Act::Go(loc.clone()) })
            }
            crate::sidebar::Row::Tag(i) => v.push(Item {
                label: format!("Štítek: {}", crate::theme::TAGS[*i].1),
                keys: "",
                act: Act::Go(Loc::Tag(*i)),
            }),
            _ => {}
        }
    }
    v
}

/// Best first: the label starts with the query, then a word starts with each query word, then
/// each query word appears somewhere. Ties keep the list order.
pub fn rank(labels: &[&str], query: &str) -> Vec<usize> {
    let q = fm_fs::fold(query.trim());
    let words: Vec<&str> = q.split_whitespace().collect();
    let mut scored: Vec<(u8, usize)> = labels
        .iter()
        .enumerate()
        .filter_map(|(i, l)| {
            let f = fm_fs::fold(l);
            if !words.iter().all(|w| f.contains(w)) {
                return None;
            }
            let starts = |w: &str| f.split(|c: char| !c.is_alphanumeric()).any(|part| part.starts_with(w));
            let score = if f.starts_with(&q) {
                0
            } else if words.iter().all(|w| starts(w)) {
                1
            } else {
                2
            };
            Some((score, i))
        })
        .collect();
    scored.sort_by_key(|&(s, i)| (s, i));
    scored.into_iter().map(|(_, i)| i).collect()
}

pub fn open(app: &mut App) {
    if app.sheet_open() {
        return;
    }
    let all = items(app);
    show(app, all);
}

fn show(app: &mut App, all: Vec<Item>) {
    let shown = (0..all.len()).collect();
    app.palette = Some(Palette { all, shown, sel: 0, top: 0 });
    crate::win::palette_field(app, true);
    app.invalidate();
}

/// Další… in the header's menu: every column there is, with a tick at those shown.
pub fn columns(app: &mut App) {
    if app.sheet_open() {
        return;
    }
    let all: Vec<Item> = crate::columns::every(app).into_iter().map(|(label, keys, c)| Item { label, keys, act: Act::Column(c) }).collect();
    show(app, all);
}

/// It lists the columns.
pub fn of_columns(app: &App) -> bool {
    app.palette.as_ref().is_some_and(|p| matches!(p.all.first(), Some(Item { act: Act::Column(_), .. })))
}

pub fn close(app: &mut App) {
    if app.palette.take().is_some() {
        crate::win::palette_field(app, false);
        app.invalidate();
    }
}

/// What else a command is called: found by it, shown under its own name.
const ALSO: &[(&str, &str)] = &[("Aktualizovat", "Obnovit"), ("Zobrazit ve sloupcích", "Sloupce"), ("Zobrazit jako galerii", "Galerie")];

/// The field changed.
pub fn filter(app: &mut App, query: &str) {
    if let Some(p) = app.palette.as_mut() {
        let also = |l: &str| ALSO.iter().find(|a| a.0 == l).map_or(String::new(), |a| format!(" {}", a.1));
        let labels: Vec<String> = p.all.iter().map(|i| format!("{}{}", i.label, also(&i.label))).collect();
        p.shown = rank(&labels.iter().map(String::as_str).collect::<Vec<_>>(), query);
        p.sel = 0;
        p.top = 0;
        app.invalidate();
    }
}

/// Keys while the palette is open (from its field or the window). True when handled.
pub fn key(app: &mut App, vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let page = fits(app);
    let Some(p) = app.palette.as_mut() else { return false };
    let n = p.shown.len();
    match vk {
        VK_ESCAPE => close(app),
        VK_RETURN => run(app, None),
        VK_DOWN | VK_UP | VK_NEXT | VK_PRIOR | VK_HOME | VK_END if n > 0 => {
            p.sel = match vk {
                VK_DOWN => (p.sel + 1) % n,
                VK_UP => (p.sel + n - 1) % n,
                VK_NEXT => (p.sel + page).min(n - 1),
                VK_PRIOR => p.sel.saturating_sub(page),
                VK_HOME => 0,
                _ => n - 1,
            };
            if p.sel < p.top {
                p.top = p.sel;
            } else if p.sel >= p.top + page {
                p.top = p.sel + 1 - page;
            }
            app.invalidate();
        }
        _ => return false,
    }
    true
}

/// Wheel over the card: moves the visible window, the selection stays put.
pub fn scroll(app: &mut App, rows: isize) {
    let page = fits(app);
    if let Some(p) = app.palette.as_mut() {
        let max = p.shown.len().saturating_sub(page);
        p.top = (p.top as isize + rows).clamp(0, max as isize) as usize;
        app.invalidate();
    }
}

/// Runs the selected row, or visible row `row` (a click). The palette closes first, so a
/// command that opens its own field (Go to Folder, search) gets the focus.
pub fn run(app: &mut App, row: Option<usize>) {
    let Some(p) = app.palette.as_ref() else { return };
    let k = row.map_or(p.sel, |r| p.top + r);
    let Some(item) = p.shown.get(k).and_then(|&i| p.all.get(i)).cloned() else { return };
    if let Act::Column(c) = item.act {
        crate::columns::toggle(app, c);
        app.palette.as_mut().into_iter().for_each(|p| p.sel = k);
        return;
    }
    close(app);
    match item.act {
        Act::Own(c) => crate::shell::run_command(app, c),
        Act::F(f) => f(app),
        Act::Tag(i) => crate::shell::toggle_tag(app, i),
        Act::Column(_) => {}
        Act::Go(loc) => match loc {
            Loc::Search { text, scope } => app.open_search(text, scope),
            other => app.go(other),
        },
    }
    app.invalidate();
}

pub struct Parts {
    pub card: Rect,
    pub field: Rect,
    pub rows: Vec<Rect>,
}

pub fn parts(app: &App) -> Parts {
    let b = app.lay.body;
    let n = app.palette.as_ref().map_or(0, |p| p.shown.len().min(fits(app)));
    let list_h = if n == 0 { ROW } else { n as f32 * ROW };
    let card = Rect::new(b.cx() - W.min(b.w - 24.0) / 2.0, b.y + 12.0, W.min(b.w - 24.0), FIELD + 1.0 + 6.0 + list_h + 6.0);
    let field = Rect::new(card.x + 40.0, card.y + 8.0, card.w - 52.0, FIELD - 16.0);
    let rows = (0..n).map(|k| Rect::new(card.x + 6.0, card.y + FIELD + 7.0 + k as f32 * ROW, card.w - 12.0, ROW)).collect();
    Parts { card, field, rows }
}

pub fn edit_rect(app: &App) -> Rect {
    let f = parts(app).field;
    // On glass the text box is as high as its text and in the middle of its capsule.
    if app.theme.glass.is_some() { f.center(f.w, 18.0) } else { f }
}

/// The visible rows: label and whether Enter runs it (for screen readers).
pub fn rows(app: &App) -> Vec<(String, bool)> {
    let Some(p) = &app.palette else { return Vec::new() };
    let label = |i: &Item| if ticked(app, i) == Some(true) { format!("{}, zobrazeno", i.label) } else { i.label.clone() };
    p.shown.iter().enumerate().skip(p.top).take(fits(app)).map(|(i, &j)| (label(&p.all[j]), i == p.sel)).collect()
}

/// A column's box; None for a command.
fn ticked(app: &App, i: &Item) -> Option<bool> {
    let Act::Column(c) = i.act else { return None };
    Some(crate::columns::shown(app).iter().any(|s| s.0 == c))
}

pub fn hit(app: &App, x: f32, y: f32) -> Hit {
    let p = parts(app);
    match p.rows.iter().position(|r| r.contains(x, y)) {
        Some(k) => Hit::Palette(k),
        None if p.card.contains(x, y) => Hit::PaletteCard,
        None => Hit::None,
    }
}

pub fn paint(app: &App, c: &mut Canvas, t: &Theme) {
    let Some(p) = &app.palette else { return };
    let parts = parts(app);
    let card = parts.card;
    crate::paint::popover(c, t, card);
    if t.glass.is_some() {
        // A solid field of its own: the text box in it cannot be see-through.
        let f = Rect::new(card.x + 6.0, card.y + 6.0, card.w - 12.0, FIELD - 12.0);
        c.round(f, f.h / 2.0, crate::win::field_ground(t, t.card));
        c.round_stroke(f, f.h / 2.0, t.edge, 0.0);
    } else {
        c.hline(card.x, card.r(), card.y + FIELD, t.edge);
    }
    c.icon(crate::paint::g::SEARCH, crate::phosphor::Weight::Bold, Rect::new(card.x + 14.0, card.y, 20.0, FIELD), 14.0, t.ink3);
    if p.shown.is_empty() {
        let r = Rect::new(card.x + 16.0, card.y + FIELD + 6.0, card.w - 32.0, ROW);
        c.text(if of_columns(app) { "Žádný sloupec neodpovídá" } else { "Žádný příkaz neodpovídá" }, r, Font::Body, t.ink3, Align::Start);
        return;
    }
    for (k, r) in parts.rows.iter().enumerate() {
        let i = p.top + k;
        let Some(item) = p.shown.get(i).and_then(|&j| p.all.get(j)) else { break };
        let on = i == p.sel;
        if on {
            c.round(*r, t.round(6.0, 20.0), t.accent);
        } else if app.hover == Hit::Palette(k) {
            c.round(*r, t.round(6.0, 20.0), t.hover);
        }
        let (ink, ink2) = if on { (t.on_accent, t.on_accent) } else { (t.ink, t.ink3) };
        let mut text = r.inset(10.0, 0.0);
        if let Some(shown) = ticked(app, item) {
            crate::dups::tick_box(c, t, *r, shown, ink, t.accent, on);
            text = text.cut_left(24.0);
        }
        let kw = if item.keys.is_empty() { 0.0 } else { c.measure(item.keys, Font::Small) + 8.0 };
        c.text(&item.label, Rect::new(text.x, text.y, text.w - kw, text.h), Font::Body, ink, Align::Start);
        if kw > 0.0 {
            c.text(item.keys, text, Font::Small, ink2, Align::End);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::rank;

    #[test]
    fn a_command_is_found_by_its_other_name() {
        let mut app = crate::app::App::new(crate::app::Loc::Computer);
        let all = super::items(&app);
        app.palette = Some(super::Palette { shown: Vec::new(), sel: 0, top: 0, all });
        super::filter(&mut app, "obnovit");
        assert_eq!(super::rows(&app)[0], ("Aktualizovat".into(), true));
    }

    #[test]
    fn ranks_prefix_then_word_starts_then_contains() {
        let labels = ["Nová karta", "Nová složka", "Nová složka s výběrem", "Zobrazit jako seznam", "Přejít: Stažené soubory", "Řadit podle názvu"];
        assert_eq!(rank(&labels, "nova sl"), [1, 2]);
        assert_eq!(rank(&labels, "sloz"), [1, 2]);
        assert_eq!(rank(&labels, "stazene"), [4]);
        assert_eq!(rank(&labels, "radit"), [5]);
        assert_eq!(rank(&labels, "seznam"), [3]);
        assert_eq!(rank(&labels, "  ").len(), labels.len());
        assert!(rank(&labels, "xyz").is_empty());
        // "kar" starts a word of "Nová karta" only; "ova" only appears inside words.
        assert_eq!(rank(&labels, "kar"), [0]);
        assert_eq!(rank(&labels, "ova")[..2], [0, 1]);
    }
}
