//! `--dev-keys` steps for the list (scripts/dev only). They post window messages to fm's own
//! window or call its handlers; the system's mouse and keyboard are never touched.
use crate::app::{App, Drag};
use std::time::Instant;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::*;

/// `wheel:DELTA:X:Y`, `hwheel:…`, `down:X:Y`, `move:X:Y`, `up:X:Y` (DIPs), `view`, `perf:N`
/// (N frames, each scrolled a row further), `vmenu:K:MS[:PICK]`, `tip:X:Y`, `frame`, `sortby:K`, `reload`, `all`. False when the step is not one of these.
pub fn step(app: &mut App, step: &str, log: &mut String) -> bool {
    let mut it = step.split(':');
    let name = it.next().unwrap_or("");
    let v: Vec<f32> = it.filter_map(|p| p.parse().ok()).collect();
    let at = |x: f32, y: f32| LPARAM((((y * app.scale) as i32 as u32) << 16 | ((x * app.scale) as i32 as u32 & 0xFFFF)) as i32 as isize);
    let send = |m: u32, w: usize, l: LPARAM| unsafe {
        SendMessageW(app.hwnd, m, Some(WPARAM(w)), Some(l));
    };
    match (name, v.as_slice()) {
        ("wheel" | "hwheel", [d, x, y]) => {
            let p = crate::win::to_screen(app, *x, *y);
            let l = LPARAM(((p.y as u32) << 16 | (p.x as u32 & 0xFFFF)) as i32 as isize);
            send(if name == "wheel" { WM_MOUSEWHEEL } else { WM_MOUSEHWHEEL }, ((*d as i32 as u32) << 16) as usize, l);
        }
        ("down", [x, y]) => send(WM_LBUTTONDOWN, 1, at(*x, *y)),
        // Never a real drag out: without a button held, OLE would drop at the user's own pointer.
        ("move", [x, y]) if matches!(app.drag, Drag::Pending { at, band: None, .. } if (x - at.0).hypot(y - at.1) > 4.0) => {
            app.drag = Drag::None;
            app.pressed = crate::app::Hit::None;
            *log += &format!("would drag {} items out\n", app.tab().sel.count());
        }
        ("move", [x, y]) => send(WM_MOUSEMOVE, 1, at(*x, *y)),
        ("up", [x, y]) => send(WM_LBUTTONUP, 0, at(*x, *y)),
        ("view", _) => {
            let t = app.tab();
            let drag = match app.drag {
                Drag::None => "none",
                Drag::Band { .. } => "band",
                Drag::Pending { .. } => "pending",
                Drag::Scroll { .. } => "thumb",
                Drag::Page { .. } => "page",
                _ => "other",
            };
            *log += &format!("view {:?} {} items loading {} scroll {:.2} across {:.2}/{:.2} selected {} drag {drag} hover {:?} sidebar {} animations {} body {:?}\n", t.view, t.entries.len(), t.loading, t.scroll, t.scroll_x, t.col_scroll, t.sel.count(), app.hover, app.sidebar_on, crate::theme::animations_enabled(), app.lay.body);
        }
        // What each pane shows, the one in use first.
        ("panes", _) => {
            *log += &format!("panes of {} tabs, share {:?}, focus {:?}, title {:?}\n", app.tabs.len(), crate::panes::share(app), app.focus, unsafe {
                let mut b = [0u16; 260];
                let n = GetWindowTextW(app.hwnd, &mut b) as usize;
                String::from_utf16_lossy(&b[..n])
            });
            crate::panes::each_shown(app, |a| {
                let t = a.tab();
                let picked: Vec<_> = t.sel.indices().iter().map(|&i| t.entries[i].name.clone()).collect();
                *log += &format!("  {} {} {:?} {} items loading {} scroll {:.1} selected {picked:?} hover {:?} at {:?}\n", if a.guest { "beside" } else { "in use" }, if t.right { "right" } else { "left" }, t.view, t.entries.len(), t.loading, t.scroll, a.hover, a.lay.pane);
            });
        }
        // pdrop:N:MODS:HOLD:PATH: PATH held over row N of the other pane (`-` its empty part) for HOLD ms and
        // dropped, with the MK_ keys MODS.
        ("pdrop", _) => {
            let v: Vec<&str> = step.splitn(5, ':').collect();
            crate::droptarget::dev(app, &["--dev-drop", v[4], &format!("beside:{}", v[1]), v[3], "drop", "--dev-mods", v[2]].map(String::from));
        }
        ("mid", [x, y]) => {
            send(WM_MBUTTONDOWN, 0, at(*x, *y));
            send(WM_MBUTTONUP, 0, at(*x, *y));
        }
        // rpress:X:Y:MS[:PICK]: the right button as the window gets it, the menu taken as `menu` does.
        #[cfg(debug_assertions)]
        ("rpress", [x, y, ..]) => {
            crate::shell::menudev::arm(step.splitn(4, ':').nth(3).unwrap_or("300"));
            send(WM_RBUTTONDOWN, 2, at(*x, *y));
            send(WM_RBUTTONUP, 0, at(*x, *y));
            *log += &format!("{step}\n{}", crate::shell::menudev::log());
        }
        // The time the UI thread is held by a click on the column with this number.
        ("sortby", [k]) => {
            let key = [crate::fsys::SortKey::Name, crate::fsys::SortKey::Modified, crate::fsys::SortKey::Kind][*k as usize % 3];
            let s = Instant::now();
            app.set_sort(key);
            *log += &format!("click {key:?}: {:.1} ms, sorting {}\n", s.elapsed().as_secs_f32() * 1000.0, app.tab().loading);
        }
        ("reload", _) => {
            let s = Instant::now();
            app.reload(None);
            *log += &format!("reload: {:.1} ms, waiting {}\n", s.elapsed().as_secs_f32() * 1000.0, app.tab().loading);
        }
        // The window goes under the resting pointer: what a real hover does, without moving it.
        ("under", [x, y]) => unsafe {
            let (at, mut pt, mut r) = (crate::win::to_screen(app, *x, *y), Default::default(), Default::default());
            let _ = (GetCursorPos(&mut pt), GetWindowRect(app.hwnd, &mut r));
            let _ = SetWindowPos(app.hwnd, None, r.left + pt.x - at.x, r.top + pt.y - at.y, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
        },
        // Shows or hides the columns with these places in the header's menu, and sorts by the last.
        ("cols", ks) => {
            let all = crate::columns::choices(app);
            for k in ks {
                crate::columns::toggle(app, all[*k as usize]);
            }
            if let Some(k) = ks.last() {
                app.set_sort(all[*k as usize]);
            }
        }
        // 0 the ⋯ menu, 1 the column header's, 2 the folded view button's: MS on the screen, then
        // written out (and answered with PICK).
        #[cfg(debug_assertions)]
        ("vmenu", [k, ..]) => {
            crate::shell::menudev::arm(step.splitn(3, ':').nth(2).unwrap_or("300"));
            match *k as usize {
                0 => crate::shell::more_menu(app),
                1 => {
                    let h = app.lay.header.unwrap_or_default();
                    app.right_click(h.x + 60.0, h.cy(), crate::win::to_screen(app, h.x + 60.0, h.cy()));
                }
                _ => crate::viewmenu::view_menu(app),
            }
            *log += &format!("{step}\n{}", crate::shell::menudev::log());
        }
        ("size", [w, h]) => unsafe {
            let _ = SetWindowPos(app.hwnd, None, 0, 0, (w * app.scale) as i32, (h * app.scale) as i32, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        },
        ("fold", [g]) => app.fold(*g as usize),
        ("all", _) => {
            app.tab_mut().sel.select_all();
            app.deselect_folded();
        }
        // The tip of what lies there: its text in the log, and on the screen for shot-app -Class.
        ("tip", [x, y]) => {
            let h = app.hit(*x, *y);
            let t = crate::tooltip::text(app, h, !matches!(h, crate::app::Hit::Row(i) if !app.on_name(i, *x) && !crate::dups::on_advice(app, i, *x)));
            *log += &format!("tip {h:?}: {t:?}\n");
            if let Some(t) = t {
                crate::tooltip::show(app, &t, crate::win::to_screen(app, *x, *y));
            }
        }
        // One frame alone: a glide or fade seen step by step.
        ("frame", _) => crate::win::paint_for_dev(app),
        ("perf", [n]) => {
            let mut ms: Vec<f32> = (0..*n as usize)
                .map(|_| {
                    let s = Instant::now();
                    app.tab_mut().scroll += crate::layout::row_h();
                    app.clamp_scroll();
                    crate::win::paint_for_dev(app);
                    s.elapsed().as_secs_f32() * 1000.0
                })
                .collect();
            ms.sort_by(f32::total_cmp);
            *log += &format!("frames {} median {:.2} ms worst {:.2} ms\n", ms.len(), ms[ms.len() / 2], ms[ms.len() - 1]);
        }
        _ => return false,
    }
    true
}
