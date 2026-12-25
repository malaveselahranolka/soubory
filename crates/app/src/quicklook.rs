//! Quick Look (Space): a floating preview window that follows the selection of the window that
//! opened it. What it shows comes from `preview.rs`; cloud placeholders are never read: they show
//! the cached thumbnail or the icon and say how to download them.
use crate::app::{App, View};
use crate::fsys::{self, Entry, wide};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font, Gfx};
use crate::phosphor::{Ico, Weight};
use crate::preview::{Content, Part, Preview, Value};
use crate::theme::Theme;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Direct2D::*, Dwm::*, Gdi::*},
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::*,
};

pub mod uia;

const BAR_H: f32 = 44.0;
/// The player's controls, below the picture.
const STRIP_H: f32 = 44.0;
/// The next frame when the content is still being read (`load`).
const TIMER_LOADING: usize = 1;
/// The next try after a frame that did not reach the window.
const TIMER_LOST: usize = 2;

struct Ql {
    hwnd: HWND,
    /// The fm window it follows.
    owner: HWND,
    gfx: Gfx,
    rt: Option<ID2D1HwndRenderTarget>,
    /// A frame was on the window since it is open.
    painted: bool,
    view: Preview,
    /// TIMER_LOADING is on: what is painted meanwhile may be over in a moment.
    quiet: bool,
    path: PathBuf,
    entry: Entry,
    index: (usize, usize),
    /// The inside of the window in DIPs.
    size: (f32, f32),
    scale: f32,
    /// The part under the pointer, the one the button went down on in the bar, and the one the
    /// keyboard is on: only Tab and a screen reader move that.
    hover: Option<Part>,
    pressed: Option<Part>,
    focus: Option<Part>,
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
        let mut ql = Box::new(Ql::new(hwnd, gfx, entry.clone(), app.theme.clone()));
        (ql.owner, ql.scale) = (app.hwnd, crate::win::scale_of(hwnd, None));
        ql.dress();
        OWNER.set(app.hwnd);
        QL.with(|q| *q.borrow_mut() = Some(ql));
        load(app, path, entry, index);
        // Shown before its first frame the window is black and then white, until the message loop
        // comes to it. The first frame takes long, for it makes a graphics device, and one drawn
        // before the window is shown is lost: once to have the device, then at once for the eye.
        with_ql(paint);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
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
    fn new(hwnd: HWND, gfx: Gfx, entry: Entry, theme: Theme) -> Ql {
        let view = Preview::new(hwnd, false, 2560);
        let (path, index, size, scale) = (PathBuf::new(), (1, 1), (0.0, 0.0), 1.0);
        Ql { hwnd, owner: HWND::default(), gfx, rt: None, painted: false, view, quiet: false, path, entry, index, size, scale, hover: None, pressed: None, focus: None, theme, own: None }
    }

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

    /// Another file, or the same one read again: a link of that number is another one now.
    fn settle(&mut self) {
        if self.view.fresh() {
            [&mut self.hover, &mut self.pressed, &mut self.focus].into_iter().for_each(|p| _ = p.take_if(|p| matches!(p, Part::Link(_))));
        }
    }

    /// The content changed. Most files are read and most operations done in a moment: what was
    /// shown stays that long instead of blinking. A renamed file is gone until the list has it.
    fn changed(&mut self) {
        self.quiet = self.view.waits() && self.rt.is_some();
        if self.quiet {
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_LOADING, if self.view.returns() { 150 } else { 500 }, None);
            }
        } else {
            self.invalidate();
        }
    }

    /// The place for a handler's preview: all below the bar.
    fn place_host(&mut self) {
        let (mut rc, s) = (RECT::default(), self.scale);
        // Nothing to measure in an offscreen render, which says how large it is.
        if unsafe { GetClientRect(self.hwnd, &mut rc) }.is_ok() {
            self.size = (rc.right as f32 / s, rc.bottom as f32 / s);
        }
        let r = areas(self).0;
        self.view.put(RECT { left: 0, top: (r.y * s).round() as i32, right: (r.r() * s).round() as i32, bottom: (r.b() * s).round() as i32 });
    }
}

/// The main window's theme changed: an open preview changes with it.
pub fn restyle(app: &App) {
    with_ql(|ql| {
        ql.theme = app.theme.clone();
        ql.view.forget_bitmap();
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
            ql.place_host();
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
    if with_ql(|ql| crate::links::on(&ql.path, root)) == Some(true) {
        close();
    }
}

/// `--dev-keys`, after "ql:": a key with its modifiers ("ctrl+end", "tab"), a size ("900x700"),
/// "click:X:Y", "drag:X:Y:X2:Y2", "move:X:Y" and "wheel:X:Y:NOTCHES[:ctrl]" in DIPs, "place": the
/// parts, the focus and how far it is scrolled, "lost": the graphics device is; anything else:
/// what it shows.
pub fn dev(what: &str) -> String {
    let Some((h, scale, state)) = with_ql(|ql| (ql.hwnd, ql.scale, format!("{} {} of {}: {}", ql.entry.name, ql.index.0, ql.index.1, ql.view.state()))) else { return "closed".into() };
    if what == "place" {
        return with_ql(|ql| {
            let bar: Vec<Part> = bar(ql).buttons.iter().map(|b| b.0).collect();
            format!("focus {:?} hover {:?} {} | {bar:?} | „{}“", ql.focused(), ql.hover, ql.view.dev(), middle_text(ql))
        })
        .unwrap_or_default();
    }
    if what == "lost" {
        with_ql(|ql| {
            ql.drop_target();
            ql.invalidate();
        });
        return String::new();
    }
    let key = match what {
        "top" | "start" => "ctrl+home",
        "end" => "ctrl+end",
        "zoom+" => "ctrl+plus",
        "zoom-" => "ctrl+minus",
        "fit" => "ctrl+0",
        k => k,
    };
    if crate::win::dev::press(h, key) {
        return String::new();
    }
    let (word, rest) = what.split_once(':').unwrap_or((what, ""));
    let n: Vec<f32> = rest.split(':').filter_map(|v| v.parse().ok()).collect();
    let at = |x: f32, y: f32| LPARAM((((y * scale) as isize) << 16) | ((x * scale) as isize & 0xFFFF));
    unsafe {
        let send = |msg, w: usize, l| SendMessageW(h, msg, Some(WPARAM(w)), Some(l));
        match (word, &n[..]) {
            ("move", &[x, y]) => _ = send(WM_MOUSEMOVE, 0, at(x, y)),
            ("click", &[x, y]) => {
                send(WM_LBUTTONDOWN, 1, at(x, y));
                send(WM_LBUTTONUP, 0, at(x, y));
            }
            ("drag", &[x, y, to_x, to_y]) => {
                send(WM_LBUTTONDOWN, 1, at(x, y));
                send(WM_MOUSEMOVE, 1, at(to_x, to_y));
                send(WM_LBUTTONUP, 0, at(to_x, to_y));
            }
            ("wheel", &[x, y, notches]) => {
                let mut p = POINT { x: (x * scale) as i32, y: (y * scale) as i32 };
                let _ = ClientToScreen(h, &mut p);
                if rest.ends_with("ctrl") {
                    with_ql(|ql| ql.view.wheel_zoom(x, y, notches));
                    let _ = InvalidateRect(Some(h), None, false);
                } else {
                    send(WM_MOUSEWHEEL, (((notches * 120.0) as i16 as u16 as usize) << 16) & 0xFFFF_0000, LPARAM(((p.y as isize) << 16) | (p.x as isize & 0xFFFF)));
                }
            }
            _ => {
                if let Some((w, hh)) = what.split_once('x').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))) {
                    let _ = SetWindowPos(h, None, 0, 0, w, hh, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
                }
                return state;
            }
        }
    }
    String::new()
}

