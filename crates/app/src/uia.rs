//! UI Automation: screen readers (Narrator, NVDA, JAWS) and automation tools see the window as
//! a toolbar of buttons, the sidebar's places, tabs, column headers, the list of items with its
//! group headers, the preview pane, the path and the status bar, with names, selection and the
//! actions Open / Select / Scroll into view. Short messages are announced as notifications.
//!
//! Providers keep only the window handle and an identity (an item's path, a sidebar row's
//! label), and resolve it against the live App on every call: a provider a client still holds
//! after the list changed finds its item again or reports "not available"; after the window is
//! gone it always does. Calls arrive on the UI thread (COM threading, STA) and may arrive while
//! the thread pumps inside a menu or a drag, so they only read; anything that changes state is
//! posted to the window (WM_APP_UIA) and done there.
// UIA constants are named like the SDK (UIA_NamePropertyId) and used as match patterns.
#![allow(non_upper_case_globals)]
use crate::app::{App, Focus, Hit, View};
use crate::fsys;
use crate::geom::Rect;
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

fn gone() -> Error {
    Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32))
}

fn not_now() -> Error {
    Error::from_hresult(HRESULT(UIA_E_INVALIDOPERATION as i32))
}

/// "Nothing here": S_OK with a null result (an end of navigation, an unsupported pattern).
fn none<T>() -> Result<T> {
    Err(Error::empty())
}

fn app_at(hwnd: isize) -> Result<&'static App> {
    let p = crate::win::app_of(HWND(hwnd as *mut c_void));
    if p.is_null() { Err(gone()) } else { Ok(unsafe { &*p }) }
}

const BUTTONS: &[Hit] = &[Hit::SidebarBtn, Hit::Back, Hit::Fwd, Hit::View(0), Hit::View(1), Hit::View(2), Hit::View(3), Hit::More];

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
    /// The preview pane (facts about the selected item).
    Pane,
    Status,
    /// The command palette and the batch rename sheet, both over the window.
    Palette,
    Batch,
    /// The settings sheet over the window, and an element of it (settings::elements code).
    Settings,
    Setting(u16),
    /// A picker's bottom bar; its buttons are `Button(Hit::Pick(_))`.
    PickBar,
}

// ---- resolving identities against the live window ------------------------------------------------------

fn place_label(row: &Row) -> Option<String> {
    match row {
        Row::Item { label, .. } => Some(label.clone()),
        Row::Tag(i) => Some(crate::theme::TAGS[*i].1.to_string()),
        Row::Divider | Row::Spacer => None,
    }
}

