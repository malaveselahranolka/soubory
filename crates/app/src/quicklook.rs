//! Quick Look (Space): a floating preview window that follows the selection of the window that
//! opened it. What it shows comes from `preview.rs`; cloud placeholders are never read: they show
//! the cached thumbnail or the icon and say how to download them.
use crate::actions::{self, Act, Look};
use crate::app::{App, View};
use crate::fsys::{self, Entry, wide};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font, Gfx};
use crate::phosphor::{Ico, Weight};
use crate::preview::{Content, Part, Preview, Value};
use crate::swap::Stamp;
use crate::theme::Theme;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use crop::Crop;
use turn::Then;
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    time::Instant,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Direct2D::*, Dwm::*, Gdi::*},
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::*,
};

mod crop;
mod turn;
pub mod uia;

const BAR_H: f32 = 44.0;
/// Around a picture.
const PAD: (f32, f32) = (16.0, 16.0);
/// The player's controls, below the picture.
const STRIP_H: f32 = 44.0;
/// The next frame when the content is still being read (`load`).
const TIMER_LOADING: usize = 1;
/// Turns are written once nothing was pressed for so long.
const TIMER_TURN: usize = 2;
const REST: u32 = 600;
/// What was said in the bar goes.
const TIMER_SAID: usize = 3;
/// The next try after a frame that did not reach the window.
const TIMER_LOST: usize = 4;

struct Ql {
    hwnd: HWND,
    /// The fm window it follows.
    owner: HWND,
    gfx: Gfx,
    rt: Option<ID2D1HwndRenderTarget>,
    /// A frame was on the window since it is open.
    drawn: bool,
    view: Preview,
    /// TIMER_LOADING is on: what is painted meanwhile may be over in a moment.
    quiet: bool,
    path: PathBuf,
    entry: Entry,
    /// Its row, from 1 (0: it has none), and how many there are.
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
    /// The picture may be turned and cropped.
    edits: bool,
    crop: Option<Crop>,
    /// It is to be cropped, as soon as it is here.
    crops: bool,
    /// The file is to be opened, as soon as the picture is turned in it.
    opens: bool,
    /// How fm has left the file, when it has turned or made it. For a picture that was not read since.
    left: Option<Stamp>,
    /// By so many quarters it was turned in the file while it was on show.
    stands: u8,
    /// The copy or the crop on show was made from this file. True: it stands for the row of that one,
    /// for its own is not in the list, or not yet.
    from: Option<(PathBuf, bool)>,
    /// What came of the last turn or crop, and whether that is bad news.
    said: Option<(String, bool)>,
    /// It has been painted where it can be seen, and goes after a while.
    seen: bool,
    /// It came of an undo and names its file, so it stays when that brings another one on show.
    names: bool,
}

thread_local! {
    static QL: RefCell<Option<Box<Ql>>> = const { RefCell::new(None) };
    /// The window whose preview is open (null: none). Apart from the state, which is away while
    /// it is worked with (`with_ql`) and must not look closed then.
    static OWNER: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    /// Of the window closed last, and since when: a new graphics device holds the main window for a tenth of a
    /// second and more, this one has it already.
    static KEPT: Cell<Option<(Gfx, Instant)>> = const { Cell::new(None) };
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
    let Ok(gfx) = KEPT.take().map_or_else(Gfx::new, |k| Ok(k.0)) else { return };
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
        let (hover, pressed, focus, own, crop, left, from, said) = Default::default();
        Ql { hwnd, owner: HWND::default(), gfx, rt: None, drawn: false, view, quiet: false, path, entry, index, size, scale, hover, pressed, focus, theme, own, edits: false, crop, crops: false, opens: false, left, stands: 0, from, said, seen: false, names: false }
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

    fn show(&mut self, path: PathBuf, entry: Entry) {
        let title = wide(&entry.name);
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(title.as_ptr()));
        }
        self.place_host();
        self.view.ground = self.theme.card;
        self.view.show(&path, &entry);
        // Beside a player there is less room.
        self.place_host();
        self.path = path;
        self.entry = entry;
        self.changed();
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
    leave(OWNER.get());
}

/// Closes it, then writes the turns: what is said of them meets a window `to` that can show it.
fn leave(to: HWND) {
    OWNER.set(HWND::default());
    if let Some(ql) = QL.with(|q| q.borrow_mut().take()) {
        destroy(ql);
    }
    write_for(to);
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
            let crop = ql.crop.as_ref().map_or(String::new(), |c| format!(" | crop {}", c.value()));
            let said = ql.said.as_ref().map_or(String::new(), |s| format!(" | said {}", s.0));
            format!("focus {:?} hover {:?} {} | {bar:?} | „{}“{crop}{said}", ql.focused(), ql.hover, ql.view.dev(), middle_text(ql))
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
        leave(crate::win::windows().into_iter().find(|&w| w != window).unwrap_or(window));
    }
}

