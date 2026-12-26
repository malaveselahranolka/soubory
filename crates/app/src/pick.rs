//! Option 2's picker (docs/ARCHITECTURE.md §2): an fm window that picks files for another app's
//! Open dialog. `fm_dialog_shim.dll` in that app hands the request to the resident fm's door, or
//! starts `fm --pick <pipe>`; both end in [`start`]. The window is a normal fm window (sidebar,
//! views, search) plus a bottom bar: "Nový" (the background menu's New items), the file types,
//! "Zrušit" and the dialog's OK button.
//!
//! The pipe (protocol in `fm_dialog_shim::proto`): read the request, say Ready once the window is
//! up, answer exactly once. Every way a shown picker closes answers (Drop); before Ready it only
//! lets go, and the host shows the system dialog instead.
use crate::app::{App, Hit, Loc};
use crate::fsys::{Entry, wide};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::theme::{Color, Theme};
use fm_dialog_shim::proto::{self, Msg, Request};
use std::{
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        Storage::FileSystem::*,
        System::{Pipes::*, Threading::GetCurrentProcessId},
        UI::{Input::KeyboardAndMouse::IsWindowEnabled, Shell::FOLDERID_Documents, WindowsAndMessaging::*},
    },
    core::PCWSTR,
};

pub const H_TYPES: u8 = 0;
pub const H_CANCEL: u8 = 1;
pub const H_OK: u8 = 2;
pub const H_NEW: u8 = 3;
const BTN_H: f32 = 28.0;

/// The folder of the last pick: where the next picker opens unless the app names one.
/// shortcut: kept in memory only (the resident fm lives all session); persist it if users miss it after a restart.
static LAST: Mutex<Option<PathBuf>> = Mutex::new(None);

pub struct Picker {
    pub req: Request,
    /// The host's pipe; invalid once answered or gone.
    pipe: HANDLE,
    /// Ready was sent: from now on every close answers.
    ready: bool,
    /// The file type shown (index into `req.filters`).
    pub filter: usize,
    /// Answered: the window stays until the host's window can take the foreground, at most so long.
    handing: Option<Instant>,
}

impl Drop for Picker {
    fn drop(&mut self) {
        if self.ready {
            self.answer(Msg::Cancelled);
        } else {
            self.let_go();
        }
    }
}

impl Picker {
    /// A picker that answers nobody (`fm --render --pick`, tests).
    pub fn offline(req: Request) -> Picker {
        Picker::new(req, HANDLE::default())
    }

    fn new(req: Request, pipe: HANDLE) -> Picker {
        let filter = (req.index as usize).saturating_sub(1).min(req.filters.len().saturating_sub(1));
        Picker { req, pipe, ready: false, filter, handing: None }
    }

    pub fn title(&self) -> &str {
        if self.req.title.trim().is_empty() { "Otevřít" } else { &self.req.title }
    }

    pub fn ok_label(&self) -> &str {
        if self.req.ok.trim().is_empty() { "Otevřít" } else { &self.req.ok }
    }

    fn send(&self, m: &Msg) -> bool {
        let b = proto::to_bytes(&m.encode());
        !self.pipe.is_invalid() && unsafe { WriteFile(self.pipe, Some(&b), None, None) }.is_ok()
    }

    /// The window is up (the shim brings it back when the host is brought forward). False when
    /// the host gave up meanwhile: the window then closes.
    pub fn ready(&mut self, hwnd: HWND) -> bool {
        if self.pipe.is_invalid() {
            return true;
        }
        self.ready = self.send(&Msg::Ready(hwnd.0 as isize));
        if !self.ready {
            self.let_go();
        }
        self.ready
    }

    /// The one answer. The host's process may take the foreground now; see [`hand_back`].
    fn answer(&mut self, m: Msg) {
        if self.pipe.is_invalid() {
            return;
        }
        self.send(&m);
        let owner = HWND(self.req.owner as *mut _);
        unsafe {
            let mut pid = 0u32;
            GetWindowThreadProcessId(owner, Some(&mut pid));
            let mut shim = 0u32;
            let _ = GetNamedPipeServerProcessId(self.pipe, &mut shim);
            for p in [pid, shim].into_iter().filter(|&p| p != 0) {
                let _ = AllowSetForegroundWindow(p);
            }
        }
        self.let_go();
    }

