//! Quick Look (Space): a floating preview window that follows the selection of the window that
//! opened it. What it shows comes from `preview.rs`; cloud placeholders are never read: they show
//! the cached thumbnail or the icon and say how to download them.
use crate::app::{App, View};
use crate::fsys::{self, Entry, wide};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font, Gfx};
use crate::preview::{Content, Preview};
use crate::theme::Theme;
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Direct2D::*, Dwm::*, Gdi::*},
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::*,
};

const BAR_H: f32 = 44.0;
/// The next frame when the content is still being read (`load`).
const TIMER_LOADING: usize = 1;

struct Ql {
    hwnd: HWND,
    /// The fm window it follows.
    owner: HWND,
    gfx: Gfx,
    rt: Option<ID2D1HwndRenderTarget>,
    view: Preview,
    path: PathBuf,
    entry: Entry,
    index: (usize, usize),
    scale: f32,
    hover_open: bool,
    theme: Theme,
    /// fm draws this item's icon (decided where it was opened).
    own: Option<crate::fileicons::Own>,
}

thread_local! {
    static QL: RefCell<Option<Box<Ql>>> = const { RefCell::new(None) };
    /// The window whose preview is open (null: none). Apart from the state, which is away while
    /// it is worked with (`with_ql`) and must not look closed then.
    static OWNER: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
}

fn is_open() -> bool {
    !OWNER.get().is_invalid()
}

pub fn toggle(app: &mut App) {
    let mine = OWNER.get() == app.hwnd;
    close();
    if !mine {
        open(app);
    }
}

fn current_item(app: &App) -> Option<(PathBuf, Entry, (usize, usize))> {
    let t = app.tab();
    let i = t.sel.focus.filter(|&f| t.sel.is(f)).or(t.sel.first())?;
    Some((t.path_of(i), t.entries[i].clone(), (i + 1, t.entries.len())))
}

fn open(app: &mut App) {
    let Some((path, entry, index)) = current_item(app) else { return };
    let Ok(gfx) = Gfx::new() else { return };
    unsafe {
        let hinst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap_or_default();
        let class = w!("FmQuickLook");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: HICON(GetClassLongPtrW(app.hwnd, GCLP_HICON) as *mut _),
            hIconSm: HICON(GetClassLongPtrW(app.hwnd, GCLP_HICONSM) as *mut _),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let scale = app.scale;
        let (w, h) = initial_size(app, &entry);
        // Centered over the main window.
        let mut mr = RECT::default();
        let _ = GetWindowRect(app.hwnd, &mut mr);
        let (pw, ph) = ((w * scale) as i32, (h * scale) as i32);
        let x = (mr.left + mr.right - pw) / 2;
        let y = (mr.top + mr.bottom - ph) / 2;
        let title = wide(&entry.name);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            x,
            y.max(mr.top),
            pw,
            ph,
            Some(app.hwnd),
            None,
            Some(hinst.into()),
            None,
        ) else {
            return;
        };
        let mut ql = Box::new(Ql {
            hwnd,
            owner: app.hwnd,
            gfx,
            rt: None,
            view: Preview::new(hwnd, false, 2560),
            path: PathBuf::new(),
            entry: entry.clone(),
            index,
            scale: crate::win::scale_of(hwnd, None),
            hover_open: false,
            theme: app.theme.clone(),
            own: None,
        });
        ql.dress();
        OWNER.set(app.hwnd);
        QL.with(|q| *q.borrow_mut() = Some(ql));
        load(app, path, entry, index);
        let _ = ShowWindow(hwnd, SW_SHOW);
    }
}

fn initial_size(app: &App, e: &Entry) -> (f32, f32) {
    let (mw, mh) = (app.w.max(600.0), app.h.max(400.0));
    if crate::preview::reads(e) {
        ((mw * 0.7).clamp(560.0, 980.0), (mh * 0.85).clamp(420.0, 900.0))
    } else {
        ((mw * 0.8).clamp(560.0, 1200.0), (mh * 0.85).clamp(420.0, 900.0))
    }
}

