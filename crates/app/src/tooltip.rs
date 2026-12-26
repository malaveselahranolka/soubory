//! Tooltips: Windows' own tooltip window, shown after the pointer has rested on something for as
//! long as elsewhere in Windows. Buttons say their name and shortcut, cut texts are shown whole,
//! files give their kind, size and date.
use crate::app::{App, Hit, Loc, View};
use crate::columns;
use crate::fsys::{self, Entry};
use crate::gfx::Font;
use crate::panes;
use crate::sidebar::Row;
use std::cell::RefCell;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::SystemParametersInfoForDpi;
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, w};

pub const TIMER_TIP: usize = 0xC3;
/// „…“ on the path bar.
pub const PATH_MORE: &str = "Nadřazené složky, které se sem nevešly";
/// A tip goes away on its own after this long.
const STAYS: u32 = 12_000;

#[derive(Default)]
struct State {
    /// The tooltip window, its owner, and the scale and theme it was made for.
    tip: Option<(HWND, HWND, f32, bool)>,
    font: Option<HFONT>,
    /// What the pointer rests on: the item, whether it is on the item's name, and the tab.
    on: (Hit, bool, usize),
    shown: bool,
    /// When the last tip went: the next one comes sooner while the pointer goes along a toolbar.
    gone: Option<Instant>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::default();
}

/// The pointer moved (App::mouse_move, after the hover is known).
pub fn moved(app: &mut App, x: f32) {
    if app.hwnd.is_invalid() {
        return;
    }
    let (k, h) = panes::pointed(app);
    let on = (h, matches!(h, Hit::Row(i) if panes::with_pane(app, k, |a| a.on_name(i, x) || crate::dups::on_advice(a, i, x))), k);
    let (same, soon) = ST.with(|s| {
        let s = s.borrow();
        (s.on == on, s.shown || s.gone.is_some_and(|t| t.elapsed() < Duration::from_millis(300)))
    });
    if same {
        return;
    }
    hide(app.hwnd);
    ST.with(|s| s.borrow_mut().on = on);
    if let Hit::Row(i) = on.0 {
        let (p, e) = (app.tabs[k].path_of(i), app.tabs[k].entries[i].clone());
        crate::media::soon(app, &p, &e);
    }
    // Nothing is asked for while a sheet is open or a file dragged; the timer checks again.
    let wait = unsafe { GetDoubleClickTime() };
    if on.0 != Hit::None {
        unsafe {
            SetTimer(Some(app.hwnd), TIMER_TIP, if soon && !matches!(on.0, Hit::Row(_) | Hit::ColRow(..)) { wait / 5 } else { wait }, None);
        }
    }
}

/// Any press, key, wheel turn or a pointer that left: the tip goes and stays away until the
/// pointer is on something else.
pub fn hide(hwnd: HWND) {
    // No borrow is held while a message is sent: it may come back to the window.
    let tip = ST.with(|s| {
        let mut s = s.borrow_mut();
        let shown = std::mem::take(&mut s.shown);
        if shown {
            s.gone = Some(Instant::now());
        }
        s.tip.filter(|_| shown)
    });
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_TIP);
        if let Some((tip, owner, ..)) = tip {
            let ti = info(owner, PWSTR::null());
            SendMessageW(tip, TTM_TRACKACTIVATE, Some(WPARAM(0)), Some(LPARAM(&ti as *const _ as isize)));
        }
    }
}

/// Messages that end a tip, or the wait for one.
pub fn message(hwnd: HWND, msg: u32) {
    if matches!(
        msg,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_KEYDOWN | WM_SYSKEYDOWN | WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_ACTIVATE | 0x02A3 | WM_ENTERSIZEMOVE | WM_ENTERMENULOOP | WM_CLOSE
    ) {
        hide(hwnd);
        // 0x02A3 is WM_MOUSELEAVE: coming back to the same thing asks again.
        if msg == 0x02A3 {
            ST.with(|s| s.borrow_mut().on = (Hit::None, false, 0));
        }
    }
    if msg == WM_DESTROY {
        ST.with(|s| {
            let mut s = s.borrow_mut();
            // The tooltip window goes with its owner.
            s.tip.take_if(|t| t.1 == hwnd);
        });
    }
}