    fn let_go(&mut self) {
        if !self.pipe.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.pipe);
            }
        }
        self.pipe = HANDLE::default();
    }

    /// The host still waits (its end of the pipe is open).
    fn alive(&self) -> bool {
        self.pipe.is_invalid() || unsafe { PeekNamedPipe(self.pipe, None, 0, None, None, None) }.is_ok()
    }
}

/// Opens a picker for the request waiting on `pipe`. None when there is nothing to pick for (the
/// host gave up, the request is unreadable, the window did not open); the host then shows the
/// system dialog. Only for the start of a process of its own: it waits for the host and the disk.
pub fn start(pipe: &str) -> Option<HWND> {
    open_ready(prepare(pipe)?)
}

/// The door's way: other windows live on, so the waiting happens on a thread and the hub opens the
/// picker once everything is read ([`opened`]).
pub fn start_soon(pipe: String, hub: isize, msg: u32) {
    std::thread::spawn(move || {
        let Some(r) = prepare(&pipe) else { return };
        let l = Box::into_raw(Box::new(r));
        unsafe {
            if PostMessageW(Some(HWND(hub as *mut _)), msg, WPARAM(0), LPARAM(l as isize)).is_err() {
                drop(Box::from_raw(l));
            }
        }
    });
}

/// The hub got start_soon's message.
pub fn opened(l: LPARAM) {
    open_ready(*unsafe { Box::from_raw(l.0 as *mut (Loc, Picker)) });
}

fn open_ready((loc, p): (Loc, Picker)) -> Option<HWND> {
    crate::win::open_window(loc, None, Some(p))
}

fn prepare(pipe: &str) -> Option<(Loc, Picker)> {
    if !proto::valid_pipe(pipe) {
        crate::prefs::log("pick: not a pick pipe");
        return None;
    }
    let h = connect(pipe)?;
    let Some(req) = read_request(h).filter(|r| r.pipe == pipe) else {
        crate::prefs::log("pick: no request on the pipe");
        unsafe {
            let _ = CloseHandle(h);
        }
        return None;
    };
    let loc = start_loc(&req, LAST.lock().ok().and_then(|l| l.clone()));
    Some((loc, Picker::new(req, h)))
}

fn connect(pipe: &str) -> Option<HANDLE> {
    let w = wide(pipe);
    for _ in 0..2 {
        match unsafe { CreateFileW(PCWSTR(w.as_ptr()), (GENERIC_READ | GENERIC_WRITE).0, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) } {
            Ok(h) => {
                let _ = unsafe { SetNamedPipeHandleState(h, Some(&PIPE_READMODE_MESSAGE), None, None) };
                return Some(h);
            }
            Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => unsafe {
                let _ = WaitNamedPipeW(PCWSTR(w.as_ptr()), 1000);
            },
            Err(_) => break,
        }
    }
    crate::prefs::log("pick: the pipe is gone");
    None
}