impl Ql {
    /// The frame in the theme's colours. The glass look brings its opaque tokens, not real glass:
    /// what lies behind a redirected window comes out black as soon as Windows drops the backdrop.
    fn dress(&mut self) {
        let dark = BOOL::from(self.theme.is_dark());
        let backdrop = DWMSBT_TRANSIENTWINDOW;
        unsafe {
            let _ = DwmSetWindowAttribute(self.hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&dark as *const BOOL).cast(), 4);
            let _ = DwmSetWindowAttribute(self.hwnd, DWMWA_SYSTEMBACKDROP_TYPE, (&backdrop as *const DWM_SYSTEMBACKDROP_TYPE).cast(), 4);
            // The opaque stand-ins of glass have a hue: the title bar shares it, where Mica would be grey.
            let caption = if self.theme.glass.is_some() { crate::win::colorref(self.theme.chrome).0 } else { DWMWA_COLOR_DEFAULT };
            let _ = DwmSetWindowAttribute(self.hwnd, DWMWA_CAPTION_COLOR, (&caption as *const u32).cast(), 4);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn drop_target(&mut self) {
        if let Some(dc) = self.rt.take().and_then(|rt| rt.cast::<ID2D1DeviceContext>().ok()) {
            crate::thumbs::forget_dc(dc.as_raw() as usize);
        }
        self.view.forget_bitmap();
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// The content changed. Most files are read and most operations done in a moment: what was
    /// shown stays that long instead of blinking.
    fn changed(&self) {
        if self.view.waits() && self.rt.is_some() {
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_LOADING, 150, None);
            }
        } else {
            self.invalidate();
        }
    }

    /// The place for a handler's preview: all below the bar.
    fn place_host(&mut self) {
        let r = content_rect(self);
        let s = self.scale;
        self.view.put(RECT { left: 0, top: (r.y * s).round() as i32, right: (r.r() * s).round() as i32, bottom: (r.b() * s).round() as i32 });
    }
}

/// The main window's theme changed: an open preview changes with it.
pub fn restyle(app: &App) {
    with_ql(|ql| {
        ql.theme = app.theme.clone();
        let s = crate::win::scale_of(ql.hwnd, None);
        if ql.scale != s {
            ql.scale = s;
            ql.drop_target();
            ql.place_host();
        }
        ql.dress();
    });
}

/// A thumbnail or an icon arrived.
pub fn repaint() {
    with_ql(|ql| ql.invalidate());
}

/// For results that come from other threads (preview.rs).
pub fn with_preview(f: &mut dyn FnMut(&mut Preview) -> bool) {
    with_ql(|ql| {
        if f(&mut ql.view) {
            ql.changed();
        }
    });
}

pub fn close() {
    OWNER.set(HWND::default());
    if let Some(ql) = QL.with(|q| q.borrow_mut().take()) {
        destroy(ql);
    }
}

/// Closes it when its file is on the drive `root` ("E:\\"), which is to be removed.
pub fn close_on(root: &str) {
    if with_ql(|ql| crate::fsys::root_key(&ql.path).as_deref() == Some(root)) == Some(true) {
        close();
    }
}

/// `--dev-keys`: a key pressed in the preview, a size, or what it shows.
pub fn dev(what: &str) -> String {
    let Some((h, state)) = with_ql(|ql| (ql.hwnd, format!("{} {} of {}: {}", ql.entry.name, ql.index.0, ql.index.1, ql.view.state()))) else { return "closed".into() };
    let vk = match what {
        "left" => VK_LEFT,
        "right" => VK_RIGHT,
        "up" => VK_UP,
        "down" => VK_DOWN,
        "esc" => VK_ESCAPE,
        "space" => VK_SPACE,
        "end" | "top" => {
            with_ql(|ql| {
                if what == "end" { ql.view.flow.to_end() } else { ql.view.flow.to_start() }
                ql.invalidate();
            });
            return state;
        }
        _ => {
            if let Some((w, hh)) = what.split_once('x').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))) {
                unsafe {
                    let _ = SetWindowPos(h, None, 0, 0, w, hh, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            return state;
        }
    };
    unsafe {
        SendMessageW(h, WM_KEYDOWN, Some(WPARAM(vk.0 as usize)), None);
    }
    String::new()
}

/// `window` is closing: a preview it opened goes with it.
pub fn owner_closed(window: HWND) {
    if OWNER.get() == window {
        close();
    }
}

