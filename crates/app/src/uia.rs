//! UI Automation: screen readers (Narrator, NVDA, JAWS) and automation tools see the window as
//! a toolbar of buttons, the sidebar's places, tabs, column headers, the list of items with its
//! group headers, the preview pane with what it shows of a file, the path and the status bar, with names, selection and the
//! actions Open / Select / Scroll / Fold. With two panes each has its own list, headers, path
//! and status bar, and the line between them is a separator that can be set. Short messages are announced as notifications. What a
//! folded group holds is not in the tree, as it is not on the screen.
//!
//! Providers keep only the window handle and an identity (an item's path, a sidebar row's
//! label), and resolve it against the live App on every call: a provider a client still holds
//! after the list changed finds its item again or reports "not available"; after the window is
//! gone it always does. Calls arrive on the UI thread (COM threading, STA) and may arrive while
//! the thread pumps inside a menu or a drag, so they only read; anything that changes state is
//! posted to the window (WM_APP_UIA) and done there.
// UIA constants are named like the SDK (UIA_NamePropertyId) and used as match patterns.
#![allow(non_upper_case_globals)]
use crate::app::{App, Focus, Hit};
use crate::fsys;
use crate::geom::Rect;
use crate::panes::{self, Look};
use crate::placebar::Above;
use crate::preview::{Part, Value};
use crate::quicklook::uia as parts;
use crate::sidebar::Row;
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::c_void,
    path::{Path, PathBuf},
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, WPARAM},
    Graphics::Gdi::{ClientToScreen, ScreenToClient},
    System::{
        Com::SAFEARRAY,
        Ole::{SafeArrayCreateVector, SafeArrayPutElement},
        Variant::{VARIANT, VT_I4, VT_UNKNOWN},
    },
    UI::{Accessibility::*, Input::KeyboardAndMouse::SetFocus, WindowsAndMessaging::{GUI_INMENUMODE, GUITHREADINFO, GetGUIThreadInfo, PostMessageW}},
};
use windows_core::{BOOL, BSTR, Error, HRESULT, IUnknown, Interface, Result, implement};

/// UI Automation request for the window's own tree (lParam of WM_GETOBJECT).
pub const ROOT_OBJECT_ID: i32 = UiaRootObjectId;

pub(crate) fn gone() -> Error {
    Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32))
}

pub(crate) fn not_now() -> Error {
    Error::from_hresult(HRESULT(UIA_E_INVALIDOPERATION as i32))
}

/// "Nothing here": S_OK with a null result (an end of navigation, an unsupported pattern).
pub(crate) fn none<T>() -> Result<T> {
    Err(Error::empty())
}

fn app_at(hwnd: isize) -> Result<&'static mut App> {
    let p = crate::win::app_of(HWND(hwnd as *mut c_void));
    if p.is_null() {
        return Err(gone());
    }
    let app = unsafe { &mut *p };
    // Nothing pumps messages while the other pane is read, so no call should ever come then.
    if app.guest { Err(not_now()) } else { Ok(app) }
}

/// The toolbar's targets; those a narrow window folds away are not there.
const BUTTONS: &[Hit] = &[Hit::SidebarBtn, Hit::Back, Hit::Fwd, Hit::Up, Hit::View(0), Hit::View(1), Hit::View(2), Hit::View(3), Hit::ViewMenu, Hit::More, Hit::Search];

#[derive(Clone, Debug, PartialEq)]
enum Kind {
    Toolbar,
    /// Anything that is clicked in one of the bars (`controls`).
    Button(Hit),
    Tabs,
    Scope,
    Headers,
    Path,
    Sidebar,
    /// A sidebar row: index (a hint) and its place (the identity; labels repeat).
    Place(usize, String),
    /// The item list of the current place.
    Content,
    /// An item: index (a hint) and its path (the identity).
    Item(usize, PathBuf),
    /// The header above a group of items: index and its label.
    Group(usize, String),
    /// The preview pane (facts about the selected item), and what it shows of the file: a part and
    /// the reading of the file it belongs to (link 3 of the next file is another one).
    Pane,
    Part(Part, u64),
    Status,
    /// The line between two panes.
    Divider,
    /// The list under a text field.
    Suggest,
    /// The command palette, the batch rename, the resize and the merge sheet, all over the window.
    Palette,
    Batch,
    Resize,
    Merge,
    /// The settings sheet over the window, and an element of it (settings::elements code).
    Settings,
    Setting(u16),
    /// A picker's bottom bar; its buttons are `Button(Hit::Pick(_))`.
    PickBar,
    /// The panel of running file operations, and one of them (its number).
    Progress,
    Op(u64),
    /// The bar of the shelf; what is in it are `Button(Hit::Shelf(_))`.
    Shelf,
}

/// What each of two panes has for itself. All else belongs to the window and speaks of the pane in use.
fn paned(k: &Kind) -> bool {
    match k {
        Kind::Button(h) => paned(&bar_of(*h)),
        k => matches!(k, Kind::Scope | Kind::Headers | Kind::Content | Kind::Item(..) | Kind::Group(..) | Kind::Path | Kind::Status),
    }
}

// ---- resolving identities against the live window ------------------------------------------------------

fn place_label(row: &Row) -> Option<String> {
    match row {
        Row::Item { label, .. } => Some(label.clone()),
        Row::Tag(i) => Some(crate::theme::TAGS[*i].1.to_string()),
        Row::Note { text, .. } => Some(text.to_string()),
        Row::Divider | Row::Spacer => None,
    }
}

/// A sidebar row's identity: where it goes (two favourites can both be called "src"), and in the
/// folder tree the place it grows from (the same folder can be under two).
fn place_key(row: &Row) -> Option<String> {
    match row {
        Row::Item { loc, twig: crate::tree::Twig { root: Some(root), .. }, .. } => Some(format!("{loc:?} {root:?}")),
        Row::Item { loc, .. } => Some(format!("{loc:?}")),
        Row::Tag(i) => Some(format!("Tag({i})")),
        Row::Note { dir, depth, .. } => Some(format!("Note({dir:?} {depth})")),
        Row::Divider | Row::Spacer => None,
    }
}

fn place(app: &App, k: usize) -> Kind {
    Kind::Place(k, app.side_rows.get(k).and_then(place_key).unwrap_or_default())
}

fn place_index(app: &App, hint: usize, key: &str) -> Option<usize> {
    if !app.sidebar_on {
        return None;
    }
    let is = |k: usize| app.side_rows.get(k).and_then(place_key).as_deref() == Some(key);
    if is(hint) { Some(hint) } else { (0..app.side_rows.len()).find(|&k| is(k)) }
}

fn places(app: &App) -> Vec<usize> {
    if !app.sidebar_on {
        return Vec::new();
    }
    (0..app.side_rows.len()).filter(|&k| !matches!(app.side_rows[k], Row::Divider | Row::Spacer) && !crate::tree::folded(&app.side_rows[k])).collect()
}

fn item_index(app: &App, hint: usize, path: &Path) -> Option<usize> {
    let t = app.tab();
    let dir = t.dir();
    let is = |i: usize| {
        t.entries.get(i).is_some_and(|e| match &e.full {
            Some(f) => f == path,
            None => path.parent() == Some(dir.as_path()) && path.file_name().is_some_and(|n| n == e.name.as_str()),
        })
    };
    if is(hint) { Some(hint) } else { (0..t.entries.len()).find(|&i| is(i)) }
}

/// `i` is not inside a folded group.
fn open(app: &App, i: usize) -> bool {
    app.geo().open_item(i, true) == Some(i)
}

fn item(app: &App, i: usize) -> Kind {
    Kind::Item(i, app.tab().path_of(i))
}

/// Everything right under the window, each with whether it is the right pane's.
fn top_level(app: &App) -> Vec<(Kind, bool)> {
    // The sheet is modal: what it covers is out of reach for a reader too.
    if app.settings.is_some() {
        return vec![(Kind::Settings, false)];
    }
    if app.palette.is_some() {
        return vec![(Kind::Palette, false)];
    }
    if app.batch.is_some() {
        return vec![(Kind::Batch, false)];
    }
    if app.resize.is_some() {
        return vec![(Kind::Resize, false)];
    }
    if app.merge.is_some() {
        return vec![(Kind::Merge, false)];
    }
    let mut v = vec![(Kind::Toolbar, false)];
    let there = [(app.suggest.is_some(), Kind::Suggest), (app.sidebar_on, Kind::Sidebar), (app.lay.tabs.is_some(), Kind::Tabs)];
    v.extend(there.into_iter().filter(|t| t.0).map(|t| (t.1, false)));
    let both = panes::both(app);
    for right in [false, true] {
        let Some(k) = panes::half(app, right) else { continue };
        let l = panes::lay(app, k);
        let there = [
            (l.scope.is_some(), Kind::Scope),
            (l.header.is_some(), Kind::Headers),
            (true, Kind::Content),
            (app.lay.preview.is_some() && right == both, Kind::Pane),
            (true, Kind::Path),
            (true, Kind::Status),
            (both && !right, Kind::Divider),
        ];
        v.extend(there.into_iter().filter(|t| t.0).map(|t| (t.1, right)));
    }
    if app.pick.is_some() {
        v.push((Kind::PickBar, false));
    }
    if app.progress_open {
        v.push((Kind::Progress, false));
    }
    if app.lay.shelf.is_some() {
        v.push((Kind::Shelf, false));
    }
    v
}

/// The panel in reading order: each operation, then its buttons.
fn operations(app: &App) -> Vec<Kind> {
    let rows = crate::progress::view::shown_rows(app);
    rows.iter().flat_map(|(_, r)| std::iter::once(Kind::Op(r.id)).chain(r.buttons.iter().map(|d| Kind::Button(Hit::ProgressBtn(r.id, *d))))).collect()
}

fn operation(app: &App, id: u64) -> Option<(Rect, crate::progress::Row)> {
    crate::progress::view::shown_rows(app).into_iter().find(|r| r.1.id == id)
}

/// What the bar `k` holds, in reading order.
fn controls(app: &App, k: &Kind) -> Vec<Hit> {
    match k {
        // The open search field is a window of its own.
        Kind::Toolbar => BUTTONS.iter().copied().filter(|&h| crate::focus::rect(app, h).is_some() && !(h == Hit::Search && crate::win::search_active(app))).collect(),
        Kind::Tabs if app.lay.tabs.is_some() => crate::panes::starts(&app.tabs).map(Hit::Tab).chain(crate::tabs::list_rect(app).map(|_| Hit::TabList)).chain([Hit::NewTab]).collect(),
        Kind::Scope if app.lay.scope.is_some() => (0..).take_while(|&k| pill(app, k).is_some()).map(Hit::Scope).collect(),
        Kind::Headers if app.lay.header.is_some() => crate::boxes::head(app).map(|_| Hit::CheckAll).into_iter().chain(crate::columns::rects(app).iter().map(|c| Hit::Header(c.0))).chain(crate::sieve::stops(app)).collect(),
        // So is the address being edited.
        Kind::Path if crate::win::path_editing(app) => Vec::new(),
        Kind::Path => {
            let n = crate::paint::crumb_layout(app).len();
            // Each folder, then the button with its subfolders; the last one's are the list itself.
            let more = crate::paint::path_more(app).map(|_| Hit::PathMore);
            more.into_iter().chain((0..n).flat_map(|k| [Hit::Crumb(k), Hit::CrumbMenu(k)]).take((n * 2).saturating_sub(1))).chain([Hit::PathBar]).collect()
        }
        Kind::Suggest => (0..crate::suggest::labels(app).len()).map(Hit::Suggest).collect(),
        Kind::Status => {
            let b = crate::paint::bar_slots(app);
            let there = [(crate::sieve::pill(app).is_some(), Hit::SieveOff), (b.strip.w > 0.0, Hit::Progress), (b.slider.w > 0.0, Hit::IconSlider), (b.close.w > 0.0, Hit::PaneClose(app.tab().right as usize))];
            there.into_iter().filter(|p| p.0).map(|p| p.1).collect()
        }
        Kind::Progress => crate::progress::view::controls(app),
        Kind::PickBar => crate::pick::buttons(app).into_iter().map(Hit::Pick).collect(),
        Kind::Shelf => crate::shelfbar::parts(app).into_iter().map(|p| Hit::Shelf(p.0)).collect(),
        Kind::Palette => (0..crate::palette::rows(app).len()).map(Hit::Palette).collect(),
        Kind::Batch => crate::batch::controls(app).into_iter().map(|c| Hit::Batch(c.0)).collect(),
        Kind::Resize => crate::resize::controls(app).into_iter().map(|c| Hit::Resize(c.0)).collect(),
        Kind::Merge => crate::actions::merge::controls(app).into_iter().map(|c| Hit::Merge(c.code)).collect(),
        _ => Vec::new(),
    }
}

/// What the preview pane holds.
fn shown_parts(app: &App) -> Vec<Kind> {
    if app.lay.preview.is_none() {
        return Vec::new();
    }
    app.pane.all().into_iter().map(|p| part(app, p.0)).collect()
}

fn part(app: &App, p: Part) -> Kind {
    Kind::Part(p, if matches!(p, Part::Link(_)) { app.pane.stamp() } else { 0 })
}

fn bar_of(h: Hit) -> Kind {
    match h {
        Hit::Tab(_) | Hit::NewTab | Hit::TabList => Kind::Tabs,
        Hit::Suggest(_) => Kind::Suggest,
        Hit::Scope(_) => Kind::Scope,
        Hit::Header(_) | Hit::CheckAll | Hit::Sieve(_) => Kind::Headers,
        Hit::Crumb(_) | Hit::CrumbMenu(_) | Hit::PathMore | Hit::PathBar => Kind::Path,
        Hit::IconSlider | Hit::Progress | Hit::PaneClose(_) | Hit::SieveOff => Kind::Status,
        Hit::ProgressBtn(..) => Kind::Progress,
        Hit::Pick(_) => Kind::PickBar,
        Hit::Shelf(_) => Kind::Shelf,
        Hit::Palette(_) => Kind::Palette,
        Hit::Batch(_) => Kind::Batch,
        Hit::Resize(_) => Kind::Resize,
        Hit::Merge(_) => Kind::Merge,
        _ => Kind::Toolbar,
    }
}