/// A sidebar row's identity: where it goes (two favourites can both be called "src").
fn place_key(row: &Row) -> Option<String> {
    match row {
        Row::Item { loc, .. } => Some(format!("{loc:?}")),
        Row::Tag(i) => Some(format!("Tag({i})")),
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
    (0..app.side_rows.len()).filter(|&k| place_key(&app.side_rows[k]).is_some()).collect()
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

fn item(app: &App, i: usize) -> Kind {
    Kind::Item(i, app.tab().path_of(i))
}

fn top_level(app: &App) -> Vec<Kind> {
    // The sheet is modal: what it covers is out of reach for a reader too.
    if app.settings.is_some() {
        return vec![Kind::Settings];
    }
    if app.palette.is_some() {
        return vec![Kind::Palette];
    }
    if app.batch.is_some() {
        return vec![Kind::Batch];
    }
    let mut v = vec![Kind::Toolbar];
    if app.sidebar_on {
        v.push(Kind::Sidebar);
    }
    let l = &app.lay;
    let there = [(l.tabs, Kind::Tabs), (l.scope, Kind::Scope), (l.header, Kind::Headers)];
    v.extend(there.into_iter().filter_map(|(r, k)| r.map(|_| k)));
    v.push(Kind::Content);
    if l.preview.is_some() {
        v.push(Kind::Pane);
    }
    v.push(Kind::Path);
    v.push(Kind::Status);
    if app.pick.is_some() {
        v.push(Kind::PickBar);
    }
    v
}

/// What the bar `k` holds, in reading order.
fn controls(app: &App, k: &Kind) -> Vec<Hit> {
    match k {
        Kind::Toolbar => BUTTONS.to_vec(),
        Kind::Tabs if app.lay.tabs.is_some() => (0..app.tabs.len()).map(Hit::Tab).chain([Hit::NewTab]).collect(),
        Kind::Scope if app.lay.scope.is_some() => (0..crate::paint::scope_pills(app, None).len()).map(Hit::Scope).collect(),
        Kind::Headers if app.lay.header.is_some() => crate::paint::col_layout(app).iter().map(|c| Hit::Header(c.0)).collect(),
        Kind::Path => {
            let n = crate::paint::crumb_layout(app).len();
            // Each folder, then the button with its subfolders; the last one's are the list itself.
            (0..n).flat_map(|k| [Hit::Crumb(k), Hit::CrumbMenu(k)]).take((n * 2).saturating_sub(1)).collect()
        }
        Kind::Status if app.tab().view == View::Icons => vec![Hit::IconSlider],
        Kind::PickBar => crate::pick::buttons(app).into_iter().map(Hit::Pick).collect(),
        Kind::Palette => (0..crate::palette::rows(app).len()).map(Hit::Palette).collect(),
        Kind::Batch => crate::batch::controls(app).into_iter().map(|c| Hit::Batch(c.0)).collect(),
        _ => Vec::new(),
    }
}

fn bar_of(h: Hit) -> Kind {
    match h {
        Hit::Tab(_) | Hit::NewTab => Kind::Tabs,
        Hit::Scope(_) => Kind::Scope,
        Hit::Header(_) => Kind::Headers,
        Hit::Crumb(_) | Hit::CrumbMenu(_) => Kind::Path,
        Hit::IconSlider => Kind::Status,
        Hit::Pick(_) => Kind::PickBar,
        Hit::Palette(_) => Kind::Palette,
        Hit::Batch(_) => Kind::Batch,
        _ => Kind::Toolbar,
    }
}

fn group(app: &App, g: usize) -> Option<Kind> {
    app.tab().groups.get(g).map(|x| Kind::Group(g, x.label.clone()))
}

/// The group that starts with item `i`.
fn group_at(app: &App, i: usize) -> Option<Kind> {
    let g = app.tab().groups.iter().position(|g| g.start == i)?;
    group(app, g)
}

fn setting(app: &App, code: u16) -> Option<(String, crate::settings::Role, Rect)> {
    crate::settings::elements(app).into_iter().find(|e| e.0 == code).map(|e| (e.1, e.2, e.3))
}

/// The element still exists; an item or place may have moved (its index is refreshed).
fn resolve(app: &App, k: &Kind) -> Option<Kind> {
    match k {
        Kind::Place(hint, key) => place_index(app, *hint, key).map(|i| Kind::Place(i, key.clone())),
        Kind::Item(hint, path) => item_index(app, *hint, path).map(|i| Kind::Item(i, path.clone())),
        Kind::Sidebar if !app.sidebar_on => None,
        Kind::PickBar if app.pick.is_none() => None,
        Kind::Settings if app.settings.is_none() => None,
        Kind::Setting(c) => setting(app, *c).map(|_| Kind::Setting(*c)),
        Kind::Palette if app.palette.is_none() => None,
        Kind::Batch if app.batch.is_none() => None,
        Kind::Pane if app.lay.preview.is_none() => None,
        Kind::Tabs if app.lay.tabs.is_none() => None,
        Kind::Scope if app.lay.scope.is_none() => None,
        Kind::Headers if app.lay.header.is_none() => None,
        Kind::Group(hint, label) => {
            let g = &app.tab().groups;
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
            let n = app.tab().entries.len();
            if !last && let Some(g) = group_at(app, 0) {
                return Some(g);
            }
            (n > 0).then(|| item(app, if last { n - 1 } else { 0 }))
        }
        Kind::Settings => {
            let e = crate::settings::elements(app);
            if last { e.last() } else { e.first() }.map(|e| Kind::Setting(e.0))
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
        Kind::Button(h) => {
            let c = controls(app, &bar_of(*h));
            let i = c.iter().position(|b| b == h)?;
            step(i, c.len()).map(|j| Kind::Button(c[j]))
        }
        Kind::Group(g, _) => {
            let start = app.tab().groups.get(*g)?.start;
            if next { Some(item(app, start)) } else { start.checked_sub(1).map(|i| item(app, i)) }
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
            let j = step(*i, app.tab().entries.len());
            let g = if next { j.and_then(|j| group_at(app, j)) } else { group_at(app, *i) };
            g.or_else(|| j.map(|j| item(app, j)))
        }
        top => {
            let v = top_level(app);
            let at = v.iter().position(|x| x == top)?;
            step(at, v.len()).map(|j| v[j].clone())
        }
    }
}

fn parent(k: &Kind) -> Option<Kind> {
    match k {
        Kind::Button(h) => Some(bar_of(*h)),
        Kind::Place(..) => Some(Kind::Sidebar),
        Kind::Item(..) | Kind::Group(..) => Some(Kind::Content),
        Kind::Setting(_) => Some(Kind::Settings),
        _ => None, // the root
    }
}

fn button_name(app: &App, h: Hit) -> String {
    match h {
        Hit::SidebarBtn if app.sidebar_on => "Skrýt postranní panel",
        Hit::SidebarBtn => "Zobrazit postranní panel",
        Hit::Back => "Zpět",
        Hit::Fwd => "Vpřed",
        Hit::View(0) => "Ikony",
        Hit::View(1) => "Seznam",
        Hit::View(2) => "Sloupce",
        Hit::View(3) => "Galerie",
        Hit::NewTab => "Nová karta",
        Hit::IconSlider => "Velikost ikon",
        Hit::Pick(k) => return crate::pick::button_name(app, k),
        Hit::Tab(i) => return app.tabs.get(i).map(|t| t.loc.title()).unwrap_or_default(),
        Hit::Scope(k) => return crate::paint::scope_pills(app, None).get(k).map(|p| format!("Hledat: {}", p.1)).unwrap_or_default(),
        Hit::Header(c) => {
            let title = if c == crate::layout::Col::Modified { app.date_word() } else { c.title() };
            return match crate::paint::sorted_by(app, c) {
                Some(asc) => format!("{title}, seřazeno {}", if asc { "vzestupně" } else { "sestupně" }),
                None => title.to_string(),
            };
        }
        Hit::Crumb(k) => return crate::paint::crumb_layout(app).into_iter().nth(k).map(|c| c.2).unwrap_or_default(),
        Hit::CrumbMenu(k) => return crate::paint::crumb_layout(app).get(k).map(|c| format!("Podsložky: {}", c.2)).unwrap_or_default(),
        Hit::Palette(k) => return crate::palette::rows(app).into_iter().nth(k).map(|r| r.0).unwrap_or_default(),
        Hit::Batch(c) => return batch_control(app, c).map(|c| c.1.to_string()).unwrap_or_default(),
        _ => "Další akce",
    }
    .to_string()
}

fn batch_control(app: &App, code: u8) -> Option<(u8, &'static str, Rect, Option<bool>)> {
    crate::batch::controls(app).into_iter().find(|c| c.0 == code)
}

/// One of a set (views, tabs, search places): whether it is the picked one.
fn button_picked(app: &App, h: Hit) -> Option<bool> {
    match h {
        Hit::View(v) => Some(app.tab().view as usize == v),
        Hit::Tab(i) => Some(i == app.cur),
        Hit::Scope(k) => crate::paint::scope_pills(app, None).get(k).map(|p| p.2),
        Hit::Palette(k) => crate::palette::rows(app).get(k).map(|r| r.1),
        Hit::Batch(c) => batch_control(app, c).and_then(|c| c.3),
        _ => None,
    }
}

fn button_type(app: &App, h: Hit) -> UIA_CONTROLTYPE_ID {
    match h {
        Hit::Tab(_) => UIA_TabItemControlTypeId,
        Hit::Header(_) => UIA_HeaderItemControlTypeId,
        Hit::Palette(_) => UIA_ListItemControlTypeId,
        Hit::IconSlider => UIA_SliderControlTypeId,
        _ if button_picked(app, h).is_some() => UIA_RadioButtonControlTypeId,
        _ => UIA_ButtonControlTypeId,
    }
}

fn button_enabled(app: &App, h: Hit) -> bool {
    match h {
        Hit::Back => app.tab().hist.can_back(),
        Hit::Fwd => app.tab().hist.can_forward(),
        Hit::Pick(k) => crate::pick::button_enabled(app, k),
        _ => true,
    }
}

fn rect_of(app: &App, k: &Kind) -> Rect {
    let l = &app.lay;
    match k {
        Kind::Toolbar => l.toolbar,
        Kind::Button(h) => match h {
            Hit::Pick(k) => crate::pick::button_rect(app, *k).unwrap_or_default(),
            Hit::SidebarBtn => l.sidebar_btn,
            Hit::Back => l.back,
            Hit::Fwd => l.fwd,
            Hit::View(v) => l.views[(*v).min(3)],
            Hit::Tab(i) => crate::paint::tab_rect(app, *i).unwrap_or_default(),
            Hit::NewTab => l.tabs.map_or(Rect::default(), |r| r.right(36.0)),
            Hit::Scope(k) => app.scope_rects.borrow().get(*k).copied().unwrap_or_default(),
            Hit::Header(c) => {
                let h = l.header.unwrap_or_default();
                crate::paint::col_layout(app).iter().find(|x| x.0 == *c).map_or(Rect::default(), |x| Rect::new(x.1, h.y, x.2, h.h))
            }
            Hit::Crumb(k) => crate::paint::crumb_rect(app, *k).unwrap_or_default(),
            Hit::CrumbMenu(k) => crate::paint::crumb_rect(app, *k).map(crate::paint::chevron_rect).unwrap_or_default(),
            Hit::IconSlider => crate::paint::slider_rect(app),
            Hit::Palette(k) => crate::palette::parts(app).rows.get(*k).copied().unwrap_or_default(),
            Hit::Batch(c) => batch_control(app, *c).map(|c| c.2).unwrap_or_default(),
            _ => l.more,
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
        Kind::Path => {
            let c = crate::paint::crumb_layout(app);
            let end = c.last().map_or(l.status.x, |c| c.0.r());
            Rect::new(l.status.x, l.status.y, end - l.status.x, l.status.h)
        }
        Kind::Palette => crate::palette::parts(app).card,
        Kind::Batch => crate::batch::parts(app).sheet,
        Kind::Status => l.status,
        Kind::Settings => crate::settings::card(app),
        Kind::Setting(c) => setting(app, *c).map_or(Rect::default(), |e| e.2),
        Kind::PickBar => l.pick.unwrap_or_default(),
    }
}

fn screen_rect(app: &App, r: Rect) -> UiaRect {
    let s = app.scale;
    let mut p = POINT { x: (r.x * s).round() as i32, y: (r.y * s).round() as i32 };
    unsafe {
        let _ = ClientToScreen(app.hwnd, &mut p);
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
        _ => false,
    }
}

/// The element with keyboard focus inside the window (None: an edit field or nothing).
fn focused(app: &App) -> Option<Kind> {
    if app.settings.is_some() {
        return crate::settings::focused(app).map(Kind::Setting);
    }
    match app.focus {
        Focus::Content => match app.tab().sel.focus.filter(|&f| f < app.tab().entries.len()) {
            Some(f) => Some(item(app, f)),
            None => Some(Kind::Content),
        },
        Focus::Sidebar if app.sidebar_on => Some(Kind::Sidebar),
        _ => None,
    }
}

fn place_selected(app: &App, k: usize) -> bool {
    match app.side_rows.get(k) {
        Some(Row::Item { loc, .. }) => &app.tab().loc == loc,
        Some(Row::Tag(i)) => app.tab().loc == crate::app::Loc::Tag(*i),
        _ => false,
    }
}

fn runtime_id(k: &Kind) -> [i32; 3] {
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
        Kind::Sidebar => (3, 0),
        Kind::Place(_, key) => (4, hash(key)),
        Kind::Content => (5, 0),
        Kind::Item(_, p) => (6, hash(&p.to_string_lossy())),
        Kind::Status => (7, 0),
        Kind::PickBar => (9, 0),
        Kind::Settings => (10, 0),
        Kind::Setting(c) => (11, *c as i32),
    };
    [UiaAppendRuntimeId as i32, tag, id]
}

fn int_array(v: &[i32]) -> *mut SAFEARRAY {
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
    IScrollItemProvider
)]
struct Node {
    hwnd: isize,
    kind: Kind,
}

fn node(hwnd: isize, kind: Kind) -> Node {
    Node { hwnd, kind }
}

fn root(hwnd: isize) -> IRawElementProviderSimple {
    Root { hwnd }.into()
}

fn fragment(hwnd: isize, k: Option<Kind>) -> Result<IRawElementProviderFragment> {
    match k {
        Some(k) => Ok(node(hwnd, k).into()),
        None => none(),
    }
}

const OPTIONS: ProviderOptions = ProviderOptions(ProviderOptions_ServerSideProvider.0 | ProviderOptions_UseComThreading.0);

impl IRawElementProviderSimple_Impl for Root_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(OPTIONS)
    }
    fn GetPatternProvider(&self, _: UIA_PATTERN_ID) -> Result<IUnknown> {
        none()
    }
    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        // The window's own name and type come from the host (its title, "okno").
        Ok(match id {
            UIA_ProviderDescriptionPropertyId => VARIANT::from("fm"),
            _ => VARIANT::default(),
        })
    }
    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        unsafe { UiaHostProviderFromHwnd(HWND(self.hwnd as *mut c_void)) }
    }
}

