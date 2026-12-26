//! The list's columns. A column and a sort key are one thing ([`SortKey`]): whatever can be shown
//! sorts, and the other way round. A tab's set is empty until the user changes it; the place's
//! own set applies then.
use crate::app::{App, Drag, Hit, Loc};
use crate::fsys::{self, Entry, SortKey as Col};
use crate::gfx::Font;
use crate::layout;
use crate::media::Prop;
use crate::props;
use crate::shell::*;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Columns with their widths, the name first. The name's 0 means the rest of the window.
pub type Set = Vec<(Col, f32)>;

const MIN_W: f32 = 48.0;
const MAX_W: f32 = 1200.0;
/// Room on each side of a header edge where it can be dragged.
const EDGE: f32 = 4.0;

struct Def {
    col: Col,
    /// In views.txt.
    id: &'static str,
    title: &'static str,
    /// In menus ("Řadit podle").
    menu: &'static str,
    w: f32,
}

const fn def(col: Col, id: &'static str, title: &'static str, menu: &'static str, w: f32) -> Def {
    Def { col, id, title, menu, w }
}

/// Menu order.
const DEFS: [Def; 21] = [
    def(Col::Name, "name", "Název", "Název", 0.0),
    def(Col::Ticked, "ticked", "Do koše", "Označení do koše", 76.0),
    def(Col::Modified, "modified", "Změněno", "Datum změny", 150.0),
    def(Col::Created, "created", "Vytvořeno", "Datum vytvoření", 150.0),
    def(Col::Share, "share", "Podíl", "Podíl", 150.0),
    def(Col::Size, "size", "Velikost", "Velikost", 92.0),
    def(Col::Kind, "kind", "Druh", "Druh", 150.0),
    def(Col::Ext, "ext", "Přípona", "Přípona", 84.0),
    def(Col::Tags, "tags", "Štítky", "Štítky", 96.0),
    def(Col::Location, "location", "Umístění", "Umístění", 220.0),
    def(Col::Advice, "advice", "Návrh", "Návrh", 190.0),
    def(Col::Opened, "opened", "Otevřeno", "Naposledy otevřeno", 150.0),
    def(Col::Free, "free", "Volné místo", "Volné místo", 110.0),
    def(Col::Media(Prop::Dimensions), "dimensions", "Rozměry", "Rozměry", 110.0),
    def(Col::Media(Prop::Taken), "taken", "Pořízeno", "Datum pořízení", 150.0),
    def(Col::Media(Prop::Length), "length", "Délka", "Délka", 80.0),
    def(Col::Media(Prop::Artist), "artist", "Interpret", "Interpret", 160.0),
    def(Col::Media(Prop::Album), "album", "Album", "Album", 160.0),
    def(Col::Media(Prop::Song), "song", "Skladba", "Název skladby", 180.0),
    def(Col::Media(Prop::Cloud), "cloud", "Stav dostupnosti", "Stav dostupnosti", 170.0),
    def(Col::Compare, "compare", "Porovnání", "Porovnání", 160.0),
];

fn def_of(col: Col) -> &'static Def {
    DEFS.iter().find(|d| d.col == col).unwrap_or(&DEFS[0])
}

pub fn id(col: Col) -> &'static str {
    match col {
        Col::Media(Prop::Win(i)) => props::id(i),
        _ => def_of(col).id,
    }
}

pub fn from_id(s: &str) -> Option<Col> {
    DEFS.iter().find(|d| d.id == s).map(|d| d.col).or_else(|| props::by_id(s).map(|i| Col::Media(Prop::Win(i))))
}

pub fn title(loc: &Loc, col: Col) -> &'static str {
    match col {
        // A drive's size is what it can hold.
        Col::Size if *loc == Loc::Computer => "Celková velikost",
        Col::Modified if in_bin(loc) => "Odstraněno",
        Col::Media(Prop::Win(i)) => props::title(i),
        _ => def_of(col).title,
    }
}

/// What lies in the Recycle Bin has the time it was deleted at instead of its last change.
fn in_bin(loc: &Loc) -> bool {
    matches!(loc, Loc::Shell { id, .. } if crate::shellns::is_recycle_bin(id))
}

pub fn menu_title(loc: &Loc, col: Col) -> &'static str {
    match col {
        Col::Size if *loc == Loc::Computer => "Celková velikost",
        Col::Modified if in_bin(loc) => "Datum odstranění",
        Col::Media(Prop::Win(i)) => props::title(i),
        _ => def_of(col).menu,
    }
}

