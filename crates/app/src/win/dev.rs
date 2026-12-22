//! Steps of `--dev-keys` for the address, search and tabs (scripts/dev): keys and text go to the
//! field that has the focus in this thread, clicks through the window's own mouse handlers.
//! `edit:alt+enter`, `text:cmd /k`, `click:200:690`, `rclick:x:y`, `mclick:x:y`, `ui`.
use super::*;

fn key_named(k: &str) -> Option<VIRTUAL_KEY> {
    Some(match k {
        "del" => VK_DELETE,
        "enter" => VK_RETURN,
        "esc" => VK_ESCAPE,
        "back" => VK_BACK,
        "tab" => VK_TAB,
        "up" => VK_UP,
        "down" => VK_DOWN,
        "left" => VK_LEFT,
        "right" => VK_RIGHT,
        "home" => VK_HOME,
        "end" => VK_END,
        "space" => VK_SPACE,
        "comma" => VK_OEM_COMMA,
        k if k.len() > 1 && k.starts_with('f') => VIRTUAL_KEY(0x6F + k[1..].parse::<u16>().ok()?),
        k if k.len() == 1 => VIRTUAL_KEY(k.to_ascii_uppercase().as_bytes()[0] as u16),
        _ => return None,
    })
}

/// The field or window that has the keyboard; with another program in front, the one that would.
fn focused(app: &App) -> HWND {
    let f = unsafe { GetFocus() };
    let open = || EDITS.with(|e| e.borrow().iter().rev().find(|x| x.owner == app.hwnd).map(|x| x.hwnd));
    if f.is_invalid() { open().unwrap_or(app.hwnd) } else { f }
}

/// True when the step was one of these.
pub(super) fn step(app: &mut App, step: &str, log: &mut String) -> bool {
    // Negative: from the right or the bottom edge.
    let (w, h) = (app.w, app.h);
    let from = |v: f32, all: f32| if v < 0.0 { all + v } else { v };
    let point = |s: &str| s.split_once(':').and_then(|(x, y)| Some((from(x.parse().ok()?, w), from(y.parse().ok()?, h))));
    if let Some(combo) = step.strip_prefix("edit:") {
        let (m, k) = combo.rsplit_once('+').unwrap_or(("", combo));
        let Some(vk) = key_named(k) else { return true };
        unsafe {
            // This thread's own key state, read by mods(); nothing is synthesized globally.
            let mut old = [0u8; 256];
            let _ = GetKeyboardState(&mut old);
            let mut now = old;
            for (name, v) in [("ctrl", VK_CONTROL), ("shift", VK_SHIFT), ("alt", VK_MENU)] {
                now[v.0 as usize] = if m.contains(name) { 0x80 } else { 0 };
            }
            let _ = SetKeyboardState(&now);
            let msg = if m.contains("alt") { WM_SYSKEYDOWN } else { WM_KEYDOWN };
            SendMessageW(focused(app), msg, Some(WPARAM(vk.0 as usize)), Some(LPARAM(1)));
            let _ = SetKeyboardState(&old);
        }
    } else if let Some(t) = step.strip_prefix("text:") {
        let w = wide(t);
        unsafe {
            let _ = SetWindowTextW(focused(app), PCWSTR(w.as_ptr()));
        }
    } else if let Some((x, y)) = step.strip_prefix("click:").and_then(point) {
        let l = LPARAM((((y * app.scale) as isize) << 16) | (x * app.scale) as isize);
        unsafe {
            SendMessageW(app.hwnd, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(l));
            SendMessageW(app.hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(l));
        }
    } else if let Some((x, y)) = step.strip_prefix("dclick:").and_then(point) {
        let l = LPARAM((((y * app.scale) as isize) << 16) | (x * app.scale) as isize);
        for m in [WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDBLCLK, WM_LBUTTONUP] {
            unsafe {
                SendMessageW(app.hwnd, m, Some(WPARAM(1)), Some(l));
            }
        }
    } else if let Some((x, y)) = step.strip_prefix("mclick:").and_then(point) {
        app.middle_click(x, y);
    } else if let Some((a, b)) = step.strip_prefix("tabdrag:").and_then(|s| s.split_once('>')).and_then(|(a, b)| Some((point(a)?, point(b)?))) {
        app.mouse_down(a.0, a.1, false, false);
        app.mouse_move((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
        app.mouse_move(b.0, b.1);
        app.mouse_up(b.0, b.1, false, false);
        let mut all = Vec::new();
        for_each_app(|a| all.push(a.tabs.iter().map(|t| format!("{} {}{}", t.loc.title(), t.entries.len(), if t.loading { "…" } else { "" })).collect::<Vec<_>>().join("|")));
        *log += &format!("windows {all:?}\n");
    } else if step == "rect" {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(app.hwnd, &mut r);
        }
        *log += &format!("rect {},{},{},{} client {}x{} full {} max {} windows {} place {:?} view {:?} icons {}\n", r.left, r.top, r.right, r.bottom, app.w, app.h, app.full.is_some(), app.maximized, windows().len(), crate::prefs::placement(app), app.tab().view, app.icon_size());
    } else if step == "max" {
        caption(app, Cap::Max);
    } else if step == "active" {
        // Windows gives a test window no focus while someone works elsewhere.
        app.active = true;
        app.invalidate();
    } else if step == "ui" {
        let field = EDITS.with(|e| e.borrow().iter().filter(|x| x.owner == app.hwnd).map(|x| (x.kind as u8, x.hwnd)).collect::<Vec<_>>());
        let focus = focused(app);
        let field: Vec<String> = field.into_iter().map(|(k, h)| format!("{k}{}={:?}", if h == focus { "*" } else { "" }, edit_text(h))).collect();
        *log += &format!(
            "ui tab {}/{} {:?} hist {}{} n={} fields [{}] note {:?} bar {:?} list {} first {:?}\n",
            app.cur + 1,
            app.tabs.len(),
            app.tab().loc,
            if app.tab().hist.can_back() { "<" } else { "" },
            if app.tab().hist.can_forward() { ">" } else { "" },
            app.tab().entries.len(),
            field.join(" "),
            crate::address::waiting(app).or_else(|| app.status_note.as_ref().map(|n| n.text.clone())),
            crate::search::status(app),
            app.suggest.is_some(),
            app.tab().entries.iter().take(3).map(|e| e.name.as_str()).collect::<Vec<_>>()
        );
    } else {
        return false;
    }
    true
}