impl IRawElementProviderFragment_Impl for Root_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let app = app_at(self.hwnd)?;
        let v = top_level(app);
        match direction {
            NavigateDirection_FirstChild => fragment(self.hwnd, v.first().cloned()),
            NavigateDirection_LastChild => fragment(self.hwnd, v.last().cloned()),
            _ => none(), // parent and siblings: the host window's
        }
    }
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
    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(Root { hwnd: self.hwnd }.into())
    }
}

impl IRawElementProviderFragmentRoot_Impl for Root_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        let app = app_at(self.hwnd)?;
        let mut p = POINT { x: x as i32, y: y as i32 };
        unsafe {
            let _ = ScreenToClient(app.hwnd, &mut p);
        }
        let (cx, cy) = (p.x as f32 / app.scale, p.y as f32 / app.scale);
        let l = &app.lay;
        let k = match app.hit(cx, cy) {
            Hit::Settings(c) => Some(if setting(app, c).is_some() { Kind::Setting(c) } else { Kind::Settings }),
            Hit::Row(i) => Some(item(app, i)),
            Hit::SideRow(k) => app.side_rows.get(k).and_then(place_key).map(|key| Kind::Place(k, key)),
            Hit::Group(g) => group(app, g),
            Hit::TabClose(i) => Some(Kind::Button(Hit::Tab(i))),
            Hit::PaletteCard => Some(Kind::Palette),
            h if controls(app, &bar_of(h)).contains(&h) => Some(Kind::Button(h)),
            _ if app.batch.is_some() => Some(Kind::Batch),
            _ if app.palette.is_some() => Some(Kind::Palette),
            _ if l.pick.is_some_and(|r| r.contains(cx, cy)) => Some(Kind::PickBar),
            _ if l.preview.is_some_and(|r| r.contains(cx, cy)) => Some(Kind::Pane),
            _ if l.body.contains(cx, cy) => Some(Kind::Content),
            _ if app.sidebar_on && l.sidebar.contains(cx, cy) => Some(Kind::Sidebar),
            _ if l.toolbar.contains(cx, cy) => Some(Kind::Toolbar),
            _ if l.status.contains(cx, cy) => Some(Kind::Status),
            _ => None,
        };
        fragment(self.hwnd, k)
    }
    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        let app = app_at(self.hwnd)?;
        fragment(self.hwnd, focused(app))
    }
}