/// TIMER_TIP: the pointer has rested long enough, or the tip has been there long enough.
pub fn tick(app: &mut App) {
    unsafe {
        let _ = KillTimer(Some(app.hwnd), TIMER_TIP);
        let (on, shown) = ST.with(|s| (s.borrow().on, s.borrow().shown));
        let mut pt = POINT::default();
        let free = matches!(app.drag, crate::app::Drag::None) && app.pressed == Hit::None;
        if shown || !free || app.sheet_open() || (on.2, on.0) != panes::pointed(app) || GetCursorPos(&mut pt).is_err() || WindowFromPoint(pt) != app.hwnd {
            hide(app.hwnd);
            return;
        }
        if let Some(text) = panes::with_pane(app, on.2, |a| text(a, on.0, on.1)) {
            show(app, &text, pt);
            SetTimer(Some(app.hwnd), TIMER_TIP, STAYS, None);
        }
    }
}

fn info(owner: HWND, text: PWSTR) -> TTTOOLINFOW {
    TTTOOLINFOW {
        cbSize: size_of::<TTTOOLINFOW>() as u32,
        uFlags: TTF_IDISHWND | TTF_TRACK | TTF_ABSOLUTE | TTF_TRANSPARENT,
        hwnd: owner,
        uId: owner.0 as usize,
        lpszText: text,
        ..Default::default()
    }
}

pub fn show(app: &App, text: &str, pt: POINT) {
    show_in(app.hwnd, app.scale, app.theme.is_dark(), text, pt);
}

/// In any of fm's windows. It ends by itself only with [`TIMER_TIP`] of that window.
pub fn show_in(hwnd: HWND, scale: f32, dark: bool, text: &str, pt: POINT) {
    let mut w: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let made_for = (hwnd, scale, dark);
    unsafe {
        let tip = match ST.with(|s| s.borrow().tip) {
            Some(t) if (t.1, t.2, t.3) == made_for => t.0,
            old => {
                if let Some(old) = old {
                    let _ = DestroyWindow(old.0);
                }
                let Some(tip) = create(hwnd, scale, dark) else { return };
                ST.with(|s| s.borrow_mut().tip = Some((tip, made_for.0, made_for.1, made_for.2)));
                tip
            }
        };
        let ti = info(hwnd, PWSTR(w.as_mut_ptr()));
        let l = Some(LPARAM(&ti as *const _ as isize));
        SendMessageW(tip, TTM_UPDATETIPTEXTW, None, l);
        let size = SendMessageW(tip, TTM_GETBUBBLESIZE, None, l).0 as u32;
        let (tw, th) = ((size & 0xFFFF) as i32, (size >> 16) as i32);
        // Below the pointer, as everywhere; above it or further left at the screen's edge.
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut mi);
        let below = pt.y + (20.0 * scale) as i32;
        let y = if below + th > mi.rcWork.bottom { pt.y - th - (4.0 * scale) as i32 } else { below };
        let x = pt.x.min(mi.rcWork.right - tw).max(mi.rcWork.left);
        SendMessageW(tip, TTM_TRACKPOSITION, None, Some(LPARAM(((y as u32) << 16 | (x as u32 & 0xFFFF)) as i32 as isize)));
        SendMessageW(tip, TTM_TRACKACTIVATE, Some(WPARAM(1)), l);
        ST.with(|s| s.borrow_mut().shown = true);
    }
}

unsafe fn create(hwnd: HWND, scale: f32, dark: bool) -> Option<HWND> {
    unsafe {
        let _ = InitCommonControlsEx(&INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_BAR_CLASSES });
        let tip = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
            TOOLTIPS_CLASSW,
            PCWSTR::null(),
            WS_POPUP | WINDOW_STYLE(TTS_NOPREFIX | TTS_ALWAYSTIP),
            0,
            0,
            0,
            0,
            Some(hwnd),
            None,
            None,
            None,
        )
        .ok()?;
        let _ = SetWindowTheme(tip, if dark { w!("DarkMode_Explorer") } else { PCWSTR::null() }, PCWSTR::null());
        let mut m = NONCLIENTMETRICSW { cbSize: size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        if SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS.0, m.cbSize, Some(&mut m as *mut _ as *mut _), 0, (scale * 96.0).round() as u32).is_ok() {
            let font = CreateFontIndirectW(&m.lfStatusFont);
            SendMessageW(tip, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(0)));
            // The tooltip made before this one is gone, its font is free.
            if let Some(old) = ST.with(|s| s.borrow_mut().font.replace(font)) {
                let _ = DeleteObject(old.into());
            }
        }
        // Lets a text break into lines.
        SendMessageW(tip, TTM_SETMAXTIPWIDTH, None, Some(LPARAM((440.0 * scale) as isize)));
        let ti = info(hwnd, PWSTR(w!("").as_ptr() as *mut _));
        SendMessageW(tip, TTM_ADDTOOLW, None, Some(LPARAM(&ti as *const _ as isize)));
        Some(tip)
    }
}