/// Numbers stand at the right edge.
pub fn right_aligned(col: Col) -> bool {
    matches!(col, Col::Size | Col::Free | Col::Media(Prop::Length)) || matches!(col, Col::Media(Prop::Win(i)) if props::sort(i) == props::Sort::Number)
}

/// The direction a first click sorts in: dates and sizes newest and largest first.
pub fn natural_asc(col: Col) -> bool {
    !matches!(col, Col::Modified | Col::Created | Col::Size | Col::Share | Col::Opened | Col::Free) && !matches!(col, Col::Media(p) if crate::media::is_date(p))
}

/// The columns that mean something in this place, in menu order, then those the user took from the
/// list of all (Další…).
pub fn choices(app: &App) -> Vec<Col> {
    let t = app.tab();
    let more = t.cols.iter().map(|c| c.0).filter(|c| matches!(c, Col::Media(Prop::Cloud | Prop::Win(_))) && has_more(app));
    let listed = matches!(t.loc, Loc::Search { .. } | Loc::Recents | Loc::Tag(_) | Loc::Usage { files: true, .. } | Loc::Duplicates(_) | Loc::Shelf | Loc::Home) || has_origin(app);
    DEFS.iter()
        .map(|d| d.col)
        .filter(|c| match t.loc {
            Loc::Computer => matches!(c, Col::Name | Col::Kind | Col::Size | Col::Free),
            _ => match c {
                Col::Location => listed,
                Col::Opened => t.loc == Loc::Recents,
                Col::Ticked | Col::Advice => matches!(t.loc, Loc::Duplicates(_)),
                // Its drives.
                Col::Free => t.loc == Loc::Home,
                Col::Share => matches!(t.loc, Loc::Usage { files: false, .. }),
                // The index does not have it.
                Col::Created => !matches!(t.loc, Loc::Usage { .. }),
                // Comes and goes with the comparison.
                Col::Compare => false,
                Col::Media(Prop::Cloud) => false,
                // Items of a phone or the Recycle Bin are not files that could be read.
                Col::Media(_) => !matches!(t.loc, Loc::Shell { .. }),
                _ => true,
            },
        })
        .chain(more)
        .collect()
}

/// The list Další…: the title, what tells it from another of the same title, the column. Those shown
/// come first, then fm's own, then Windows'.
pub fn every(app: &App) -> Vec<(String, &'static str, Col)> {
    let mut v: Vec<Col> = shown(app).into_iter().map(|c| c.0).collect();
    let rest = choices(app).into_iter().chain([Col::Media(Prop::Cloud)]).chain(props::all().iter().map(|&i| Col::Media(Prop::Win(i))));
    for c in rest {
        if !v.contains(&c) {
            v.push(c);
        }
    }
    v.retain(|c| !matches!(c, Col::Name | Col::Ticked | Col::Compare));
    let titles: Vec<&str> = v.iter().map(|c| menu_title(&app.tab().loc, *c)).collect();
    let mut times: std::collections::HashMap<&str, u32> = Default::default();
    titles.iter().for_each(|t| *times.entry(t).or_default() += 1);
    v.iter().zip(&titles).map(|(c, t)| (t.to_string(), if times[t] > 1 && matches!(c, Col::Media(Prop::Win(_))) { id(*c) } else { "" }, *c)).collect()
}

/// Its items are files Windows can be asked about.
pub fn has_more(app: &App) -> bool {
    !matches!(app.tab().loc, Loc::Computer | Loc::Shell { .. })
}

/// An ordinary folder has no such column: sorted by it, all its files would be the same.
pub fn only_in_places(col: Col) -> bool {
    matches!(col, Col::Location | Col::Opened | Col::Ticked | Col::Advice | Col::Free | Col::Share | Col::Compare)
}

/// The Recycle Bin: its items say where they were deleted from.
fn has_origin(app: &App) -> bool {
    app.tab().entries.first().is_some_and(|e| e.origin.is_some())
}