impl Node_Impl {
    /// The live element, or "not available" when it is gone.
    fn live(&self) -> Result<(&'static App, Kind)> {
        let app = app_at(self.hwnd)?;
        let k = resolve(app, &self.kind).ok_or_else(gone)?;
        Ok((app, k))
    }
    fn simple(&self, k: Kind) -> IRawElementProviderSimple {
        node(self.hwnd, k).into()
    }
}

impl IRawElementProviderSimple_Impl for Node_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(OPTIONS)
    }
    fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
        let (app, k) = self.live()?;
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
            Kind::Content | Kind::Sidebar | Kind::Tabs => pattern == UIA_SelectionPatternId,
            Kind::Item(..) => [UIA_SelectionItemPatternId, UIA_InvokePatternId, UIA_ScrollItemPatternId].contains(&pattern),
            Kind::Place(..) => [UIA_SelectionItemPatternId, UIA_InvokePatternId].contains(&pattern),
            Kind::Button(Hit::IconSlider) => pattern == UIA_RangeValuePatternId,
            Kind::Button(h) => pattern == UIA_InvokePatternId || pattern == UIA_SelectionItemPatternId && button_picked(app, h).is_some(),
            _ => false,
        };
        if has { Ok(node(self.hwnd, k).into()) } else { none() }
    }
    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        let (app, k) = self.live()?;
        let control = |c: UIA_CONTROLTYPE_ID| VARIANT::from(c.0);
        let v = match (&k, id) {
            (_, UIA_ProviderDescriptionPropertyId) => VARIANT::from("fm"),
            (_, UIA_IsEnabledPropertyId) => VARIANT::from(match k {
                Kind::Button(h) => button_enabled(app, h),
                _ => true,
            }),
            (_, UIA_IsOffscreenPropertyId) => VARIANT::from(offscreen(app, &k)),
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
            (Kind::Button(h), UIA_ControlTypePropertyId) => control(button_type(app, *h)),
            (Kind::Button(h), UIA_NamePropertyId) => VARIANT::from(button_name(app, *h).as_str()),
            // "2 z 3" is the reader's own wording.
            (Kind::Button(Hit::Tab(i)), UIA_PositionInSetPropertyId) => VARIANT::from(*i as i32 + 1),
            (Kind::Button(Hit::Tab(_)), UIA_SizeOfSetPropertyId) => VARIANT::from(app.tabs.len() as i32),
            (Kind::Tabs, UIA_ControlTypePropertyId) => control(UIA_TabControlTypeId),
            (Kind::Tabs, UIA_NamePropertyId) => VARIANT::from("Karty"),
            (Kind::Scope, UIA_ControlTypePropertyId) => control(UIA_GroupControlTypeId),
            (Kind::Scope, UIA_NamePropertyId) => VARIANT::from("Kde hledat"),
            (Kind::Headers, UIA_ControlTypePropertyId) => control(UIA_HeaderControlTypeId),
            (Kind::Headers, UIA_NamePropertyId) => VARIANT::from("Záhlaví sloupců"),
            (Kind::Path, UIA_ControlTypePropertyId) => control(UIA_ToolBarControlTypeId),
            (Kind::Path, UIA_NamePropertyId) => VARIANT::from("Cesta"),
            (Kind::Palette, UIA_ControlTypePropertyId) => control(UIA_ListControlTypeId),
            (Kind::Palette, UIA_NamePropertyId) => VARIANT::from("Příkazy"),
            (Kind::Batch, UIA_ControlTypePropertyId) => control(UIA_GroupControlTypeId),
            (Kind::Batch, UIA_NamePropertyId) => VARIANT::from("Hromadné přejmenování"),
            (Kind::Group(..), UIA_ControlTypePropertyId) => control(UIA_TextControlTypeId),
            (Kind::Group(g, label), UIA_NamePropertyId) => {
                VARIANT::from(format!("{label}, {}", fsys::format_count(app.tab().groups[*g].len)).as_str())
            }
            (Kind::Pane, UIA_ControlTypePropertyId) => control(UIA_PaneControlTypeId),
            (Kind::Pane, UIA_NamePropertyId) => VARIANT::from(pane_text(app).as_str()),
            (Kind::Button(_), UIA_IsKeyboardFocusablePropertyId) => VARIANT::from(false),
            (Kind::Sidebar, UIA_ControlTypePropertyId) => control(UIA_ListControlTypeId),
            (Kind::Sidebar, UIA_NamePropertyId) => VARIANT::from("Postranní panel"),
            (Kind::Place(..), UIA_ControlTypePropertyId) => control(UIA_ListItemControlTypeId),
            (Kind::Place(i, _), UIA_NamePropertyId) => VARIANT::from(app.side_rows.get(*i).and_then(place_label).unwrap_or_default().as_str()),
            (Kind::Content, UIA_ControlTypePropertyId) => control(UIA_ListControlTypeId),
            (Kind::Content, UIA_NamePropertyId) => VARIANT::from(app.tab().loc.title().as_str()),
            (Kind::Content, UIA_IsKeyboardFocusablePropertyId) => VARIANT::from(true),
            (Kind::Content, UIA_HasKeyboardFocusPropertyId) => VARIANT::from(has_focus(app) && focused(app) == Some(Kind::Content)),
            (Kind::Item(..), UIA_ControlTypePropertyId) => control(UIA_ListItemControlTypeId),
            (Kind::Item(i, _), UIA_NamePropertyId) => VARIANT::from(app.tab().entries[*i].shown(app.prefs.show_ext)),
            (Kind::Item(i, _), UIA_ItemTypePropertyId) => VARIANT::from(crate::fsys::kind_name(&app.tab().entries[*i]).as_str()),
            (Kind::Item(i, _), UIA_HelpTextPropertyId) => VARIANT::from(describe(app, &app.tab().entries[*i]).as_str()),
            (Kind::Item(i, _), UIA_PositionInSetPropertyId) => VARIANT::from(*i as i32 + 1),
            (Kind::Item(..), UIA_SizeOfSetPropertyId) => VARIANT::from(app.tab().entries.len() as i32),
            (Kind::Item(..), UIA_IsKeyboardFocusablePropertyId) => VARIANT::from(true),
            (Kind::Item(..), UIA_HasKeyboardFocusPropertyId) => VARIANT::from(has_focus(app) && focused(app).as_ref() == Some(&k)),
            (Kind::Status, UIA_ControlTypePropertyId) => control(UIA_StatusBarControlTypeId),
            (Kind::Status, UIA_NamePropertyId) => VARIANT::from(crate::paint::status_text(app).as_str()),
            _ => VARIANT::default(),
        };
        Ok(v)
    }
    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        none()
    }
}