fn group(app: &App, g: usize) -> Option<Kind> {
    app.shown_groups().get(g).map(|x| Kind::Group(g, x.label.clone()))
}

/// The last thing of group `g`: its last item, or its header when it is folded.
fn group_end(app: &App, g: usize) -> Option<Kind> {
    let x = app.shown_groups().get(g)?;
    if x.closed || x.len == 0 { group(app, g) } else { Some(item(app, x.start + x.len - 1)) }
}

/// Pill or button `k` of the bar over the list: its name, whether it is the picked one of a set,
/// and whether it can be used.
fn pill(app: &App, k: usize) -> Option<(String, Option<bool>, bool)> {
    use crate::search::Pill;
    match crate::placebar::above(app)? {
        Above::Search => crate::search::pills(app).into_iter().nth(k).filter(|p| p.0 != Pill::Rest || k < app.scope_rects.borrow().len()).map(|(p, name, on)| match p {
            Pill::Filter => (name, None, true),
            Pill::Rest => (crate::search::elsewhere::left_out(app.tab()).filter(|_| name == crate::search::elsewhere::READ).map_or(name.clone(), |s| format!("{name}. {s}")), None, true),
            _ => (format!("Hledat: {name}"), Some(on), true),
        }),
        Above::Place => crate::placebar::labels(app).get(k).map(|b| (b.0.to_string(), None, b.1)),
        Above::Compare => crate::compare::labels(app).into_iter().nth(k).map(|b| (b.0, None, b.1)),
        Above::Duplicates => crate::dups::labels(app).into_iter().nth(k).map(|b| (b.0, None, b.1)),
        Above::Usage => crate::usage::labels(app).get(k).filter(|_| k < app.scope_rects.borrow().len()).map(|p| (p.0.to_string(), p.1, true)),
    }
}

fn setting(app: &App, code: u16) -> Option<(String, crate::settings::Role, Rect)> {
    crate::settings::elements(app).into_iter().find(|e| e.0 == code).map(|e| (e.1, e.2, e.3))
}

/// The element still exists; an item or place may have moved (its index is refreshed).
fn resolve(app: &App, k: &Kind) -> Option<Kind> {
    match k {
        Kind::Place(hint, key) => place_index(app, *hint, key).map(|i| Kind::Place(i, key.clone())),
        Kind::Item(hint, path) => item_index(app, *hint, path).filter(|&i| open(app, i)).map(|i| Kind::Item(i, path.clone())),
        Kind::Sidebar if !app.sidebar_on => None,
        Kind::PickBar if app.pick.is_none() => None,
        Kind::Progress if !app.progress_open => None,
        Kind::Shelf if app.lay.shelf.is_none() => None,
        Kind::Op(id) => operation(app, *id).map(|_| k.clone()),
        Kind::Part(..) => shown_parts(app).contains(k).then(|| k.clone()),
        Kind::Settings if app.settings.is_none() => None,
        Kind::Setting(c) => setting(app, *c).map(|_| Kind::Setting(*c)),
        Kind::Palette if app.palette.is_none() => None,
        Kind::Batch if app.batch.is_none() => None,
        Kind::Resize if app.resize.is_none() => None,
        Kind::Merge if app.merge.is_none() => None,
        Kind::Pane if app.lay.preview.is_none() => None,
        Kind::Suggest if app.suggest.is_none() => None,
        Kind::Tabs if app.lay.tabs.is_none() => None,
        Kind::Divider if app.lay.divider.is_none() => None,
        Kind::Scope if app.lay.scope.is_none() => None,
        Kind::Headers if app.lay.header.is_none() => None,
        Kind::Group(hint, label) => {
            let g = app.shown_groups();
            let is = |i: usize| g.get(i).is_some_and(|x| x.label == *label);
            if is(*hint) { group(app, *hint) } else { (0..g.len()).find(|&i| is(i)).and_then(|i| group(app, i)) }
        }
        Kind::Button(h) => controls(app, &bar_of(*h)).contains(h).then(|| k.clone()),
        other => Some(other.clone()),
    }
}

fn first_child(app: &App, k: &Kind, last: bool) -> Option<Kind> {
    match k {
        Kind::Sidebar => {
            let p = places(app);
            let k = if last { p.last() } else { p.first() };
            k.map(|&k| place(app, k))
        }
        Kind::Content => {
            let (n, g) = (app.tab().entries.len(), app.shown_groups().len());
            match g {
                0 => (n > 0).then(|| item(app, if last { n - 1 } else { 0 })),
                _ if last => group_end(app, g - 1),
                _ => group(app, 0),
            }
        }
        Kind::Settings => {
            let e = crate::settings::elements(app);
            if last { e.last() } else { e.first() }.map(|e| Kind::Setting(e.0))
        }
        Kind::Progress | Kind::Pane => {
            let v = if *k == Kind::Pane { shown_parts(app) } else { operations(app) };
            if last { v.last() } else { v.first() }.cloned()
        }
        bar => {
            let c = controls(app, bar);
            if last { c.last() } else { c.first() }.map(|&h| Kind::Button(h))
        }
    }
}

fn sibling(app: &App, k: &Kind, next: bool) -> Option<Kind> {
    let step = |i: usize, n: usize| if next { (i + 1 < n).then(|| i + 1) } else { i.checked_sub(1) };
    match k {
        Kind::Op(_) | Kind::Button(Hit::ProgressBtn(..)) | Kind::Part(..) => {
            let v = if let Kind::Part(..) = k { shown_parts(app) } else { operations(app) };
            let at = v.iter().position(|x| x == k)?;
            step(at, v.len()).map(|j| v[j].clone())
        }
        Kind::Button(h) => {
            let c = controls(app, &bar_of(*h));
            let i = c.iter().position(|b| b == h)?;
            step(i, c.len()).map(|j| Kind::Button(c[j]))
        }
        Kind::Group(g, _) => {
            let x = app.shown_groups().get(*g)?;
            match next {
                true if x.closed || x.len == 0 => group(app, g + 1),
                true => Some(item(app, x.start)),
                false => g.checked_sub(1).and_then(|g| group_end(app, g)),
            }
        }
        Kind::Place(i, _) => {
            let p = places(app);
            let at = p.iter().position(|x| x == i)?;
            step(at, p.len()).map(|j| place(app, p[j]))
        }
        Kind::Setting(c) => {
            let e = crate::settings::elements(app);
            let at = e.iter().position(|x| x.0 == *c)?;
            step(at, e.len()).map(|j| Kind::Setting(e[j].0))
        }
        Kind::Item(i, _) => {
            // A group's header stands between the last item of one group and the first of the next.
            let g = app.geo().group_of(*i);
            match app.shown_groups().get(g) {
                Some(x) if next && i + 1 == x.start + x.len => group(app, g + 1),
                Some(x) if !next && *i == x.start => group(app, g),
                _ => step(*i, app.tab().entries.len()).map(|j| item(app, j)),
            }
        }
        _ => None, // `beside`
    }
}

/// The next or previous one of `k` in the right (or the left, or the only) pane.
fn beside(app: &App, k: &Kind, right: bool, next: bool) -> Option<(Kind, bool)> {
    if parent(k).is_some() {
        return sibling(app, k, next).map(|k| (k, right));
    }
    let v = top_level(app);
    // What belongs to the window has no side of its own.
    let at = v.iter().position(|x| x.0 == *k && (x.1 == right || !paned(k)))?;
    v.get(if next { at + 1 } else { at.checked_sub(1)? }).cloned()
}

fn parent(k: &Kind) -> Option<Kind> {
    match k {
        Kind::Button(h) => Some(bar_of(*h)),
        Kind::Place(..) => Some(Kind::Sidebar),
        Kind::Item(..) | Kind::Group(..) => Some(Kind::Content),
        Kind::Setting(_) => Some(Kind::Settings),
        Kind::Op(_) => Some(Kind::Progress),
        Kind::Part(..) => Some(Kind::Pane),
        _ => None, // the root
    }
}

pub fn button_name(app: &App, h: Hit) -> String {
    match h {
        Hit::SidebarBtn if app.sidebar_on => "Skrýt postranní panel",
        Hit::SidebarBtn => "Zobrazit postranní panel",
        Hit::Back => "Zpět",
        Hit::Fwd => "Vpřed",
        Hit::Up => "Nahoru",
        Hit::View(0) => "Ikony",
        Hit::View(1) => "Seznam",
        Hit::View(2) => "Sloupce",
        Hit::View(3) => "Galerie",
        Hit::ViewMenu => "Zobrazení a řazení",
        Hit::Search => "Hledat",
        Hit::NewTab => "Nová karta",
        Hit::TabList => "Seznam karet",
        Hit::PathBar => "Upravit cestu",
        Hit::Sieve(k) => return crate::sieve::rows(app).get(k).map_or_else(|| "Zrušit filtr sloupce".into(), |r| format!("{}, {}", r.label, r.n)),
        Hit::SieveOff => return format!("Zrušit filtr, {}", crate::paint::status_text(app, app.cur)),
        Hit::IconSlider => "Velikost ikon",
        Hit::PaneClose(_) => "Zavřít panel",
        Hit::Pick(k) => return crate::pick::button_name(app, k),
        Hit::Shelf(p) => crate::shelfbar::label(p),
        Hit::CheckAll => "Vybrat vše",
        Hit::Progress => return format!("Průběh operací: {}", crate::progress::strip().map(|s| s.text).unwrap_or_default()),
        // Which operation: "Zrušit" alone says little to who does not see the row.
        Hit::ProgressBtn(id, what) => return format!("{}: {}", what.label(), operation(app, id).map(|r| r.1.title).unwrap_or_default()),
        Hit::Tab(i) => return crate::panes::title(&app.tabs, i),
        Hit::Scope(k) => return pill(app, k).map(|p| p.0).unwrap_or_default(),
        Hit::Suggest(k) => return crate::suggest::labels(app).into_iter().nth(k).map(|r| r.0).unwrap_or_default(),
        Hit::Header(c) => {
            let title = crate::columns::title(&app.tab().loc, c);
            let title = if crate::sieve::holds(app.tab(), c) { format!("{title}, filtrováno") } else { title.to_string() };
            return match crate::paint::sorted_by(app, c) {
                Some(asc) => format!("{title}, seřazeno {}", if asc { "vzestupně" } else { "sestupně" }),
                None => title,
            };
        }
        Hit::Crumb(k) => return crate::paint::crumb_layout(app).into_iter().nth(k).map(|c| c.2).unwrap_or_default(),
        Hit::CrumbMenu(k) => return crate::paint::crumb_layout(app).get(k).map(|c| format!("Podsložky: {}", c.2)).unwrap_or_default(),
        Hit::PathMore => crate::tooltip::PATH_MORE,
        Hit::Palette(k) => return crate::palette::rows(app).into_iter().nth(k).map(|r| r.0).unwrap_or_default(),
        Hit::Batch(_) | Hit::Resize(_) => return sheet_control(app, h).map(|c| c.1.to_string()).unwrap_or_default(),
        Hit::Merge(c) => return crate::actions::merge::control(app, c).map(|c| c.name).unwrap_or_default(),
        _ => "Další akce",
    }
    .to_string()
}

fn sheet_control(app: &App, h: Hit) -> Option<(u8, &'static str, Rect, Option<bool>)> {
    let (all, code) = match h {
        Hit::Batch(c) => (crate::batch::controls(app), c),
        Hit::Resize(c) => (crate::resize::controls(app), c),
        _ => return None,
    };
    all.into_iter().find(|c| c.0 == code)
}

/// One of a set (views, tabs, search places): whether it is the picked one.
fn button_picked(app: &App, h: Hit) -> Option<bool> {
    match h {
        Hit::View(v) => Some(app.tab().view as usize == v),
        Hit::Tab(i) => Some(i == crate::panes::start(&app.tabs, app.cur)),
        Hit::Scope(k) => pill(app, k)?.1,
        Hit::Suggest(k) => crate::suggest::labels(app).get(k).map(|r| r.1),
        Hit::Palette(k) => crate::palette::rows(app).get(k).map(|r| r.1),
        Hit::Batch(_) | Hit::Resize(_) => sheet_control(app, h).and_then(|c| c.3),
        Hit::Merge(c) => crate::actions::merge::control(app, c)?.picked,
        _ => None,
    }
}

fn button_type(app: &App, h: Hit) -> UIA_CONTROLTYPE_ID {
    match h {
        Hit::Tab(_) => UIA_TabItemControlTypeId,
        Hit::Header(_) => UIA_HeaderItemControlTypeId,
        Hit::CheckAll => UIA_CheckBoxControlTypeId,
        Hit::Sieve(k) if k < crate::sieve::rows(app).len() => UIA_CheckBoxControlTypeId,
        Hit::Palette(_) | Hit::Suggest(_) | Hit::Merge(crate::actions::merge::C_ROW..) => UIA_ListItemControlTypeId,
        Hit::IconSlider => UIA_SliderControlTypeId,
        _ if button_picked(app, h).is_some() => UIA_RadioButtonControlTypeId,
        _ => UIA_ButtonControlTypeId,
    }
}

fn button_enabled(app: &App, h: Hit) -> bool {
    match h {
        Hit::Back => app.tab().hist.can_back(),
        Hit::Fwd => app.tab().hist.can_forward(),
        Hit::Up => app.can_up(),
        Hit::Pick(k) => crate::pick::button_enabled(app, k),
        Hit::Shelf(p) => crate::shelfbar::enabled(app, p),
        Hit::Scope(k) => pill(app, k).is_some_and(|p| p.2),
        Hit::Merge(c) => crate::actions::merge::control(app, c).is_some_and(|c| c.on),
        Hit::Sieve(k) => k < crate::sieve::rows(app).len() || crate::sieve::menu(app).is_some_and(|m| crate::sieve::holds(app.tab(), m.col)),
        _ => true,
    }
}