/// The place's own columns.
fn defaults(app: &App) -> Set {
    let cols: &[Col] = match app.tab().loc {
        Loc::Computer => &[Col::Name, Col::Kind, Col::Size, Col::Free],
        Loc::Recents => &[Col::Name, Col::Location, Col::Opened, Col::Size, Col::Kind],
        Loc::Search { .. } | Loc::Tag(_) | Loc::Shelf | Loc::Home => &[Col::Name, Col::Location, Col::Modified, Col::Size, Col::Kind],
        Loc::Usage { files: false, .. } => &[Col::Name, Col::Share, Col::Size, Col::Modified],
        Loc::Usage { .. } => &[Col::Name, Col::Location, Col::Size, Col::Modified],
        Loc::Duplicates(_) => &[Col::Name, Col::Ticked, Col::Location, Col::Advice, Col::Modified, Col::Size],
        _ if has_origin(app) => &[Col::Name, Col::Location, Col::Modified, Col::Size, Col::Kind],
        _ => crate::media::columns_of(&app.tab().loc).unwrap_or(&[Col::Name, Col::Modified, Col::Size, Col::Kind]),
    };
    let mut v: Set = cols.iter().map(|&c| (c, width(app, c))).collect();
    if app.tab().compare.is_some() {
        // The marks stay in the narrowest window, where the name needs its room as well.
        v.insert(1, (Col::Compare, width(app, Col::Compare).min((app.lay.body.w * 0.42).max(MIN_W))));
    }
    v
}

fn width(app: &App, col: Col) -> f32 {
    // "Celková velikost" needs more room than "Velikost".
    match (col, &app.tab().loc) {
        (Col::Size, Loc::Computer) => 130.0,
        // "aspoň 999 GB".
        (Col::Size, Loc::Usage { .. }) => 110.0,
        (Col::Media(Prop::Win(i)), _) => match props::sort(i) {
            props::Sort::Text => 160.0,
            props::Sort::Date => 150.0,
            props::Sort::Number | props::Sort::Grade => 110.0,
        },
        _ => def_of(col).w,
    }
}

/// What the list shows now. The place's own set drops columns from the right in a narrow window
/// (Finder does the same); the user's own set stays whole and the list scrolls sideways.
pub fn shown(app: &App) -> Set {
    if !app.tab().cols.is_empty() {
        return app.tab().cols.clone();
    }
    let mut v = defaults(app);
    if matches!(app.tab().loc, Loc::Usage { .. }) {
        // The size stays the longest, then the share or the place, a little narrower if need be.
        const NAME: f32 = 130.0;
        let mut room = app.lay.body.w - 2.0 * layout::INSET - NAME;
        let mut full = false;
        for (col, least) in [(Col::Size, 0.0), (v[1].0, 90.0), (Col::Modified, f32::MAX)] {
            let Some(k) = v.iter().position(|c| c.0 == col) else { continue };
            full |= room < v[k].1.min(least);
            if full {
                v.remove(k);
            } else {
                v[k].1 = v[k].1.min(room.max(80.0));
                room -= v[k].1;
            }
        }
        // Less than an ordinary list leaves the name.
        if room + NAME < 160.0 {
            v[0].1 = room.max(0.0) + NAME;
        }
        return v;
    }
    if matches!(app.tab().loc, Loc::Duplicates(_)) {
        // The boxes stay the longest. The place tells the copies apart, so it takes what room there is.
        const NAME: f32 = 160.0;
        let mut room = app.lay.body.w - 2.0 * layout::INSET - NAME;
        let mut full = false;
        v.retain_mut(|(c, w)| {
            let least = if *c == Col::Location { 110.0 } else { *w };
            if matches!(c, Col::Name | Col::Ticked) {
                room -= if *c == Col::Ticked { *w } else { 0.0 };
                return true;
            }
            full |= room < least;
            *w = w.min(room.max(least));
            room -= if full { 0.0 } else { *w };
            !full
        });
        if room < 0.0
            && let Some(name) = v.iter_mut().find(|c| c.0 == Col::Name)
        {
            name.1 = (NAME + room).max(MIN_W);
        }
        return v;
    }
    // Of two items of one name only the place tells which is which: it stays, narrower if need be,
    // when nothing else does.
    if let Some(k) = v.iter().position(|c| c.0 == Col::Location).filter(|&k| app.lay.body.w - 260.0 < v[k].1) {
        const NAME: f32 = 190.0;
        let room = app.lay.body.w - 2.0 * layout::INSET;
        let w = (room - NAME).clamp(110.0, v[k].1);
        return vec![(Col::Name, (room - w).max(MIN_W)), (Col::Location, w)];
    }
    let mut budget = app.lay.body.w - 260.0;
    v.retain(|(c, w)| {
        if *c == Col::Name {
            return true;
        }
        budget -= w;
        budget >= 0.0 || *c == Col::Compare
    });
    v
}

/// Column rects on the screen: (column, x, width).
pub fn rects(app: &App) -> Vec<(Col, f32, f32)> {
    let b = app.lay.body;
    layout::columns(b.x - app.tab().scroll_x, b.w, &shown(app))
}