/// "Dokument PDF, 48,0 kB, změněno Dnes 4:35" (what a reader adds after the name).
fn describe(app: &App, e: &crate::fsys::Entry) -> String {
    let mut parts = vec![crate::fsys::kind_name(e)];
    if e.size_known() {
        parts.push(crate::fsys::format_size(e.size));
    }
    let date = crate::fsys::format_date(e.modified);
    if !date.is_empty() {
        parts.push(format!("{} {date}", app.date_word().to_lowercase()));
    }
    parts.join(", ")
}

/// The preview pane in words: the item it shows and its facts.
fn pane_text(app: &App) -> String {
    let t = app.tab();
    match t.sel.focus.filter(|&f| t.sel.is(f)).or(t.sel.first()).and_then(|i| t.entries.get(i)) {
        Some(e) => format!("Náhled: {}, {}", e.name, describe(app, e)),
        None => "Náhled".into(),
    }
}

fn has_focus(app: &App) -> bool {
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() == app.hwnd }
}

impl IRawElementProviderFragment_Impl for Node_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let (app, k) = self.live()?;
        match direction {
            NavigateDirection_Parent => match parent(&k) {
                Some(p) => fragment(self.hwnd, Some(p)),
                None => Ok(Root { hwnd: self.hwnd }.into()),
            },
            NavigateDirection_NextSibling => fragment(self.hwnd, sibling(app, &k, true)),
            NavigateDirection_PreviousSibling => fragment(self.hwnd, sibling(app, &k, false)),
            NavigateDirection_FirstChild => fragment(self.hwnd, first_child(app, &k, false)),
            NavigateDirection_LastChild => fragment(self.hwnd, first_child(app, &k, true)),
            _ => none(),
        }
    }
    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        Ok(int_array(&runtime_id(&self.kind)))
    }
    fn BoundingRectangle(&self) -> Result<UiaRect> {
        let (app, k) = self.live()?;
        let r = rect_of(app, &k);
        let r = match k {
            Kind::Item(..) | Kind::Group(..) => clipped(r, app.lay.body),
            Kind::Place(..) => clipped(r, app.lay.sidebar),
            _ => r,
        };
        Ok(screen_rect(app, r))
    }
    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn SetFocus(&self) -> Result<()> {
        let (_, k) = self.live()?;
        post(self.hwnd, Action::Focus(k));
        Ok(())
    }
    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(Root { hwnd: self.hwnd }.into())
    }
}