fn rect_of(app: &App, k: &Kind) -> Rect {
    let l = &app.lay;
    match k {
        Kind::Toolbar => l.toolbar,
        Kind::Button(h) => match h {
            Hit::NewTab => l.tabs.map_or(Rect::default(), |r| crate::tabs::rects(app, r).1),
            Hit::TabList => crate::tabs::list_rect(app).unwrap_or_default(),
            Hit::PathBar => crate::paint::path_rest(app),
            Hit::Suggest(k) => crate::suggest::rects(app).and_then(|r| r.1.get(*k).copied()).unwrap_or_default(),
            Hit::CrumbMenu(k) => crate::paint::crumb_rect(app, *k).map(crate::paint::chevron_rect).unwrap_or_default(),
            Hit::IconSlider => crate::paint::bar_slots(app).slider,
            Hit::PaneClose(_) => crate::paint::close_rect(app),
            Hit::Palette(k) => crate::palette::parts(app).rows.get(*k).copied().unwrap_or_default(),
            Hit::Batch(_) | Hit::Resize(_) => sheet_control(app, *h).map(|c| c.2).unwrap_or_default(),
            Hit::Merge(c) => crate::actions::merge::control(app, *c).map(|c| c.at).unwrap_or_default(),
            h => crate::focus::rect(app, *h).unwrap_or_default(),
        },
        Kind::Sidebar => l.sidebar,
        Kind::Place(i, _) => crate::paint::side_row_rect(app, *i),
        Kind::Content => l.body,
        Kind::Item(i, _) => app.item_rect(*i),
        Kind::Group(g, _) => app.group_header_rect(*g),
        Kind::Tabs => l.tabs.unwrap_or_default(),
        Kind::Scope => l.scope.unwrap_or_default(),
        Kind::Headers => l.header.unwrap_or_default(),
        Kind::Pane => l.preview.unwrap_or_default(),
        Kind::Part(p, _) => app.pane.all().into_iter().find(|x| x.0 == *p).map(|x| x.1).unwrap_or_default(),
        Kind::Path => {
            let end = crate::paint::path_rest(app).r();
            Rect::new(l.status.x, l.status.y, end - l.status.x, l.status.h)
        }
        Kind::Palette => crate::palette::parts(app).card,
        Kind::Batch => crate::batch::parts(app).sheet,
        Kind::Resize => crate::resize::parts(app).sheet,
        Kind::Merge => crate::actions::merge::parts(app).sheet,
        Kind::Status => l.status,
        Kind::Divider => l.divider.unwrap_or_default(),
        Kind::Settings => crate::settings::card(app),
        Kind::Setting(c) => setting(app, *c).map_or(Rect::default(), |e| e.2),
        Kind::PickBar => l.pick.unwrap_or_default(),
        Kind::Shelf => l.shelf.unwrap_or_default(),
        Kind::Suggest => crate::suggest::rects(app).map(|r| r.0).unwrap_or_default(),
        Kind::Progress => crate::progress::view::panel_rect(app).unwrap_or_default(),
        Kind::Op(id) => operation(app, *id).map(|r| r.0).unwrap_or_default(),
    }
}

pub(crate) fn screen_rect(hwnd: HWND, s: f32, r: Rect) -> UiaRect {
    let mut p = POINT { x: (r.x * s).round() as i32, y: (r.y * s).round() as i32 };
    unsafe {
        let _ = ClientToScreen(hwnd, &mut p);
    }
    UiaRect { left: p.x as f64, top: p.y as f64, width: (r.w * s).max(0.0) as f64, height: (r.h * s).max(0.0) as f64 }
}

/// The part of `r` inside `clip` (items scrolled partly out of the list).
fn clipped(r: Rect, clip: Rect) -> Rect {
    let (x0, y0) = (r.x.max(clip.x), r.y.max(clip.y));
    let (x1, y1) = (r.r().min(clip.r()), r.b().min(clip.b()));
    Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

fn offscreen(app: &App, k: &Kind) -> bool {
    match k {
        Kind::Item(..) | Kind::Group(..) => !rect_of(app, k).intersects(&app.lay.body),
        Kind::Place(..) => !rect_of(app, k).intersects(&app.lay.sidebar),
        Kind::Button(Hit::Tab(_)) => !rect_of(app, k).intersects(&app.lay.tabs.unwrap_or_default()),
        Kind::Button(Hit::Header(_)) => !rect_of(app, k).intersects(&app.lay.header.unwrap_or_default()),
        Kind::Button(Hit::Sieve(k)) => !crate::sieve::seen(app, *k),
        Kind::Button(_) => rect_of(app, k).w <= 0.0,
        _ => false,
    }
}

/// The element with keyboard focus inside the window (None: an edit field or nothing).
fn focused(app: &App) -> Option<Kind> {
    if app.settings.is_some() {
        return crate::settings::focused(app).map(Kind::Setting);
    }
    if app.batch.is_some() {
        return crate::batch::focused(app).map(|c| Kind::Button(Hit::Batch(c)));
    }
    if app.resize.is_some() {
        return crate::resize::focused(app).map(|c| Kind::Button(Hit::Resize(c)));
    }
    if app.merge.is_some() {
        return crate::actions::merge::focused(app).map(|c| Kind::Button(Hit::Merge(c)));
    }
    match app.focus {
        Focus::Content => match app.tab().sel.focus.filter(|&f| f < app.tab().entries.len()) {
            Some(f) => Some(item(app, f)),
            None => Some(Kind::Content),
        },
        Focus::Bar(Hit::SideRow(k)) => app.side_rows.get(k).and_then(place_key).map(|key| Kind::Place(k, key)),
        Focus::Bar(Hit::PaneResize) => app.lay.divider.map(|_| Kind::Divider),
        Focus::Bar(Hit::Preview(p)) => Some(part(app, p)).filter(|k| shown_parts(app).contains(k)),
        Focus::Bar(h @ Hit::Progress) => crate::focus::rect(app, h).map(|_| Kind::Button(h)),
        Focus::Bar(h) => controls(app, &bar_of(h)).contains(&h).then_some(Kind::Button(h)),
        Focus::Search => None,
    }
}

/// The same with the half it is in: the strip of file operations is always in the right one.
fn focus_at(app: &App) -> Option<(Kind, bool)> {
    focused(app).map(|k| {
        let right = panes::is_right(app) || k == Kind::Button(Hit::Progress) && panes::both(app);
        (k, right)
    })
}

/// The folder tree's part of a place: its level and its chevron. None for a note in the tree,
/// which only says something.
fn twig(app: &App, k: usize) -> Option<crate::tree::Twig> {
    match app.side_rows.get(k)? {
        Row::Item { twig, .. } => Some(twig.clone()),
        Row::Note { .. } => None,
        _ => Some(Default::default()),
    }
}

fn place_selected(app: &App, k: usize) -> bool {
    match app.side_rows.get(k) {
        Some(Row::Item { loc, .. }) => app.tab().loc.shows(loc),
        Some(Row::Tag(i)) => app.tab().loc == crate::app::Loc::Tag(*i),
        _ => false,
    }
}

/// One number more for what is in the right one of two panes.
fn runtime_id(k: &Kind, right: bool) -> Vec<i32> {
    let hash = |s: &str| {
        // FNV-1a folded to 31 bits: stable for the same path within a session.
        let mut h: u32 = 0x811c9dc5;
        for b in s.bytes() {
            h = (h ^ b as u32).wrapping_mul(0x01000193);
        }
        (h & 0x7fff_ffff) as i32
    };
    let (tag, id) = match k {
        Kind::Toolbar => (1, 0),
        Kind::Button(h) => (2, hash(&format!("{h:?}"))),
        Kind::Tabs => (12, 0),
        Kind::Scope => (13, 0),
        Kind::Headers => (14, 0),
        Kind::Path => (15, 0),
        Kind::Group(_, label) => (16, hash(label)),
        Kind::Pane => (17, 0),
        Kind::Palette => (18, 0),
        Kind::Batch => (19, 0),
        Kind::Resize => (27, 0),
        Kind::Merge => (28, 0),
        Kind::Suggest => (20, 0),
        Kind::Sidebar => (3, 0),
        Kind::Place(_, key) => (4, hash(key)),
        Kind::Content => (5, 0),
        Kind::Item(_, p) => (6, hash(&p.to_string_lossy())),
        Kind::Status => (7, 0),
        Kind::Divider => (21, 0),
        Kind::PickBar => (9, 0),
        Kind::Settings => (10, 0),
        Kind::Setting(c) => (11, *c as i32),
        Kind::Progress => (22, 0),
        Kind::Op(id) => (23, *id as i32),
        Kind::Part(p, of) => (24 + parts::id(*p)[0], parts::id(*p)[1] ^ (*of as i32) << 16),
        Kind::Shelf => (26, 0),
    };
    let mut v = vec![UiaAppendRuntimeId as i32, tag, id];
    // What is the window's is one element, whichever pane it was reached from.
    v.extend((right && paned(k)).then_some(1));
    v
}

pub(crate) fn int_array(v: &[i32]) -> *mut SAFEARRAY {
    unsafe {
        let sa = SafeArrayCreateVector(VT_I4, 0, v.len() as u32);
        if !sa.is_null() {
            for (i, x) in v.iter().enumerate() {
                let at = i as i32;
                let _ = SafeArrayPutElement(sa, &at, (x as *const i32).cast());
            }
        }
        sa
    }
}

fn provider_array(v: &[IRawElementProviderSimple]) -> *mut SAFEARRAY {
    unsafe {
        let sa = SafeArrayCreateVector(VT_UNKNOWN, 0, v.len() as u32);
        if !sa.is_null() {
            for (i, p) in v.iter().enumerate() {
                let at = i as i32;
                // The array takes its own reference.
                let _ = SafeArrayPutElement(sa, &at, p.as_raw());
            }
        }
        sa
    }
}

// ---- providers ----------------------------------------------------------------------------------------------

#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IRawElementProviderFragmentRoot)]
struct Root {
    hwnd: isize,
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    ISelectionProvider,
    ISelectionItemProvider,
    IInvokeProvider,
    IToggleProvider,
    IRangeValueProvider,
    IValueProvider,
    IExpandCollapseProvider,
    IScrollProvider,
    IScrollItemProvider
)]
struct Node {
    hwnd: isize,
    kind: Kind,
    /// Of the right one of two panes.
    right: bool,
}

fn node(hwnd: isize, kind: Kind, right: bool) -> Node {
    let right = right && paned(&kind);
    Node { hwnd, kind, right }
}

fn root(hwnd: isize) -> IRawElementProviderSimple {
    Root { hwnd }.into()
}

fn fragment(hwnd: isize, k: Option<(Kind, bool)>) -> Result<IRawElementProviderFragment> {
    match k {
        Some((k, right)) => Ok(node(hwnd, k, right).into()),
        None => none(),
    }
}

pub(crate) const OPTIONS: ProviderOptions = ProviderOptions(ProviderOptions_ServerSideProvider.0 | ProviderOptions_UseComThreading.0);

impl IRawElementProviderSimple_Impl for Root_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(OPTIONS)
    }
    fn GetPatternProvider(&self, _: UIA_PATTERN_ID) -> Result<IUnknown> {
        none()
    }
    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> { crate::health::guard(|| {
        // The window's own name and type come from the host (its title, "okno").
        Ok(match id {
            UIA_ProviderDescriptionPropertyId => VARIANT::from("fm"),
            UIA_ProcessIdPropertyId => VARIANT::from(std::process::id() as i32),
            _ => VARIANT::default(),
        })
    }) }
    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> { crate::health::guard(|| {
        unsafe { UiaHostProviderFromHwnd(HWND(self.hwnd as *mut c_void)) }
    }) }
}

impl IRawElementProviderFragment_Impl for Root_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> { crate::health::guard(|| {
        let app = app_at(self.hwnd)?;
        let v = top_level(app);
        match direction {
            NavigateDirection_FirstChild => fragment(self.hwnd, v.first().cloned()),
            NavigateDirection_LastChild => fragment(self.hwnd, v.last().cloned()),
            _ => none(), // parent and siblings: the host window's
        }
    }) }
    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut()) // the host window's
    }
    fn BoundingRectangle(&self) -> Result<UiaRect> {
        Ok(UiaRect::default()) // the host window's
    }
    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn SetFocus(&self) -> Result<()> {
        Ok(())
    }
    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> { crate::health::guard(|| {
        Ok(Root { hwnd: self.hwnd }.into())
    }) }
}

impl IRawElementProviderFragmentRoot_Impl for Root_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> { crate::health::guard(|| {
        let app = app_at(self.hwnd)?;
        let mut p = POINT { x: x as i32, y: y as i32 };
        unsafe {
            let _ = ScreenToClient(app.hwnd, &mut p);
        }
        let (cx, cy) = (p.x as f32 / app.scale, p.y as f32 / app.scale);
        let k = panes::at(app, cx, cy);
        let look = panes::look(app, k);
        let app = &*look;
        let l = &app.lay;
        let k = match app.hit(cx, cy) {
            // The other pane's as well: only the pane itself was entered.
            h @ Hit::PaneClose(k) => return fragment(self.hwnd, Some((Kind::Button(h), k == 1 && panes::both(app)))),
            h @ Hit::Progress => return fragment(self.hwnd, Some((Kind::Button(h), panes::both(app)))),
            Hit::PaneResize => Some(Kind::Divider),
            Hit::Preview(p) => Some(part(app, p)),
            Hit::Settings(c) => Some(if setting(app, c).is_some() { Kind::Setting(c) } else { Kind::Settings }),
            Hit::Row(i) => Some(item(app, i)),
            Hit::SideRow(k) => app.side_rows.get(k).and_then(place_key).map(|key| Kind::Place(k, key)),
            Hit::Group(g) | Hit::GroupFold(g) => group(app, g),
            Hit::TabClose(i) => Some(Kind::Button(Hit::Tab(i))),
            Hit::PaletteCard => Some(Kind::Palette),
            Hit::ProgressCard => {
                let rows = crate::progress::view::shown_rows(app);
                Some(rows.iter().find(|r| r.0.contains(cx, cy)).map_or(Kind::Progress, |r| Kind::Op(r.1.id)))
            }
            Hit::HeaderMenu(c) => Some(Kind::Button(Hit::Header(c))),
            Hit::PathBar if !crate::paint::path_rest(app).contains(cx, cy) => Some(Kind::Status),
            h if controls(app, &bar_of(h)).contains(&h) => Some(Kind::Button(h)),
            _ if app.batch.is_some() => Some(Kind::Batch),
            _ if app.resize.is_some() => Some(Kind::Resize),
            _ if app.merge.is_some() => Some(Kind::Merge),
            _ if app.palette.is_some() => Some(Kind::Palette),
            _ if l.pick.is_some_and(|r| r.contains(cx, cy)) => Some(Kind::PickBar),
            _ if l.preview.is_some_and(|r| r.contains(cx, cy)) => Some(Kind::Pane),
            _ if l.body.contains(cx, cy) => Some(Kind::Content),
            _ if app.sidebar_on && l.sidebar.contains(cx, cy) => Some(Kind::Sidebar),
            _ if l.toolbar.contains(cx, cy) => Some(Kind::Toolbar),
            _ if l.status.contains(cx, cy) => Some(Kind::Status),
            _ => None,
        };
        fragment(self.hwnd, k.map(|k| (k, panes::is_right(app))))
    }) }
    fn GetFocus(&self) -> Result<IRawElementProviderFragment> { crate::health::guard(|| {
        let app = app_at(self.hwnd)?;
        fragment(self.hwnd, focus_at(app))
    }) }
}