// ---- what a tip says --------------------------------------------------------------------------------------

/// `whole` when it does not fit `w`.
fn cut(app: &App, whole: &str, font: Font, w: f32) -> Option<String> {
    app.gfx().is_some_and(|g| g.measure(whole, font) > w + 0.5).then(|| whole.to_string())
}

pub fn text(app: &App, on: Hit, on_name: bool) -> Option<String> {
    let l = &app.lay;
    Some(match on {
        Hit::SidebarBtn => format!("{} (Ctrl+Shift+S)", crate::uia::button_name(app, on)),
        Hit::Back => "Zpět (Alt+←)".into(),
        Hit::Fwd => "Vpřed (Alt+→)".into(),
        Hit::Up => "Nahoru (Alt+↑)".into(),
        Hit::View(k) => format!("{} (Ctrl+{})", crate::uia::button_name(app, on), k + 1),
        Hit::ViewMenu | Hit::More => crate::uia::button_name(app, on),
        // The open field says so itself.
        Hit::Search if l.search_icon => "Hledat (Ctrl+F)".into(),
        Hit::NewTab => "Nová karta (Ctrl+T)".into(),
        Hit::Progress => crate::progress::view::tip()?,
        Hit::Shelf(p) => crate::shelfbar::tip(app, p)?,
        Hit::Scope(k) if app.tab().compare.is_some() => crate::compare::tip(app, k)?,
        Hit::Scope(k) if matches!(app.tab().loc, Loc::Search { .. }) && crate::search::pills(app).get(k)?.0 == crate::search::Pill::Rest => crate::search::status(app)?,
        Hit::Scope(k) if crate::placebar::above(app) == Some(crate::placebar::Above::Search) => {
            let w = app.scope_rects.borrow().get(k)?.w;
            cut(app, &crate::search::pills(app).get(k)?.1, Font::Small, w - 20.0)?
        }
        Hit::Sieve(k) => crate::sieve::value(app, k).and_then(|(s, w)| cut(app, &s, Font::Body, w))?,
        Hit::Preview(p) => app.pane.tip(p)?,
        Hit::TabClose(_) => "Zavřít kartu (Ctrl+W)".into(),
        Hit::PaneClose(_) => "Zavřít panel".into(),
        Hit::IconSlider => "Velikost ikon (Ctrl+kolečko myši)".into(),
        // A line for each half of a divided card.
        Hit::Tab(k) if panes::card(&app.tabs, k).len() > 1 => {
            let line = |t: &crate::app::Tab| t.loc.folder().map_or_else(|| t.loc.title(), |p| p.to_string_lossy().into_owned());
            app.tabs[panes::card(&app.tabs, k)].iter().map(line).collect::<Vec<_>>().join("\n")
        }
        Hit::Tab(k) => {
            let loc = &app.tabs.get(k)?.loc;
            match loc.folder() {
                Some(p) => p.to_string_lossy().into_owned(),
                None => cut(app, &loc.title(), Font::Small, crate::paint::tab_rect(app, k)?.w - 56.0)?,
            }
        }
        Hit::Crumb(k) => match crate::paint::crumb_path(app, k)? {
            Loc::Folder(p) | Loc::Usage { dir: p, .. } => cut(app, &fsys::display_name(&p), Font::Small, crate::paint::crumb_rect(app, k)?.w - 10.0).map(|_| p.to_string_lossy().into_owned())?,
            _ => return None,
        },
        Hit::PathMore => PATH_MORE.into(),
        Hit::CheckAll => "Vybrat vše (Ctrl+A)".into(),
        Hit::HeaderMenu(c) => format!("Filtrovat: {}", columns::title(&app.tab().loc, c)),
        Hit::SieveOff => format!("{}\nZrušit filtr (Esc)", crate::sieve::words(app.tab())),
        Hit::Header(c) => {
            let w = columns::rects(app).iter().find(|x| x.0 == c)?.2;
            cut(app, columns::title(&app.tab().loc, c), Font::Small, w - 30.0)?
        }
        Hit::SideRow(k) => match app.side_rows.get(k)? {
            row @ Row::Item { label, loc, eject, .. } => {
                let w = crate::paint::side_row_rect(app, k).w;
                let w = w - crate::tree::indent(row, w) - if *eject { 70.0 } else { 44.0 };
                let whole = cut(app, label, Font::Side, w);
                match loc.folder().and_then(crate::facts::drive_text) {
                    Some(space) => format!("{label}\n{space}"),
                    None => whole?,
                }
            }
            _ => return None,
        },
        Hit::Row(i) if on_name => {
            let e = app.tab().entries.get(i)?;
            let whole = match app.tab().view {
                View::List => {
                    let marks = crate::cloudstate::width(crate::cloudstate::of(&app.tab().path_of(i), e));
                    cut(app, e.shown(app.prefs.show_ext), Font::Body, crate::paint::name_col_width(app) - 36.0 - marks - crate::boxes::indent(app))
                }
                // Two lines; a word may leave some of the first one empty.
                View::Icons => cut(app, e.shown(app.prefs.show_ext), Font::Small, 1.7 * (crate::paint::tile_parts(app, i).1.w - 8.0)),
                View::Tiles => cut(app, e.shown(app.prefs.show_ext), Font::Body, crate::paint::tiles_parts(app, i).1.w),
                View::Columns => cut(app, e.shown(app.prefs.show_ext), Font::Body, crate::layout::COL_W - 70.0 - crate::boxes::indent(app)),
                View::Names => cut(app, e.shown(app.prefs.show_ext), Font::Body, crate::names::name_rect(app, app.item_rect(i)).w - crate::cloudstate::width(crate::cloudstate::known(&app.tab().path_of(i), e))),
                View::Gallery => Some(e.shown(app.prefs.show_ext).to_string()),
            };
            // Why this copy, in whole also where its column has no room.
            let why = crate::dups::advice(app.tab(), i);
            let about = about(&app.tab().path_of(i), e, whole);
            if why.is_empty() { about } else { format!("{why}\n{about}") }
        }
        Hit::ColRow(k, i) => {
            let t = app.tab();
            let p = if k < t.cols_left.len() { t.cols_left.get(k) } else { t.col_right.as_ref() }?;
            let e = p.entries.get(i)?;
            about(&e.path_in(&p.dir), e, cut(app, e.shown(app.prefs.show_ext), Font::Body, crate::layout::COL_W - 70.0 - crate::boxes::indent(app)))
        }
        _ => return None,
    })
}