/// The request, the pipe's first message (the shim writes it as soon as we are connected).
fn read_request(h: HANDLE) -> Option<Request> {
    let start = Instant::now();
    loop {
        let (mut avail, mut left) = (0u32, 0u32);
        unsafe { PeekNamedPipe(h, None, 0, None, Some(&mut avail), Some(&mut left)) }.ok()?;
        if avail > 0 {
            let mut buf = vec![0u8; left.max(avail) as usize];
            let mut n = 0u32;
            unsafe { ReadFile(h, Some(&mut buf), Some(&mut n), None) }.ok()?;
            return Request::decode(&proto::from_bytes(&buf[..n as usize])?);
        }
        if start.elapsed() > Duration::from_secs(3) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Is `p` a folder? The window opens within half a second whatever its drive does: a drive that has
/// not answered by then counts as one that has it, and the window shows that it waits.
fn is_folder(p: &std::path::Path) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    let p = p.to_path_buf();
    std::thread::spawn(move || tx.send(p.is_dir()));
    rx.recv_timeout(Duration::from_millis(500)).unwrap_or(true)
}

/// SetFolder, else the last picker's folder, else SetDefaultFolder, else Documents (Windows' order).
fn start_loc(req: &Request, last: Option<PathBuf>) -> Loc {
    [Some(PathBuf::from(&req.folder)), last, Some(PathBuf::from(&req.default_folder))]
        .into_iter()
        .flatten()
        .find(|p| p.is_absolute() && is_folder(p))
        .or_else(|| crate::fsys::known_place(&FOLDERID_Documents))
        .map_or(Loc::Computer, Loc::Folder)
}

// ---- file types ----------------------------------------------------------------------------------

/// The patterns of a filter spec (`*.png; *.JPG`), lowercased; None when it shows everything.
pub fn patterns(spec: &str) -> Option<Vec<String>> {
    let v: Vec<String> = spec.split(';').map(|p| p.trim().to_lowercase()).filter(|p| !p.is_empty()).collect();
    (!v.is_empty() && !v.iter().any(|p| p == "*" || p == "*.*")).then_some(v)
}

/// Folders and shortcuts always show, as in the system dialog; files only when a pattern matches.
pub fn shows(patterns: &[String], e: &Entry) -> bool {
    let name = e.name.to_lowercase();
    e.is_dir || name.ends_with(".lnk") || patterns.iter().any(|p| wild(p, &name))
}

/// The patterns of the file type a picker window shows; None outside pickers and for "all files".
pub fn filter_of(app: &App) -> Option<Vec<String>> {
    let p = app.pick.as_ref()?;
    patterns(&p.req.filters.get(p.filter)?.1)
}

/// `*` and `?` wildcards, as in a file dialog's file types.
fn wild(p: &str, s: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (p.chars().collect(), s.chars().collect());
    let (mut i, mut j, mut star, mut mark) = (0, 0, None, 0);
    while j < s.len() {
        if i < p.len() && (p[i] == '?' || p[i] == s[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some(i);
            mark = j;
            i += 1;
        } else if let Some(st) = star {
            i = st + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

// ---- picking ---------------------------------------------------------------------------------------

/// A file or shortcut on disk, as far as the listing says: not a folder, not a shell item.
fn is_file(app: &App, i: usize) -> bool {
    let t = app.tab();
    t.entries.get(i).is_some_and(|e| !e.is_dir && e.shell.is_none()) && !matches!(t.loc, Loc::Shell { .. }) && t.path_of(i).is_absolute()
}

/// What App::open does in a picker: a file is picked; None leaves folders to App::open. Anything
/// else (a phone's file, a Control Panel item) is neither picked nor launched.
pub fn open(app: &mut App, i: usize) -> Option<()> {
    if is_file(app, i) {
        accept(app, &[i]);
        return Some(());
    }
    (!app.tab().entries.get(i)?.is_dir).then_some(())
}

/// Enter and the OK button: the selected files, or into the one selected folder.
pub fn accept_selection(app: &mut App) {
    let sel = app.tab().sel.indices();
    accept(app, &sel);
}

/// What a picked item is on disk; a shortcut gives what it points to, as in the system dialog.
enum Picked {
    File(PathBuf),
    Folder(PathBuf),
    Missing,
}

fn look(p: PathBuf) -> Picked {
    let p = crate::shell::link_target(&p).unwrap_or(p);
    match std::fs::metadata(&p) {
        Ok(m) if m.is_dir() => Picked::Folder(p),
        Ok(_) => Picked::File(p),
        Err(_) => Picked::Missing,
    }
}

fn accept(app: &mut App, items: &[usize]) {
    if let [i] = *items
        && !is_file(app, i)
    {
        app.open(i, false);
        return;
    }
    if items.is_empty() {
        return;
    }
    if items.iter().any(|&i| !is_file(app, i)) {
        app.fail("Vyberte jen soubory.");
        return;
    }
    let paths: Vec<PathBuf> = items.iter().map(|&i| app.tab().path_of(i)).collect();
    let loc = app.tab().loc.clone();
    crate::bg::run(
        app,
        move || paths.into_iter().map(look).collect::<Vec<_>>(),
        // The user went elsewhere before a slow disk answered: nothing is picked behind their back.
        move |app, v| {
            if app.tab().loc == loc {
                picked(app, v);
            }
        },
    );
}

fn picked(app: &mut App, mut v: Vec<Picked>) {
    if v.len() == 1
        && let Picked::Folder(d) = &mut v[0]
    {
        app.go(Loc::Folder(std::mem::take(d)));
        app.invalidate();
        return;
    }
    if v.iter().any(|p| matches!(p, Picked::Folder(_))) {
        app.fail("Vyberte jen soubory.");
        return;
    }
    let files: Option<Vec<PathBuf>> = v.into_iter().map(|p| if let Picked::File(p) = p { Some(p) } else { None }).collect();
    let Some(paths) = files else {
        app.fail("Soubor (nebo cíl zástupce) neexistuje.");
        return;
    };
    if paths.len() > 1 && app.pick.as_ref().is_some_and(|p| !p.req.multi) {
        app.fail("Vyberte jeden soubor.");
        return;
    }
    if let Ok(mut last) = LAST.lock() {
        *last = paths[0].parent().map(PathBuf::from);
    }
    finish(app, Msg::Picked(paths.iter().map(|p| p.to_string_lossy().into_owned()).collect()));
}

/// Answers and closes the window, once the foreground is back with the host.
fn finish(app: &mut App, m: Msg) {
    let Some(p) = app.pick.as_mut() else { return };
    if !p.pipe.is_invalid() {
        p.answer(m);
        p.handing = Some(Instant::now() + Duration::from_millis(300));
    }
    hand_back(app);
}

/// The foreground goes back to the host's window while ours still has it. Chrome and Electron
/// (Claude) run the dialog in a helper process that may not take the foreground itself, and once
/// our window is gone Windows activates some other app instead. The shim enables its owner when
/// the answer arrives; a disabled window is not activated, so a timer waits for that (briefly: a
/// host may keep it disabled itself).
fn hand_back(app: &mut App) {
    if let Some((until, p)) = app.pick.as_ref().and_then(|p| Some((p.handing?, p))) {
        let owner = HWND(p.req.owner as *mut _);
        unsafe {
            let ours = |w: HWND| {
                let mut pid = 0u32;
                GetWindowThreadProcessId(w, Some(&mut pid));
                pid == GetCurrentProcessId()
            };
            if IsWindow(Some(owner)).as_bool() && ours(GetForegroundWindow()) {
                if !IsWindowEnabled(owner).as_bool() && Instant::now() < until {
                    SetTimer(Some(app.hwnd), crate::win::TIMER_PICK, 10, None);
                    return;
                }
                let _ = SetForegroundWindow(owner);
            }
        }
    }
    if let Some(p) = app.pick.as_mut() {
        p.handing = None;
    }
    crate::win::close(app);
}

/// Esc, "Zrušit".
pub fn cancel(app: &mut App) {
    finish(app, Msg::Cancelled);
}

/// The window is about to go (its X, Alt+F4). True when it must stay a moment: the answer goes
/// first, while ours is still the foreground window and may hand that to the host's. From Drop,
/// after DestroyWindow, Windows has already activated another app and the host's window stayed
/// behind it.
pub fn closing(app: &mut App) -> bool {
    if app.pick.as_ref().is_some_and(|p| p.handing.is_some() || (p.ready && !p.pipe.is_invalid())) {
        finish(app, Msg::Cancelled);
        return true;
    }
    false
}

/// A single-select dialog keeps one item selected (Ctrl/Shift clicks, Ctrl+A, a band).
pub fn clamp(app: &mut App) {
    if app.pick.as_ref().is_none_or(|p| p.req.multi) || app.tab().sel.count() < 2 {
        return;
    }
    let t = app.tab_mut();
    if let Some(f) = t.sel.focus.or_else(|| t.sel.indices().first().copied()) {
        t.sel.select_only(f);
    }
}

/// Once a second: the host may have gone (closed, crashed, gave up); its picker goes too. Not
/// while a menu tracks (its caller still holds the window).
pub fn tick(app: &mut App) {
    if app.pick.as_ref().is_some_and(|p| p.handing.is_some()) {
        hand_back(app);
        return;
    }
    if crate::uia::in_menu() {
        return;
    }
    if let Some(p) = app.pick.as_mut()
        && !p.alive()
    {
        p.let_go();
        crate::win::close(app);
    }
}

// ---- bottom bar ----------------------------------------------------------------------------------

pub struct Parts {
    pub new: Rect,
    pub types: Option<Rect>,
    pub cancel: Rect,
    pub ok: Rect,
}

/// The bar's controls: Nový and the file types aligned with the content, the buttons on the right.
pub fn parts(app: &App) -> Option<Parts> {
    let p = app.pick.as_ref()?;
    let bar = app.lay.pick?;
    let m = |s: &str, f: Font| app.gfx().map_or(s.chars().count() as f32 * 7.0, |g| g.measure(s, f));
    let y = bar.y + (bar.h - BTN_H) / 2.0;
    let ok_w = (m(p.ok_label(), Font::BodyStrong) + 32.0).max(96.0);
    let cancel_w = (m("Zrušit", Font::Body) + 32.0).max(88.0);
    let ok = Rect::new(bar.r() - 16.0 - ok_w, y, ok_w, BTN_H);
    let cancel = Rect::new(ok.x - 8.0 - cancel_w, y, cancel_w, BTN_H);
    let new_w = (m("Nový", Font::Body) + 44.0).max(72.0);
    // The file types say why some files are not there: they go over the edge of the sidebar before they go.
    let last = if p.req.filters.is_empty() { cancel.x } else { cancel.x - 16.0 - 120.0 - 8.0 - new_w };
    let new = Rect::new((app.lay.card.x + 12.0).min(last).max(bar.x + 12.0), y, new_w, BTN_H);
    let types = p.req.filters.get(p.filter).and_then(|(name, spec)| {
        let x = new.r() + 8.0;
        let room = cancel.x - 16.0 - x;
        (room >= 80.0).then(|| Rect::new(x, y, (m(type_label(name, spec), Font::Body) + 44.0).clamp(120.0, 320.0).min(room), BTN_H))
    });
    Some(Parts { new, types, cancel, ok })
}

/// New items go into a folder on disk (not search results, Recents or a shell place).
fn can_create(app: &App) -> bool {
    app.tab().loc.folder().is_some()
}

/// The bar's buttons, for UI Automation (in the bar's order).
pub fn buttons(app: &App) -> Vec<u8> {
    let Some(p) = parts(app) else { return Vec::new() };
    [Some(H_NEW), p.types.map(|_| H_TYPES), Some(H_CANCEL), Some(H_OK)].into_iter().flatten().collect()
}

pub fn button_rect(app: &App, k: u8) -> Option<Rect> {
    let p = parts(app)?;
    match k {
        H_NEW => Some(p.new),
        H_TYPES => p.types,
        H_CANCEL => Some(p.cancel),
        H_OK => Some(p.ok),
        _ => None,
    }
}

pub fn button_name(app: &App, k: u8) -> String {
    let Some(p) = app.pick.as_ref() else { return String::new() };
    match k {
        H_NEW => "Nový".into(),
        H_TYPES => p.req.filters.get(p.filter).map(|(n, s)| format!("Typ souboru: {}", type_label(n, s))).unwrap_or_default(),
        H_CANCEL => "Zrušit".into(),
        _ => p.ok_label().into(),
    }
}

pub fn button_enabled(app: &App, k: u8) -> bool {
    match k {
        H_NEW => can_create(app),
        H_OK => app.tab().sel.count() > 0,
        _ => true,
    }
}

fn type_label<'a>(name: &'a str, spec: &'a str) -> &'a str {
    if name.trim().is_empty() { spec } else { name }
}

pub fn hit(app: &App, x: f32, y: f32) -> Hit {
    let Some(p) = parts(app) else { return Hit::None };
    if p.new.contains(x, y) {
        Hit::Pick(H_NEW)
    } else if p.types.is_some_and(|r| r.contains(x, y)) {
        Hit::Pick(H_TYPES)
    } else if p.cancel.contains(x, y) {
        Hit::Pick(H_CANCEL)
    } else if p.ok.contains(x, y) {
        Hit::Pick(H_OK)
    } else {
        // Chrome, like the toolbar: it moves the window.
        Hit::Drag
    }
}

pub fn click(app: &mut App, k: u8) {
    match k {
        H_NEW if can_create(app) => {
            let Some(r) = parts(app).map(|p| p.new) else { return };
            let pt = crate::win::to_screen(app, r.x, r.y - 2.0);
            crate::shell::new_items_menu(app, pt, windows::Win32::UI::WindowsAndMessaging::TPM_BOTTOMALIGN);
        }
        H_TYPES => types_menu(app),
        H_CANCEL => cancel(app),
        H_OK => accept_selection(app),
        _ => {}
    }
}

/// The file types as a native menu over the field, the shown one checked.
fn types_menu(app: &mut App) {
    let (Some(Parts { types: Some(r), .. }), Some(p)) = (parts(app), app.pick.as_ref()) else { return };
    let pt = crate::win::to_screen(app, r.x, r.y - 2.0);
    let chosen = unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        for (k, (name, spec)) in p.req.filters.iter().enumerate() {
            crate::shell::append(m, k as u32 + 1, &type_label(name, spec).replace('&', "&&"), k == p.filter, true);
        }
        let _ = SetForegroundWindow(app.hwnd);
        let r = TrackPopupMenuEx(m, (TPM_RETURNCMD | TPM_BOTTOMALIGN | TPM_LEFTALIGN).0, pt.x, pt.y, app.hwnd, None);
        let _ = PostMessageW(Some(app.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m);
        (r.0 as usize).checked_sub(1)
    };
    if let (Some(k), Some(p)) = (chosen, app.pick.as_mut()) {
        p.filter = k;
        app.reload(None);
        crate::views::refresh_columns(app);
        app.invalidate();
    }
}

pub fn paint(app: &App, c: &mut Canvas, t: &Theme) {
    let (Some(parts), Some(p)) = (parts(app), app.pick.as_ref()) else { return };
    let hot = |k: u8| app.hover == Hit::Pick(k);
    let down = |k: u8| hot(k) && app.pressed == Hit::Pick(k);
    let field = crate::paint::over(t.field, t.chrome);
    let state = |c: &mut Canvas, r: Rect, k: u8| {
        if down(k) {
            c.round(r, 6.0, t.press);
        } else if hot(k) {
            c.round(r, 6.0, t.hover);
        }
    };
    // Each button's ground, at rest and under the pointer.
    let button = |c: &mut Canvas, r: Rect, k: u8, on: bool| {
        if t.glass.is_some() {
            return crate::paint::glass_button(c, t, r, on && hot(k), down(k));
        }
        c.round(r, 6.0, field);
        if on {
            state(c, r, k);
        }
        c.round_stroke(r, 6.0, t.edge, 0.0);
    };
    let pad = t.round(10.0, 28.0);
    // Nový: a dropdown button, greyed where nothing can be created.
    let new_on = can_create(app);
    button(c, parts.new, H_NEW, new_on);
    c.text("Nový", parts.new.cut_left(pad).cut_right(26.0), Font::Body, if new_on { t.ink } else { t.ink4 }, Align::Start);
    c.icon(crate::paint::g::DOWN, crate::phosphor::Weight::Bold, parts.new.right(26.0), 12.0, if new_on { t.ink2 } else { t.ink4 });
    if let (Some(r), Some((name, spec))) = (parts.types, p.req.filters.get(p.filter)) {
        button(c, r, H_TYPES, true);
        let label = c.fit_path(type_label(name, spec), Font::Body, r.w - 26.0 - pad);
        c.text(&label, r.cut_left(pad).cut_right(26.0), Font::Body, t.ink, Align::Start);
        c.icon(crate::paint::g::DOWN, crate::phosphor::Weight::Bold, r.right(26.0), 12.0, t.ink2);
    }
    button(c, parts.cancel, H_CANCEL, true);
    c.text("Zrušit", parts.cancel, Font::Body, t.ink, Align::Center);
    // The default button, dimmed until something is selected.
    let on = app.tab().sel.count() > 0;
    if on {
        let rad = t.round(6.0, parts.ok.h);
        c.round(parts.ok, rad, t.accent);
        if hot(H_OK) {
            c.round(parts.ok, rad, Color { a: if down(H_OK) { 0.22 } else { 0.12 }, ..t.on_accent });
        }
    } else {
        button(c, parts.ok, H_OK, false);
    }
    c.text(p.ok_label(), parts.ok, Font::BodyStrong, if on { t.on_accent } else { t.ink4 }, Align::Center);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, dir: bool) -> Entry {
        Entry { name: name.into(), is_dir: dir, size: 0, modified: 0, created: 0, attrs: 0, full: None, shell: None, origin: None, sized: false, label: None }
    }

    #[test]
    fn file_types() {
        let p = patterns(" *.PNG ; *.jpg;;").unwrap();
        assert_eq!(p, ["*.png", "*.jpg"]);
        assert!(shows(&p, &entry("Léto.png", false)) && shows(&p, &entry("A.JPG", false)));
        assert!(!shows(&p, &entry("a.png.txt", false)) && !shows(&p, &entry("png", false)));
        assert!(shows(&p, &entry("Fotky.txt", true)), "folders always show");
        assert!(shows(&p, &entry("Smlouva.pdf.LNK", false)), "shortcuts too");
        assert_eq!(patterns("*.*"), None);
        assert_eq!(patterns("*"), None);
        assert_eq!(patterns(""), None);
        let q = patterns("report-??.pdf;*.tar.gz").unwrap();
        assert!(shows(&q, &entry("report-07.pdf", false)) && !shows(&q, &entry("report-7.pdf", false)));
        assert!(shows(&q, &entry("a.b.tar.gz", false)) && !shows(&q, &entry("a.tar.gzip", false)));
        assert!(wild("*", "") && wild("a*", "a") && !wild("a?", "a"));
    }

    #[test]
    fn request_to_window() {
        let dir = std::env::temp_dir().join(format!("fm-pick-unit-{}", std::process::id()));
        let other = dir.join("jiná");
        std::fs::create_dir_all(&other).unwrap();
        let d = |p: &std::path::Path| p.to_string_lossy().into_owned();
        let req = |folder: String, default_folder: String| Request { folder, default_folder, ..Default::default() };
        // SetFolder wins, then the last picker's folder, then SetDefaultFolder.
        assert_eq!(start_loc(&req(d(&dir), d(&other)), Some(other.clone())), Loc::Folder(dir.clone()));
        assert_eq!(start_loc(&req(d(&dir.join("chybí")), d(&dir)), Some(other.clone())), Loc::Folder(other.clone()));
        assert_eq!(start_loc(&req(String::new(), d(&other)), None), Loc::Folder(other.clone()));
        assert!(matches!(start_loc(&req("relativní".into(), String::new()), None), Loc::Folder(_) | Loc::Computer));
        // A server that is off (an address nobody has) is not waited for: the window opens there
        // and says so, or elsewhere when Windows already knows.
        let t = Instant::now();
        let at = start_loc(&req(r"\\192.0.2.1\nic".into(), d(&dir)), None);
        assert!([PathBuf::from(r"\\192.0.2.1\nic"), dir.clone()].map(Loc::Folder).contains(&at), "{at:?}");
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        // The file type index is 1-based and clamped; labels default to Czech.
        let mut r = Request { index: 2, filters: vec![("A".into(), "*.a".into()), ("B".into(), "*.b".into())], ..Default::default() };
        assert_eq!(Picker::offline(r.clone()).filter, 1);
        r.index = 9;
        assert_eq!(Picker::offline(r.clone()).filter, 1);
        r.index = 0;
        let p = Picker::offline(r);
        assert_eq!((p.filter, p.title(), p.ok_label()), (0, "Otevřít", "Otevřít"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bar_offers_new_items_where_they_can_be_made() {
        let dir = std::env::temp_dir().join(format!("fm-pick-bar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = App::new(Loc::Folder(dir.clone()));
        app.offscreen = true;
        app.pick = Some(Picker::offline(Request { filters: vec![("Vše".into(), "*.*".into())], ..Default::default() }));
        app.reload(None);
        let p = parts(&app).expect("a picker has its bar");
        let types = p.types.unwrap();
        assert!(p.new.r() < types.x && types.r() < p.cancel.x && p.cancel.r() < p.ok.x, "Nový, types, Zrušit, OK from the left");
        assert_eq!(hit(&app, p.new.x + 4.0, p.new.y + 4.0), Hit::Pick(H_NEW));
        assert_eq!(buttons(&app), [H_NEW, H_TYPES, H_CANCEL, H_OK]);
        assert_eq!((button_name(&app, H_NEW).as_str(), button_enabled(&app, H_NEW)), ("Nový", true));
        assert_eq!(button_name(&app, H_TYPES), "Typ souboru: Vše");
        assert!(!button_enabled(&app, H_OK), "nothing selected yet");
        // The narrowest window with the widest sidebar: the file types never cover Zrušit.
        (app.w, app.side_peek, app.sidebar_w) = (640.0, true, 320.0);
        app.relayout();
        let p = parts(&app).unwrap();
        assert!(p.types.is_none_or(|t| t.r() < p.cancel.x) && p.new.r() < p.cancel.x, "{:?} {:?} {:?}", p.new, p.types, p.cancel);
        // One not so narrow says which files are left out, and Nový gives up its place above the list for it.
        (app.w, app.sidebar_w) = (600.0, 220.0);
        app.relayout();
        let p = parts(&app).unwrap();
        let types = p.types.expect("the file types");
        assert!(p.new.x >= app.lay.pick.unwrap().x + 12.0 && p.new.r() < types.x && types.r() < p.cancel.x, "{:?} {types:?} {:?}", p.new, p.cancel);
        app.tab_mut().loc = Loc::Computer;
        assert!(!button_enabled(&app, H_NEW), "nothing is made outside a folder");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// For tests that look at `LAST`: it is one for all of them.
    static ALONE: Mutex<()> = Mutex::new(());

    /// Another program waits for a file: Enter in Quick Look gives it the one shown and starts none.
    #[test]
    fn quick_look_picks_too() {
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let d = crate::links::tests::Dir::new("ql-pick");
        std::fs::create_dir_all(d.0.join("složka")).unwrap();
        std::fs::write(d.0.join("a.txt"), "x").unwrap();
        let mut app = App::new(Loc::Folder(d.0.clone()));
        app.offscreen = true;
        app.pick = Some(Picker::offline(Default::default()));
        app.reload(None);
        // What Enter started, and whether something was picked in the folder.
        let mut enter = |row: usize, name: &str| {
            app.tab_mut().sel.select_only(row);
            crate::quicklook::open_shown(Some(&mut app), HWND::default(), &d.0.join(name));
            let log = std::fs::read_to_string(std::env::temp_dir().join(r"fm-test-log\fm.log")).unwrap_or_default();
            let all = log.lines().filter_map(|l| l.split_once(" open: ")).filter_map(|l| std::path::Path::new(l.1).strip_prefix(&d.0).ok().map(PathBuf::from)).collect::<Vec<_>>();
            (all, LAST.lock().unwrap().as_ref() == Some(&d.0), app.tab().loc == Loc::Folder(d.0.join("složka")))
        };
        // The list went on below Quick Look: what it shows is no row any more.
        assert_eq!(enter(1, "b.txt"), (vec![], false, false));
        assert_eq!(enter(1, "a.txt"), (vec![], true, false));
        assert_eq!(enter(0, "složka"), (vec![], true, true));
    }

    #[test]
    fn picker_window_lists_and_selects_as_asked() {
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("fm-pick-app-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("složka")).unwrap();
        for f in ["a.png", "b.txt", "c.jpg"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        let mut app = App::new(Loc::Folder(dir.clone()));
        app.offscreen = true;
        let req = Request { filters: vec![("Obrázky".into(), "*.png;*.jpg".into()), ("Vše".into(), "*.*".into())], index: 1, ..Default::default() };
        app.pick = Some(Picker::offline(req));
        app.reload(None);
        let names = |app: &App| app.tab().entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&app), ["složka", "a.png", "c.jpg"], "filtered, folders kept");
        app.pick.as_mut().unwrap().filter = 1;
        app.reload(None);
        assert_eq!(names(&app).len(), 4, "all files");
        // Single select: Ctrl+A leaves one item.
        app.key(windows::Win32::UI::Input::KeyboardAndMouse::VK_A, true, false, false);
        assert_eq!(app.tab().sel.count(), 1);
        app.pick.as_mut().unwrap().req.multi = true;
        app.key(windows::Win32::UI::Input::KeyboardAndMouse::VK_A, true, false, false);
        assert_eq!(app.tab().sel.count(), 4);
        // Only files are picked; one folder is opened instead.
        assert!(!is_file(&app, 0) && is_file(&app, 1));
        assert_eq!(open(&mut app, 0), None, "a folder is left to App::open");
        // A shell item (as a phone's file is) is neither picked nor launched.
        app.tab_mut().entries[3].shell = crate::shellns::ShellId::known(&windows::Win32::UI::Shell::FOLDERID_RecycleBinFolder);
        assert_eq!(open(&mut app, 3), Some(()));
        assert!(app.pick.is_some(), "nothing was answered");
        // „Domů“ in a dialog: its drives and folders are opened, a recent file is the answer.
        let mut home = crate::home::tests::page(&[dir.join("složka")], &[dir.join("b.txt"), dir.join("c.jpg")]);
        let req = Request { filters: vec![("Obrázky".into(), "*.png;*.jpg".into())], index: 1, ..Default::default() };
        home.pick = Some(Picker::offline(req));
        home.reload(None);
        assert_eq!(names(&home), ["složka", "Data (Q:)", "c.jpg"]);
        home.tab_mut().sel.set_many(0..3, &[]);
        accept_selection(&mut home);
        assert_eq!(home.status_note.take().map(|n| n.text).as_deref(), Some("Vyberte jen soubory."));
        *LAST.lock().unwrap() = None;
        home.tab_mut().sel.select_only(2);
        accept_selection(&mut home);
        assert_eq!((home.status_note.is_none(), LAST.lock().unwrap().take()), (true, Some(dir.clone())), "picked");
        home.tab_mut().sel.select_only(0);
        accept_selection(&mut home);
        assert_eq!(home.tab().loc, Loc::Folder(dir.join("složka")));
        // A file gone meanwhile keeps the picker open and says so.
        app.tab_mut().sel.select_only(1);
        std::fs::remove_file(dir.join("a.png")).unwrap();
        accept_selection(&mut app);
        assert!(app.status_note.as_ref().is_some_and(|n| n.bad && n.text.contains("neexistuje")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