impl Node_Impl {
    /// The live element, or "not available" when it is gone. The app is the one its pane sees and
    /// must be bound to a name: the pane is given back when it is dropped.
    fn live(&self) -> Result<(Look, Kind)> {
        let app = app_at(self.hwnd)?;
        let pane = if paned(&self.kind) { panes::half(app, self.right).ok_or_else(gone)? } else { app.cur };
        let look = panes::look(app, pane);
        let k = resolve(&look, &self.kind).ok_or_else(gone)?;
        Ok((look, k))
    }
    fn simple(&self, k: Kind) -> IRawElementProviderSimple {
        node(self.hwnd, k, self.right).into()
    }
    /// How far an arrow moves a slider; `other` the icon size.
    fn step(&self, other: f64) -> Result<f64> {
        let (look, k) = self.live()?;
        Ok(match k {
            Kind::Divider => 5.0,
            Kind::Part(p, _) => parts::range(&look.pane, p).unwrap_or_default().2,
            _ => other,
        })
    }
    fn percent(&self, vertical: bool) -> Result<f64> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        let app = &*look;
        Ok(scroll_bar(app, &k, vertical).map_or(UIA_ScrollPatternNoScroll, |b| (b.pos / b.max() * 100.0).clamp(0.0, 100.0) as f64))
    }) }
    fn view_size(&self, vertical: bool) -> Result<f64> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        let app = &*look;
        Ok(scroll_bar(app, &k, vertical).map_or(100.0, |b| (b.view / b.len * 100.0) as f64))
    }) }
}

impl IRawElementProviderSimple_Impl for Node_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(OPTIONS)
    }
    fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> Result<IUnknown> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        let app = &*look;
        let has = match k {
            Kind::Setting(c) => {
                use crate::settings::Role;
                match setting(app, c).map(|e| e.1) {
                    Some(Role::Radio(_)) => [UIA_SelectionItemPatternId, UIA_InvokePatternId].contains(&pattern),
                    Some(Role::Check(_)) => pattern == UIA_TogglePatternId,
                    Some(Role::Button) => pattern == UIA_InvokePatternId,
                    _ => false,
                }
            }
            Kind::Content | Kind::Sidebar if pattern == UIA_ScrollPatternId => scroll_bar(app, &k, true).or(scroll_bar(app, &k, false)).is_some(),
            Kind::Pane => pattern == UIA_ScrollPatternId && scroll_bar(app, &k, true).is_some(),
            Kind::Content | Kind::Sidebar | Kind::Tabs => pattern == UIA_SelectionPatternId,
            Kind::Group(..) => [UIA_ExpandCollapsePatternId, UIA_ScrollItemPatternId].contains(&pattern),
            Kind::Item(i, _) if pattern == UIA_TogglePatternId => crate::dups::ticked(app.tab(), i).is_some() || crate::boxes::on(app),
            Kind::Button(Hit::CheckAll) => pattern == UIA_TogglePatternId,
            Kind::Button(Hit::Sieve(k)) if k < crate::sieve::rows(app).len() => pattern == UIA_TogglePatternId,
            Kind::Button(Hit::Header(c)) if pattern == UIA_ExpandCollapsePatternId => crate::sieve::offered(app.tab(), c),
            Kind::Item(..) => [UIA_SelectionItemPatternId, UIA_InvokePatternId, UIA_ScrollItemPatternId].contains(&pattern),
            Kind::Place(i, _) => twig(app, i).is_some_and(|t| {
                [UIA_SelectionItemPatternId, UIA_InvokePatternId, UIA_ScrollItemPatternId].contains(&pattern) || pattern == UIA_ExpandCollapsePatternId && t.open.is_some()
            }),
            Kind::Button(Hit::IconSlider) | Kind::Divider => pattern == UIA_RangeValuePatternId,
            Kind::Button(Hit::Progress) => [UIA_InvokePatternId, UIA_ExpandCollapsePatternId].contains(&pattern),
            Kind::Part(p, _) => parts::has(&app.pane, p, pattern),
            Kind::Op(id) => pattern == UIA_RangeValuePatternId && operation(app, id).is_some_and(|r| r.1.part.is_some()),
            Kind::Button(h) => pattern == UIA_InvokePatternId || pattern == UIA_SelectionItemPatternId && button_picked(app, h).is_some(),
            _ => false,
        };
        if has { Ok(node(self.hwnd, k, self.right).into()) } else { none() }
    }) }
    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        let app = &*look;
        let control = |c: UIA_CONTROLTYPE_ID| VARIANT::from(c.0);
        let v = match (&k, id) {
            (_, UIA_ProviderDescriptionPropertyId) => VARIANT::from("fm"),
            // Windows 11 24H2 says 0 for it by itself.
            (_, UIA_ProcessIdPropertyId) => VARIANT::from(std::process::id() as i32),
            (_, UIA_IsEnabledPropertyId) => VARIANT::from(match k {
                Kind::Button(h) => button_enabled(app, h),
                _ => true,
            }),
            (_, UIA_IsOffscreenPropertyId) => VARIANT::from(offscreen(app, &k)),
            (Kind::Part(p, _), UIA_IsKeyboardFocusablePropertyId) => VARIANT::from(crate::focus::reaches(app, Hit::Preview(*p))),
            (Kind::Part(..), UIA_HasKeyboardFocusPropertyId) => VARIANT::from(has_focus(app) && focused(app).as_ref() == Some(&k)),
            (Kind::Part(p, _), id) => parts::property(&app.pane, *p, id),
            (Kind::Settings, UIA_ControlTypePropertyId) => control(UIA_GroupControlTypeId),
            (Kind::Settings, UIA_NamePropertyId) => VARIANT::from("Nastavení"),
            (Kind::Setting(c), UIA_ControlTypePropertyId) => {
                use crate::settings::Role;
                control(match setting(app, *c).map(|e| e.1) {
                    Some(Role::Radio(_)) => UIA_RadioButtonControlTypeId,
                    Some(Role::Check(_)) => UIA_CheckBoxControlTypeId,
                    Some(Role::Button) => UIA_ButtonControlTypeId,
                    _ => UIA_TextControlTypeId,
                })
            }
            (Kind::Setting(c), UIA_NamePropertyId) => VARIANT::from(setting(app, *c).map(|e| e.0).unwrap_or_default().as_str()),
            (Kind::Setting(_), UIA_IsKeyboardFocusablePropertyId) => VARIANT::from(true),
            (Kind::Setting(_), UIA_HasKeyboardFocusPropertyId) => VARIANT::from(has_focus(app) && focused(app).as_ref() == Some(&k)),
            (Kind::Toolbar, UIA_ControlTypePropertyId) => control(UIA_ToolBarControlTypeId),
            (Kind::Toolbar, UIA_NamePropertyId) => VARIANT::from("Panel nástrojů"),
            (Kind::PickBar, UIA_ControlTypePropertyId) => control(UIA_ToolBarControlTypeId),
            (Kind::PickBar, UIA_NamePropertyId) => VARIANT::from("Výběr souboru"),
            (Kind::Progress, UIA_ControlTypePropertyId) => control(UIA_GroupControlTypeId),
            (Kind::Progress, UIA_NamePropertyId) => VARIANT::from("Průběh operací"),
            (Kind::Shelf, UIA_ControlTypePropertyId) => control(UIA_GroupControlTypeId),
            (Kind::Shelf, UIA_NamePropertyId) => VARIANT::from(crate::shelfbar::full_text().as_str()),
            (Kind::Op(_), UIA_ControlTypePropertyId) => control(UIA_ProgressBarControlTypeId),
            (Kind::Op(n), UIA_NamePropertyId) => VARIANT::from(operation(app, *n).map(|r| format!("{} {}", r.1.title, r.1.place)).unwrap_or_default().trim_end()),
            (Kind::Op(n), UIA_HelpTextPropertyId) => VARIANT::from(operation(app, *n).map(|r| r.1.detail).unwrap_or_default().as_str()),
            (Kind::Button(h), UIA_ControlTypePropertyId) => control(button_type(app, *h)),
            (Kind::Button(h), UIA_NamePropertyId) => VARIANT::from(button_name(app, *h).as_str()),
            // "2 z 3" is the reader's own wording.
            (Kind::Button(Hit::Tab(i)), UIA_PositionInSetPropertyId) => VARIANT::from(crate::panes::slot(&app.tabs, *i) as i32 + 1),
            (Kind::Button(Hit::Tab(_)), UIA_SizeOfSetPropertyId) => VARIANT::from(crate::panes::count(&app.tabs) as i32),
            (Kind::Tabs, UIA_ControlTypePropertyId) => control(UIA_TabControlTypeId),
            (Kind::Tabs, UIA_NamePropertyId) => VARIANT::from("Karty"),
            (Kind::Scope, UIA_ControlTypePropertyId) => control(UIA_GroupControlTypeId),
            (Kind::Scope, UIA_NamePropertyId) if app.tab().compare.is_some() => VARIANT::from(format!("Porovnání: {}", crate::compare::text(app)).as_str()),
            (Kind::Scope, UIA_NamePropertyId) => VARIANT::from(match crate::placebar::above(app) {
                // What was not searched, how far that is and what could not be read.
                Some(Above::Search) => crate::search::elsewhere::status(app.tab()).map_or("Kde hledat".into(), |s| format!("Kde hledat. {s}")),
                Some(Above::Usage) => "Co zabírá místo".into(),
                Some(Above::Duplicates) => "Duplicity".into(),
                Some(Above::Place | Above::Compare) | None => "Místo".to_string(),
            }.as_str()),
            (Kind::Headers, UIA_ControlTypePropertyId) => control(UIA_HeaderControlTypeId),
            (Kind::Headers, UIA_NamePropertyId) => VARIANT::from("Záhlaví sloupců"),
            (Kind::Path, UIA_ControlTypePropertyId) => control(UIA_ToolBarControlTypeId),
            (Kind::Path, UIA_NamePropertyId) => VARIANT::from("Cesta"),
            (Kind::Palette, UIA_ControlTypePropertyId) => control(UIA_ListControlTypeId),
            (Kind::Palette, UIA_NamePropertyId) => VARIANT::from(if crate::palette::of_columns(app) { "Sloupce" } else { "Příkazy" }),
            (Kind::Batch, UIA_ControlTypePropertyId) => control(UIA_GroupControlTypeId),
            (Kind::Batch, UIA_NamePropertyId) => VARIANT::from("Hromadné přejmenování"),
            (Kind::Resize, UIA_ControlTypePropertyId) => control(UIA_GroupControlTypeId),
            (Kind::Resize, UIA_NamePropertyId) => VARIANT::from(app.resize.as_ref().map(|r| r.title()).unwrap_or_default().as_str()),
            (Kind::Merge, UIA_HelpTextPropertyId) => VARIANT::from(app.merge.as_ref().map(|m| m.line()).unwrap_or_default().as_str()),
            (Kind::Resize, UIA_HelpTextPropertyId) => VARIANT::from(app.resize.as_ref().map(|r| r.line()).unwrap_or_default().as_str()),
            (Kind::Merge, UIA_ControlTypePropertyId) => control(UIA_GroupControlTypeId),
            (Kind::Merge, UIA_NamePropertyId) => VARIANT::from(app.merge.as_ref().map(|m| m.title()).unwrap_or_default().as_str()),
            (Kind::Group(..), UIA_ControlTypePropertyId) => control(UIA_GroupControlTypeId),
            (Kind::Group(g, label), UIA_NamePropertyId) => {
                VARIANT::from(format!("{label}, {}", fsys::format_count(app.shown_groups()[*g].len)).as_str())
            }
            (Kind::Pane, UIA_ControlTypePropertyId) => control(UIA_PaneControlTypeId),
            (Kind::Pane, UIA_NamePropertyId) => VARIANT::from(pane_text(app).as_str()),
            (Kind::Suggest, UIA_ControlTypePropertyId) => control(UIA_ListControlTypeId),
            (Kind::Suggest, UIA_NamePropertyId) => VARIANT::from("Návrhy"),
            (Kind::Button(h), UIA_IsKeyboardFocusablePropertyId) => VARIANT::from(matches!(h, Hit::Batch(_) | Hit::Resize(_) | Hit::Merge(_)) || crate::focus::reaches(app, *h)),
            (Kind::Divider, UIA_ControlTypePropertyId) => control(UIA_SeparatorControlTypeId),
            (Kind::Divider, UIA_NamePropertyId) => VARIANT::from("Hranice panelů"),
            (Kind::Divider, UIA_IsKeyboardFocusablePropertyId) => VARIANT::from(true),
            // It has the keyboard also while its pane is not the one in use.
            (Kind::Button(Hit::Progress), UIA_HasKeyboardFocusPropertyId) => VARIANT::from(in_window(app) && app.focus == Focus::Bar(Hit::Progress)),
            (Kind::Place(i, _), UIA_IsKeyboardFocusablePropertyId) => VARIANT::from(twig(app, *i).is_some()),
            (Kind::Button(_) | Kind::Place(..) | Kind::Divider, UIA_HasKeyboardFocusPropertyId) => VARIANT::from(has_focus(app) && focused(app).as_ref() == Some(&k)),
            (Kind::Sidebar, UIA_ControlTypePropertyId) => control(if app.prefs.side_tree { UIA_TreeControlTypeId } else { UIA_ListControlTypeId }),
            (Kind::Sidebar, UIA_NamePropertyId) => VARIANT::from("Postranní panel"),
            (Kind::Place(i, _), UIA_ControlTypePropertyId) => control(match twig(app, *i) {
                None => UIA_TextControlTypeId,
                _ if app.prefs.side_tree => UIA_TreeItemControlTypeId,
                _ => UIA_ListItemControlTypeId,
            }),
            // The rows are one flat list; how deep each is tells its level.
            (Kind::Place(i, _), UIA_LevelPropertyId) if app.prefs.side_tree => twig(app, *i).map_or_else(VARIANT::default, |t| VARIANT::from(t.depth as i32 + 1)),
            (Kind::Place(i, _), UIA_NamePropertyId) => VARIANT::from(app.side_rows.get(*i).and_then(place_label).unwrap_or_default().as_str()),
            (Kind::Content, UIA_ControlTypePropertyId) => control(UIA_ListControlTypeId),
            (Kind::Content, UIA_NamePropertyId) => VARIANT::from(list_name(app).as_str()),
            (Kind::Content, UIA_IsKeyboardFocusablePropertyId) => VARIANT::from(true),
            (Kind::Content, UIA_HasKeyboardFocusPropertyId) => VARIANT::from(has_focus(app) && focused(app) == Some(Kind::Content)),
            (Kind::Item(..), UIA_ControlTypePropertyId) => control(UIA_ListItemControlTypeId),
            (Kind::Item(i, _), UIA_NamePropertyId) => VARIANT::from(app.tab().entries[*i].shown(app.prefs.show_ext)),
            (Kind::Item(i, _), UIA_ItemTypePropertyId) => VARIANT::from(crate::fsys::kind_name(&app.tab().entries[*i]).as_str()),
            (Kind::Item(i, _), UIA_HelpTextPropertyId) => VARIANT::from((crate::dups::describe(app.tab(), *i) + &describe(app, &app.tab().entries[*i])).as_str()),
            (Kind::Item(i, _), UIA_PositionInSetPropertyId) => VARIANT::from((*i - folded(app, *i)) as i32 + 1),
            (Kind::Item(..), UIA_SizeOfSetPropertyId) => VARIANT::from(shown_count(app) as i32),
            (Kind::Item(..), UIA_IsKeyboardFocusablePropertyId) => VARIANT::from(true),
            (Kind::Item(..), UIA_HasKeyboardFocusPropertyId) => VARIANT::from(has_focus(app) && focused(app).as_ref() == Some(&k)),
            (Kind::Status, UIA_ControlTypePropertyId) => control(UIA_StatusBarControlTypeId),
            (Kind::Status, UIA_NamePropertyId) => VARIANT::from(crate::paint::status_line(app, app.cur).as_str()),
            _ => VARIANT::default(),
        };
        Ok(v)
    }) }
    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        none()
    }
}