/// `window` was minimised, and the preview it opened with it.
pub fn pause(window: HWND) {
    if OWNER.get() == window {
        with_ql(|ql| ql.view.pause());
    }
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
    let hidden = app.prefs.show_hidden;
    let same = with_ql(|ql| {
        ql.view.hidden = hidden;
        (ql.view.has(&path, &entry), ql.index == index && (ql.entry.size, ql.entry.sized) == (entry.size, entry.sized))
    });
    match same {
        Some((true, true)) => {}
        // The same item moved (a re-sort) or its folder size arrived: no reload, the preview
        // keeps playing. Else it changed, or the user wants to see other items of a folder.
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
    crate::media::soon(app, &path, &entry);
    with_ql(|ql| {
        let title = wide(&entry.name);
        unsafe {
            let _ = SetWindowTextW(ql.hwnd, PCWSTR(title.as_ptr()));
        }
        ql.place_host();
        ql.view.ground = ql.theme.card;
        ql.view.hidden = hidden;
        ql.view.show(&path, &entry);
        // Beside a player there is less room.
        ql.place_host();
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

/// The content below the bar, and the strip of a player's controls below that.
fn areas(ql: &Ql) -> (Rect, Rect) {
    areas_in(ql.size.0, ql.size.1, matches!(ql.view.content, Content::Media))
}

fn areas_in(w: f32, h: f32, media: bool) -> (Rect, Rect) {
    let all = Rect::new(0.0, BAR_H, w, (h - BAR_H).max(0.0));
    let strip = all.bottom(if media { STRIP_H.min(all.h) } else { 0.0 });
    (all.cut_bottom(strip.h), strip)
}

// ---- the bar ---------------------------------------------------------------------------------------

/// What stands in the bar: the counter at the left, unless the bar is too narrow, one text in the
/// middle, and the buttons in the order of Tab, each group 8 px from the next.
struct Bar {
    counter: bool,
    middle: Rect,
    buttons: Vec<(Part, Rect)>,
}

/// `plain`: the width of „Prostý text“, where it has something to switch. When the text in the
/// middle has less than 80 px, one group after another gives way; the keys work all the same.
fn bar_in(w: f32, mut plain: Option<f32>, mut zooms: bool) -> Bar {
    let open = Rect::new(w - 16.0 - 84.0, (BAR_H - 28.0) / 2.0, 84.0, 28.0);
    let mut counter = true;
    loop {
        let mut buttons = vec![(Part::Open, open)];
        let mut x = open.x;
        let zoom = [(Part::ZoomIn, 32.0), (Part::Fit, 52.0), (Part::ZoomOut, 32.0)];
        for group in [zooms.then_some(&zoom[..]), plain.map(|w| (Part::Plain, w)).as_ref().map(std::slice::from_ref)].into_iter().flatten() {
            x -= 8.0;
            for &(p, w) in group {
                x -= w;
                buttons.push((p, Rect::new(x, open.y, w, open.h)));
            }
        }
        buttons.reverse();
        let left = if counter { 120.0 } else { 16.0 };
        let middle = Rect::new(left, 0.0, (x - 16.0 - left).max(0.0), BAR_H);
        if middle.w < 80.0 {
            if zooms {
                zooms = false;
                continue;
            } else if plain.take().is_some() {
                continue;
            } else if counter {
                counter = false;
                continue;
            }
        }
        return Bar { counter, middle, buttons };
    }
}

fn bar(ql: &Ql) -> Bar {
    let plain = ql.view.plain().then(|| ql.gfx.measure(&ql.view.label(Part::Plain).0, Font::Small).ceil() + 20.0);
    bar_in(ql.size.0, plain, ql.view.zooms())
}

/// Tab's way round the window.
fn ring(ql: &Ql) -> Vec<Part> {
    ql.view.parts().into_iter().chain(bar(ql).buttons).map(|p| p.0).collect()
}

impl Ql {
    fn at(&self, x: f32, y: f32) -> Option<Part> {
        bar(self).buttons.into_iter().find(|b| b.1.contains(x, y)).map(|b| b.0).or_else(|| self.view.at(x, y))
    }

    /// What has the keyboard, while it is there.
    fn focused(&self) -> Option<Part> {
        self.focus.filter(|p| ring(self).contains(p))
    }

    /// Tab: nothing, then each part, then nothing again.
    fn tab(&mut self, back: bool) {
        let r = ring(self);
        let now = self.focused().and_then(|p| r.iter().position(|x| *x == p)).map_or(0, |i| i + 1);
        let n = r.len() + 1;
        self.focus = ((now + if back { n - 1 } else { 1 }) % n).checked_sub(1).map(|i| r[i]);
    }
}

/// What a key asks for that is not done inside the preview.
#[derive(Debug, PartialEq)]
enum After {
    Nothing,
    Press(Part),
    Close,
    /// Another file.
    Step,
}

impl Ql {
    /// The control in focus comes first, then the content, then the window.
    fn key(&mut self, vk: VIRTUAL_KEY, ctrl: bool, shift: bool) -> After {
        let focus = self.focused();
        match (vk, focus) {
            (VK_TAB, _) if !ctrl => self.tab(shift),
            (VK_SPACE | VK_RETURN, Some(p)) if p != Part::Doc => return After::Press(p),
            (VK_ESCAPE, Some(_)) => self.focus = None,
            _ if !ctrl && !shift && focus.is_some_and(|p| self.view.key_on(p, vk)) || self.view.key(vk, ctrl, shift) => {}
            (VK_ESCAPE | VK_SPACE, _) => return After::Close,
            (VK_RETURN, _) => return After::Press(Part::Open),
            (VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END, _) => return After::Step,
            _ => return After::Nothing,
        }
        self.invalidate();
        After::Nothing
    }
}

/// A button of the bar or a control of the content.
fn press(p: Part) {
    if p != Part::Open {
        with_ql(|ql| {
            ql.view.press(p);
            ql.invalidate();
        });
    } else if let Some((h, path)) = with_ql(|ql| (ql.hwnd, ql.path.clone())) {
        let app = unsafe { crate::win::app_of(OWNER.get()).as_mut() };
        close();
        open_shown(app, h, &path);
    }
}

/// As Enter in the list: a folder or an archive opens in the window it is shown in, and a picker
/// picks the file.
pub fn open_shown(app: Option<&mut App>, h: HWND, path: &Path) {
    let row = app.as_ref().and_then(|a| current_item(a)).filter(|c| c.0 == path).map(|c| c.2.0 - 1);
    match (app, row) {
        (Some(app), Some(i)) => app.open(i, false),
        // The list has gone on. No picker starts a program, its host waits for a file.
        (Some(app), None) if app.pick.is_some() => {}
        _ => crate::shell::open_path(h, path),
    }
}

// ---- window ------------------------------------------------------------------------------------------

/// Whether the frame reached the window. Where it did not, TIMER_LOST sees to the next one.
fn paint(ql: &mut Ql) -> bool {
    // Each try makes a graphics device, and the main window waits for it.
    if ql.rt.is_none() && ql.gfx.trouble.waiting() {
        return false;
    }
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(ql.hwnd, &mut rc);
    }
    let (pw, ph) = (rc.right.max(1) as u32, rc.bottom.max(1) as u32);
    if ql.rt.is_none() {
        ql.rt = ql.gfx.hwnd_target(ql.hwnd, pw, ph, ql.scale).ok();
    }
    let Some(rt) = ql.rt.clone() else { return failed(ql) };
    unsafe {
        let _ = rt.Resize(&windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U { width: pw, height: ph });
    }
    ql.size = (pw as f32 / ql.scale, ph as f32 / ql.scale);
    let (gfx_ptr, theme): (*const Gfx, _) = (&ql.gfx, ql.theme.clone());
    let ok = unsafe { &*gfx_ptr }.frame_hwnd(&rt, ql.scale, |c| draw(ql, c, &theme));
    if !ok {
        ql.drop_target();
        return failed(ql);
    }
    ql.gfx.trouble.over();
    let lost = covered(&rt);
    if lost {
        unsafe { SetTimer(Some(ql.hwnd), TIMER_LOST, 500, None) };
    }
    !lost
}

/// Direct2D drops a frame without an error while nothing can be seen (a locked computer).
fn covered(rt: &ID2D1HwndRenderTarget) -> bool {
    let state = unsafe { rt.CheckWindowState() };
    state & D2D1_WINDOW_STATE_OCCLUDED != D2D1_WINDOW_STATE_NONE
}

fn failed(ql: &mut Ql) -> bool {
    let wait = ql.gfx.trouble.failed();
    if ql.gfx.trouble.first() {
        crate::prefs::log("drawing failed in Quick Look");
    }
    unsafe { SetTimer(Some(ql.hwnd), TIMER_LOST, wait.as_millis() as u32, None) };
    false
}

fn draw(ql: &mut Ql, c: &mut Canvas, t: &Theme) {
    let (w, h) = ql.size;
    let top = Rect::new(0.0, 0.0, w, BAR_H);
    let (area, strip) = areas(ql);
    c.fill(Rect::new(0.0, BAR_H, w, h - BAR_H), t.card);
    draw_content(ql, c, t, area);
    let focus = ql.focused();
    ql.view.draw_strip(c, t, strip, (ql.hover, focus));
    // After the content, which says how large it is now.
    c.fill(top, t.chrome);
    c.hline(0.0, w, BAR_H - 1.0 / c.scale, t.edge);
    let bar = bar(ql);
    if bar.counter {
        let (i, n) = ql.index;
        c.text(&format!("{i} z {n}"), top.inset(16.0, 0.0), Font::Small, t.ink2, Align::Start);
    }
    for &(p, b) in &bar.buttons {
        draw_button(ql, c, t, p, b);
    }
    c.text(&middle_text(ql), bar.middle, Font::Small, t.ink3, Align::Center);
    if let Some(p) = focus {
        match bar.buttons.iter().find(|b| b.0 == p) {
            Some(b) => c.round_stroke(b.1.inset(1.0, 1.0), t.round(5.0, b.1.h - 2.0), t.focus, 1.5),
            None => ql.view.ring(c, t, p),
        }
    }
}

/// The second line of the card: why there is nothing to see, or what plays.
fn note(ql: &Ql) -> String {
    match ql.view.content {
        Content::Flow(_) | Content::Image { .. } | Content::Handler => "",
        Content::Cloud if ql.entry.is_dir => "Složka je jen v OneDrivu. Její obsah se načte, až ji otevřete.",
        Content::Cloud => "Soubor je jen v OneDrivu. Tlačítkem Otevřít ho stáhnete.",
        Content::Loading => "Načítá se…",
        Content::Media => return ql.view.says().unwrap_or_default(),
        _ if ql.view.why().is_some() => ql.view.why().unwrap_or_default(),
        _ if ql.entry.is_dir => "",
        _ => "Náhled tohoto typu souboru není k dispozici.",
    }
    .into()
}

/// The address of the link under the pointer or the keyboard, otherwise what the file is. The
/// status comes first, for the end is what gets cut.
fn middle_text(ql: &Ql) -> String {
    let link = |p: Option<Part>| p.filter(|p| matches!(p, Part::Link(_))).and_then(|p| ql.view.tip(p));
    if let Some(address) = link(ql.hover).or_else(|| link(ql.focused())) {
        let w = bar(ql).middle.w;
        return with_host(address, &|s| ql.gfx.measure(s, Font::Small) <= w);
    }
    facts(ql)
}

/// An address for a line that cuts what does not fit at its end: the server is never what is cut.
/// Of a name too long itself the end stays, for that says whose it is.
fn with_host(address: String, fits: &dyn Fn(&str) -> bool) -> String {
    let from = address.find("://").map_or(0, |i| i + 3);
    let end = address[from..].find(['/', '?', '#']).map_or(address.len(), |i| from + i);
    let rest = address[end..].chars().next().map_or(String::new(), |c| format!("{c}…"));
    if fits(&address) || fits(&format!("{}{rest}", &address[..end])) {
        return address;
    }
    let starts: Vec<usize> = address[from..end].char_indices().map(|c| from + c.0).collect();
    let tail = |i: usize| format!("…{}{rest}", &address[i..end]);
    let k = starts.partition_point(|&i| !fits(&tail(i)));
    starts.get(k).map_or(address.clone(), |&i| tail(i))
}

/// What the tooltip says: of a link its whole address, where the middle of the bar has no room for it.
fn tip(ql: &Ql) -> Option<String> {
    let p = ql.hover.filter(|_| ql.pressed.is_none())?;
    ql.view.tip(p).filter(|t| !matches!(p, Part::Link(_)) || ql.gfx.measure(t, Font::Small) > bar(ql).middle.w)
}

fn facts(ql: &Ql) -> String {
    let size = ql.entry.size_known().then(|| fsys::format_size(ql.entry.size));
    let parts = [Some(ql.view.status()).filter(|s| !s.is_empty()), Some(fsys::kind_name(&ql.entry)), size];
    parts.into_iter().flatten().collect::<Vec<_>>().join(" – ")
}

fn draw_button(ql: &Ql, c: &mut Canvas, t: &Theme, p: Part, b: Rect) {
    let (hot, r) = (ql.hover == Some(p), t.round(6.0, b.h));
    if p == Part::Open {
        c.round(b, r, if hot { t.press } else { t.field });
        c.round_stroke(b, r, t.edge, 0.0);
        return c.text("Otevřít", b, Font::Small, t.ink, Align::Center);
    }
    let ink = crate::paint::toggle(c, t, b, ql.view.value(p) == Value::Toggle(true), hot);
    if hot && ql.pressed == Some(p) {
        c.round(b, r, t.press);
    }
    match p {
        Part::ZoomOut => c.icon(Ico::Minus, Weight::Bold, b, 14.0, ink),
        Part::ZoomIn => c.icon(Ico::Plus, Weight::Bold, b, 14.0, ink),
        Part::Fit => c.text(&ql.view.percent().unwrap_or_default(), b, Font::Small, ink, Align::Center),
        _ => c.text(&ql.view.label(p).0, b, Font::Small, ink, Align::Center),
    }
}

fn draw_content(ql: &mut Ql, c: &mut Canvas, t: &Theme, area: Rect) {
    let pad = if matches!(ql.view.content, Content::Flow(_)) { (24.0, 16.0) } else { (16.0, 16.0) };
    if ql.view.draw(c, t, area, pad) || matches!(ql.view.content, Content::Handler) {
        // Always there when there is more: this window is for reading.
        for b in ql.view.bars() {
            crate::scroll::draw(c, t, &b, false, false, 1.0);
        }
        return;
    }
    // Beside a player's controls a low window has less room: the picture and the texts take 190.
    let mid = area.center(area.w.min(420.0), area.h.clamp(190.0, 260.0));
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
    let (why, y) = (note(ql), mid.y + s + 42.0);
    let wide = (area.w - 32.0).min(mid.w + 80.0);
    if c.measure(&why, Font::Small) <= wide {
        return c.text(&why, Rect::new(mid.x - 40.0, y, mid.w + 80.0, 20.0), Font::Small, t.ink3, Align::Center);
    }
    let h = c.g.measure_wrapped(&why, Font::Small, wide);
    c.text_wrapped(&why, Rect::new(area.cx() - wide / 2.0, y, wide, h + 2.0), Font::Small, t.ink3, Align::Center);
}

/// `--render --quicklook file`: all that is inside the window, once the file is read. `keys`, one
/// after the other as in `--dev-keys` („tab,ctrl+end“), and where the pointer is.
pub fn render(app: &mut App, out: &std::path::Path, file: &std::path::Path, keys: &str, pointer: Option<(f32, f32)>) -> windows::core::Result<()> {
    let entry = fsys::entry_of(file).ok_or_else(windows::core::Error::from_thread)?;
    let mut ql = Ql::new(HWND::default(), Gfx::new()?, entry, app.theme.clone());
    (ql.size, ql.scale, ql.index, ql.path) = ((app.w, app.h), app.scale, (3, 12), file.to_path_buf());
    ql.own = crate::fileicons::own_in(&mut app.icons, &ql.entry, file.parent().unwrap_or(file), false);
    ql.view.show(file, &ql.entry);
    let (g, t) = (Gfx::new()?, app.theme.clone());
    // Where things are is known after a frame.
    let frame = |ql: &mut Ql| g.render_png(out, app.w, app.h, app.scale, |c| draw(ql, c, &t));
    frame(&mut ql)?;
    for k in keys.split(',') {
        if let Some((vk, ctrl, shift, _)) = crate::win::dev::combo(k) {
            ql.key(vk, ctrl, shift);
            frame(&mut ql)?;
        }
    }
    ql.hover = pointer.and_then(|(x, y)| ql.at(x, y));
    frame(&mut ql)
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
    ql.0.as_mut().map(|ql| {
        ql.settle();
        f(ql)
    })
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
        crate::tooltip::message(hwnd, msg);
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                with_ql(|ql| ql.painted |= paint(ql));
                let _ = EndPaint(hwnd, &ps);
                uia::after_paint(hwnd);
                LRESULT(0)
            }
            // The content's ground until the first frame. After that never: a capture
            // (PrintWindow) asks for it too, and would find nothing else.
            WM_ERASEBKGND => {
                with_ql(|ql| {
                    if !ql.painted {
                        let mut rc = RECT::default();
                        let _ = GetClientRect(hwnd, &mut rc);
                        let b = CreateSolidBrush(crate::win::colorref(ql.theme.card));
                        FillRect(HDC(w.0 as *mut _), &rc, b);
                        let _ = DeleteObject(b.into());
                    }
                });
                LRESULT(1)
            }
            WM_SIZE => {
                if w.0 == SIZE_MINIMIZED as usize {
                    with_ql(|ql| ql.view.pause());
                }
                with_ql(Ql::place_host);
                let _ = InvalidateRect(Some(hwnd), None, false);
                // At once: what a larger window uncovers is black until then, and while the mouse
                // pulls at its edge a paint waits.
                let _ = UpdateWindow(hwnd);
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
            WM_TIMER if w.0 == TIMER_LOST => {
                with_ql(|ql| {
                    // Nothing is painted for nobody: the timer goes on.
                    if ql.rt.as_ref().is_some_and(covered) {
                        return;
                    }
                    let _ = KillTimer(Some(hwnd), TIMER_LOST);
                    ql.gfx.trouble.try_now();
                    ql.invalidate();
                });
                LRESULT(0)
            }
            WM_TIMER if w.0 == TIMER_LOADING => {
                let _ = KillTimer(Some(hwnd), TIMER_LOADING);
                with_ql(|ql| ql.quiet = false);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let notches = ((w.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
                let mut p = POINT { x: (l.0 & 0xFFFF) as i16 as i32, y: ((l.0 >> 16) & 0xFFFF) as i16 as i32 };
                let _ = ScreenToClient(hwnd, &mut p);
                let (ctrl, shift, _) = crate::win::mods();
                let by = notches * crate::win::wheel_lines() as f32 * 18.0;
                // A sideways wheel counts to the right, the other one up.
                let (dx, dy) = if msg == WM_MOUSEHWHEEL { (by, 0.0) } else if shift { (-by, 0.0) } else { (0.0, -by) };
                with_ql(|ql| {
                    let (x, y) = (p.x as f32 / ql.scale, p.y as f32 / ql.scale);
                    if ctrl && msg == WM_MOUSEWHEEL && ql.view.wheel_zoom(x, y, notches) || ql.view.wheel(x, y, notches, (dx, dy)) {
                        ql.invalidate();
                    }
                });
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = ((l.0 & 0xFFFF) as i16 as f32, ((l.0 >> 16) & 0xFFFF) as i16 as f32);
                with_ql(|ql| {
                    let (x, y) = (x / ql.scale, y / ql.scale);
                    let hover = ql.at(x, y);
                    if ql.view.drag(x, y) || hover != ql.hover {
                        ql.invalidate();
                    }
                    if hover != ql.hover {
                        ql.hover = hover;
                        crate::tooltip::hide(hwnd);
                        SetTimer(Some(hwnd), crate::tooltip::TIMER_TIP, GetDoubleClickTime(), None);
                    }
                });
                // Leaving says so: a button must not stay lit.
                let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, ..Default::default() });
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                with_ql(|ql| {
                    if ql.hover.take().is_some() {
                        ql.invalidate();
                    }
                });
                LRESULT(0)
            }
            WM_TIMER if w.0 == crate::tooltip::TIMER_TIP => {
                let _ = KillTimer(Some(hwnd), crate::tooltip::TIMER_TIP);
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let tip = with_ql(|ql| Some((tip(ql)?, ql.scale, ql.theme.is_dark()))).flatten();
                if let Some((text, scale, dark)) = tip.filter(|_| WindowFromPoint(pt) == hwnd) {
                    crate::tooltip::show_in(hwnd, scale, dark, &text, pt);
                }
                LRESULT(0)
            }
            WM_SETCURSOR if (l.0 & 0xFFFF) as u32 == HTCLIENT && with_ql(|ql| matches!(ql.hover, Some(Part::Link(_)))) == Some(true) => {
                SetCursor(LoadCursorW(None, IDC_HAND).ok());
                LRESULT(1)
            }
            // The focus stays where Tab put it.
            WM_LBUTTONDOWN => {
                let (x, y) = ((l.0 & 0xFFFF) as i16 as f32, ((l.0 >> 16) & 0xFFFF) as i16 as f32);
                SetCapture(hwnd);
                with_ql(|ql| {
                    let (x, y) = (x / ql.scale, y / ql.scale);
                    ql.pressed = bar(ql).buttons.into_iter().find(|b| b.1.contains(x, y)).map(|b| b.0);
                    if ql.pressed.is_none() {
                        ql.view.down(x, y);
                    }
                    ql.invalidate();
                });
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = ((l.0 & 0xFFFF) as i16 as f32, ((l.0 >> 16) & 0xFFFF) as i16 as f32);
                let hit = with_ql(|ql| {
                    let (x, y) = (x / ql.scale, y / ql.scale);
                    ql.view.up(x, y);
                    ql.invalidate();
                    ql.pressed.take().filter(|p| ql.at(x, y) == Some(*p))
                });
                let _ = ReleaseCapture();
                if let Some(p) = hit.flatten() {
                    press(p);
                }
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                with_ql(|ql| {
                    ql.pressed = None;
                    ql.view.let_loose();
                });
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = VIRTUAL_KEY(w.0 as u16);
                let (ctrl, shift, _) = crate::win::mods();
                match with_ql(|ql| ql.key(vk, ctrl, shift)) {
                    Some(After::Press(p)) => press(p),
                    Some(After::Close) => close(),
                    // Moves the selection in the main window; the preview follows.
                    Some(After::Step) => {
                        if let Some(app) = crate::win::app_of(OWNER.get()).as_mut() {
                            step(app, vk);
                        }
                    }
                    Some(After::Nothing) | None => {}
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                close();
                LRESULT(0)
            }
            WM_GETOBJECT if l.0 as i32 == crate::uia::ROOT_OBJECT_ID => uia::get_object(hwnd, w, l),
            crate::win::WM_APP_UIA => {
                uia::act(l);
                LRESULT(0)
            }
            WM_DESTROY => {
                uia::forget(hwnd);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_gives_way_group_by_group() {
        let zoom = [Part::ZoomOut, Part::Fit, Part::ZoomIn];
        for w in [200.0, 300.0, 420.0, 1200.0] {
            for (plain, zooms) in [(None, false), (Some(82.0), false), (None, true), (Some(82.0), true)] {
                let b = bar_in(w, plain, zooms);
                let what = format!("{w} {plain:?} {zooms}: {:?}", b.buttons);
                assert_eq!(b.buttons.last(), Some(&(Part::Open, Rect::new(w - 100.0, 8.0, 84.0, 28.0))), "{what}");
                // The counter, the text and the buttons, from left to right, clear of one another.
                let mut at = if b.counter { 120.0 } else { 16.0 };
                assert_eq!(b.middle.x, at, "{what}");
                at = b.middle.r() + 16.0;
                for (_, r) in &b.buttons {
                    assert!(r.x >= at - 0.01 && r.r() <= w - 15.99, "{what}");
                    at = r.r();
                }
                // What is missing is missing in that order, and only for want of room.
                let has = |p: Part| b.buttons.iter().any(|x| x.0 == p);
                assert_eq!(zoom.map(has), [has(Part::Fit); 3]);
                assert!(!has(Part::Fit) || zooms && (has(Part::Plain) || plain.is_none()), "{what}");
                assert!(b.counter || !has(Part::Fit) && !has(Part::Plain), "{what}");
                let whole = b.counter && has(Part::Fit) == zooms && has(Part::Plain) == plain.is_some();
                assert!(whole || b.middle.w < 80.0 + 120.0 + 8.0, "{what}");
                assert!(b.middle.w >= 80.0 || !b.counter, "{what}");
            }
        }
        assert!(bar_in(1200.0, Some(82.0), true).buttons.len() == 5 && bar_in(420.0, Some(82.0), true).buttons.len() == 2);
        // As it always was, without anything to press but the one button.
        assert_eq!(bar_in(900.0, None, false).middle, Rect::new(120.0, 0.0, 664.0, BAR_H));
    }

    /// Quick Look over the sample document, 900 by 500, painted once.
    pub(super) fn painted() -> (Ql, Gfx) {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let theme = Theme::light(&crate::theme::AccentPalette::default());
        let mut ql = Ql::new(HWND::default(), Gfx::new().unwrap(), crate::app::tests::test_entry("a.txt"), theme);
        ql.size = (900.0, 500.0);
        ql.view.content = Content::Flow(crate::flow::sample());
        ql.view.flow.set(crate::flow::sample());
        let g = Gfx::new().unwrap();
        frame(&mut ql, &g);
        (ql, g)
    }

    /// Its pixels, four bytes each.
    fn frame(ql: &mut Ql, g: &Gfx) -> Vec<u8> {
        let out = std::env::temp_dir().join(format!("fm-ql-{}-{:?}.png", std::process::id(), std::thread::current().id()));
        let (t, (w, h)) = (ql.theme.clone(), ql.size);
        g.render_png(&out, w, h, 1.0, |c| draw(ql, c, &t)).unwrap();
        let (iw, ih, px) = crate::preview::decode_image(&out, 4096).unwrap();
        let _ = std::fs::remove_file(&out);
        assert_eq!((iw as f32, ih as f32), (w, h));
        px
    }

    /// A real window over the sample document, not shown.
    fn window() -> HWND {
        let class = w!("FmQuickLookTest");
        let h = unsafe {
            RegisterClassExW(&WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(wndproc), lpszClassName: class, ..Default::default() });
            CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, w!(""), WS_POPUP, 50, 50, 600, 400, None, None, None, None).unwrap()
        };
        let mut ql = Box::new(painted().0);
        ql.hwnd = h;
        QL.with(|q| *q.borrow_mut() = Some(ql));
        h
    }

    /// The first frame comes with the message loop, which may take a while.
    #[test]
    fn before_its_first_frame_the_window_has_its_ground() {
        let h = window();
        let ground = with_ql(|ql| {
            ql.theme = Theme::dark(&crate::theme::AccentPalette::default());
            crate::win::colorref(ql.theme.card).0.swap_bytes() >> 8
        });
        let _ = unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
        let mut seen = 0;
        for _ in 0..200 {
            let (w, px) = crate::win::dev::picture(h);
            seen = px[px.len() / 2 + w / 2] & 0xFF_FFFF;
            if Some(seen) == ground {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        close();
        assert_eq!(Some(seen), ground, "{seen:06x}");
    }

    /// The device was lost: nothing else would ask for a frame.
    #[test]
    fn a_frame_that_failed_is_drawn_again() {
        let h = window();
        crate::gfx::tests::FAKE.set(Some("lost"));
        let wanted = || unsafe { GetUpdateRect(h, None, false).as_bool() };
        unsafe {
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            let _ = UpdateWindow(h);
        }
        assert!(with_ql(|ql| ql.rt.is_none()) == Some(true) && !wanted());
        let t = std::time::Instant::now();
        let mut m = MSG::default();
        while !wanted() && t.elapsed().as_secs() < 60 {
            unsafe {
                while !wanted() && PeekMessageW(&mut m, Some(h), 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let again = wanted();
        close();
        assert!(again);
    }

    /// The computer is locked: looked at whether anything can be seen again, not painted for nobody.
    #[test]
    fn nothing_is_painted_while_nothing_can_be_seen() {
        let h = window();
        unsafe {
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            let _ = UpdateWindow(h);
        }
        // So it is on a desktop that is not shown, where the tests run.
        let hidden = || with_ql(|ql| unsafe { ql.rt.as_ref().unwrap().CheckWindowState() } & D2D1_WINDOW_STATE_OCCLUDED != D2D1_WINDOW_STATE_NONE) == Some(true);
        let (mut asks, before) = (false, hidden());
        for _ in 0..3 {
            unsafe {
                let _ = ValidateRect(Some(h), None);
                SendMessageW(h, WM_TIMER, Some(WPARAM(TIMER_LOST)), None);
                asks |= GetUpdateRect(h, None, false).as_bool();
            }
        }
        let looks = unsafe { KillTimer(Some(h), TIMER_LOST) }.is_ok();
        let all = before && hidden();
        close();
        // Somewhere else than there somebody may see it.
        assert!(!all || !asks && looks, "asks for a frame {asks}, looks again {looks}");
    }

    /// Each try makes a graphics device, and the main window waits for it.
    #[test]
    fn a_failure_that_lasts_is_tried_less_and_less_often() {
        let h = window();
        let _ = unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
        for _ in 0..3 {
            crate::gfx::tests::FAKE.set(Some("lost"));
            unsafe {
                // The pause is over.
                SendMessageW(h, WM_TIMER, Some(WPARAM(TIMER_LOST)), None);
                let _ = UpdateWindow(h);
            }
        }
        // Another reason to paint, long before the next try.
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
            let _ = UpdateWindow(h);
        }
        let (early, next) = with_ql(|ql| (ql.rt.is_some(), ql.gfx.trouble.failed())).unwrap();
        close();
        assert_eq!((early, next.as_millis()), (false, 5000));
    }

    /// The content had the focus, and another file without anything to focus came: no ring stays.
    #[test]
    fn nothing_is_ringed_without_the_focus() {
        let (mut ql, g) = painted();
        ql.focus = Some(Part::Doc);
        let ringed = frame(&mut ql, &g);
        ql.focus = None;
        assert!(ringed != frame(&mut ql, &g), "a text that scrolls has one");
        ql.view.content = Content::Image { w: 2, h: 2, data: vec![255; 16] };
        let bare = frame(&mut ql, &g);
        for p in [Part::Doc, Part::Link(0), Part::ZoomIn] {
            ql.focus = Some(p);
            assert_eq!(ql.focused(), None);
            assert!(frame(&mut ql, &g) == bare, "{p:?}");
        }
    }

    /// The reason stays inside the window, however narrow it is.
    #[test]
    fn a_reason_is_whole_in_a_narrow_window() {
        let (mut ql, g) = painted();
        ql.view.content = Content::Internet;
        for w in [200.0, 300.0, 420.0, 520.0, 900.0] {
            ql.size.0 = w;
            let px = frame(&mut ql, &g);
            let row = w as usize * 4;
            let ground = &px[px.len() - 4..];
            let edge = |x: usize| (BAR_H as usize + 1..500).all(|y| &px[y * row + x * 4..][..4] == ground);
            assert!((0..8).chain(w as usize - 8..w as usize).all(edge), "{w}");
        }
    }

    /// Tab goes round the content, its links and the bar, and Esc goes out by one step; the keys of
    /// the window work with nothing in focus.
    #[test]
    fn tab_goes_round_and_escape_leaves_by_steps() {
        let (mut ql, g) = painted();
        assert_eq!(ql.key(VK_RIGHT, false, false), After::Step);
        let mut round = Vec::new();
        for _ in 0..4 {
            assert_eq!(ql.key(VK_TAB, false, false), After::Nothing);
            round.push(ql.focus);
        }
        assert_eq!(round, [Some(Part::Doc), Some(Part::Link(0)), Some(Part::Open), None]);
        ql.key(VK_TAB, false, true);
        assert_eq!((ql.focus, ql.key(VK_SPACE, false, false)), (Some(Part::Open), After::Press(Part::Open)));
        ql.key(VK_TAB, false, true);
        assert_eq!((ql.key(VK_RETURN, false, false), middle_text(&ql).as_str()), (After::Press(Part::Link(0)), "https://example.test/navod"));
        // On the content the arrows scroll and Space closes as before.
        ql.key(VK_TAB, false, true);
        assert_eq!((ql.focus, ql.key(VK_DOWN, false, false)), (Some(Part::Doc), After::Nothing));
        frame(&mut ql, &g);
        assert_eq!((ql.view.flow.place().0, ql.key(VK_SPACE, false, false)), (54.0, After::Close));
        assert_eq!((ql.key(VK_ESCAPE, false, false), ql.focus), (After::Nothing, None));
        assert_eq!(ql.key(VK_ESCAPE, false, false), After::Close);
        assert_eq!((ql.key(VK_DOWN, false, false), ql.key(VK_RETURN, false, false)), (After::Step, After::Press(Part::Open)));
    }

    /// A paragraph was cut within a link: Tab goes on from it.
    #[test]
    fn tab_goes_past_a_link_over_two_pieces() {
        let (mut ql, g) = painted();
        ql.size.1 = 3000.0;
        let doc = || crate::markdown::read(&crate::flow::tests::link_over_a_cut()).unwrap();
        ql.view.content = Content::Flow(doc());
        ql.view.flow.set(doc());
        frame(&mut ql, &g);
        let mut round = Vec::new();
        for _ in 0..4 {
            ql.key(VK_TAB, false, false);
            round.push(ql.focus);
        }
        assert_eq!(round, [Some(Part::Link(0)), Some(Part::Link(1)), Some(Part::Open), None]);
    }

    #[test]
    fn what_is_only_in_the_cloud_is_called_what_it_is() {
        let (mut ql, _) = painted();
        ql.view.content = Content::Cloud;
        assert!(note(&ql).starts_with("Soubor je jen v OneDrivu."));
        ql.entry.is_dir = true;
        assert!(note(&ql).starts_with("Složka je jen v OneDrivu."));
    }

    /// The keyboard was on a link and another file came, or the same one again: Enter opens the
    /// file, not whatever has that number now.
    #[test]
    fn a_link_loses_the_focus_with_its_text() {
        let (mut ql, g) = painted();
        ql.settle();
        ql.focus = Some(Part::Link(0));
        ql.settle();
        assert_eq!(ql.key(VK_RETURN, false, false), After::Press(Part::Link(0)));
        (ql.hover, ql.pressed) = (ql.focus, ql.focus);
        ql.view.forget_file();
        frame(&mut ql, &g);
        QL.with(|q| *q.borrow_mut() = Some(Box::new(ql)));
        assert_eq!(with_ql(|ql| (ql.key(VK_RETURN, false, false), ql.hover, ql.pressed)), Some((After::Press(Part::Open), None, None)));
        // The content and the bar are the same parts in every file.
        with_ql(|ql| {
            ql.focus = Some(Part::Doc);
            ql.view.forget_file();
        });
        assert_eq!(with_ql(|ql| ql.focus), Some(Some(Part::Doc)));
        QL.with(|q| q.borrow_mut().take());
    }

    /// Whose the address is can always be read, and the tooltip has all that the bar has no room for.
    #[test]
    fn a_long_address_shows_its_server() {
        let short = |a: &str, n: usize| with_host(a.into(), &|s| s.chars().count() <= n);
        for (a, n, want) in [
            ("https://a.cz/b", 14, "https://a.cz/b"),
            // Cut at the end by the drawing.
            ("https://a.cz/dlouhá/cesta", 14, "https://a.cz/dlouhá/cesta"),
            ("https://banka.cz.dlouhé.utocnik.example/b", 20, "…é.utocnik.example/…"),
            ("https://banka.cz@utocnik.example/", 19, "…@utocnik.example/…"),
            ("https://banka.cz.utocnik.example", 16, "…utocnik.example"),
            ("mailto:nekdo@dlouhe-jmeno.example?subject=a", 16, "…jmeno.example?…"),
            ("https://a.cz", 1, "https://a.cz"),
        ] {
            assert_eq!(short(a, n), want, "{a} in {n}");
        }
        let (mut ql, g) = painted();
        let long = format!("https://ucet.banka.cz.prihlaseni.{}.utocnik.example/vstup", "x".repeat(150));
        let mut doc = crate::flow::sample();
        doc.links[0] = long.clone();
        ql.view.flow.set(doc);
        ql.size.0 = 560.0;
        frame(&mut ql, &g);
        ql.hover = Some(Part::Link(0));
        let said = middle_text(&ql);
        assert!(said.starts_with('…') && said.ends_with(".utocnik.example/…") && ql.gfx.measure(&said, Font::Small) <= bar(&ql).middle.w, "{said}");
        assert_eq!(tip(&ql), Some(long));
        // One that fits stands in the bar already.
        ql.view.flow.set(crate::flow::sample());
        frame(&mut ql, &g);
        assert_eq!((middle_text(&ql).as_str(), tip(&ql)), ("https://example.test/navod", None));
    }

    /// The news that a file is another one comes to Quick Look and to the pane of every window.
    #[test]
    fn a_changed_file_is_read_again_wherever_it_is_shown() {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let f = std::env::temp_dir().join(format!("fm-ql-news-{}.txt", std::process::id()));
        std::fs::write(&f, "old").unwrap();
        let e = Entry { size: 3, ..crate::app::tests::test_entry("a.txt") };
        let mut apps = [(); 2].map(|_| Box::new(App::new(crate::app::Loc::Computer)));
        for a in &mut apps {
            a.offscreen = true;
            crate::win::stand_in(a);
            a.pane.show(&f, &e);
        }
        let mut ql = Box::new(Ql::new(apps[0].hwnd, Gfx::new().unwrap(), e.clone(), apps[0].theme.clone()));
        ql.view.show(&f, &e);
        QL.with(|q| *q.borrow_mut() = Some(ql));
        let shown = || {
            let mut all = vec![with_ql(|ql| ql.view.flow.words(9)).unwrap()];
            crate::win::for_each_app(|a| all.push(a.pane.flow.words(9)));
            all
        };
        let says = |word: &str| assert!(shown().len() == 3 && shown().iter().all(|t| t.contains(word)), "{word}: {:?}", shown());
        says("old");
        std::fs::write(&f, "new").unwrap();
        crate::preview::changed(&[&*f.with_extension("jpg")].into());
        crate::preview::tests::deliver();
        says("old");
        crate::preview::changed(&[&*f].into());
        crate::preview::tests::deliver();
        says("new");
        QL.with(|q| q.borrow_mut().take());
        std::fs::remove_file(&f).unwrap();
    }

    #[test]
    fn a_player_has_a_strip_below_the_picture() {
        assert_eq!(areas_in(800.0, 600.0, false), (Rect::new(0.0, 44.0, 800.0, 556.0), Rect::new(0.0, 600.0, 800.0, 0.0)));
        assert_eq!(areas_in(800.0, 600.0, true), (Rect::new(0.0, 44.0, 800.0, 512.0), Rect::new(0.0, 556.0, 800.0, 44.0)));
        assert_eq!(areas_in(800.0, 60.0, true).0.h, 0.0);
    }
}