fn destroy(mut ql: Box<Ql>) {
    let hwnd = ql.hwnd;
    // Gone for the eye at once: letting go of a graphics device can take a moment.
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    ql.drop_target();
    // Takes a handler's window out of this one first (preview.rs).
    drop(ql);
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

/// Called after every paint of the main window: follow its selection.
pub fn follow(app: &mut App) {
    if !is_open() || OWNER.get() != app.hwnd {
        return;
    }
    let Some((path, entry, index)) = current_item(app) else { return };
    let same = QL.with(|q| {
        q.borrow().as_ref().map(|ql| {
            let e = &ql.entry;
            let content = e.size == entry.size && e.modified == entry.modified;
            // In place only for a folder (its size arrived) or an item that just moved; a file
            // whose size or date changed is previewed again.
            (ql.path == path && (entry.is_dir || content), ql.index == index && content && e.sized == entry.sized)
        })
    });
    match same {
        Some((true, true)) => {}
        // The same item moved (a re-sort) or its folder size arrived: no reload, the preview
        // keeps playing.
        Some((true, false)) => {
            with_ql(|ql| {
                ql.index = index;
                ql.entry = entry;
                ql.invalidate();
            });
        }
        _ => load(app, path, entry, index),
    }
}

fn load(app: &mut App, path: PathBuf, entry: Entry, index: (usize, usize)) {
    let (own, hidden) = (crate::paint::own_icon(app, &entry), app.prefs.show_hidden);
    with_ql(|ql| {
        let title = wide(&entry.name);
        unsafe {
            let _ = SetWindowTextW(ql.hwnd, PCWSTR(title.as_ptr()));
        }
        ql.place_host();
        ql.view.ground = ql.theme.card;
        ql.view.hidden = hidden;
        ql.view.show(&path, &entry);
        ql.path = path;
        ql.entry = entry;
        ql.own = own;
        ql.index = index;
        ql.changed();
    });
}

/// The next or previous item in the folder's order. Up and down in a grid go by rows, as there.
fn step(app: &mut App, vk: VIRTUAL_KEY) {
    let grid = matches!(app.tab().view, View::Icons | View::Tiles);
    if grid && matches!(vk, VK_UP | VK_DOWN) || matches!(vk, VK_HOME | VK_END) {
        app.key(vk, false, false, false);
    } else {
        app.tab_mut().sel.move_by(if matches!(vk, VK_LEFT | VK_UP) { -1 } else { 1 }, false, false);
        app.reveal_focus();
    }
    app.invalidate();
}

fn content_rect(ql: &Ql) -> Rect {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(ql.hwnd, &mut rc);
    }
    let (w, h) = (rc.right as f32 / ql.scale, rc.bottom as f32 / ql.scale);
    Rect::new(0.0, BAR_H, w, (h - BAR_H).max(0.0))
}

// ---- window ------------------------------------------------------------------------------------------

fn paint(ql: &mut Ql, theme: &Theme) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(ql.hwnd, &mut rc);
    }
    let (pw, ph) = (rc.right.max(1) as u32, rc.bottom.max(1) as u32);
    if ql.rt.is_none() {
        ql.rt = ql.gfx.hwnd_target(ql.hwnd, pw, ph, ql.scale).ok();
    }
    let Some(rt) = ql.rt.clone() else { return };
    unsafe {
        let _ = rt.Resize(&windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U { width: pw, height: ph });
    }
    let (w, h) = (pw as f32 / ql.scale, ph as f32 / ql.scale);
    let gfx_ptr: *const Gfx = &ql.gfx;
    let ok = unsafe { &*gfx_ptr }.frame_hwnd(&rt, ql.scale, |c| draw(ql, c, theme, w, h));
    if !ok {
        ql.drop_target();
    }
}

fn draw(ql: &mut Ql, c: &mut Canvas, t: &Theme, w: f32, h: f32) {
    let bar = Rect::new(0.0, 0.0, w, BAR_H);
    let area = Rect::new(0.0, BAR_H, w, h - BAR_H);
    c.fill(area, t.card);
    // Bar: position and the Open button.
    c.fill(bar, t.chrome);
    c.hline(0.0, w, BAR_H - 1.0 / c.scale, t.edge);
    let (i, n) = ql.index;
    c.text(&format!("{i} z {n}"), bar.inset(16.0, 0.0), Font::Small, t.ink2, Align::Start);
    let open = open_button(w);
    let r = t.round(6.0, open.h);
    c.round(open, r, if ql.hover_open { t.press } else { t.field });
    c.round_stroke(open, r, t.edge, 0.0);
    c.text("Otevřít", open, Font::Small, t.ink, Align::Center);
    // The status comes first, for the end is what gets cut.
    let mut kind = ql.view.status();
    if !kind.is_empty() {
        kind += " – ";
    }
    kind += &fsys::kind_name(&ql.entry);
    if ql.entry.size_known() {
        kind = format!("{kind} – {}", fsys::format_size(ql.entry.size));
    }
    c.text(&kind, Rect::new(120.0, 0.0, (open.x - 136.0).max(0.0), BAR_H), Font::Small, t.ink3, Align::Center);

    let pad = if matches!(ql.view.content, Content::Flow(_)) { (24.0, 16.0) } else { (16.0, 16.0) };
    if ql.view.draw(c, t, area, pad) || matches!(ql.view.content, Content::Handler) {
        // Always there when there is more: this window is for reading.
        for b in ql.view.bars() {
            crate::scroll::draw(c, t, &b, false, false, 1.0);
        }
        return;
    }
    let mid = area.center(area.w.min(420.0), 260.0);
    let s = 128.0;
    let img = match ql.own {
        Some(crate::fileicons::Own::Folder(_)) => None,
        own => crate::thumbs::image(c, &ql.path, ql.entry.modified, ql.entry.attrs, s, own.is_some()),
    };
    match (img, ql.own) {
        (Some((bmp, bw, bh, _)), _) => {
            let k = (s / bw).min(s / bh);
            c.bitmap(&bmp, mid.top(s).center(bw * k, bh * k).snap(c.scale), 1.0);
        }
        (None, Some(o)) => crate::fileicons::draw(c, t, o, &ql.entry, mid.top(s).center(s, s), None, 1.0),
        (None, None) => {}
    }
    c.text(&ql.entry.name, Rect::new(mid.x, mid.y + s + 16.0, mid.w, 24.0), Font::BodyStrong, t.ink, Align::Center);
    let note = match ql.view.content {
        Content::Cloud => "Soubor je jen v OneDrivu. Tlačítkem Otevřít ho stáhnete.",
        Content::Loading => "Načítá se…",
        _ if ql.view.why().is_some() => ql.view.why().unwrap_or_default(),
        _ if ql.entry.is_dir => "",
        _ => "Náhled tohoto typu souboru není k dispozici.",
    };
    c.text(note, Rect::new(mid.x - 40.0, mid.y + s + 42.0, mid.w + 80.0, 20.0), Font::Small, t.ink3, Align::Center);
}