/// "Dokumenty", or with two panes also which one it is.
fn list_name(app: &App) -> String {
    let title = app.tab().loc.title();
    match panes::both(app) {
        false => title,
        true => format!("{} panel: {title}", if app.tab().right { "Pravý" } else { "Levý" }),
    }
}

/// How many items before `i` are inside folded groups.
fn folded(app: &App, i: usize) -> usize {
    app.shown_groups().iter().filter(|g| g.closed && g.start < i).map(|g| g.len).sum()
}

fn shown_count(app: &App) -> usize {
    let n = app.tab().entries.len();
    n - folded(app, n)
}

/// The bar that scrolls `k` up and down, or sideways.
fn scroll_bar(app: &App, k: &Kind, vertical: bool) -> Option<crate::scroll::Bar> {
    use crate::scroll::Area;
    crate::scroll::bars(app).into_iter().find(|b| b.vertical == vertical && match b.area {
        Area::Main | Area::Across => *k == Kind::Content,
        Area::Side => *k == Kind::Sidebar,
        Area::Preview => *k == Kind::Pane,
        Area::Doc | Area::DocAcross => matches!(k, Kind::Part(Part::Doc, _)),
        Area::Pane(_) => false,
    })
}

/// "Dokument PDF, 48,0 kB, změněno Dnes 4:35" (what a reader adds after the name).
fn describe(app: &App, e: &crate::fsys::Entry) -> String {
    let mut parts = vec![crate::fsys::kind_name(e)];
    if matches!(app.tab().loc, crate::app::Loc::Usage { .. }) {
        return format!("{}, {}", parts[0], crate::usage::describe(app.tab(), e));
    }
    // A drive: its kind, and in words what its bar shows.
    if let Some(p) = e.full.as_deref().filter(|_| app.tab().is_drive(e)) {
        return [Some(crate::columns::text(e, fsys::SortKey::Kind)), crate::facts::drive_text(p)].into_iter().flatten().collect::<Vec<_>>().join(", ");
    }
    if e.size_known() {
        parts.push(crate::fsys::format_size(e.size));
    }
    let date = crate::fsys::format_date(e.modified);
    if !date.is_empty() {
        parts.push(format!("{} {date}", crate::columns::title(&app.tab().loc, fsys::SortKey::Modified).to_lowercase()));
    }
    let cloud = crate::cloudstate::text(&e.path_in(&app.tab().dir()), e);
    if !cloud.is_empty() {
        parts.push(cloud);
    }
    if let Some(c) = &app.tab().compare {
        parts.push(crate::compare::mark(app.tab(), e).spoken(c.side));
    }
    parts.join(", ")
}

/// The preview pane in words: the item it shows and its facts.
fn pane_text(app: &App) -> String {
    let t = app.tab();
    match t.sel.focus.filter(|&f| t.sel.is(f)).or(t.sel.first()).and_then(|i| t.entries.get(i)) {
        Some(_) if t.sel.count() > 1 => format!("Náhled: {}, {}", fsys::format_count(t.sel.count()), fsys::format_size(crate::paint::picked_size(app, app.cur))),
        // With its page, or what keeps it from being shown.
        Some(e) => [format!("Náhled: {}, {}", e.name, describe(app, e)), app.pane.status(), app.pane.why().unwrap_or_default().trim_end_matches('.').to_string()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", "),
        None => "Náhled".into(),
    }
}

/// The keyboard is in the window; never in the pane beside the one in use.
fn has_focus(app: &App) -> bool {
    !app.guest && in_window(app)
}

fn in_window(app: &App) -> bool {
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() == app.hwnd }
}

impl IRawElementProviderFragment_Impl for Node_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        let app = &*look;
        match direction {
            NavigateDirection_Parent => match parent(&k) {
                Some(p) => fragment(self.hwnd, Some((p, self.right))),
                None => Ok(Root { hwnd: self.hwnd }.into()),
            },
            NavigateDirection_NextSibling => fragment(self.hwnd, beside(app, &k, self.right, true)),
            NavigateDirection_PreviousSibling => fragment(self.hwnd, beside(app, &k, self.right, false)),
            NavigateDirection_FirstChild => fragment(self.hwnd, first_child(app, &k, false).map(|k| (k, self.right))),
            NavigateDirection_LastChild => fragment(self.hwnd, first_child(app, &k, true).map(|k| (k, self.right))),
            _ => none(),
        }
    }) }
    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> { crate::health::guard(|| {
        Ok(int_array(&runtime_id(&self.kind, self.right)))
    }) }
    fn BoundingRectangle(&self) -> Result<UiaRect> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        let app = &*look;
        let r = rect_of(app, &k);
        let r = match k {
            Kind::Item(..) | Kind::Group(..) => clipped(r, app.lay.body),
            Kind::Place(..) => clipped(r, app.lay.sidebar),
            Kind::Button(Hit::Tab(_)) => clipped(r, app.lay.tabs.unwrap_or_default()),
            Kind::Button(Hit::Header(_)) => clipped(r, app.lay.header.unwrap_or_default()),
            _ => r,
        };
        Ok(screen_rect(app.hwnd, app.scale, r))
    }) }
    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn SetFocus(&self) -> Result<()> { crate::health::guard(|| {
        let (_, k) = self.live()?;
        post(self.hwnd, self.right, Action::Focus(k));
        Ok(())
    }) }
    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> { crate::health::guard(|| {
        Ok(Root { hwnd: self.hwnd }.into())
    }) }
}

impl ISelectionProvider_Impl for Node_Impl {
    fn GetSelection(&self) -> Result<*mut SAFEARRAY> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        let app = &*look;
        let v: Vec<IRawElementProviderSimple> = match k {
            // shortcut: at most 5000 selected items are reported; Ctrl+A in a huge folder stays fast.
            Kind::Content => app.tab().sel.indices().into_iter().take(5000).map(|i| self.simple(item(app, i))).collect(),
            Kind::Sidebar => places(app)
                .into_iter()
                .filter(|&p| place_selected(app, p))
                .map(|p| self.simple(place(app, p)))
                .collect(),
            Kind::Tabs => vec![self.simple(Kind::Button(Hit::Tab(crate::panes::start(&app.tabs, app.cur))))],
            _ => return Err(not_now()),
        };
        Ok(provider_array(&v))
    }) }
    fn CanSelectMultiple(&self) -> Result<BOOL> { crate::health::guard(|| {
        let (_, k) = self.live()?;
        Ok((k == Kind::Content).into())
    }) }
    fn IsSelectionRequired(&self) -> Result<BOOL> {
        Ok(false.into())
    }
}

impl ISelectionItemProvider_Impl for Node_Impl {
    fn Select(&self) -> Result<()> { crate::health::guard(|| {
        let (_, k) = self.live()?;
        post(self.hwnd, self.right, Action::Select(k, SelOp::Only));
        Ok(())
    }) }
    fn AddToSelection(&self) -> Result<()> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        match (&*look, k) {
            (_, k @ Kind::Item(..)) => post(self.hwnd, self.right, Action::Select(k, SelOp::Add)),
            (app, Kind::Place(i, _)) if place_selected(app, i) => {}
            (app, Kind::Button(h)) if button_picked(app, h) == Some(true) => {}
            _ => return Err(not_now()), // one place at a time
        }
        Ok(())
    }) }
    fn RemoveFromSelection(&self) -> Result<()> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        match (&*look, k) {
            (_, k @ Kind::Item(..)) => post(self.hwnd, self.right, Action::Select(k, SelOp::Remove)),
            (app, Kind::Place(i, _)) if !place_selected(app, i) => {}
            (app, Kind::Button(h)) if button_picked(app, h) == Some(false) => {}
            _ => return Err(not_now()),
        }
        Ok(())
    }) }
    fn IsSelected(&self) -> Result<BOOL> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        let app = &*look;
        Ok(match k {
            Kind::Item(i, _) => app.tab().sel.is(i),
            Kind::Place(i, _) => place_selected(app, i),
            Kind::Button(h) => button_picked(app, h) == Some(true),
            Kind::Setting(c) => matches!(setting(app, c), Some((_, crate::settings::Role::Radio(true), _))),
            _ => false,
        }
        .into())
    }) }
    fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> { crate::health::guard(|| {
        let (_, k) = self.live()?;
        match k {
            Kind::Item(..) => Ok(self.simple(Kind::Content)),
            Kind::Place(..) => Ok(self.simple(Kind::Sidebar)),
            Kind::Setting(_) => Ok(self.simple(Kind::Settings)),
            Kind::Button(h) => Ok(self.simple(bar_of(h))),
            _ => none(),
        }
    }) }
}

impl IInvokeProvider_Impl for Node_Impl {
    fn Invoke(&self) -> Result<()> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        let app = &*look;
        if let Kind::Button(h) = k {
            if !button_enabled(app, h) {
                return Err(Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTENABLED as i32)));
            }
        }
        post(self.hwnd, self.right, Action::Invoke(k));
        Ok(())
    }) }
}

/// A box, a switch or a value of a filter.
fn ticked(app: &App, k: &Kind) -> bool {
    match *k {
        Kind::Setting(c) => matches!(setting(app, c), Some((_, crate::settings::Role::Check(true), _))),
        Kind::Part(p, _) => app.pane.value(p) == Value::Toggle(true),
        Kind::Item(i, _) => crate::dups::ticked(app.tab(), i).unwrap_or(app.tab().sel.is(i)),
        Kind::Button(Hit::CheckAll) => crate::boxes::all(app),
        Kind::Button(Hit::Sieve(k)) => crate::sieve::rows(app).get(k).is_some_and(|r| r.on),
        _ => false,
    }
}

impl IToggleProvider_Impl for Node_Impl {
    fn Toggle(&self) -> Result<()> { crate::health::guard(|| {
        let (_, k) = self.live()?;
        // An item is opened by Invoke.
        post(self.hwnd, self.right, if matches!(k, Kind::Item(..)) { Action::Tick(k) } else { Action::Invoke(k) });
        Ok(())
    }) }
    fn ToggleState(&self) -> Result<ToggleState> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        Ok(if ticked(&look, &k) { ToggleState_On } else { ToggleState_Off })
    }) }
}