/// A header's place, for the keyboard's focus.
pub fn header_rect(app: &App, col: Col) -> Option<crate::geom::Rect> {
    let h = app.lay.header?;
    rects(app).into_iter().find(|c| c.0 == col).map(|(_, x, w)| crate::geom::Rect::new(x, h.y, w, h.h))
}

/// The list goes sideways as far as this header needs.
pub fn reveal(app: &mut App, col: Col) {
    let (b, Some(r)) = (app.lay.body, header_rect(app, col)) else { return };
    app.tab_mut().scroll_x += (r.r() - b.r()).max(0.0).min(r.x - b.x);
    app.clamp_scroll();
}

/// The user's set from now on, with every width as it is on the screen.
fn own(app: &mut App) -> &mut Set {
    let now: Set = rects(app).into_iter().map(|(c, _, w)| (c, w)).collect();
    let t = app.tab_mut();
    t.cols = now;
    &mut t.cols
}

// ---- cells ----------------------------------------------------------------------------------------------

/// The folder an item of a list from many places is in.
pub fn location(e: &Entry) -> String {
    e.origin.clone().unwrap_or_else(|| e.full.as_ref().and_then(|p| p.parent()).map(|p| crate::shell::plain(p).to_string_lossy().into_owned()).unwrap_or_default())
}

/// A cell's text; the name, the tags and what comes from inside the file are the list's own.
pub fn text(e: &Entry, col: Col) -> String {
    match col {
        Col::Name | Col::Tags | Col::Media(_) | Col::Share | Col::Compare | Col::Ticked | Col::Advice => String::new(),
        Col::Modified => fsys::format_date(e.modified),
        Col::Created => fsys::format_date(e.created),
        // Folders: their size from the index once it has reported it.
        Col::Size if !e.size_known() => "—".into(),
        Col::Size => fsys::format_size(e.size),
        Col::Kind => e.full.as_deref().filter(|_| e.is_dir).and_then(crate::facts::drive_kind).map_or_else(|| fsys::kind_name(e), str::to_string),
        Col::Ext => e.ext().to_lowercase(),
        Col::Location => location(e),
        Col::Opened => e.full.as_ref().map_or_else(String::new, |p| fsys::format_date(crate::facts::opened(p))),
        Col::Free => e.full.as_ref().and_then(|p| crate::facts::free(p)).map_or_else(|| "—".into(), fsys::format_size),
    }
}

// ---- the header with the mouse ---------------------------------------------------------------------------

pub fn hit(app: &App, x: f32) -> Hit {
    let cols = rects(app);
    // The edge belongs to the column on its left.
    if let Some((c, ..)) = cols.iter().rev().find(|(_, cx, cw)| (x - cx - cw).abs() <= EDGE) {
        return Hit::HeaderEdge(*c);
    }
    cols.iter().find(|(_, cx, cw)| x >= *cx && x < cx + cw).map_or(Hit::Empty, |&(c, cx, cw)| {
        if x >= cx + cw - crate::sieve::ARROW && crate::sieve::offered(app.tab(), c) { Hit::HeaderMenu(c) } else { Hit::Header(c) }
    })
}

pub fn press(app: &mut App, h: Hit, x: f32) {
    match h {
        Hit::HeaderEdge(col) => {
            let w = rects(app).iter().find(|c| c.0 == col).map_or(0.0, |c| c.2);
            app.drag = Drag::ColWidth { col, start_x: x, start_w: w, moved: false };
        }
        Hit::Header(col) => app.drag = Drag::ColMove { col, start_x: x, x, moved: false },
        _ => {}
    }
}

pub fn drag(app: &mut App, px: f32) {
    match &mut app.drag {
        Drag::ColWidth { col, start_x, start_w, moved } => {
            let (col, w) = (*col, (*start_w + px - *start_x).clamp(MIN_W, MAX_W).round());
            if !*moved && (px - *start_x).abs() < 1.0 {
                return;
            }
            // From the first move all widths are fixed: with the name filling the window, the
            // edge would run away from the pointer.
            if !std::mem::replace(moved, true) {
                own(app);
            }
            if let Some(c) = app.tab_mut().cols.iter_mut().find(|c| c.0 == col) {
                c.1 = w;
            }
            app.clamp_scroll();
        }
        Drag::ColMove { col, start_x, x, moved } => {
            // The name stays first.
            *moved |= (px - *start_x).abs() > 4.0 && *col != Col::Name;
            *x = px;
        }
        _ => return,
    }
    app.invalidate();
}