impl ISelectionProvider_Impl for Node_Impl {
    fn GetSelection(&self) -> Result<*mut SAFEARRAY> {
        let (app, k) = self.live()?;
        let v: Vec<IRawElementProviderSimple> = match k {
            // shortcut: at most 5000 selected items are reported; Ctrl+A in a huge folder stays fast.
            Kind::Content => app.tab().sel.indices().into_iter().take(5000).map(|i| self.simple(item(app, i))).collect(),
            Kind::Sidebar => places(app)
                .into_iter()
                .filter(|&p| place_selected(app, p))
                .map(|p| self.simple(place(app, p)))
                .collect(),
            Kind::Tabs => vec![self.simple(Kind::Button(Hit::Tab(app.cur)))],
            _ => return Err(not_now()),
        };
        Ok(provider_array(&v))
    }
    fn CanSelectMultiple(&self) -> Result<BOOL> {
        let (_, k) = self.live()?;
        Ok((k == Kind::Content).into())
    }
    fn IsSelectionRequired(&self) -> Result<BOOL> {
        Ok(false.into())
    }
}

impl ISelectionItemProvider_Impl for Node_Impl {
    fn Select(&self) -> Result<()> {
        let (_, k) = self.live()?;
        post(self.hwnd, Action::Select(k, SelOp::Only));
        Ok(())
    }
    fn AddToSelection(&self) -> Result<()> {
        match self.live()? {
            (_, k @ Kind::Item(..)) => post(self.hwnd, Action::Select(k, SelOp::Add)),
            (app, Kind::Place(i, _)) if place_selected(app, i) => {}
            (app, Kind::Button(h)) if button_picked(app, h) == Some(true) => {}
            _ => return Err(not_now()), // one place at a time
        }
        Ok(())
    }
    fn RemoveFromSelection(&self) -> Result<()> {
        match self.live()? {
            (_, k @ Kind::Item(..)) => post(self.hwnd, Action::Select(k, SelOp::Remove)),
            (app, Kind::Place(i, _)) if !place_selected(app, i) => {}
            (app, Kind::Button(h)) if button_picked(app, h) == Some(false) => {}
            _ => return Err(not_now()),
        }
        Ok(())
    }
    fn IsSelected(&self) -> Result<BOOL> {
        let (app, k) = self.live()?;
        Ok(match k {
            Kind::Item(i, _) => app.tab().sel.is(i),
            Kind::Place(i, _) => place_selected(app, i),
            Kind::Button(h) => button_picked(app, h) == Some(true),
            Kind::Setting(c) => matches!(setting(app, c), Some((_, crate::settings::Role::Radio(true), _))),
            _ => false,
        }
        .into())
    }
    fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
        let (_, k) = self.live()?;
        match k {
            Kind::Item(..) => Ok(self.simple(Kind::Content)),
            Kind::Place(..) => Ok(self.simple(Kind::Sidebar)),
            Kind::Setting(_) => Ok(self.simple(Kind::Settings)),
            Kind::Button(h) => Ok(self.simple(bar_of(h))),
            _ => none(),
        }
    }
}