/// The icon size slider, how much of a file operation is done, and the line between two panes: how
/// much of the room the left one has. The last two in percent.
impl IRangeValueProvider_Impl for Node_Impl {
    fn SetValue(&self, v: f64) -> Result<()> {
        let (_, k) = self.live()?;
        let v = match k {
            Kind::Op(_) => return Err(not_now()),
            Kind::Divider | Kind::Part(..) => v,
            _ => v.clamp(32.0, 256.0),
        };
        post(self.hwnd, self.right, Action::Set(k, v));
        Ok(())
    }
    fn Value(&self) -> Result<f64> {
        let (look, k) = self.live()?;
        Ok(match k {
            Kind::Op(id) => percent_done(&look, id),
            Kind::Divider => percent_left(&look),
            Kind::Part(p, _) => parts::range(&look.pane, p).unwrap_or_default().0,
            _ => look.icon_size() as f64,
        })
    }
    fn IsReadOnly(&self) -> Result<BOOL> {
        Ok(matches!(self.kind, Kind::Op(_)).into())
    }
    fn Maximum(&self) -> Result<f64> {
        let (look, k) = self.live()?;
        Ok(match k {
            Kind::Op(_) => 100.0,
            Kind::Divider => 100.0 - least(&look),
            Kind::Part(p, _) => parts::range(&look.pane, p).unwrap_or_default().1,
            _ => 256.0,
        })
    }
    fn Minimum(&self) -> Result<f64> {
        let (look, k) = self.live()?;
        Ok(match k {
            Kind::Op(_) | Kind::Part(..) => 0.0,
            Kind::Divider => least(&look),
            _ => 32.0,
        })
    }
    fn LargeChange(&self) -> Result<f64> {
        self.step(32.0)
    }
    fn SmallChange(&self) -> Result<f64> {
        self.step(16.0)
    }
}

/// What a part of the preview pane has to read.
impl IValueProvider_Impl for Node_Impl {
    fn SetValue(&self, _: &windows_core::PCWSTR) -> Result<()> {
        Err(not_now())
    }
    fn Value(&self) -> Result<BSTR> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        let Kind::Part(p, _) = k else { return Err(not_now()) };
        Ok(BSTR::from(parts::text(&look.pane, p).unwrap_or_default()))
    }) }
    fn IsReadOnly(&self) -> Result<BOOL> {
        Ok(true.into())
    }
}

fn percent_done(app: &App, id: u64) -> f64 {
    operation(app, id).and_then(|r| r.1.part).map_or(0.0, |p| crate::progress::percent(p) as f64)
}

fn percent_left(app: &App) -> f64 {
    (panes::share(app).unwrap_or(0.5) * 100.0).round() as f64
}

/// The least a pane can have, in percent.
fn least(app: &App) -> f64 {
    (panes::least_share(app) * 100.0).ceil() as f64
}

/// A group of items, a folder of the sidebar's tree, the strip of file operations with its panel.
impl IExpandCollapseProvider_Impl for Node_Impl {
    fn Expand(&self) -> Result<()> { crate::health::guard(|| {
        let (_, k) = self.live()?;
        post(self.hwnd, self.right, Action::Fold(k, false));
        Ok(())
    }) }
    fn Collapse(&self) -> Result<()> { crate::health::guard(|| {
        let (_, k) = self.live()?;
        post(self.hwnd, self.right, Action::Fold(k, true));
        Ok(())
    }) }
    fn ExpandCollapseState(&self) -> Result<ExpandCollapseState> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        let app = &*look;
        let closed = match k {
            Kind::Group(g, _) => app.shown_groups()[g].closed,
            Kind::Place(i, _) => match twig(app, i).and_then(|t| t.open) {
                Some(open) => !open,
                None => return Ok(ExpandCollapseState_LeafNode),
            },
            Kind::Button(Hit::Progress) => !app.progress_open,
            Kind::Button(Hit::Header(c)) => crate::sieve::menu(app).is_none_or(|m| m.col != c),
            _ => false,
        };
        Ok(if closed { ExpandCollapseState_Collapsed } else { ExpandCollapseState_Expanded })
    }) }
}

/// Where a client's request brings a bar; `line` is its small step.
pub(crate) fn scrolled(b: &crate::scroll::Bar, amount: ScrollAmount, line: f32) -> f32 {
    b.pos
        + match amount {
            ScrollAmount_LargeDecrement => -b.view,
            ScrollAmount_SmallDecrement => -line,
            ScrollAmount_LargeIncrement => b.view,
            _ => line,
        }
}

/// The list, the sidebar and the preview pane: what their scroll bars do.
impl IScrollProvider_Impl for Node_Impl {
    fn Scroll(&self, across: ScrollAmount, down: ScrollAmount) -> Result<()> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        let app = &*look;
        for (amount, vertical) in [(across, false), (down, true)] {
            if amount == ScrollAmount_NoAmount {
                continue;
            }
            let b = scroll_bar(app, &k, vertical).ok_or_else(not_now)?;
            post(self.hwnd, self.right, Action::Scroll(k.clone(), vertical, scrolled(&b, amount, crate::layout::row_h())));
        }
        Ok(())
    }) }
    fn SetScrollPercent(&self, across: f64, down: f64) -> Result<()> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        let app = &*look;
        for (percent, vertical) in [(across, false), (down, true)] {
            if percent == UIA_ScrollPatternNoScroll {
                continue;
            }
            let b = scroll_bar(app, &k, vertical).ok_or_else(not_now)?;
            if !(0.0..=100.0).contains(&percent) {
                return Err(Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG));
            }
            post(self.hwnd, self.right, Action::Scroll(k.clone(), vertical, b.max() * percent as f32 / 100.0));
        }
        Ok(())
    }) }
    fn HorizontalScrollPercent(&self) -> Result<f64> {
        self.percent(false)
    }
    fn VerticalScrollPercent(&self) -> Result<f64> {
        self.percent(true)
    }
    fn HorizontalViewSize(&self) -> Result<f64> {
        self.view_size(false)
    }
    fn VerticalViewSize(&self) -> Result<f64> {
        self.view_size(true)
    }
    fn HorizontallyScrollable(&self) -> Result<BOOL> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        let app = &*look;
        Ok(scroll_bar(app, &k, false).is_some().into())
    }) }
    fn VerticallyScrollable(&self) -> Result<BOOL> { crate::health::guard(|| {
        let (look, k) = self.live()?;
        let app = &*look;
        Ok(scroll_bar(app, &k, true).is_some().into())
    }) }
}

impl IScrollItemProvider_Impl for Node_Impl {
    fn ScrollIntoView(&self) -> Result<()> { crate::health::guard(|| {
        let (_, k) = self.live()?;
        post(self.hwnd, self.right, Action::Reveal(k));
        Ok(())
    }) }
}

// ---- actions, done on the window's own turn ---------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum SelOp {
    Only,
    Add,
    Remove,
}

enum Action {
    Invoke(Kind),
    /// The box of a duplicate.
    Tick(Kind),
    Select(Kind, SelOp),
    Focus(Kind),
    Reveal(Kind),
    /// The slider's value.
    Set(Kind, f64),
    /// A group or a folder of the tree folded (true) or opened.
    Fold(Kind, bool),
    /// Up and down (true) or sideways, to this position.
    Scroll(Kind, bool, f32),
}

fn post(hwnd: isize, right: bool, a: Action) {
    let b = Box::into_raw(Box::new((right, a)));
    unsafe {
        if PostMessageW(Some(HWND(hwnd as *mut c_void)), crate::win::WM_APP_UIA, WPARAM(0), LPARAM(b as isize)).is_err() {
            drop(Box::from_raw(b));
        }
    }
}

pub(crate) fn in_menu() -> bool {
    let mut g = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    // fm's own UI thread (0 would ask about whichever app is in front).
    let me = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    unsafe { GetGUIThreadInfo(me, &mut g) }.is_ok() && g.flags.contains(GUI_INMENUMODE)
}

/// WM_APP_UIA: a client asked for an action; the element is looked up again first.
pub fn act(app: &mut App, l: LPARAM) {
    let (right, a) = *unsafe { Box::from_raw(l.0 as *mut (bool, Action)) };
    // Not under a press or drag, nor inside a menu (its commands read the selection when
    // chosen): the item under the pointer or a menu's target must not change. Dropped, as a
    // click there would be.
    if !matches!(app.drag, crate::app::Drag::None) || matches!(app.pressed, Hit::Row(_)) || in_menu() {
        return;
    }
    // An open rename closes first, as a click would (the action may move or replace the rows).
    crate::win::end_rename(app);
    let (Action::Invoke(kind) | Action::Tick(kind) | Action::Select(kind, _) | Action::Focus(kind) | Action::Reveal(kind) | Action::Set(kind, _) | Action::Fold(kind, _) | Action::Scroll(kind, ..)) = &a;
    let pane = if paned(kind) { panes::half(app, right) } else { Some(app.cur) };
    let Some(pane) = pane else { return };
    let Some(mut k) = resolve(&panes::look(app, pane), kind) else { return };
    // Under a sheet only its own elements answer.
    if app.sheet_open() && !matches!(k, Kind::Setting(_) | Kind::Button(Hit::Palette(_) | Hit::Batch(_) | Hit::Resize(_) | Hit::Merge(_))) {
        return;
    }
    // In the other pane it goes there first, as a press does; its ✕ only closes it, and the strip
    // of file operations is the window's.
    if pane != app.cur && !matches!(k, Kind::Button(Hit::PaneClose(_) | Hit::Progress)) {
        panes::activate(app);
        match resolve(app, kind) {
            Some(there) => k = there,
            None => return,
        }
    }
    match (a, k) {
        (Action::Invoke(_) | Action::Select(_, SelOp::Only), Kind::Setting(c)) => crate::settings::click(app, c),
        (Action::Invoke(_), Kind::Item(i, _)) => app.open(i, false),
        (Action::Tick(_), Kind::Item(i, _)) if crate::boxes::on(app) => crate::boxes::toggle(app, i),
        (Action::Tick(_), Kind::Item(i, _)) => crate::dups::turn(app, &[i]),
        (Action::Invoke(_) | Action::Select(_, SelOp::Only), Kind::Place(i, _)) => app.activate(Hit::SideRow(i)),
        (Action::Set(_, v), Kind::Button(Hit::IconSlider)) => {
            app.set_icon_size(v as f32);
            app.relayout();
        }
        (Action::Set(_, v), Kind::Divider) => {
            let was = app.prefs.split;
            panes::set_share(app, v as f32 / 100.0);
            panes::keep_share(app, was);
        }
        (Action::Set(_, v), Kind::Part(p, _)) => app.pane.set(p, v, true),
        (Action::Invoke(_), Kind::Part(p, _)) => app.pane.press(p),
        (Action::Focus(_), Kind::Part(p, _)) if crate::focus::reaches(app, Hit::Preview(p)) => crate::focus::to(app, Hit::Preview(p)),
        (Action::Fold(_, to), Kind::Group(g, _)) if app.shown_groups()[g].closed != to => app.fold(g),
        (Action::Fold(_, to), Kind::Place(i, _)) => crate::tree::fold(app, i, !to),
        (Action::Fold(_, false), Kind::Button(Hit::Header(c))) => crate::sieve::open(app, c),
        (Action::Fold(_, true), Kind::Button(Hit::Header(_))) => _ = crate::sieve::close(app),
        (Action::Fold(_, to), Kind::Button(Hit::Progress)) if app.progress_open == to => app.activate(Hit::Progress),
        (Action::Scroll(_, vertical, v), k) => {
            if let Some(area) = scroll_bar(app, &k, vertical).map(|b| b.area) {
                crate::scroll::set(app, area, v);
            }
        }
        (Action::Invoke(_), Kind::Button(Hit::Search)) => crate::win::focus_search(app),
        (Action::Invoke(_) | Action::Select(_, SelOp::Only), Kind::Button(h)) => app.activate(h),
        (Action::Select(_, op), Kind::Item(i, _)) => {
            app.focus = Focus::Content;
            let sel = &mut app.tab_mut().sel;
            match op {
                SelOp::Only => sel.select_only(i),
                SelOp::Add if !sel.is(i) => sel.toggle(i),
                SelOp::Remove if sel.is(i) => sel.toggle(i),
                _ => {}
            }
            app.reveal(i);
            crate::views::sync_columns(app);
        }
        (Action::Focus(_), Kind::Item(i, _)) => {
            app.focus = Focus::Content;
            app.tab_mut().sel.focus = Some(i);
            app.reveal(i);
            unsafe {
                let _ = SetFocus(Some(app.hwnd));
            }
        }
        (Action::Focus(_), Kind::Content) => {
            app.focus = Focus::Content;
            unsafe {
                let _ = SetFocus(Some(app.hwnd));
            }
        }
        (Action::Focus(_), Kind::Place(i, _)) => crate::focus::to(app, Hit::SideRow(i)),
        (Action::Focus(_), Kind::Divider) => crate::focus::to(app, Hit::PaneResize),
        (Action::Focus(_), Kind::Button(h)) if crate::focus::reaches(app, h) => crate::focus::to(app, h),
        (Action::Reveal(_), Kind::Item(i, _)) => app.reveal(i),
        (Action::Reveal(_), Kind::Place(i, _)) => crate::focus::reveal_side(app, i),
        (Action::Reveal(_), Kind::Group(g, _)) => {
            let top = if app.tab().view == crate::app::View::Names { crate::names::group_x(app, g) } else { app.geo().top(g) };
            crate::scroll::set(app, crate::scroll::Area::Main, top);
        }
        _ => {}
    }
    app.invalidate();
}

// ---- the window's side: WM_GETOBJECT and events ------------------------------------------------------------

/// The name a reader says for a text field (a bare EDIT has none).
pub fn name_field(h: HWND, name: &str) {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    unsafe {
        if let Ok(p) = CoCreateInstance::<_, IAccPropServices>(&CAccPropServices, None, CLSCTX_INPROC_SERVER) {
            let _ = p.SetHwndPropStr(h, windows::Win32::UI::WindowsAndMessaging::OBJID_CLIENT.0 as u32, 0, PROPID_ACC_NAME, &windows_core::HSTRING::from(name));
        }
    }
}

/// WM_GETOBJECT for UiaRootObjectId.
pub fn get_object(hwnd: HWND, w: WPARAM, l: LPARAM) -> windows::Win32::Foundation::LRESULT {
    let r = root(hwnd.0 as isize);
    unsafe { UiaReturnRawElementProvider(hwnd, w, l, &r) }
}