/// Where a dragged header would land: the index in the set, and its line's x.
fn landing(app: &App, x: f32) -> (usize, f32) {
    let cols = rects(app);
    let k = cols.iter().skip(1).take_while(|(_, cx, cw)| x > cx + cw / 2.0).count() + 1;
    (k, cols.get(k).map_or_else(|| cols.last().map_or(0.0, |c| c.1 + c.2), |c| c.1))
}

/// The dragged header and where it would go, for the painter.
pub fn moving(app: &App) -> Option<(Col, f32, f32)> {
    match app.drag {
        Drag::ColMove { col, start_x, x, moved: true } if !app.guest => {
            let from = rects(app).iter().find(|c| c.0 == col)?.1;
            Some((col, from + x - start_x, landing(app, x).1))
        }
        _ => None,
    }
}

/// The button is up. True when it was a drag, so the header is not clicked too.
pub fn release(app: &mut App, was: &Drag) -> bool {
    match *was {
        Drag::ColWidth { moved, .. } => {
            if moved {
                crate::viewstore::record(app);
            }
            true
        }
        Drag::ColMove { col, x, moved, .. } => {
            if moved {
                let (to, _) = landing(app, x);
                let set = keep_flexible(app);
                if let Some(from) = set.iter().position(|c| c.0 == col) {
                    let c = set.remove(from);
                    set.insert(if to > from { to - 1 } else { to }.clamp(1, set.len()), c);
                }
                crate::viewstore::record(app);
            }
            moved
        }
        _ => false,
    }
}

/// The user's set from now on, the name still filling the window if it does.
fn keep_flexible(app: &mut App) -> &mut Set {
    let now = shown(app);
    let t = app.tab_mut();
    t.cols = now;
    &mut t.cols
}

/// The width of a title with the marks beside it. At the right edge the one of a filter and the
/// arrow of the sorting stand side by side.
fn heading(app: &App, g: &crate::gfx::Gfx, col: Col) -> f32 {
    let both = right_aligned(col) && (crate::sieve::holds(app.tab(), col) || matches!(col, Col::Media(Prop::Win(_))));
    g.measure(title(&app.tab().loc, col), Font::Small) + if both { 48.0 } else { 34.0 }
}

/// The width a column needs for its title and what it shows. A big folder is measured around
/// what is on the screen: no one waits for 100 000 names.
fn fitting(app: &App, col: Col) -> f32 {
    let t = app.tab();
    let Some(g) = app.gfx() else { return width(app, col) };
    let head = heading(app, g, col) + if col == Col::Name { 28.0 } else { 0.0 };
    const MOST: usize = 1000;
    let from = app.visible_items().first().map_or(0, |&i| i).saturating_sub(MOST / 2).min(t.entries.len().saturating_sub(MOST));
    let dir = t.dir();
    let mut w = head;
    for (i, e) in t.entries.iter().enumerate().skip(from).take(MOST) {
        w = w.max(match col {
            Col::Name => {
                let tags = crate::tags::mask(&e.path_in(&dir)).count_ones() as f32;
                let mark = crate::cloudstate::width(crate::cloudstate::known(&e.path_in(&dir), e));
                g.measure(e.shown(app.prefs.show_ext), Font::Body) + 40.0 + crate::boxes::indent(app) + mark + if tags > 0.0 { 16.0 + 6.0 * tags } else { 0.0 }
            }
            Col::Tags => 24.0 + 6.0 * crate::tags::mask(&e.path_in(&dir)).count_ones() as f32,
            Col::Media(p) => g.measure(&crate::media::label(&e.path_in(&dir), e, p), Font::Body) + if right_aligned(col) { 30.0 } else { 20.0 },
            Col::Compare => crate::compare::width(t, e, |s, f| g.measure(s, f)) + 20.0,
            Col::Advice => g.measure(crate::dups::advice(t, i), Font::Body) + 20.0,
            _ => g.measure(&text(e, col), Font::Body) + if right_aligned(col) { 30.0 } else { 20.0 },
        });
    }
    w.ceil().clamp(MIN_W, MAX_W)
}

/// Double-click on an edge.
pub fn fit(app: &mut App, col: Col) {
    let w = fitting(app, col);
    if let Some(c) = own(app).iter_mut().find(|c| c.0 == col) {
        c.1 = w;
    }
    done(app);
}

fn done(app: &mut App) {
    app.clamp_scroll();
    crate::viewstore::record(app);
    app.invalidate();
}