impl IInvokeProvider_Impl for Node_Impl {
    fn Invoke(&self) -> Result<()> {
        let (app, k) = self.live()?;
        if let Kind::Button(h) = k {
            if !button_enabled(app, h) {
                return Err(Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTENABLED as i32)));
            }
        }
        post(self.hwnd, Action::Invoke(k));
        Ok(())
    }
}

impl IToggleProvider_Impl for Node_Impl {
    fn Toggle(&self) -> Result<()> {
        let (_, k) = self.live()?;
        post(self.hwnd, Action::Invoke(k));
        Ok(())
    }
    fn ToggleState(&self) -> Result<ToggleState> {
        let (app, k) = self.live()?;
        let on = matches!(k, Kind::Setting(c) if matches!(setting(app, c), Some((_, crate::settings::Role::Check(true), _))));
        Ok(if on { ToggleState_On } else { ToggleState_Off })
    }
}

/// The icon size slider.
impl IRangeValueProvider_Impl for Node_Impl {
    fn SetValue(&self, v: f64) -> Result<()> {
        let (_, k) = self.live()?;
        post(self.hwnd, Action::Set(k, v.clamp(32.0, 256.0) as f32));
        Ok(())
    }
    fn Value(&self) -> Result<f64> {
        Ok(self.live()?.0.prefs.icon_size as f64)
    }
    fn IsReadOnly(&self) -> Result<BOOL> {
        Ok(false.into())
    }
    fn Maximum(&self) -> Result<f64> {
        Ok(256.0)
    }
    fn Minimum(&self) -> Result<f64> {
        Ok(32.0)
    }
    fn LargeChange(&self) -> Result<f64> {
        Ok(32.0)
    }
    fn SmallChange(&self) -> Result<f64> {
        Ok(16.0)
    }
}

impl IScrollItemProvider_Impl for Node_Impl {
    fn ScrollIntoView(&self) -> Result<()> {
        let (_, k) = self.live()?;
        post(self.hwnd, Action::Reveal(k));
        Ok(())
    }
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
    Select(Kind, SelOp),
    Focus(Kind),
    Reveal(Kind),
    /// The slider's value.
    Set(Kind, f32),
}