/// WM_DESTROY: clients drop their providers for this window.
pub fn forget(hwnd: HWND) {
    SEEN.with(|s| s.borrow_mut().remove(&(hwnd.0 as isize)));
    unsafe {
        UiaReturnRawElementProvider(hwnd, WPARAM(0), LPARAM(0), None::<&IRawElementProviderSimple>);
    }
}

/// What a reader was told of one pane.
#[derive(Clone)]
struct Shown {
    /// The place and its list: a change re-reads the children.
    list: (String, usize, Option<PathBuf>, Option<PathBuf>),
    /// The labels of the folded groups.
    folded: Vec<String>,
    /// Count and the first selected item's path (an index moves when the list reloads).
    selection: (usize, Option<PathBuf>),
    /// That index now.
    first: usize,
    /// Its tab and what is ticked in the filters.
    sieve: (u64, Vec<(crate::fsys::SortKey, Vec<String>)>),
}

#[derive(Clone)]
struct Seen {
    /// The left (or only) and the right pane: which of them is in use only moves the focus.
    panes: [Option<Shown>; 2],
    focus: Option<(Kind, bool)>,
    /// What has the focus is ticked. (The rows of duplicates say so by themselves.)
    on: bool,
    /// The open filter list.
    sieve: Option<crate::fsys::SortKey>,
    /// What the left pane has of the room.
    share: f64,
    /// The sidebar's folder tree (Tree::stamp).
    tree: (u64, u64),
    /// The short message in the status bar and the picked row of the palette or of a text field's list:
    /// focus never goes to either, so they are announced.
    note: Option<crate::app::Note>,
    row: Option<String>,
    /// „strana 3 z 12“ of the preview, while the keyboard scrolls it.
    page: Option<String>,
    /// The panel of file operations is open, and how many tenths of each are done.
    progress: (bool, Vec<(u64, u32)>),
    /// How many things the bar of the shelf says there are; 0 without one.
    shelf: usize,
}

thread_local! {
    static SEEN: RefCell<HashMap<isize, Seen>> = RefCell::new(HashMap::new());
}

fn shown(app: &App) -> Shown {
    let t = app.tab();
    let n = t.entries.len();
    let first = t.sel.first();
    Shown {
        list: (t.loc.title(), n, (n > 0).then(|| t.path_of(0)), (n > 0).then(|| t.path_of(n - 1))),
        folded: app.shown_groups().iter().filter(|g| g.closed).map(|g| g.label.clone()).collect(),
        selection: (t.sel.count(), first.map(|i| t.path_of(i))),
        first: first.unwrap_or(0),
        sieve: (t.id, t.sieve.picks.clone()),
    }
}

fn seen(app: &mut App) -> Seen {
    let panes = [false, true].map(|right| panes::half(app, right).map(|k| shown(&panes::look(app, k))));
    let focus = if has_focus(app) { focus_at(app) } else { None };
    Seen {
        panes,
        on: focus.as_ref().is_some_and(|(k, _)| match k {
            Kind::Item(..) => crate::boxes::on(app) && ticked(app, k),
            _ => ticked(app, k),
        }),
        focus,
        sieve: crate::sieve::menu(app).map(|m| m.col),
        share: percent_left(app),
        note: app.status_note.clone(),
        row: crate::palette::rows(app).into_iter().chain(crate::suggest::labels(app)).find(|r| r.1).map(|r| r.0),
        tree: app.tree.stamp,
        page: Some(app.pane.status()).filter(|s| !s.is_empty() && app.focus == Focus::Bar(Hit::Preview(Part::Doc))),
        progress: (app.progress_open, crate::progress::view::shown_rows(app).iter().filter_map(|r| Some((r.1.id, crate::progress::percent(r.1.part?) / 10))).collect()),
        shelf: app.lay.shelf.map_or(0, |_| crate::shelf::count()),
    }
}

fn notify(hwnd: isize, right: bool, text: &str, kind: NotificationKind) {
    let status: IRawElementProviderSimple = node(hwnd, Kind::Status, right).into();
    let _ = unsafe { UiaRaiseNotificationEvent(&status, kind, NotificationProcessing_ImportantMostRecent, &BSTR::from(text), &BSTR::from("fm")) };
}

/// Lets a screen reader say `text`, which no window shows as a note.
pub fn say(hwnd: HWND, text: &str) {
    if unsafe { UiaClientsAreListening() }.as_bool() && !hwnd.is_invalid() {
        notify(hwnd.0 as isize, false, text, NotificationKind_Other);
    }
}

