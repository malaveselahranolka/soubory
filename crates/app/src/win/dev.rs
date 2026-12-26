//! Steps of `--dev-keys` for the address, search and tabs (scripts/dev): keys and text go to the
//! field that has the focus in this thread, clicks through the window's own mouse handlers.
//! `edit:alt+enter`, `text:cmd /k`, `click:200:690`, `rclick:x:y`, `mclick:x:y`, `ui`; and of the window itself: `lost`, `look:glass:dark`, `free?`, `objects`, `dpi:144[:same]`, `seen`,
//! `quit` (as `fm --quit` does it), `closeapp?` (an installer's question).
use super::*;

fn key_named(k: &str) -> Option<VIRTUAL_KEY> {
    Some(match k {
        "del" => VK_DELETE,
        "ins" => VK_INSERT,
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
        "pgup" => VK_PRIOR,
        "pgdn" => VK_NEXT,
        "space" => VK_SPACE,
        "comma" => VK_OEM_COMMA,
        "plus" => VK_ADD,
        "minus" => VK_SUBTRACT,
        k if k.len() > 1 && k.starts_with('f') => VIRTUAL_KEY(0x6F + k[1..].parse::<u16>().ok()?),
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => VIRTUAL_KEY(k.to_ascii_uppercase().as_bytes()[0] as u16),
        _ => return None,
    })
}

/// The field or window that has the keyboard; with another program in front, the one that would.
fn focused(app: &App) -> HWND {
    let f = unsafe { GetFocus() };
    let open = || EDITS.with(|e| e.borrow().iter().rev().find(|x| x.owner == app.hwnd).map(|x| x.hwnd));
    if f.is_invalid() { open().unwrap_or(app.hwnd) } else { f }
}