fn post(hwnd: isize, a: Action) {
    let b = Box::into_raw(Box::new(a));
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
    let a = unsafe { Box::from_raw(l.0 as *mut Action) };
    // Not under a press or drag, nor inside a menu (its commands read the selection when
    // chosen): the item under the pointer or a menu's target must not change. Dropped, as a
    // click there would be.
    if !matches!(app.drag, crate::app::Drag::None) || matches!(app.pressed, Hit::Row(_)) || in_menu() {
        return;
    }
    // An open rename closes first, as a click would (the action may move or replace the rows).
    crate::win::end_rename(app);
    let k = match &*a {
        Action::Invoke(k) | Action::Select(k, _) | Action::Focus(k) | Action::Reveal(k) | Action::Set(k, _) => resolve(app, k),
    };
    let Some(k) = k else { return };
    // Under a sheet only its own elements answer.
    if app.sheet_open() && !matches!(k, Kind::Setting(_) | Kind::Button(Hit::Palette(_) | Hit::Batch(_))) {
        return;
    }
    match (*a, k) {
        (Action::Invoke(_) | Action::Select(_, SelOp::Only), Kind::Setting(c)) => crate::settings::click(app, c),
        (Action::Invoke(_), Kind::Item(i, _)) => app.open(i, false),
        (Action::Invoke(_) | Action::Select(_, SelOp::Only), Kind::Place(i, _)) => app.activate(Hit::SideRow(i)),
        (Action::Set(_, v), Kind::Button(Hit::IconSlider)) => {
            app.prefs.icon_size = v;
            app.relayout();
        }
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
        (Action::Reveal(_), Kind::Item(i, _)) => app.reveal(i),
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

#[derive(Clone, PartialEq, Default)]
struct Seen {
    /// The place and its list: a change re-reads the children.
    list: (String, usize, Option<PathBuf>, Option<PathBuf>),
    focus: Option<Kind>,
    /// The short message in the status bar and the palette's picked row: focus never goes to
    /// either, so they are announced.
    note: Option<crate::app::Note>,
    row: Option<String>,
    /// Count and the first selected item's path (an index moves when the list reloads).
    selection: (usize, Option<PathBuf>),
}

thread_local! {
    static SEEN: RefCell<HashMap<isize, Seen>> = RefCell::new(HashMap::new());
}

fn seen(app: &App) -> Seen {
    let t = app.tab();
    let n = t.entries.len();
    Seen {
        list: (t.loc.title(), n, (n > 0).then(|| t.path_of(0)), (n > 0).then(|| t.path_of(n - 1))),
        focus: if has_focus(app) { focused(app) } else { None },
        note: app.status_note.clone(),
        row: crate::palette::rows(app).into_iter().find(|r| r.1).map(|r| r.0),
        selection: (t.sel.count(), t.sel.first().map(|i| t.path_of(i))),
    }
}

/// After every paint (every state change paints): tells listening clients what changed.
/// Runs on the window's own turn, never inside a provider call.
pub fn after_paint(app: &App) {
    if !unsafe { UiaClientsAreListening() }.as_bool() {
        return;
    }
    let now = seen(app);
    let key = app.hwnd.0 as isize;
    let Some(prev) = SEEN.with(|s| s.borrow_mut().insert(key, now.clone())) else { return };
    let hwnd = key;
    unsafe {
        if prev.list != now.list {
            let content: IRawElementProviderSimple = node(hwnd, Kind::Content).into();
            let mut id = runtime_id(&Kind::Content);
            let _ = UiaRaiseStructureChangedEvent(&content, StructureChangeType_ChildrenInvalidated, id.as_mut_ptr(), id.len() as i32);
        }
        let say = |text: &str, kind| {
            let status: IRawElementProviderSimple = node(hwnd, Kind::Status).into();
            let _ = UiaRaiseNotificationEvent(&status, kind, NotificationProcessing_ImportantMostRecent, &BSTR::from(text), &BSTR::from("fm"));
        };
        if let Some(n) = now.note.as_ref().filter(|_| prev.note != now.note) {
            say(&n.text, if n.bad { NotificationKind_ActionAborted } else { NotificationKind_ActionCompleted });
        }
        if let Some(r) = now.row.as_ref().filter(|_| prev.row != now.row) {
            say(r, NotificationKind_Other);
        }
        // By identity: the same item at another row (a reload, a re-sort) did not change.
        if prev.focus.as_ref().map(runtime_id) != now.focus.as_ref().map(runtime_id) {
            if let Some(k) = &now.focus {
                let p: IRawElementProviderSimple = node(hwnd, k.clone()).into();
                let _ = UiaRaiseAutomationEvent(&p, UIA_AutomationFocusChangedEventId);
            }
        }
        if prev.selection != now.selection {
            match (now.selection.0, app.tab().sel.first()) {
                (1, Some(i)) => {
                    let p: IRawElementProviderSimple = node(hwnd, item(app, i)).into();
                    let _ = UiaRaiseAutomationEvent(&p, UIA_SelectionItem_ElementSelectedEventId);
                }
                _ => {
                    let p: IRawElementProviderSimple = node(hwnd, Kind::Content).into();
                    let _ = UiaRaiseAutomationEvent(&p, UIA_Selection_InvalidatedEventId);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_ids_are_stable_and_distinct() {
        let a = runtime_id(&Kind::Item(0, PathBuf::from(r"C:\a\b.txt")));
        let b = runtime_id(&Kind::Item(7, PathBuf::from(r"C:\a\b.txt")));
        let c = runtime_id(&Kind::Item(0, PathBuf::from(r"C:\a\c.txt")));
        assert_eq!(a, b, "the index is only a hint");
        assert_ne!(a, c);
        assert_ne!(runtime_id(&Kind::Content), runtime_id(&Kind::Toolbar));
        assert_eq!(a[0], UiaAppendRuntimeId as i32);
    }

    #[test]
    fn clipping_keeps_the_visible_part() {
        let r = clipped(Rect::new(0.0, 90.0, 100.0, 26.0), Rect::new(0.0, 100.0, 100.0, 300.0));
        assert_eq!((r.y, r.h), (100.0, 16.0));
        let r = clipped(Rect::new(0.0, 0.0, 10.0, 10.0), Rect::new(50.0, 50.0, 10.0, 10.0));
        assert_eq!((r.w, r.h), (0.0, 0.0));
    }
}