/// Explorer's info tip: the name when it is cut, then what the listing already knows.
fn about(p: &std::path::Path, e: &Entry, name: Option<String>) -> String {
    let mut v: Vec<String> = name.into_iter().collect();
    if let Some(d) = e.full.as_deref().and_then(crate::facts::drive_text) {
        v.push(d);
        return v.join("\n");
    }
    v.push(format!("Druh: {}", columns::text(e, fsys::SortKey::Kind)));
    if e.size_known() {
        v.push(format!("Velikost: {}", fsys::format_size(e.size)));
    }
    if e.modified != 0 {
        v.push(format!("Změněno: {}", fsys::format_date(e.modified)));
    }
    v.extend(crate::media::tip(p, e));
    if e.is_placeholder() {
        v.push("Jen online, stáhne se při otevření".into());
    }
    let cloud = crate::cloudstate::text(p, e);
    if !cloud.is_empty() && cloud != "K dispozici online" {
        v.push(format!("Stav dostupnosti: {cloud}"));
    }
    // Attributes 0x800 and 0x4000: the only place that tells them.
    if e.attrs & 0x800 != 0 {
        v.push("Komprimováno systémem Windows".into());
    }
    if e.attrs & 0x4000 != 0 {
        v.push("Zašifrováno systémem Windows".into());
    }
    v.join("\n")
}