/// After every paint (every state change paints): tells listening clients what changed.
/// Runs on the window's own turn, never inside a provider call. Raising an event may ask the
/// providers at once, so no pane is entered meanwhile.
pub fn after_paint(app: &mut App) {
    if !unsafe { UiaClientsAreListening() }.as_bool() {
        return;
    }
    let now = seen(app);
    let hwnd = app.hwnd.0 as isize;
    let Some(prev) = SEEN.with(|s| s.borrow_mut().insert(hwnd, now.clone())) else { return };
    unsafe {
        let state = |closed: bool| VARIANT::from(if closed { ExpandCollapseState_Collapsed.0 } else { ExpandCollapseState_Expanded.0 });
        let children = |k: Kind, right: bool| {
            let mut id = runtime_id(&k, right);
            let p: IRawElementProviderSimple = node(hwnd, k, right).into();
            let _ = UiaRaiseStructureChangedEvent(&p, StructureChangeType_ChildrenInvalidated, id.as_mut_ptr(), id.len() as i32);
        };
        if prev.tree != now.tree {
            children(Kind::Sidebar, false);
            if let Some((k, open)) = crate::tree::turned(app).filter(|_| prev.tree.1 != now.tree.1) {
                let p: IRawElementProviderSimple = node(hwnd, place(app, k), false).into();
                let _ = UiaRaiseAutomationPropertyChangedEvent(&p, UIA_ExpandCollapseExpandCollapseStatePropertyId, &state(open), &state(!open));
            }
        }
        if prev.panes[1].is_some() != now.panes[1].is_some() {
            let _ = UiaRaiseStructureChangedEvent(&root(hwnd), StructureChangeType_ChildrenInvalidated, std::ptr::null_mut(), 0);
        } else if now.panes[1].is_some() && prev.share != now.share {
            let p: IRawElementProviderSimple = node(hwnd, Kind::Divider, false).into();
            let _ = UiaRaiseAutomationPropertyChangedEvent(&p, UIA_RangeValueValuePropertyId, &VARIANT::from(prev.share), &VARIANT::from(now.share));
        }
        for (right, was, is) in [(false, &prev.panes[0], &now.panes[0]), (true, &prev.panes[1], &now.panes[1])] {
            let (Some(was), Some(is)) = (was, is) else { continue };
            if was.list == is.list {
                for label in was.folded.iter().chain(&is.folded).filter(|l| was.folded.contains(l) != is.folded.contains(l)) {
                    let k = panes::half(app, right).and_then(|k| resolve(&panes::look(app, k), &Kind::Group(0, label.clone())));
                    let Some(k) = k else { continue };
                    let closed = is.folded.contains(label);
                    let p: IRawElementProviderSimple = node(hwnd, k, right).into();
                    let _ = UiaRaiseAutomationPropertyChangedEvent(&p, UIA_ExpandCollapseExpandCollapseStatePropertyId, &state(!closed), &state(closed));
                }
            }
            if (&was.list, &was.folded) != (&is.list, &is.folded) {
                children(Kind::Content, right);
            }
        }
        for (k, on) in crate::dups::turned(app).into_iter().map(|(i, on)| (item(app, i), on)) {
            let state = |on: bool| VARIANT::from(if on { ToggleState_On.0 } else { ToggleState_Off.0 });
            let p: IRawElementProviderSimple = node(hwnd, k, panes::is_right(app)).into();
            let _ = UiaRaiseAutomationPropertyChangedEvent(&p, UIA_ToggleToggleStatePropertyId, &state(!on), &state(on));
        }
        for c in [prev.sieve, now.sieve].into_iter().flatten().filter(|c| prev.sieve != now.sieve && crate::columns::header_rect(app, *c).is_some()) {
            let open = now.sieve == Some(c);
            let p: IRawElementProviderSimple = node(hwnd, Kind::Button(Hit::Header(c)), panes::is_right(app)).into();
            let _ = UiaRaiseAutomationPropertyChangedEvent(&p, UIA_ExpandCollapseExpandCollapseStatePropertyId, &state(open), &state(!open));
        }
        if prev.progress.0 != now.progress.0 {
            let p: IRawElementProviderSimple = node(hwnd, Kind::Button(Hit::Progress), panes::both(app)).into();
            let _ = UiaRaiseAutomationPropertyChangedEvent(&p, UIA_ExpandCollapseExpandCollapseStatePropertyId, &state(!prev.progress.0), &state(!now.progress.0));
        }
        for (id, tenths) in &now.progress.1 {
            if let Some((_, was)) = prev.progress.1.iter().find(|p| p.0 == *id && p.1 != *tenths) {
                let p: IRawElementProviderSimple = node(hwnd, Kind::Op(*id), false).into();
                let _ = UiaRaiseAutomationPropertyChangedEvent(&p, UIA_RangeValueValuePropertyId, &VARIANT::from(*was as f64 * 10.0), &VARIANT::from(percent_done(app, *id)));
            }
        }
        let say = |text: &str, kind| notify(hwnd, panes::is_right(app), text, kind);
        if (prev.shelf > 0) != (now.shelf > 0) {
            let _ = UiaRaiseStructureChangedEvent(&root(hwnd), StructureChangeType_ChildrenInvalidated, std::ptr::null_mut(), 0);
        }
        // All windows have the bar, the one in front speaks. A note of the same moment says more and
        // comes after it.
        if prev.shelf != now.shelf && app.active {
            say(&crate::shelfbar::count_text(), NotificationKind_Other);
        }
        if let Some(n) = now.note.as_ref().filter(|_| prev.note != now.note) {
            say(&n.text, if n.bad { NotificationKind_ActionAborted } else { NotificationKind_ActionCompleted });
        }
        if let Some(r) = now.row.as_ref().filter(|_| prev.row != now.row) {
            say(r, NotificationKind_Other);
        }
        if let Some(p) = now.page.as_ref().filter(|p| prev.page.as_ref().is_some_and(|was| was != *p)) {
            say(p, NotificationKind_Other);
        }
        // By identity: the same item at another row (a reload, a re-sort) did not change.
        let id = |f: &Option<(Kind, bool)>| f.as_ref().map(|(k, right)| runtime_id(k, *right));
        if id(&prev.focus) != id(&now.focus) {
            if let Some((k, right)) = &now.focus {
                let p: IRawElementProviderSimple = node(hwnd, k.clone(), *right).into();
                let _ = UiaRaiseAutomationEvent(&p, UIA_AutomationFocusChangedEventId);
            }
        } else if let Some((k, right)) = now.focus.as_ref().filter(|_| prev.on != now.on) {
            let state = |on: bool| VARIANT::from(if on { ToggleState_On.0 } else { ToggleState_Off.0 });
            let p: IRawElementProviderSimple = node(hwnd, k.clone(), *right).into();
            let _ = UiaRaiseAutomationPropertyChangedEvent(&p, UIA_ToggleToggleStatePropertyId, &state(prev.on), &state(now.on));
        }
        for (right, was, is) in [(false, &prev.panes[0], &now.panes[0]), (true, &prev.panes[1], &now.panes[1])] {
            let (Some(was), Some(is)) = (was, is) else { continue };
            // How many are left is said nowhere near the ticks.
            if was.sieve.0 == is.sieve.0 && was.sieve.1 != is.sieve.1 && was.list.0 == is.list.0
                && let Some(k) = panes::half(app, right)
            {
                let t = &app.tabs[k];
                let text = if crate::sieve::on(t) { crate::sieve::count(t) } else { crate::paint::status_text(app, k) };
                notify(hwnd, right, &text, NotificationKind_Other);
            }
            if was.selection == is.selection {
                continue;
            }
            match &is.selection {
                (1, Some(path)) => {
                    let p: IRawElementProviderSimple = node(hwnd, Kind::Item(is.first, path.clone()), right).into();
                    let _ = UiaRaiseAutomationEvent(&p, UIA_SelectionItem_ElementSelectedEventId);
                }
                _ => {
                    let p: IRawElementProviderSimple = node(hwnd, Kind::Content, right).into();
                    let _ = UiaRaiseAutomationEvent(&p, UIA_Selection_InvalidatedEventId);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::View;

    /// What the preview pane shows of a file is below it, and the keyboard can be on it.
    #[test]
    fn the_preview_pane_has_its_parts() {
        let mut app = App::new(crate::app::Loc::Computer);
        app.offscreen = true;
        (app.w, app.h, app.preview_on) = (1100.0, 700.0, true);
        app.reload(None);
        app.relayout();
        assert_eq!(first_child(&app, &Kind::Pane, false), None);
        let r = app.lay.preview.unwrap().center(44.0, 44.0);
        app.pane.content = crate::preview::Content::Media;
        app.pane.play = Some(r);
        let k = Kind::Part(Part::Play, 0);
        assert_eq!((first_child(&app, &Kind::Pane, false), first_child(&app, &Kind::Pane, true), parent(&k)), (Some(k.clone()), Some(k.clone()), Some(Kind::Pane)));
        assert_eq!((resolve(&app, &k), sibling(&app, &k, true), rect_of(&app, &k)), (Some(k.clone()), None, r));
        app.focus = Focus::Bar(Hit::Preview(Part::Play));
        assert_eq!(focused(&app), Some(k.clone()));
        app.pane.play = None;
        assert_eq!((resolve(&app, &k), focused(&app)), (None, None));
    }

    /// A place in the network that leads into a share, and a drive that is not connected: Windows has
    /// no word for their kind and nobody knows their space.
    #[test]
    fn a_drive_nothing_is_known_of_has_a_description() {
        let (place, gone) = (std::env::temp_dir().join(r"filmy\2024"), crate::fsys::free_drive(0));
        // Nor is a server asked, which would hold up the window: this computer's own share has a word.
        assert_eq!(crate::facts::drive_kind(std::path::Path::new(r"\\localhost\C$\")), None);
        let mut app = crate::home::tests::page(&[], &[]);
        for loc in [crate::app::Loc::Home, crate::app::Loc::Computer] {
            app.tab_mut().loc = loc.clone();
            for p in [&place, &gone] {
                let e = crate::home::drive("filmy".into(), p.clone());
                app.tab_mut().given.of.insert(p.clone(), 1);
                assert!(app.tab().is_drive(&e));
                assert_eq!(describe(&app, &e), crate::columns::text(&e, fsys::SortKey::Kind), "{loc:?} {p:?}");
                app.tab_mut().entries = vec![e];
                app.tab_mut().sel = crate::sel::Selection::new(1);
                app.tab_mut().sel.select_only(0);
                assert!(!pane_text(&app).trim_end().ends_with(','), "{}", pane_text(&app));
            }
        }
    }

    #[test]
    fn runtime_ids_are_stable_and_distinct() {
        let a = runtime_id(&Kind::Item(0, PathBuf::from(r"C:\a\b.txt")), false);
        let b = runtime_id(&Kind::Item(7, PathBuf::from(r"C:\a\b.txt")), false);
        let c = runtime_id(&Kind::Item(0, PathBuf::from(r"C:\a\c.txt")), false);
        assert_eq!(a, b, "the index is only a hint");
        assert_ne!(a, c);
        assert_ne!(runtime_id(&Kind::Content, false), runtime_id(&Kind::Toolbar, false));
        assert_eq!(a[0], UiaAppendRuntimeId as i32);
    }

    /// Everything under the list, forwards and backwards.
    fn walk(app: &App) -> Vec<String> {
        let name = |k: &Kind| match k {
            Kind::Group(_, l) => format!("[{l}]"),
            Kind::Item(i, _) => app.tab().entries[*i].name.clone(),
            k => format!("{k:?}"),
        };
        let run = |back: bool| {
            let mut v = Vec::new();
            let mut at = first_child(app, &Kind::Content, back);
            while let Some(k) = at {
                assert_eq!(resolve(app, &k).as_ref(), Some(&k));
                v.push(name(&k));
                at = sibling(app, &k, !back);
            }
            v
        };
        let (there, mut back) = (run(false), run(true));
        back.reverse();
        assert_eq!(there, back);
        there
    }

    #[test]
    fn the_panel_of_file_operations_is_in_the_tree() {
        let mut app = App::new(crate::app::Loc::Computer);
        app.offscreen = true;
        (app.w, app.h) = (1000.0, 700.0);
        app.relayout();
        assert!(!controls(&app, &Kind::Status).contains(&Hit::Progress));
        crate::progress::fake("run:42");
        crate::progress::fake("wait");
        let strip = Kind::Button(Hit::Progress);
        assert_eq!(resolve(&app, &strip), Some(strip));
        assert!(button_name(&app, Hit::Progress).starts_with("Průběh operací: 42"));
        assert!(!top_level(&app).contains(&(Kind::Progress, false)));
        crate::progress::view::toggle(&mut app);
        assert!(top_level(&app).contains(&(Kind::Progress, false)));
        let run = |back: bool| {
            let mut v = Vec::new();
            let mut at = first_child(&app, &Kind::Progress, back);
            while let Some(k) = at {
                assert_eq!((resolve(&app, &k).as_ref(), parent(&k)), (Some(&k), Some(Kind::Progress)));
                assert!(rect_of(&app, &k).w > 0.0);
                v.push(k.clone());
                at = sibling(&app, &k, !back);
            }
            v
        };
        let (there, mut back) = (run(false), run(true));
        back.reverse();
        assert_eq!(there, back);
        let names: Vec<String> = there.iter().map(|k| if let Kind::Button(h) = k { button_name(&app, *h) } else { format!("{k:?}")[..2].to_string() }).collect();
        let (a, b) = ("Kopírování 312 položek", "Přesun „film.mkv“");
        assert_eq!(names, ["Op".to_string(), format!("Pozastavit: {a}"), format!("Zrušit: {a}"), "Op".into(), format!("Spustit hned: {b}"), format!("Zrušit: {b}")]);
        let Kind::Op(id) = there[0] else { panic!() };
        assert_eq!(percent_done(&app, id), 42.0);
        crate::progress::view::close(&mut app);
        assert_eq!(resolve(&app, &there[0]), None);
    }

    /// The bar of the shelf is the window's: one group with its buttons, the same from both panes.
    #[test]
    fn the_shelf_is_a_group_with_its_buttons() {
        let _ = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
        let (mut app, d) = panes::tests::real("uia-shelf");
        assert!(!top_level(&app).iter().any(|k| k.0 == Kind::Shelf) && resolve(&app, &Kind::Shelf).is_none());
        let files: Vec<_> = (0..3).map(|i| d.join("a").join(format!("a{i}.txt"))).collect();
        crate::shelf::add(&mut app, files, 3);
        assert_eq!(top_level(&app).last(), Some(&(Kind::Shelf, false)));
        assert_eq!(crate::shelfbar::full_text(), "Polička: 3 položky, a0.txt, a1.txt, a2.txt");
        for right in [false, true] {
            let k = panes::half(&app, right).unwrap();
            let look = panes::look(&mut app, k);
            let mut v = Vec::new();
            let mut at = first_child(&look, &Kind::Shelf, false);
            while let Some(Kind::Button(h)) = at {
                let k = Kind::Button(h);
                assert_eq!((resolve(&look, &k).as_ref(), parent(&k)), (Some(&k), Some(Kind::Shelf)));
                assert!(rect_of(&look, &k).w > 0.0 && button_enabled(&look, h) && button_type(&look, h) == UIA_ButtonControlTypeId);
                assert_eq!(runtime_id(&k, true), runtime_id(&k, false));
                v.push(button_name(&look, h));
                at = sibling(&look, &k, true);
            }
            assert_eq!(v, ["Zobrazit poličku", "Kopírovat sem", "Přesunout sem", "Další možnosti poličky", "Vyprázdnit poličku"]);
        }
        // Asked of the element, it goes to the pane in use.
        act(&mut app, LPARAM(Box::into_raw(Box::new((true, Action::Invoke(Kind::Button(Hit::Shelf(crate::shelfbar::Part::Body)))))) as isize));
        assert_eq!((app.cur, &app.tab().loc), (0, &crate::app::Loc::Shelf));
        assert!(!button_enabled(&app, Hit::Shelf(crate::shelfbar::Part::Copy)));
        app.tab_mut().sel.select_all();
        crate::shelf::remove_selection(&mut app);
        assert_eq!(resolve(&app, &Kind::Shelf), None);
        assert_eq!(crate::shelfbar::count_text(), "Polička je prázdná");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A header opens its filter, whose values are check boxes after the headers; the count takes it off.
    #[test]
    fn the_filter_of_a_column_is_in_the_tree() {
        let mut app = App::new(crate::app::Loc::Folder(r"C:\x".into()));
        app.offscreen = true;
        (app.w, app.h) = (1000.0, 700.0);
        app.tab_mut().view = View::List;
        app.tab_mut().entries = ["a.txt", "s.txt", "t.txt"].iter().map(|n| crate::app::tests::test_entry(n)).collect();
        app.tab_mut().sel = crate::sel::Selection::new(3);
        app.relayout();
        let head = Hit::Header(crate::fsys::SortKey::Name);
        let n = controls(&app, &Kind::Headers).len();
        let send = |app: &mut App, a: Action| act(app, LPARAM(Box::into_raw(Box::new((false, a))) as isize));
        send(&mut app, Action::Fold(Kind::Button(head), false));
        let v = controls(&app, &Kind::Headers);
        assert_eq!(v[n..], [0, 1, 2].map(Hit::Sieve));
        assert_eq!(v[n..].iter().map(|h| (button_name(&app, *h), button_type(&app, *h), button_enabled(&app, *h))).collect::<Vec<_>>(), [
            ("A–H, 1".to_string(), UIA_CheckBoxControlTypeId, true),
            ("Q–Z, 2".to_string(), UIA_CheckBoxControlTypeId, true),
            ("Zrušit filtr sloupce".to_string(), UIA_ButtonControlTypeId, false),
        ]);
        let row = Kind::Button(Hit::Sieve(1));
        assert_eq!((resolve(&app, &row).as_ref(), parent(&row), offscreen(&app, &row), focused(&app)), (Some(&row), Some(Kind::Headers), false, Some(Kind::Button(Hit::Sieve(0)))));
        send(&mut app, Action::Invoke(row));
        assert_eq!(app.tab().entries.len(), 2);
        assert!(crate::sieve::rows(&app)[1].on && button_name(&app, head).starts_with("Název, filtrováno"));
        send(&mut app, Action::Fold(Kind::Button(head), true));
        assert_eq!(controls(&app, &Kind::Headers).len(), n);
        assert_eq!(button_name(&app, Hit::SieveOff), "Zrušit filtr, 2 z 3 položek");
    }

    #[test]
    fn folded_items_are_not_in_the_tree() {
        let mut app = App::new(crate::app::Loc::Folder(r"C:\x".into()));
        app.offscreen = true;
        (app.w, app.h) = (1000.0, 700.0);
        let t = app.tab_mut();
        t.view = View::List;
        t.group = crate::groups::GroupKey::Name;
        t.entries = ["a1", "a2", "k1", "s1", "s2"].iter().map(|n| crate::app::tests::test_entry(n)).collect();
        t.sel = crate::sel::Selection::new(5);
        t.resort(true);
        app.relayout();
        let labels: Vec<String> = app.shown_groups().iter().map(|g| g.label.clone()).collect();
        let [a, b, c] = &labels[..] else { panic!("{labels:?}") };
        let g = |l: &String| format!("[{l}]");
        assert_eq!(walk(&app), [&g(a), "a1", "a2", &g(b), "k1", &g(c), "s1", "s2"]);
        let held = item(&app, 2);
        app.fold(1);
        assert_eq!(walk(&app), [&g(a), "a1", "a2", &g(b), &g(c), "s1", "s2"]);
        assert_eq!(resolve(&app, &held), None);
        assert_eq!((folded(&app, 3), shown_count(&app)), (1, 4));
        app.fold(0);
        app.fold(2);
        assert_eq!(walk(&app), [g(a), g(b), g(c)]);
        app.fold_all(false);
        assert_eq!(walk(&app).len(), 8);
    }

    #[test]
    fn each_pane_has_its_own_elements() {
        let (mut app, d) = panes::tests::real("uia");
        panes::beside(&mut app, |a| a.reload(None));
        let own = [Kind::Headers, Kind::Content, Kind::Path, Kind::Status];
        let of = |right: bool| own.iter().map(move |k| (k.clone(), right)).collect::<Vec<_>>();
        let tops = [vec![(Kind::Toolbar, false), (Kind::Sidebar, false)], of(false), vec![(Kind::Divider, false)], of(true)].concat();
        assert_eq!(top_level(&app), tops);
        // One after the other there and back, from whichever pane is asked.
        for w in tops.windows(2) {
            let (a, b) = (&w[0], &w[1]);
            let at = |app: &App, r: bool| panes::half(app, r).unwrap();
            let (left, right) = (at(&app, a.1), at(&app, b.1));
            assert_eq!(beside(&panes::look(&mut app, left), &a.0, a.1, true).as_ref(), Some(b));
            assert_eq!(beside(&panes::look(&mut app, right), &b.0, b.1, false).as_ref(), Some(a));
            assert_ne!(runtime_id(&a.0, a.1), runtime_id(&b.0, b.1));
        }
        assert_ne!(runtime_id(&Kind::Content, false), runtime_id(&Kind::Content, true));
        // Names, items, the ✕ and the focus of each.
        for right in [false, true] {
            let k = panes::half(&app, right).unwrap();
            let look = panes::look(&mut app, k);
            assert_eq!(list_name(&look), if right { "Pravý panel: b" } else { "Levý panel: a" });
            assert_eq!(walk(&look).len(), if right { 5 } else { 3 });
            assert_eq!(controls(&look, &Kind::Status), [Hit::PaneClose(right as usize)]);
            assert_eq!((rect_of(&look, &Kind::Content), has_focus(&look)), (look.lay.body, !right));
        }
        assert!(!app.guest && app.cur == 0);
        // An action goes to its pane first; the line and the ✕ do not.
        let ask = |app: &mut App, right: bool, a: Action| act(app, LPARAM(Box::into_raw(Box::new((right, a))) as isize));
        ask(&mut app, true, Action::Set(Kind::Divider, 40.0));
        assert_eq!((app.cur, percent_left(&app)), (0, 40.0));
        ask(&mut app, true, Action::Set(Kind::Divider, 1.0));
        assert_eq!(percent_left(&app).max(least(&app)), least(&app));
        ask(&mut app, false, Action::Select(Kind::Item(9, d.join("a").join("a1.txt")), SelOp::Only));
        assert_eq!((app.cur, app.tab().sel.count()), (0, 1));
        ask(&mut app, true, Action::Select(Kind::Item(0, d.join("b").join("b2.txt")), SelOp::Only));
        assert_eq!((app.cur, app.tab().sel.first(), app.tabs[0].sel.count()), (1, Some(2), 1));
        ask(&mut app, false, Action::Invoke(Kind::Button(Hit::PaneClose(0))));
        assert_eq!((app.tabs.len(), list_name(&app)), (1, "b".to_string()));
        // What was the right pane's is gone, the only one is as it always was.
        assert_eq!((panes::half(&app, true), panes::is_right(&app)), (None, false));
        assert_eq!(top_level(&app).len(), 6);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn clipping_keeps_the_visible_part() {
        let r = clipped(Rect::new(0.0, 90.0, 100.0, 26.0), Rect::new(0.0, 100.0, 100.0, 300.0));
        assert_eq!((r.y, r.h), (100.0, 16.0));
        let r = clipped(Rect::new(0.0, 0.0, 10.0, 10.0), Rect::new(50.0, 50.0, 10.0, 10.0));
        assert_eq!((r.w, r.h), (0.0, 0.0));
    }
}