fn open_button(w: f32) -> Rect {
    Rect::new(w - 16.0 - 84.0, (BAR_H - 28.0) / 2.0, 84.0, 28.0)
}

/// The state while it is worked with; it goes back even after a panic, unless the preview was
/// closed (or another opened) meanwhile.
struct Away(Option<Box<Ql>>);

impl Drop for Away {
    fn drop(&mut self) {
        let Some(ql) = self.0.take() else { return };
        let spare = QL.with(|q| {
            let mut slot = q.borrow_mut();
            if slot.is_none() && OWNER.get() == ql.owner {
                *slot = Some(ql);
                return None;
            }
            Some(ql)
        });
        if let Some(ql) = spare {
            destroy(ql);
        }
    }
}

/// Runs `f` on the Quick Look state with the state moved out of the cell, so messages that a
/// window call sends meanwhile find nothing instead of a borrowed cell.
fn with_ql<R>(f: impl FnOnce(&mut Ql) -> R) -> Option<R> {
    let mut ql = Away(QL.with(|q| q.borrow_mut().take()));
    ql.0.as_mut().map(|ql| f(ql))
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { wndproc_inner(hwnd, msg, w, l) })) {
        Ok(r) => r,
        Err(e) => {
            crate::prefs::log(&format!("panic in Quick Look (msg {msg:#x}): {}", crate::win::panic_text(&e)));
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
    }
}

unsafe fn wndproc_inner(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                with_ql(|ql| {
                    let theme = ql.theme.clone();
                    paint(ql, &theme)
                });
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                with_ql(Ql::place_host);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_DPICHANGED => {
                with_ql(|ql| {
                    ql.scale = crate::win::scale_of(hwnd, Some((w.0 & 0xFFFF) as u32));
                    ql.drop_target();
                    ql.dress();
                });
                let r = &*(l.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                LRESULT(0)
            }
            WM_TIMER if w.0 == TIMER_LOADING => {
                let _ = KillTimer(Some(hwnd), TIMER_LOADING);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((w.0 >> 16) & 0xFFFF) as i16 as f32;
                with_ql(|ql| {
                    if ql.view.wheel(-delta / 120.0 * 3.0 * 18.0) {
                        ql.invalidate();
                    }
                });
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = ((l.0 & 0xFFFF) as i16 as f32, ((l.0 >> 16) & 0xFFFF) as i16 as f32);
                let changed = with_ql(|ql| {
                    let r = content_rect(ql);
                    let hot = open_button(r.w).contains(x / ql.scale, y / ql.scale);
                    let c = hot != ql.hover_open;
                    ql.hover_open = hot;
                    c
                });
                if changed == Some(true) {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = ((l.0 & 0xFFFF) as i16 as f32, ((l.0 >> 16) & 0xFFFF) as i16 as f32);
                let target = with_ql(|ql| {
                    let r = content_rect(ql);
                    open_button(r.w).contains(x / ql.scale, y / ql.scale).then(|| ql.path.clone())
                })
                .flatten();
                if let Some(p) = target {
                    crate::shell::open_path(hwnd, &p);
                    close();
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = VIRTUAL_KEY(w.0 as u16);
                match vk {
                    VK_ESCAPE | VK_SPACE => close(),
                    VK_RETURN => {
                        if let Some(p) = with_ql(|ql| ql.path.clone()) {
                            crate::shell::open_path(hwnd, &p);
                            close();
                        }
                    }
                    VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END => {
                        // Moves the selection in the main window; the preview follows.
                        if let Some(app) = crate::win::app_of(OWNER.get()).as_mut() {
                            step(app, vk);
                        }
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                close();
                LRESULT(0)
            }
            WM_DESTROY => LRESULT(0),
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}