fn destroy(mut ql: Box<Ql>) {
    let hwnd = ql.hwnd;
    // Gone for the eye at once: letting go of a graphics device can take a moment.
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    let sound = ql.rt.is_some();
    ql.drop_target();
    // Takes a handler's window out of this one first (preview.rs).
    let gfx = {
        let ql = *ql;
        ql.gfx
    };
    if sound {
        KEPT.set(Some((gfx, Instant::now())));
        crate::win::watch_pools();
    }
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

/// Once a second: gives the graphics device back, some 50 MB, when no window needed it for a minute. True
/// while there is one.
pub fn rest() -> bool {
    let kept = KEPT.take().filter(|k| k.1.elapsed().as_secs() < 60);
    let any = kept.is_some();
    KEPT.set(kept);
    any
}

/// Called after every paint of the main window: follow its selection.
pub fn follow(app: &mut App) {
    if !is_open() || OWNER.get() != app.hwnd {
        return;
    }
    let Some((path, entry, index)) = current_item(app).or_else(|| again(app)) else { return rowless(app) };
    let (hidden, edits) = (app.prefs.show_hidden, actions::in_look(app, index.0 - 1));
    let same = with_ql(|ql| {
        ql.view.hidden = hidden;
        // The same file in another place, which may only show it.
        if ql.path == path && std::mem::replace(&mut ql.edits, edits) != edits {
            (ql.crop, ql.crops) = Default::default();
            ql.invalidate();
        }
        if ql.path == path {
            // A copy has a row of its own by now.
            _ = ql.from.as_mut().is_some_and(|f| std::mem::take(&mut f.1));
        }
        // Its row says so before the operation is over, and then the picture is read again anyway.
        let ours = ql.path == path && turn::writing(&path) || ql.from.as_ref().is_some_and(|(p, stands)| *stands && *p == path);
        (ours || ql.view.has(&path, &entry), ours || ql.index == index && (ql.entry.size, ql.entry.sized) == (entry.size, entry.sized))
    });
    match same {
        Some((true, true)) => {}
        // The same item moved (a re-sort) or its folder size arrived: no reload, the preview
        // keeps playing. Else it changed, or the user wants to see other items of a folder.
        Some((true, false)) => {
            with_ql(|ql| {
                if std::mem::replace(&mut ql.index, index).0 == 0 && ql.view.why() == Some(crate::preview::GONE) {
                    ql.view.anew();
                }
                ql.entry = entry;
                ql.invalidate();
            });
        }
        _ => load(app, path, entry, index),
    }
}

/// The row of its file, wherever the selection is. None for what has no path to be asked about (a phone,
/// a file in a ZIP): neither is it ever called gone.
fn row(t: &crate::app::Tab, ql: &Ql) -> Option<usize> {
    (0..t.entries.len()).find(|&i| t.entries[i].name == ql.entry.name && !ql.entry.id_only() && t.path_of(i) == ql.path)
}

/// Its file had lost its row, and here it is again: with nothing selected the preview goes on with it.
fn again(app: &App) -> Option<(PathBuf, Entry, (usize, usize))> {
    let t = app.tab();
    let i = with_ql(|ql| row(t, ql).filter(|_| ql.index.0 == 0 && !t.loading)).flatten()?;
    Some((t.path_of(i), t.entries[i].clone(), (i + 1, t.entries.len())))
}

/// Nothing is selected. The file stays on show, unless it has lost its row for being gone.
fn rowless(app: &mut App) {
    let t = app.tab();
    let lost = with_ql(|ql| {
        let ours = turn::writing(&ql.path) || ql.from.is_some() || ql.view.returns();
        if t.loading || ql.index.0 == 0 || ours || ql.entry.id_only() || row(t, ql).is_some() {
            return None;
        }
        // (The other one: whether the focus stands before where it was.)
        ql.index = (0, t.sel.focus.is_some_and(|f| f + 1 < ql.index.0) as usize);
        ql.invalidate();
        Some(ql.path.clone())
    });
    // (A filter may hide it, or the list is of another folder by now.)
    let Some(path) = lost.flatten() else { return };
    let p = path.clone();
    // Windows says "not found" also when there is no way to its drive or server; then nothing is known.
    let gone = move || fsys::Ways::default().blocked(&p).is_none() && std::fs::symlink_metadata(&p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    crate::bg::run(app, gone, move |_, gone| {
        with_ql(|ql| {
            if gone && ql.path == path && ql.index.0 == 0 {
                ql.view.lost();
                ql.invalidate();
            }
        });
    });
}

fn load(app: &mut App, path: PathBuf, entry: Entry, index: (usize, usize)) {
    let (own, hidden, edits) = (crate::paint::own_icon(app, &entry), app.prefs.show_hidden, actions::in_look(app, index.0 - 1));
    crate::media::soon(app, &path, &entry);
    let other = with_ql(|ql| {
        let other = ql.path != path;
        if other {
            (ql.crop, ql.crops, ql.opens, ql.left, ql.stands, ql.from) = Default::default();
            if !ql.names {
                ql.said = None;
            }
        }
        ql.view.hidden = hidden;
        (ql.own, ql.edits, ql.index) = (own, edits, index);
        ql.show(path, entry);
        other
    });
    // Only now: what is said of the picture that was left is not for this window any more.
    if other == Some(true) {
        write();
    }
}

/// The next or previous item in the folder's order. Up and down in a grid go by rows, as there.
fn step(app: &mut App, vk: VIRTUAL_KEY) {
    let grid = matches!(app.tab().view, View::Icons | View::Tiles);
    if grid && matches!(vk, VK_UP | VK_DOWN) || matches!(vk, VK_HOME | VK_END) {
        app.key(vk, false, false, false);
    } else {
        let sel = &mut app.tab_mut().sel;
        let up = matches!(vk, VK_LEFT | VK_UP);
        // The file on show has gone from the list: the next one has its place by now, or the one before it.
        let there = sel.count() == 0 && sel.focus.is_some() && with_ql(|ql| ql.index) == Some((0, up as usize));
        sel.move_by(if there { 0 } else if up { -1 } else { 1 }, false, false);
        app.reveal_focus();
    }
    app.invalidate();
}

// ---- turning and cropping ----------------------------------------------------------------------------

/// Writes the turns that were pressed, before anything leaves the picture.
fn write() {
    let Some(owner) = with_ql(|ql| ql.owner) else { return };
    write_for(owner);
}

fn write_for(owner: HWND) {
    for (path, quarters) in turn::begin() {
        actions::look(owner, Act::Turn(quarters), path);
    }
}

/// Opens the file, once the picture is turned in it.
fn go_on() {
    let ready = |ql: &mut Ql| (!turn::busy(&ql.path) && std::mem::take(&mut ql.opens)).then(|| (ql.hwnd, ql.path.clone()));
    if let Some((h, path)) = with_ql(ready).flatten() {
        let app = unsafe { crate::win::app_of(OWNER.get()).as_mut() };
        close();
        open_shown(app, h, &path);
    }
}

/// Saves the crop, or has that wait for the turn. It is cut out of the picture that is on show now: of
/// the file as it was read, or as fm has left it since.
fn save() {
    let job = with_ql(|ql| {
        let was = ql.view.image().and_then(|p| p.was).or(ql.left);
        let c = ql.crop.as_mut().filter(|c| !c.whole())?;
        c.saving = true;
        Some((ql.owner, c.wic(), was, ql.path.clone()))
    });
    let Some((owner, part, was, path)) = job.flatten() else { return };
    if turn::save(&path, part) {
        write();
    } else {
        actions::look(owner, Act::Crop(part, was), path);
    }
}

/// What has waited for a turn of `path`, which is over now and has left the file like this. Without
/// `app` no window is left: fm ends when this is done.
pub fn after(app: Option<&mut App>, owner: HWND, path: PathBuf, left: Option<Stamp>, then: Then) {
    match then {
        Then::Save(part) => actions::look(app.map_or(owner, |a| a.hwnd), Act::Crop(part, left), path),
        Then::Undo => {
            // Where the picture is on show it is said, too.
            let there = with_ql(|ql| (ql.path == path).then_some(ql.owner)).flatten();
            let other = there.filter(|h| app.as_ref().is_some_and(|a| a.hwnd != *h)).and_then(crate::win::app_at);
            match other.or(app) {
                Some(app) => {
                    // A copy may have its row by now: without it the original is on show again.
                    follow(app);
                    undo(app, true);
                }
                None => crate::undo::undo_alone(),
            }
            // What was pressed since; it waits for the undo.
            write_for(owner);
        }
    }
}

fn undo(app: &mut App, back: bool) {
    let was = app.status_note.as_ref().map(|n| n.at);
    if back { crate::undo::undo(app) } else { crate::undo::redo(app) }
    // Why it does not even begin.
    if let Some(n) = app.status_note.as_ref().filter(|n| Some(n.at) != was) {
        with_ql(|ql| ql.say_of_undo(&n.text, n.bad));
    }
}

/// „Oříznout…“ in the menu of the selection.
pub fn crop(app: &mut App) {
    if OWNER.get() == app.hwnd {
        if let Some((path, ..)) = current_item(app) {
            chosen(app, &path);
        }
        follow(app);
    } else {
        close();
        open(app);
    }
    let hwnd = with_ql(|ql| {
        (ql.crops, ql.hover) = (true, None);
        ql.invalidate();
        ql.hwnd
    });
    write();
    if let Some(h) = hwnd {
        unsafe {
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            let _ = SetForegroundWindow(h);
        }
    }
}

/// The user asks for `path` itself: the copy or the crop that stands for its row makes way.
pub fn chosen(app: &mut App, path: &Path) {
    if OWNER.get() == app.hwnd && with_ql(|ql| ql.from.take_if(|f| f.1 && f.0 == path).is_some()) == Some(true) {
        app.invalidate();
    }
}

/// A crop of `path` waits for its turn.
pub fn saves(path: &Path) -> bool {
    turn::saves(path)
}

/// A turn or a crop of `path` that Quick Look over `owner` has asked for is over. `new`: the file that
/// came of it; `left`: how that one is now, or the one that was turned. Comes back with what has waited
/// for it. (By the time it may lie over another window: the picture counts.)
pub fn over(owner: HWND, act: Act, path: &Path, done: bool, new: Option<(PathBuf, Entry)>, left: Option<Stamp>, text: &str) -> (Look, Option<Then>) {
    let turned = if let Act::Turn(q) = act { Some(q) } else { None };
    let (rest, then) = if turned.is_some() { turn::over(path, done, new.as_ref().map(|n| &*n.0)) } else { Default::default() };
    let here = with_ql(|ql| {
        if ql.path != path {
            return false;
        }
        // The frame goes with a crop that is saved, and with a turn that never came about.
        if turned.is_some() != done {
            ql.crop = None;
        } else if let Some(c) = ql.crop.as_mut().filter(|_| turned.is_none()) {
            c.saving = false;
        }
        if done {
            (ql.left, ql.stands) = (left, (ql.stands + turned.unwrap_or(0)) % 4);
        }
        match (new, turned) {
            (Some((p, e)), _) => {
                ql.from = Some((ql.from.take().filter(|f| f.1).map_or_else(|| path.to_path_buf(), |f| f.0), true));
                ql.show(p, e);
            }
            (None, Some(q)) if done => ql.view.written(q),
            _ => {
                (ql.crops, ql.opens) = (false, false);
                ql.view.anew();
                ql.changed();
            }
        }
        if !text.is_empty() {
            ql.say(text, !done);
        }
        ql.soon(if ql.opens || saves(&ql.path) { 10 } else { REST });
        true
    });
    match here {
        Some(true) => return (Look::Here, then),
        // Nobody looks at it any more. (An undo goes first: `after`.)
        _ if rest && then.is_none() => write_for(owner),
        _ => {}
    }
    (if here.is_some() { Look::Elsewhere } else { Look::Closed }, then)
}

/// An undo or a redo in the window `app` is over: it says so here as well, for this window lies over
/// that one. The file on show may be the one that it took away: the one it was made from is next.
pub fn undone(app: &mut App, text: &str, bad: bool, r: &crate::shell::ops::Report) {
    if OWNER.get() != app.hwnd {
        return;
    }
    let gone = |p: &Path| r.facts.iter().any(|f| matches!(f, crate::shell::ops::Fact::Recycled(a, _) if a == p));
    let from = with_ql(|ql| {
        ql.say_of_undo(text, bad);
        ql.from.take_if(|_| gone(&ql.path))
    });
    if let Some((from, false)) = from.flatten() {
        crate::shell::show(app, vec![from], false);
    }
}

impl Ql {
    /// A timer of the window; an offscreen render has none.
    fn after(&self, timer: usize, ms: u32) {
        if !self.hwnd.is_invalid() {
            unsafe {
                SetTimer(Some(self.hwnd), timer, ms, None);
            }
        }
    }

    fn let_loose(&mut self) {
        if let Some(c) = &mut self.crop {
            c.up();
        }
    }

    fn soon(&self, ms: u32) {
        self.after(TIMER_TURN, ms);
    }

    fn say(&mut self, text: &str, bad: bool) {
        (self.said, self.names, self.seen) = (Some((text.to_string(), bad)), false, false);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_SAID);
        }
        self.invalidate();
    }

    /// The window was painted. A minimised one shows nothing, and a hidden one does not come here.
    fn painted(&mut self) {
        if let Some((_, bad)) = self.said.as_ref().filter(|_| !self.seen && !unsafe { IsIconic(self.hwnd) }.as_bool()) {
            self.after(TIMER_SAID, if *bad { 9000 } else { 4000 });
            self.seen = true;
        }
    }

    /// How the picture stands, seen from how it did when it came.
    fn stand(&self) -> u8 {
        (self.stands + turn::wanted(&self.path)) % 4
    }

    fn say_of_undo(&mut self, text: &str, bad: bool) {
        self.say(text, bad);
        self.names = true;
    }

    /// A picture that can be turned and cropped is on show, or will be in a moment.
    fn picture(&self) -> bool {
        self.edits && (self.view.image().is_some() || self.view.returns())
    }

    /// The picture as it is to be seen now: turned as was pressed, with the frame of a crop that fits.
    fn settle_picture(&mut self) {
        if !self.edits {
            return;
        }
        self.view.turn_to(turn::wanted(&self.path));
        let Some(full) = self.view.image().map(|p| p.full) else {
            // Being read, or it cannot be.
            if !self.view.returns() {
                (self.crop, self.crops, self.opens) = (None, false, false);
                // Nobody has seen what would be turned.
                turn::forget(&self.path);
            }
            return;
        };
        // (What is to be taken back first would turn it below the frame.)
        if !turn::undoes(&self.path) && std::mem::take(&mut self.crops) && self.crop.is_none() || self.crop.as_ref().is_some_and(|c| !c.is_of(full)) {
            self.crop = Some(Crop::new(full));
            self.focus = Some(Part::Frame);
        }
    }

    /// Where the picture lies while it is cropped. None: it is being read, and its frame has no place.
    fn on(&self) -> Option<Rect> {
        self.view.image().map(|_| self.view.fitted(areas(self).0, PAD, self.scale))
    }

    /// The button went down below the bar.
    fn hold(&mut self, x: f32, y: f32) {
        let on = self.on();
        match (&mut self.crop, on) {
            (Some(c), Some(on)) if y >= BAR_H && !c.saving => c.down(on, x, y),
            (Some(_), _) => {}
            (None, _) => self.view.down(x, y),
        }
    }

    /// The pointer moved; true when the frame of the crop went with it.
    fn drag(&mut self, x: f32, y: f32, ratio: bool) -> bool {
        let Some(on) = self.on() else { return false };
        self.crop.as_mut().is_some_and(|c| c.drag(on, x, y, ratio))
    }

    /// One of the buttons for a picture.
    fn edit(&mut self, p: Part) -> After {
        self.invalidate();
        match p {
            // (A crop that waits to be saved was drawn on the picture as it stands.)
            Part::TurnLeft | Part::TurnRight if self.picture() && !turn::saves(&self.path) => {
                turn::press(&self.path, if p == Part::TurnRight { 1 } else { 3 });
                self.soon(REST);
            }
            Part::Crop if self.picture() => {
                if turn::undoes(&self.path) && let Some(why) = crate::progress::no_undo() {
                    self.say(&why, true);
                }
                self.crops = true;
                self.settle_picture();
                return After::Write;
            }
            Part::CropCancel => {
                if self.crop.as_ref().is_some_and(|c| c.saving) {
                    turn::unsave(&self.path);
                }
                (self.crop, self.focus) = (None, None);
            }
            Part::CropSave if self.saves() => return After::Save,
            _ => {}
        }
        After::Nothing
    }

    /// „Uložit výřez“ has something to save.
    fn saves(&self) -> bool {
        self.crop.as_ref().is_some_and(|c| !c.whole() && !c.saving) && !turn::saves(&self.path)
    }

    /// While a picture is cropped all keys are for that, so that none closes the window or goes on to
    /// another file with the frame.
    fn crop_key(&mut self, vk: VIRTUAL_KEY, ctrl: bool, shift: bool) -> After {
        let focus = self.focused();
        let Some(c) = self.crop.as_mut() else { return After::Nothing };
        match vk {
            VK_TAB if !ctrl => self.tab(shift),
            VK_ESCAPE => return self.edit(Part::CropCancel),
            VK_SPACE | VK_RETURN if matches!(focus, Some(Part::CropCancel | Part::CropSave)) => return focus.map_or(After::Nothing, |p| self.edit(p)),
            VK_RETURN => return self.edit(Part::CropSave),
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN if !c.saving => c.arrow(vk, ctrl, shift),
            VK_A if ctrl && !c.saving => c.all(),
            _ => {}
        }
        self.invalidate();
        After::Nothing
    }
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
/// middle, and the buttons in the order of Tab, each group 8 px from the next. While a picture is
/// cropped the text stands at the left, before two buttons.
struct Bar {
    counter: bool,
    middle: Rect,
    buttons: Vec<(Part, Rect)>,
}

/// `plain`: the width of „Prostý text“, where it has something to switch. When the text in the
/// middle has less than 80 px, one group after another gives way; the keys work all the same.
/// `edits`: the buttons for a picture, before which the text itself gives way, and then the counter.
fn bar_in(w: f32, mut plain: Option<f32>, mut zooms: bool, mut edits: bool) -> Bar {
    let open = Rect::new(w - 16.0 - 84.0, (BAR_H - 28.0) / 2.0, 84.0, 28.0);
    let mut counter = true;
    loop {
        let mut buttons = vec![(Part::Open, open)];
        let mut x = open.x;
        let zoom = [(Part::ZoomIn, 32.0), (Part::Fit, 52.0), (Part::ZoomOut, 32.0)];
        let edit = [(Part::Crop, 32.0), (Part::TurnRight, 32.0), (Part::TurnLeft, 32.0)];
        for group in [edits.then_some(&edit[..]), zooms.then_some(&zoom[..]), plain.map(|w| (Part::Plain, w)).as_ref().map(std::slice::from_ref)].into_iter().flatten() {
            x -= 8.0;
            for &(p, w) in group {
                x -= w;
                buttons.push((p, Rect::new(x, open.y, w, open.h)));
            }
        }
        buttons.reverse();
        let left = if counter { 120.0 } else { 16.0 };
        let mut middle = Rect::new(left, 0.0, (x - 16.0 - left).max(0.0), BAR_H);
        if middle.w < 80.0 && edits {
            middle.w = 0.0;
            if counter && x < left {
                counter = false;
                continue;
            } else if x < 16.0 {
                edits = false;
                continue;
            }
        } else if middle.w < 80.0 {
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

/// The widths of „Zrušit“ and „Uložit výřez“.
fn crop_bar(w: f32, cancel: f32, save: f32) -> Bar {
    let at = |r: f32, w: f32| Rect::new(r - w, (BAR_H - 28.0) / 2.0, w, 28.0);
    let save = at(w - 16.0, save);
    let cancel = at(save.x - 8.0, cancel);
    let middle = Rect::new(16.0, 0.0, (cancel.x - 32.0).max(0.0), BAR_H);
    Bar { counter: false, middle, buttons: vec![(Part::CropCancel, cancel), (Part::CropSave, save)] }
}

fn bar(ql: &Ql) -> Bar {
    let wide = |p: Part| ql.gfx.measure(&ql.view.label(p).0, Font::Small).ceil() + 28.0;
    if ql.crop.is_some() {
        return crop_bar(ql.size.0, wide(Part::CropCancel), wide(Part::CropSave));
    }
    let plain = ql.view.plain().then(|| ql.gfx.measure(&ql.view.label(Part::Plain).0, Font::Small).ceil() + 20.0);
    bar_in(ql.size.0, plain, ql.view.zooms(), ql.edits && (ql.view.image().is_some() || ql.view.returns()))
}

/// Tab's way round the window.
fn ring(ql: &Ql) -> Vec<Part> {
    let buttons = bar(ql).buttons.into_iter().filter(|b| b.0 != Part::CropSave || ql.saves());
    ql.crop.iter().map(|_| Part::Frame).chain(ql.view.parts().into_iter().chain(buttons).map(|p| p.0)).collect()
}

impl Ql {
    fn at(&self, x: f32, y: f32) -> Option<Part> {
        bar(self).buttons.into_iter().find(|b| b.1.contains(x, y)).map(|b| b.0).or_else(|| self.crop.as_ref().and_then(|_| self.on()?.contains(x, y).then_some(Part::Frame))).or_else(|| self.view.at(x, y))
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
    /// The turns that were pressed.
    Write,
    /// The crop.
    Save,
    /// The last thing fm did (true), or once more what was undone.
    Undo(bool),
}

impl Ql {
    /// The control in focus comes first, then the content, then the window.
    fn key(&mut self, vk: VIRTUAL_KEY, ctrl: bool, shift: bool) -> After {
        self.settle_picture();
        if self.crop.is_some() {
            return self.crop_key(vk, ctrl, shift);
        }
        let focus = self.focused();
        match (vk, focus) {
            (VK_TAB, _) if !ctrl => self.tab(shift),
            (VK_SPACE | VK_RETURN, Some(p)) if p != Part::Doc => return After::Press(p),
            (VK_R, _) if !ctrl && self.edits => return self.edit(if shift { Part::TurnLeft } else { Part::TurnRight }),
            (VK_C, _) if !ctrl && !shift && self.edits => return self.edit(Part::Crop),
            // Not in a file yet: nothing to undo.
            (VK_Z, _) if ctrl && !shift && self.edits && (turn::unsave(&self.path) || turn::forget(&self.path)) => {}
            (VK_Z, _) if ctrl && self.edits => return After::Undo(!shift),
            (VK_Y, _) if ctrl && !shift && self.edits => return After::Undo(false),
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
    let after = with_ql(|ql| match p {
        Part::Open => After::Press(p),
        Part::TurnLeft | Part::TurnRight | Part::Crop | Part::Frame | Part::CropCancel | Part::CropSave => ql.edit(p),
        p => {
            ql.view.press(p);
            ql.invalidate();
            After::Nothing
        }
    });
    if let Some(a) = after {
        run(a);
    }
}

/// What a key or a button asked for, outside of the state.
fn run(a: After) {
    match a {
        After::Nothing | After::Step => {}
        After::Press(p) if p != Part::Open => press(p),
        After::Close => close(),
        After::Write => write(),
        After::Press(_) => {
            with_ql(|ql| ql.opens = true);
            write();
            go_on();
        }
        After::Save => save(),
        After::Undo(back) => {
            write();
            if with_ql(|ql| turn::undo(&ql.path, back)) == Some(true) {
                with_ql(|ql| ql.invalidate());
            } else if let Some(app) = unsafe { crate::win::app_of(OWNER.get()).as_mut() } {
                undo(app, back);
            }
        }
    }
}

/// WM_KEYDOWN. `again`: the key has been down since before.
fn down(vk: VIRTUAL_KEY, (ctrl, shift, alt): (bool, bool, bool), again: bool) {
    // The Enter that saved a crop must not open it, nor the Esc that left one close the window. AltGr
    // comes as Ctrl with Alt.
    if again && matches!(vk, VK_RETURN | VK_ESCAPE | VK_SPACE) || alt && matches!(vk, VK_Z | VK_Y) {
        return;
    }
    match with_ql(|ql| ql.key(vk, ctrl, shift)) {
        // Moves the selection in the main window, and the preview at once: the next key may be here
        // before that window paints.
        Some(After::Step) => {
            if let Some(app) = unsafe { crate::win::app_of(OWNER.get()).as_mut() } {
                step(app, vk);
                follow(app);
            }
        }
        Some(a) => run(a),
        None => {}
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
    // (The time of what is being played comes every 0.25 s.)
    crate::win::keep_awake(ql.owner);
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
    ql.settle_picture();
    let (w, h) = ql.size;
    let top = Rect::new(0.0, 0.0, w, BAR_H);
    let (area, strip) = areas(ql);
    c.fill(Rect::new(0.0, BAR_H, w, h - BAR_H), t.card);
    draw_content(ql, c, t, area);
    if let (Some(crop), Some(on)) = (&ql.crop, ql.on()) {
        crop.draw(c, on);
    }
    let focus = ql.focused();
    ql.view.draw_strip(c, t, strip, (ql.hover, focus));
    // After the content, which says how large it is now.
    c.fill(top, t.chrome);
    c.hline(0.0, w, BAR_H - 1.0 / c.scale, t.edge);
    let bar = bar(ql);
    if bar.counter && ql.index.0 > 0 {
        let (i, n) = ql.index;
        c.text(&format!("{i} z {n}"), top.inset(16.0, 0.0), Font::Small, t.ink2, Align::Start);
    }
    for &(p, b) in &bar.buttons {
        draw_button(ql, c, t, p, b);
    }
    draw_words(ql, c, t, bar.middle);
    if let Some(p) = focus.filter(|p| *p != Part::Frame) {
        match bar.buttons.iter().find(|b| b.0 == p) {
            // Around it, as in a sheet: on the button itself it would be blue on blue.
            Some(b) if b.0 == Part::CropSave => c.round_stroke(b.1.inset(-3.0, -3.0), t.round(9.0, b.1.h + 6.0), t.focus, 2.0),
            Some(b) => c.round_stroke(b.1.inset(1.0, 1.0), t.round(5.0, b.1.h - 2.0), t.focus, 1.5),
            None => ql.view.ring(c, t, p),
        }
    }
}

/// The text in the middle of the bar. What was just said stands there too, and below the bar when it is
/// too long for that: none of it may be cut.
fn draw_words(ql: &Ql, c: &mut Canvas, t: &Theme, middle: Rect) {
    let align = if ql.crop.is_some() { Align::Start } else { Align::Center };
    let said = ql.said.as_ref().map(|(text, bad)| (text, if *bad { t.danger } else { t.ink }));
    if let Some((text, ink)) = said.filter(|s| c.measure(s.0, Font::Small) <= middle.w) {
        return c.text(text, middle, Font::Small, ink, align);
    }
    match &ql.crop {
        Some(crop) => c.text(&crop.title(), middle, Font::Small, t.ink, align),
        None => c.text(&middle_text(ql), middle, Font::Small, t.ink3, align),
    }
    let Some((said, ink)) = said else { return };
    let w = ql.size.0 - 32.0;
    let h = c.g.measure_wrapped(said, Font::Small, w).ceil();
    let line = Rect::new(0.0, BAR_H, ql.size.0, h + 16.0);
    c.fill(line, t.chrome);
    c.hline(0.0, line.w, line.b() - 1.0 / c.scale, t.edge);
    c.text_wrapped(said, Rect::new(16.0, BAR_H + 7.0, w, h + 2.0), Font::Small, ink, Align::Center);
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
    let p = ql.hover.filter(|p| ql.pressed.is_none() && *p != Part::Frame)?;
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
    if matches!(p, Part::CropCancel | Part::CropSave) {
        return draw_crop_button(ql, c, t, p, b);
    }
    let ink = crate::paint::toggle(c, t, b, ql.view.value(p) == Value::Toggle(true), hot);
    if hot && ql.pressed == Some(p) {
        c.round(b, r, t.press);
    }
    match p {
        Part::TurnLeft => c.icon(Ico::ArrowCounterClockwise, Weight::Bold, b, 16.0, ink),
        Part::TurnRight => c.icon(Ico::ArrowClockwise, Weight::Bold, b, 16.0, ink),
        Part::Crop => c.icon(Ico::Crop, Weight::Bold, b, 16.0, ink),
        Part::ZoomOut => c.icon(Ico::Minus, Weight::Bold, b, 14.0, ink),
        Part::ZoomIn => c.icon(Ico::Plus, Weight::Bold, b, 14.0, ink),
        Part::Fit => c.text(&ql.view.percent().unwrap_or_default(), b, Font::Small, ink, Align::Center),
        _ => c.text(&ql.view.label(p).0, b, Font::Small, ink, Align::Center),
    }
}

/// „Zrušit“ as „Otevřít“ is, „Uložit výřez“ as the main button of a sheet.
fn draw_crop_button(ql: &Ql, c: &mut Canvas, t: &Theme, p: Part, b: Rect) {
    let (hot, down, r) = (ql.hover == Some(p), ql.pressed == Some(p), t.round(6.0, b.h));
    let name = ql.view.label(p).0;
    if p == Part::CropSave && ql.saves() {
        c.round(b, r, t.accent);
        if hot {
            c.round(b, r, crate::theme::Color { a: if down { 0.22 } else { 0.12 }, ..t.on_accent });
        }
        return c.text(&name, b, Font::Small, t.on_accent, Align::Center);
    }
    let off = p == Part::CropSave;
    c.round(b, r, if hot && !off { t.press } else { t.field });
    // (All other inks are the same one in high contrast.)
    let grey = if t.mode == crate::theme::Mode::HighContrast { t.ink4 } else { t.ink3 };
    c.round_stroke(b, r, if off && t.mode == crate::theme::Mode::HighContrast { grey } else { t.edge }, 0.0);
    c.text(&name, b, Font::Small, if off { grey } else { t.ink }, Align::Center);
}

fn draw_content(ql: &mut Ql, c: &mut Canvas, t: &Theme, area: Rect) {
    let pad = if matches!(ql.view.content, Content::Flow(_)) { (24.0, 16.0) } else { PAD };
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
/// after the other as in `--dev-keys` („tab,ctrl+end“; „say:“ or „fail:“ and what the bar says), and where the pointer is.
pub fn render(app: &mut App, out: &std::path::Path, file: &std::path::Path, keys: &str, pointer: Option<(f32, f32)>) -> windows::core::Result<()> {
    let entry = fsys::entry_of(file).ok_or_else(windows::core::Error::from_thread)?;
    let mut ql = Ql::new(HWND::default(), Gfx::new()?, entry, app.theme.clone());
    (ql.size, ql.scale, ql.index, ql.path) = ((app.w, app.h), app.scale, (3, 12), file.to_path_buf());
    ql.own = crate::fileicons::own_in(&mut app.icons, &ql.entry, file.parent().unwrap_or(file), false);
    ql.view.show(file, &ql.entry);
    ql.edits = !ql.entry.is_placeholder() && actions::is_picture(file);
    let (g, t) = (Gfx::new()?, app.theme.clone());
    // Where things are is known after a frame.
    let frame = |ql: &mut Ql| g.render_png(out, app.w, app.h, app.scale, |c| draw(ql, c, &t));
    frame(&mut ql)?;
    for k in keys.split(',') {
        if let Some((vk, ctrl, shift, _)) = crate::win::dev::combo(k) {
            ql.key(vk, ctrl, shift);
            frame(&mut ql)?;
        } else if let Some((how, text)) = k.split_once(':') {
            ql.say(text, how == "fail");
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
                with_ql(|ql| {
                    if paint(ql) {
                        ql.drawn = true;
                        ql.painted();
                    }
                });
                let _ = EndPaint(hwnd, &ps);
                uia::after_paint(hwnd);
                LRESULT(0)
            }
            // The content's ground until the first frame. After that never: a capture
            // (PrintWindow) asks for it too, and would find nothing else.
            WM_ERASEBKGND => {
                with_ql(|ql| {
                    if !ql.drawn {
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
            // (On while something is being written: what was pressed meanwhile is next. And while the
            // picture is being read, which may turn out to be none.)
            WM_TIMER if w.0 == TIMER_TURN => {
                let (writing, unread) = with_ql(|ql| (turn::writing(&ql.path), ql.view.returns())).unwrap_or_default();
                if !writing && !unread {
                    let _ = KillTimer(Some(hwnd), TIMER_TURN);
                }
                if !unread {
                    write();
                }
                go_on();
                LRESULT(0)
            }
            WM_TIMER if w.0 == TIMER_SAID => {
                let _ = KillTimer(Some(hwnd), TIMER_SAID);
                with_ql(|ql| ql.said = None);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            // The user turns to something else, maybe to do something with the picture there.
            WM_ACTIVATE if w.0 & 0xFFFF == WA_INACTIVE as usize => {
                write();
                DefWindowProcW(hwnd, msg, w, l)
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
                    if ql.drag(x, y, crate::win::mods().1) || ql.view.drag(x, y) || hover != ql.hover {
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
            WM_SETCURSOR if (l.0 & 0xFFFF) as u32 == HTCLIENT => {
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                let _ = ScreenToClient(hwnd, &mut p);
                let shape = with_ql(|ql| {
                    let (x, y) = (p.x as f32 / ql.scale, p.y as f32 / ql.scale);
                    let c = ql.crop.as_ref().filter(|c| y >= BAR_H && !c.saving)?;
                    Some(match c.hold(ql.on()?, x, y) {
                        crop::Hold::Inside => IDC_SIZEALL,
                        crop::Hold::Outside => IDC_CROSS,
                        crop::Hold::Edge(0, _) => IDC_SIZENS,
                        crop::Hold::Edge(_, 0) => IDC_SIZEWE,
                        crop::Hold::Edge(a, b) if a == b => IDC_SIZENWSE,
                        crop::Hold::Edge(..) => IDC_SIZENESW,
                    })
                });
                match shape.flatten() {
                    Some(shape) => {
                        SetCursor(LoadCursorW(None, shape).ok());
                        LRESULT(1)
                    }
                    None => DefWindowProcW(hwnd, msg, w, l),
                }
            }
            // The focus stays where Tab put it.
            WM_LBUTTONDOWN => {
                let (x, y) = ((l.0 & 0xFFFF) as i16 as f32, ((l.0 >> 16) & 0xFFFF) as i16 as f32);
                SetCapture(hwnd);
                with_ql(|ql| {
                    let (x, y) = (x / ql.scale, y / ql.scale);
                    ql.pressed = bar(ql).buttons.into_iter().find(|b| b.1.contains(x, y)).map(|b| b.0);
                    if ql.pressed.is_none() {
                        ql.hold(x, y);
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
                    ql.let_loose();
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
                    ql.let_loose();
                });
                LRESULT(0)
            }
            WM_KEYDOWN => {
                down(VIRTUAL_KEY(w.0 as u16), crate::win::mods(), l.0 & 1 << 30 != 0);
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
                let b = bar_in(w, plain, zooms, false);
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
        assert!(bar_in(1200.0, Some(82.0), true, false).buttons.len() == 5 && bar_in(420.0, Some(82.0), true, false).buttons.len() == 2);
        // For a picture the text gives way first, then the counter, and the three buttons last.
        for (w, text, counter, edits) in [(900.0, true, true, true), (419.0, false, true, true), (324.0, false, true, true), (300.0, false, false, true), (220.0, false, false, true), (219.0, true, false, false)] {
            let b = bar_in(w, None, false, true);
            assert_eq!((b.middle.w > 0.0, b.counter, b.buttons.len() == 4), (text, counter, edits), "{w}");
            assert!(b.buttons[0].1.x >= 16.0 && b.buttons.last().unwrap().1.r() <= w - 15.99, "{w}");
        }
        // As it always was, without anything to press but the one button.
        assert_eq!(bar_in(900.0, None, false, false).middle, Rect::new(120.0, 0.0, 664.0, BAR_H));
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
    pub(super) fn frame(ql: &mut Ql, g: &Gfx) -> Vec<u8> {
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

    /// The next one opens with the graphics device of the last; one that failed is not kept, nor one for ever.
    #[test]
    fn the_graphics_device_waits_for_the_next_window() {
        let closed = |fails: bool| {
            let h = window();
            crate::gfx::tests::FAKE.set(fails.then_some("lost"));
            unsafe {
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                let _ = UpdateWindow(h);
            }
            close();
            rest()
        };
        assert_eq!((closed(true), closed(false)), (false, true));
        KEPT.set(KEPT.take().and_then(|k| Some((k.0, k.1.checked_sub(std::time::Duration::from_secs(60))?))));
        assert!(!rest() && KEPT.take().is_none());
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
        ql.view.content = Content::Image(crate::preview::Picture { w: 2, h: 2, data: vec![255; 16], ..Default::default() });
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

#[cfg(test)]
#[path = "quicklook/edit_tests.rs"]
mod edit_tests;