/// Shows or hides a column. A new one goes where its place's menu order puts it, at the end when
/// the user has moved columns around.
pub fn toggle(app: &mut App, col: Col) {
    let mut w = width(app, col);
    if let (Col::Media(Prop::Win(_)), Some(g)) = (col, app.gfx()) {
        w = w.max(heading(app, g, col)).min(MAX_W);
    }
    let set = keep_flexible(app);
    match set.iter().position(|c| c.0 == col) {
        Some(k) => {
            set.remove(k);
        }
        None => set.push((col, w)),
    }
    let shown = set.iter().any(|c| c.0 == col);
    crate::sieve::headless(app);
    done(app);
    // Creation dates are not in the index; the search fetches them when they are shown.
    if shown && col == Col::Created && matches!(app.tab().loc, Loc::Search { .. }) {
        crate::search::run(app);
    }
}

/// The place's own columns again.
fn reset(app: &mut App) {
    app.tab_mut().cols.clear();
    crate::sieve::headless(app);
    done(app);
}

/// Right-click on the header.
pub fn menu(app: &mut App, over: Option<Col>, pt: POINT) {
    const FIT: u32 = 1;
    const FIT_ALL: u32 = 2;
    const RESET: u32 = 3;
    const FILTER: u32 = 4;
    const UNFILTER: u32 = 5;
    const MORE: u32 = 6;
    const COL0: u32 = 10;
    let cols = choices(app);
    let set = shown(app);
    let cmd = unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        if let Some(c) = over.filter(|c| crate::sieve::offered(app.tab(), *c)) {
            append(m, FILTER, "Filtrovat…\tŠipka dolů", crate::sieve::holds(app.tab(), c), true);
        }
        if crate::sieve::on(app.tab()) {
            append(m, UNFILTER, "Zrušit filtr\tEsc", false, true);
        }
        if GetMenuItemCount(Some(m)) > 0 {
            sep(m);
        }
        if over.is_some() {
            append(m, FIT, "Přizpůsobit šířku sloupce", false, true);
        }
        append(m, FIT_ALL, "Přizpůsobit šířku všech sloupců", false, true);
        sep(m);
        for (k, c) in cols.iter().enumerate() {
            if matches!(c, Col::Media(_)) && k > 0 && !matches!(cols[k - 1], Col::Media(_)) {
                sep(m);
            }
            append(m, COL0 + k as u32, menu_title(&app.tab().loc, *c), set.iter().any(|s| s.0 == *c), !matches!(c, Col::Name | Col::Ticked));
        }
        if has_more(app) {
            append(m, MORE, "Další…", false, true);
        }
        sep(m);
        append(m, RESET, "Výchozí sloupce", false, !app.tab().cols.is_empty());
        let cmd = track(app, m, pt);
        let _ = DestroyMenu(m);
        cmd
    };
    match cmd {
        FILTER => over.into_iter().for_each(|c| crate::sieve::open(app, c)),
        UNFILTER => crate::sieve::clear(app),
        MORE => crate::palette::columns(app),
        FIT => over.into_iter().for_each(|c| fit(app, c)),
        FIT_ALL => {
            let set = shown(app).iter().map(|c| (c.0, fitting(app, c.0))).collect();
            app.tab_mut().cols = set;
            done(app);
        }
        RESET => reset(app),
        c if c >= COL0 => cols.get((c - COL0) as usize).into_iter().for_each(|&c| toggle(app, c)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::View;
    use std::path::PathBuf;

    fn app_with(names: &[&str]) -> App {
        // The renderer (it measures the names) needs COM.
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        let mut app = App::new(Loc::Folder(PathBuf::from(r"Q:\sloupce")));
        app.offscreen = true;
        let t = app.tab_mut();
        t.entries = names.iter().map(|n| Entry { name: n.to_string(), is_dir: false, size: 5000, modified: 133_000_000_000_000_000, created: 0, attrs: 0, full: None, shell: None, origin: None, sized: false, label: None }).collect();
        t.icon_idx = vec![i32::MIN; names.len()];
        t.sel = crate::sel::Selection::new(names.len());
        (t.error, t.loading, t.view) = (None, false, View::List);
        app.relayout();
        app
    }

    fn edge(app: &App, col: Col) -> f32 {
        let c = rects(app).into_iter().find(|c| c.0 == col).unwrap();
        c.1 + c.2
    }

    #[test]
    fn an_edge_follows_the_pointer_and_the_list_scrolls_sideways() {
        let mut app = app_with(&["a.txt", "b.txt"]);
        let y = app.lay.header.unwrap().cy();
        let x = edge(&app, Col::Modified);
        assert_eq!(app.hit(x, y), Hit::HeaderEdge(Col::Modified));
        app.mouse_down(x, y, false, false);
        for step in [10.0, 200.0, 400.0f32] {
            app.mouse_move(x + step, y);
            assert_eq!(edge(&app, Col::Modified), x + step);
        }
        app.mouse_up(x + 400.0, y, false, false);
        assert!(app.tab().sort == Col::Name && app.tab().asc, "a drag is no click");
        assert!(crate::paint::list_width(&app) > app.lay.body.w + 300.0);
        app.tab_mut().scroll_x = f32::MAX;
        app.clamp_scroll();
        assert!((edge(&app, Col::Kind) + layout::INSET - app.lay.body.r()).abs() < 0.01, "the last column comes into view");
        // The keyboard on a header brings it into view, from either side.
        app.tab_mut().scroll_x = 0.0;
        for col in [Col::Kind, Col::Modified] {
            crate::focus::to(&mut app, Hit::Header(col));
            let (b, r) = (app.lay.body, header_rect(&app, col).unwrap());
            assert!(r.x >= b.x && r.r() <= b.r() + 0.01, "{col:?} {r:?}");
        }
        // Never narrower than a handle to pull it back by.
        app.tab_mut().cols.clear();
        app.clamp_scroll();
        let x = edge(&app, Col::Size);
        app.mouse_down(x, y, false, false);
        app.mouse_move(x - 900.0, y);
        app.mouse_up(x - 900.0, y, false, false);
        assert_eq!(app.tab().cols.iter().find(|c| c.0 == Col::Size).unwrap().1, MIN_W);
    }

    /// What hides rows has a header to say so, and a column without a filter goes quietly.
    #[test]
    fn a_column_that_goes_takes_its_filter_along_and_nothing_else() {
        let names: Vec<String> = (0..200).map(|i| format!("{i:03}.{}", if i % 2 == 0 { "txt" } else { "log" })).collect();
        let mut app = app_with(&names.iter().map(String::as_str).collect::<Vec<_>>());
        app.tab_mut().sel.select_only(0);
        app.tab_mut().scroll = 2000.0;
        toggle(&mut app, Col::Size);
        assert_eq!(app.tab().scroll, 2000.0, "the list stays where it is");
        let tick = |app: &mut App, c, v: &str| crate::sieve::set(app, c, vec![v.into()]);
        toggle(&mut app, Col::Ext);
        tick(&mut app, Col::Ext, "log");
        toggle(&mut app, Col::Ext);
        assert!(!crate::sieve::on(app.tab()) && app.tab().entries.len() == 200);
        toggle(&mut app, Col::Ext);
        tick(&mut app, Col::Ext, "log");
        tick(&mut app, Col::Name, "0–9");
        reset(&mut app);
        assert_eq!((crate::sieve::holds(app.tab(), Col::Ext), crate::sieve::holds(app.tab(), Col::Name), app.tab().entries.len()), (false, true, 200));
    }

    #[test]
    fn a_header_moves_and_a_click_sorts() {
        let mut app = app_with(&["a.txt", "b.txt"]);
        let y = app.lay.header.unwrap().cy();
        let mid = |app: &App, c: Col| rects(app).iter().find(|x| x.0 == c).map(|x| x.1 + x.2 / 2.0).unwrap();
        let order = |app: &App| shown(app).iter().map(|c| c.0).collect::<Vec<_>>();
        let (from, to) = (mid(&app, Col::Kind), mid(&app, Col::Modified) - 10.0);
        app.mouse_down(from, y, false, false);
        app.mouse_move(from - 2.0, y);
        assert!(moving(&app).is_none());
        app.mouse_move(to, y);
        assert!(moving(&app).is_some());
        app.mouse_up(to, y, false, false);
        assert_eq!(order(&app), [Col::Name, Col::Kind, Col::Modified, Col::Size]);
        assert_eq!(app.tab().sort, Col::Name);
        assert_eq!(app.tab().cols[0].1, 0.0, "the name still fills the window");
        // The name stays first, and nothing goes before it.
        let (from, to) = (mid(&app, Col::Name), mid(&app, Col::Size));
        app.mouse_down(from, y, false, false);
        app.mouse_move(to, y);
        app.mouse_up(to, y, false, false);
        let from = mid(&app, Col::Size);
        app.mouse_down(from, y, false, false);
        app.mouse_move(app.lay.body.x + 5.0, y);
        app.mouse_up(app.lay.body.x + 5.0, y, false, false);
        assert_eq!(order(&app), [Col::Name, Col::Size, Col::Kind, Col::Modified]);
        let x = mid(&app, Col::Size);
        for asc in [false, true, false] {
            app.mouse_down(x, y, false, false);
            app.mouse_up(x, y, false, false);
            assert_eq!((app.tab().sort, app.tab().asc), (Col::Size, asc));
        }
    }

    /// Search results and the other lists from many places, down to the narrowest pane.
    #[test]
    fn the_place_stays_in_a_narrow_window() {
        let mut app = app_with(&["a.txt", "a.txt"]);
        let mut cols = |loc: Loc, w: f32| {
            app.tab_mut().loc = loc;
            app.lay.body.w = w;
            let r = rects(&app);
            assert!(r.last().map(|c| c.1 + c.2 - app.lay.body.x).unwrap() <= w - layout::INSET + 0.01, "{w}: nothing to scroll sideways to");
            r.into_iter().map(|c| (c.0, c.2)).collect::<Vec<_>>()
        };
        let search = || Loc::Search { text: "a".into(), scope: None };
        for loc in [search, || Loc::Shelf] {
            assert_eq!(cols(loc(), 480.0)[1], (Col::Location, 220.0));
            for w in [479.0, 404.0, 316.0, 260.0] {
                let v = cols(loc(), w);
                assert_eq!(v.iter().map(|c| c.0).collect::<Vec<_>>(), [Col::Name, Col::Location], "{w}");
                assert!(v[0].1 >= 130.0 && v[1].1 >= 110.0, "{w}: {v:?}");
            }
            assert!(cols(loc(), 640.0).len() == 3 && cols(loc(), 900.0).len() == 5, "with room for them the others are there");
        }
        // A folder has no such column.
        assert_eq!(cols(Loc::Folder(PathBuf::from(r"Q:\sloupce")), 400.0).len(), 1);
    }

    #[test]
    fn fitting_shows_the_whole_name_and_columns_come_and_go() {
        let long = "Velmi dlouhý název souboru, který se do sloupce jen tak nevejde, protože je opravdu dlouhý a pokračuje dál a dál.txt";
        let mut app = app_with(&["a.txt", long]);
        fit(&mut app, Col::Name);
        let w = app.tab().cols[0].1;
        let text = app.gfx().unwrap().measure(long, Font::Body);
        assert!(w >= text + 36.0 && w < text + 60.0, "{w} for {text}");
        toggle(&mut app, Col::Created);
        assert_eq!(shown(&app).last().unwrap().0, Col::Created);
        toggle(&mut app, Col::Modified);
        assert!(!shown(&app).iter().any(|c| c.0 == Col::Modified));
        let all = choices(&app);
        assert!(all.contains(&Col::Ext) && !all.contains(&Col::Location) && !all.contains(&Col::Free));
        // (The state of sync waits in the list Další….)
        assert!(DEFS.iter().filter(|d| d.id != "cloud").all(|d| all.contains(&d.col) != only_in_places(d.col)));
        for c in all.into_iter().filter(|c| *c != Col::Name) {
            assert_eq!(from_id(id(c)), Some(c));
        }
    }

    /// Další…: Enter shows and hides, the list stays; the look of the folder keeps the column.
    #[test]
    fn a_column_from_the_list_of_all() {
        let mut app = app_with(&["a.txt", "b.txt"]);
        let author = from_id("System.Author").unwrap();
        assert!(!choices(&app).contains(&author) && right_aligned(from_id("System.Music.TrackNumber").unwrap()));
        let every = every(&app);
        assert_eq!(every[..3].iter().map(|e| e.2).collect::<Vec<_>>(), [Col::Modified, Col::Size, Col::Kind], "those shown come first");
        for c in [author, Col::Ext, Col::Media(Prop::Cloud)] {
            assert_eq!(every.iter().filter(|e| e.2 == c).count(), 1, "{c:?}");
        }
        crate::palette::columns(&mut app);
        let name = title(&app.tab().loc, author);
        crate::palette::filter(&mut app, name);
        assert_eq!(crate::palette::rows(&app)[0], (name.into(), true));
        crate::palette::run(&mut app, None);
        assert_eq!(crate::palette::rows(&app)[0], (format!("{name}, zobrazeno"), true));
        assert!(shown(&app).last().unwrap().0 == author && choices(&app).last() == Some(&author));
        let look = crate::viewstore::Look::of(app.tab());
        assert_eq!(crate::viewstore::Look::read(&look.write()), Some(look));
        crate::palette::run(&mut app, Some(0));
        assert!(!shown(&app).iter().any(|c| c.0 == author) && !choices(&app).contains(&author));
        crate::palette::close(&mut app);
        // A place of things that are not files has no such columns.
        app.tab_mut().loc = Loc::Computer;
        assert!(!has_more(&app));
    }
}