/// The window as Windows composes it now, its width and its pixels. Also on a desktop that nobody
/// sees; there what lies behind glass is missing. For a window of this thread: the picture is
/// asked for by a message, so from elsewhere it is one of a moment when the loop turned.
pub fn picture(h: HWND) -> (usize, Vec<u32>) {
    unsafe {
        let mut r = RECT::default();
        let _ = GetWindowRect(h, &mut r);
        let (w, hgt) = ((r.right - r.left).max(1), (r.bottom - r.top).max(1));
        let screen = GetDC(None);
        let (dc, bmp) = (CreateCompatibleDC(Some(screen)), CreateCompatibleBitmap(screen, w, hgt));
        let old = SelectObject(dc, bmp.into());
        // 2 is PW_RENDERFULLCONTENT: with the composition, not only what GDI painted.
        let _ = windows::Win32::Storage::Xps::PrintWindow(h, dc, windows::Win32::Storage::Xps::PRINT_WINDOW_FLAGS(2));
        SelectObject(dc, old);
        let mut info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -hgt, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
        let mut px = vec![0u32; (w * hgt) as usize];
        GetDIBits(dc, bmp, 0, hgt as u32, Some(px.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        (w as usize, px)
    }
}

/// The colour in the middle of the window below its bars and how many there are: a few mean that
/// nothing of fm's is there.
pub fn seen(h: HWND) -> String {
    let (w, px) = picture(h);
    let mut all: Vec<u32> = px.iter().map(|p| p & 0xFF_FFFF).collect();
    let mid = all[(px.len() / w * 6 / 10) * w + w / 2];
    all.sort_unstable();
    all.dedup();
    format!("middle {mid:06x} colours {}", all.len())
}

/// The key and whether Ctrl, Shift and Alt go with it.
pub fn combo(keys: &str) -> Option<(VIRTUAL_KEY, bool, bool, bool)> {
    let (m, k) = keys.rsplit_once('+').unwrap_or(("", keys));
    Some((key_named(k)?, m.contains("ctrl"), m.contains("shift"), m.contains("alt")))
}

/// A key with its modifiers ("ctrl+end") to a window of fm's. False: no such key.
pub fn press(to: HWND, keys: &str) -> bool {
    let Some((vk, ctrl, shift, alt)) = combo(keys) else { return false };
    unsafe {
        // This thread's own key state, read by mods(); nothing is synthesized globally.
        let mut old = [0u8; 256];
        let _ = GetKeyboardState(&mut old);
        let mut now = old;
        for (on, v) in [(ctrl, VK_CONTROL), (shift, VK_SHIFT), (alt, VK_MENU)] {
            now[v.0 as usize] = if on { 0x80 } else { 0 };
        }
        let _ = SetKeyboardState(&now);
        let msg = if alt { WM_SYSKEYDOWN } else { WM_KEYDOWN };
        SendMessageW(to, msg, Some(WPARAM(vk.0 as usize)), Some(LPARAM(1)));
        let _ = SetKeyboardState(&old);
    }
    true
}

/// `--dev-look glass,dark` and the step `look:glass:dark`.
pub(super) fn look(app: &mut App, l: &str) {
    use crate::theme::{Clarity, Look, Shade};
    let has = |s: &str| l.split([',', ':']).any(|x| x == s);
    crate::prefs::change(app, |p| {
        p.style.look = if has("glass") { Look::Glass } else { Look::Classic };
        p.style.shade = if has("dark") { Shade::Dark } else if has("light") { Shade::Light } else { Shade::System };
        p.style.clarity = if has("calm") { Clarity::Calm } else if has("clear") { Clarity::Clear } else { Clarity::Balanced };
    });
}

/// `3;X:\\a.txt`: puts the first three rows and this path on the shelf (the step `shelve:`, also
/// `--render --shelf`).
pub fn shelve(app: &mut App, what: &str) {
    let mut v = Vec::new();
    for s in what.split(';') {
        match s.parse::<usize>() {
            Ok(n) => v.extend((0..n.min(app.tab().entries.len())).map(|i| app.tab().path_of(i))),
            _ => v.push(PathBuf::from(s)),
        }
    }
    let n = v.len();
    crate::shelf::add(app, v, n);
}

/// `shelf`, `home`, or `dup`, which searches the open folder (the step `place:`, also `--render --place`).
pub fn place(app: &mut App, s: &str) {
    match s {
        "shelf" => app.go(Loc::Shelf),
        "home" => app.go(Loc::Home),
        _ => crate::dups::open(app, app.tab().dir()),
    }
}

pub(super) fn step(app: &mut App, step: &str, log: &mut String) -> bool {
    #[cfg(debug_assertions)]
    if super::launch::dev(step) {
        return true;
    }
    // Negative: from the right or the bottom edge.
    let (w, h) = (app.w, app.h);
    let from = |v: f32, all: f32| if v < 0.0 { all + v } else { v };
    let point = |s: &str| s.split_once(':').and_then(|(x, y)| Some((from(x.parse().ok()?, w), from(y.parse().ok()?, h))));
    if let Some(combo) = step.strip_prefix("edit:") {
        press(focused(app), combo);
    } else if cfg!(debug_assertions) && step == "cloudstate" {
        // What Windows says of the selected files of a sync client.
        #[cfg(debug_assertions)]
        app.tab().selected_paths().iter().for_each(|p| *log += &crate::cloudstate::told_raw(p));
    } else if step == "quit" {
        unsafe {
            let _ = PostMessageW(Some(hub()), WM_APP_QUIT, WPARAM(0), LPARAM(0));
        }
    } else if step == "closeapp?" {
        let yes = unsafe { SendMessageW(hub(), WM_QUERYENDSESSION, None, Some(LPARAM(ENDSESSION_CLOSEAPP as isize))) }.0 == 1;
        *log += &format!("closeapp {}\n", if yes { "ano" } else { "ne" });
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
    } else if let Some((x, y, n)) = step.strip_prefix("wheel:").and_then(|s| s.rsplit_once(':')).and_then(|(p, n)| Some((point(p)?.0, point(p)?.1, n.parse::<f32>().ok()?))) {
        app.wheel(x, y, n * 120.0, false);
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
    } else if step == "free?" {
        // What the status bar says is free here, and what the disk says.
        if let Some(d) = app.tab().loc.folder() {
            let w = wide(&d.to_string_lossy());
            let mut free = 0u64;
            let _ = unsafe { windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), None, None) };
            *log += &format!("free shown {:?} free {}\n", crate::facts::free_in(d).map(crate::fsys::format_size), crate::fsys::format_size(free));
        }
    } else if let Some(l) = step.strip_prefix("look:") {
        look(app, l);
    } else if step == "seen" {
        *log += &format!("seen {}\n", seen(app.hwnd));
    } else if step == "lost" {
        // The graphics device is gone while a file is previewed.
        drop_device(app);
        app.invalidate();
    } else if step == "overview" {
        crate::usage::toggle(app);
    } else if step == "dups" {
        crate::dups::toggle(app);
    } else if step == "dups?" {
        *log += &crate::dups::dump(app);
    } else if let (true, Some(s)) = (cfg!(debug_assertions), step.strip_prefix("place:")) {
        place(app, s);
    } else if step == "columns" {
        crate::palette::columns(app);
    } else if let Some(s) = step.strip_prefix("sieve:") {
        crate::sieve::dev(app, s);
    } else if let Some(s) = step.strip_prefix("shelve:") {
        shelve(app, s);
    } else if let Some((what, (at, src))) = step.strip_prefix("drop;").and_then(|s| Some((s, s.split_once(';')?))) {
        // drop;WHERE:MODS:ALLOW;SRC, as `--dev-drop` has them.
        let mut v = at.rsplitn(3, ':');
        let (allow, mods, at) = (v.next().unwrap_or_default(), v.next().unwrap_or_default(), v.next().unwrap_or_default());
        let done = crate::droptarget::dev(app, &["--dev-drop", src, at, "0", "drop", "--dev-mods", mods, "--dev-allow", allow].map(String::from));
        *log += &format!("{what}\n{done}");
    } else if step == "shelf?" {
        let names: Vec<_> = crate::shelf::paths().iter().map(|p| crate::fsys::display_name(p)).collect();
        let bar = |a: &App| crate::shelfbar::parts(a).iter().map(|(p, r)| format!("{p:?}{} {:.0}:{:.0}", if crate::shelfbar::enabled(a, *p) { "" } else { "(off)" }, r.cx(), r.cy())).collect::<Vec<_>>().join(" ");
        let f = app.tab().sel.focus.filter(|&f| f < app.tab().entries.len()).map(|f| (app.tab().entries[f].name.clone(), app.item_rect(f).b() <= app.lay.body.b()));
        *log += &format!("shelf {names:?} bar [{}] keys {:?} row {f:?} work {:?} note {:?}\n", bar(app), app.focus, crate::progress::strip().map(|s| s.text), app.status_note.as_ref().map(|n| n.text.clone()));
        for_each_other_app(app.hwnd, |a| *log += &format!("  other window: bar [{}] {:?} n={}\n", bar(a), a.tab().loc.title(), a.tab().entries.len()));
    } else if step == "usage" {
        *log += &crate::usage::dump(app);
    } else if step == "objects" {
        use windows::Win32::System::Threading::*;
        *log += &format!("user objects {}\n", unsafe { GetGuiResources(GetCurrentProcess(), GR_USEROBJECTS) });
    } else if let Some(s) = step.strip_prefix("dpi:") {
        // dpi:N, dpi:N:same: the monitor's scale changed, with the window Windows suggests or none.
        let (n, same) = s.split_once(':').map_or((s, false), |(n, _)| (n, true));
        let n = n.parse::<u32>().unwrap_or(96);
        unsafe {
            let mut r = RECT::default();
            let _ = GetWindowRect(app.hwnd, &mut r);
            if !same {
                let k = n as f32 / GetDpiForWindow(app.hwnd) as f32;
                r.right = r.left + ((r.right - r.left) as f32 * k) as i32;
                r.bottom = r.top + ((r.bottom - r.top) as f32 * k) as i32;
            }
            SendMessageW(app.hwnd, WM_DPICHANGED, Some(WPARAM((n << 16 | n) as usize)), Some(LPARAM(&r as *const RECT as isize)));
            let mut c = RECT::default();
            let _ = GetClientRect(app.hwnd, &mut c);
            *log += &format!("dpi {n}: content {:.0}x{:.0} in a client area of {}x{}, status bar ends at {:.0}\n", app.w * app.scale, app.h * app.scale, c.right, c.bottom, app.lay.status.b() * app.scale);
        }
    } else if let (true, Some((how, dir))) = (cfg!(debug_assertions), step.split_once("to:").filter(|s| ["copy", "move"].contains(&s.0))) {
        // copyto:DIR, moveto:DIR: what is selected, as a paste does it but without the clipboard.
        crate::shell::transfer(app.hwnd, app.tab().selected_paths(), PathBuf::from(dir), how == "move", crate::shell::nothing_after());
    } else if let Some(s) = step.strip_prefix("progress:") {
        // progress:run:42 and the like: an operation that is only shown.
        crate::progress::fake(s);
    } else if let (true, Some((n, ms))) = (cfg!(debug_assertions), step.strip_prefix("own:").and_then(|s| s.split_once(':')).and_then(|(n, ms)| Some((n.parse::<usize>().ok()?, ms.parse().ok()?)))) {
        // own:N:MS: work without the shell's engine on the selected files, N items of MS each, which
        // changes nothing.
        use crate::progress::{Plan, helper, own, step, stopped};
        let plan = Plan { sources: app.tab().selected_paths(), ..Default::default() };
        let work = move |_| {
            own(&format!("Převádí se {n} obrázků"));
            let each = || (0..n).any(|i| {
                step(i, n, &format!("foto {i}.jpg"));
                std::thread::sleep(std::time::Duration::from_millis(ms));
                stopped()
            });
            let cancelled = std::thread::scope(|s| s.spawn(helper(each)).join().unwrap_or(true));
            crate::prefs::log(&format!("own work ended, cancelled: {cancelled}"));
            crate::shell::ops::Report { cancelled, ..Default::default() }
        };
        crate::undo::run_plan(app.hwnd, format!("převedení {n} obrázků"), plan, work, crate::shell::nothing_after());
    } else if step == "max" {
        caption(app, Cap::Max);
    } else if step == "min" {
        caption(app, Cap::Min);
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
            crate::panes::slot(&app.tabs, app.cur) + 1,
            crate::panes::count(&app.tabs),
            app.tab().loc,
            if app.tab().hist.can_back() { "<" } else { "" },
            if app.tab().hist.can_forward() { ">" } else { "" },
            app.tab().entries.len(),
            field.join(" "),
            crate::address::waiting(app, app.cur).or_else(|| app.status_note.as_ref().map(|n| n.text.clone())),
            crate::search::status(app),
            app.suggest.is_some(),
            app.tab().entries.iter().take(3).map(|e| e.name.as_str()).collect::<Vec<_>>()
        );
    } else {
        return false;
    }
    true
}
