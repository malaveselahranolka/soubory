//! What is inside a file, for Quick Look and the preview pane: pictures and text are read by a
//! small pool, everything else goes to the file type's Windows preview handler (PDF, Office, …).
//!
//! A handler is someone else's code. It runs out of process (prevhost), is driven by a thread of
//! its own (`Host`), and starts in a hidden window that no fm window knows about; only a finished
//! preview becomes a child of the window that shows it. One that does not answer is given up and
//! its file type is not tried again until fm starts anew. The UI thread never calls into a
//! handler, and never destroys a window while a host is inside it (that would wait for prevhost).
use crate::fsys::{self, Entry, wide};
use crate::flow::{Doc, Flow, Look, Para, Piece};
use crate::geom::Rect;
use crate::gfx::Canvas;
use crate::pool::Pool;
use crate::scroll::{self, Area, Bar};
use crate::theme::{Color, Theme};
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::c_void,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst},
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Direct2D::ID2D1Bitmap, Gdi::*, Imaging::*},
        System::Com::*,
        UI::{
            Shell::{PropertiesSystem::*, *},
            WindowsAndMessaging::*,
        },
    },
    core::*,
};

/// A preview's content is ready (hub): lparam = boxed `Arrived`.
pub const WM_APP_PREVIEW: u32 = WM_APP + 66;
/// As much of a text is read, for as long. It covers what is ever read by eye.
const TEXT_MAX: u64 = 8 << 20;
const TEXT_TIME: Duration = Duration::from_secs(2);
/// A larger text is data, not code: it is not coloured.
const COLOURED: usize = 1 << 20;
/// A larger one is not taken for Markdown.
const MARKDOWN: usize = 512 << 10;
const HANDLER_KEY: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";
/// How long a handler may take to show a file, and then to answer when it is asked.
const HANDLER_LIMIT: Duration = Duration::from_secs(5);
const PING_EVERY: u32 = 2000;

pub enum Content {
    Nothing,
    Loading,
    Image { w: u32, h: u32, data: Vec<u8> },
    /// Text, tables, a listing or pages, on their way to [`Preview::flow`].
    Flow(Doc),
    Handler,
    /// No preview for this type, or it failed.
    Icon,
    Cloud,
    /// The handler did not answer.
    Stuck,
    /// Marked as coming from the internet: another program's handler does not get it.
    Internet,
}

/// What a reader found: the content, and what to say about it next to the kind and the size
/// („strana 3 z 12“, „4 složky, 120 souborů“).
pub struct Made {
    pub content: Content,
    #[allow(dead_code)] // Shown from step 2 on.
    pub note: String,
}

impl From<Content> for Made {
    fn from(content: Content) -> Made {
        Made { content, note: String::new() }
    }
}

/// What comes back to a preview from other threads ([`post`]).
pub enum What {
    Made(Made),
    Page(crate::pdf::Answer),
    Player(crate::player::Event),
}

/// What the owner of such an answer has the preview do.
#[allow(dead_code)] // The stubs only ever fail.
pub enum Step {
    Repaint,
    /// The sizes of the pages, in DIPs: they are laid out below one another.
    Sizes(Vec<(f32, f32)>),
    /// Why it cannot be shown, "" without a reason of its own. The type's next way comes.
    Failed(String),
}

/// What can be pressed, set or scrolled in a preview, in Quick Look and in the pane.
#[allow(dead_code)] // Used from step 5 on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    /// The content itself, when it scrolls.
    Doc,
    Play,
    Seek,
    Mute,
    Volume,
    /// Markdown as plain text.
    Plain,
    ZoomOut,
    /// The percentage: a press fits the width.
    Fit,
    ZoomIn,
    /// A link of the content ([`crate::flow::Doc::links`]).
    Link(u16),
    /// Quick Look's „Otevřít“.
    Open,
}

/// The state of a [`Part`], for painting and for screen readers.
#[allow(dead_code)] // Used from step 5 on.
#[derive(Clone, PartialEq, Debug)]
pub enum Value {
    Button,
    Toggle(bool),
    /// `text` is what is read aloud: „1:23 z 4:56“.
    Range { at: f64, max: f64, step: f64, text: String },
}

pub const INTERNET: &str = "Soubor je z internetu, náhled se proto neotevírá. Odblokujete ho ve Vlastnostech.";

/// What a file is previewed with, by its type alone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Cloud,
    Image,
    Text,
    Handler(GUID),
    Stuck,
    None,
}

pub fn is_text(ext: &str) -> bool {
    matches!(
        ext,
        "txt" | "md" | "markdown" | "log" | "ini" | "cfg" | "conf" | "toml" | "yaml" | "yml" | "json" | "jsonc" | "xml" | "csv" | "tsv" | "rs" | "c" | "h" | "cpp" | "hpp" | "cs" | "java" | "kt" | "go" | "py" | "rb" | "php" | "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" | "css" | "scss" | "less" | "html" | "htm" | "vue" | "svelte" | "sh" | "bash" | "ps1" | "psm1" | "bat" | "cmd" | "sql" | "lua" | "swift" | "dart" | "gitignore" | "editorconfig" | "env" | "reg" | "srt" | "vtt" | "nfo" | "properties" | "gradle" | "lock"
    )
}

pub fn is_image(ext: &str) -> bool {
    matches!(ext, "jpg" | "jpeg" | "jfif" | "png" | "gif" | "bmp" | "dib" | "tif" | "tiff" | "ico" | "webp" | "heic" | "heif" | "avif" | "jxr" | "wdp" | "dds")
}

fn kind_of(e: &Entry) -> Kind {
    let ext = e.ext().to_ascii_lowercase();
    if e.is_placeholder() {
        Kind::Cloud
    } else if e.is_dir || (e.full.is_none() && e.shell.is_some()) {
        Kind::None
    } else if is_image(&ext) {
        Kind::Image
    } else if is_text(&ext) || (e.size < 64 * 1024 && ext.is_empty()) {
        Kind::Text
    } else if ext.is_empty() {
        Kind::None
    } else if STUCK_TYPES.lock().unwrap().contains(&ext) {
        Kind::Stuck
    } else {
        handler_for(&ext).map_or(Kind::None, Kind::Handler)
    }
}

/// The type's preview handler, from the registry once per type.
fn handler_for(ext: &str) -> Option<GUID> {
    thread_local! {
        static KNOWN: RefCell<HashMap<String, Option<GUID>>> = RefCell::default();
    }
    KNOWN.with(|k| {
        *k.borrow_mut().entry(ext.to_string()).or_insert_with(|| unsafe {
            let mut buf = [0u16; 64];
            let mut len = buf.len() as u32;
            let (e, key) = (wide(&format!(".{ext}")), wide(HANDLER_KEY));
            AssocQueryStringW(ASSOCF_INIT_DEFAULTTOSTAR, ASSOCSTR_SHELLEXTENSION, PCWSTR(e.as_ptr()), PCWSTR(key.as_ptr()), Some(PWSTR(buf.as_mut_ptr())), &mut len).ok().ok()?;
            CLSIDFromString(PCWSTR(buf.as_ptr())).ok()
        })
    })
}

// ---- one preview -----------------------------------------------------------------------------

pub struct Preview {
    /// Tells results apart: they arrive in the hub for every preview.
    id: usize,
    /// The window a handler's preview is put into.
    window: HWND,
    /// That window has no surface of its own (composition only): a child needs one (layered).
    composed: bool,
    generation: u64,
    /// The same for the readers, which ask it from their threads.
    newest: Arc<AtomicU64>,
    path: PathBuf,
    entry: Option<Entry>,
    pub content: Content,
    /// Largest side of a decoded picture; 0: pictures are left to thumbnails.
    max_px: u32,
    bmp: Option<ID2D1Bitmap>,
    pub flow: Flow,
    host: Option<Host>,
    /// Where the handler's preview goes, in the window's pixels.
    place: RECT,
    /// What a handler's window shows before the handler draws.
    pub ground: Color,
    /// Something is drawn over the preview; a handler's window would lie on top of it.
    covered: bool,
}

impl Drop for Preview {
    fn drop(&mut self) {
        // What is still being read for it is not wanted any more.
        self.newest.store(u64::MAX, SeqCst);
    }
}

impl Preview {
    pub fn new(window: HWND, composed: bool, max_px: u32) -> Preview {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        Preview {
            id: NEXT.fetch_add(1, SeqCst),
            window,
            composed,
            generation: 0,
            newest: Default::default(),
            path: PathBuf::new(),
            entry: None,
            content: Content::Nothing,
            max_px,
            bmp: None,
            flow: Flow::default(),
            host: None,
            place: RECT::default(),
            ground: Color::default(),
            covered: false,
        }
    }

    /// The window it is in, once there is one (a window's App is made before the window).
    pub fn in_window(&mut self, window: HWND) {
        self.window = window;
    }

    /// Shows `path`; nothing happens when it is shown already and has not changed.
    pub fn show(&mut self, path: &Path, e: &Entry) {
        HUB.store(crate::win::hub().0 as isize, SeqCst);
        if self.path == path && self.entry.as_ref().is_some_and(|o| o.size == e.size && o.modified == e.modified && o.attrs == e.attrs) {
            return;
        }
        self.reset();
        // The same file again (it changed): stay where the reader was, e.g. a growing log.
        if self.path != path {
            self.flow = Flow::default();
        }
        self.path = path.to_path_buf();
        self.entry = Some(e.clone());
        self.start();
    }

    /// Shows nothing.
    pub fn clear(&mut self) {
        if self.entry.is_some() {
            self.reset();
            self.path = PathBuf::new();
            self.entry = None;
        }
    }

    /// Lets go of a file on the drive `root` ("E:\\"), which is to be removed.
    pub fn leave(&mut self, root: &str) {
        if fsys::root_key(&self.path).as_deref() == Some(root) {
            self.clear();
        }
    }

    fn reset(&mut self) {
        self.generation += 1;
        self.newest.store(self.generation, SeqCst);
        self.bmp = None;
        self.content = Content::Nothing;
        if let Some(h) = &self.host {
            h.detach();
            h.send(self.generation, Cmd::Clear);
        }
    }

    fn start(&mut self) {
        let Some(e) = &self.entry else { return };
        let kind = kind_of(e);
        let content = match kind {
            Kind::Cloud => Content::Cloud,
            Kind::None => Content::Icon,
            Kind::Image if self.max_px == 0 => Content::Icon,
            Kind::Stuck => Content::Stuck,
            Kind::Image | Kind::Text => {
                let job = Job { id: self.id, generation: self.generation, path: self.path.clone(), entry: e.clone(), max_px: self.max_px, hidden: false, newest: self.newest.clone(), image: kind == Kind::Image };
                if crate::win::hub().is_invalid() {
                    // Offscreen renders show the final state.
                    read(&job)
                } else {
                    queue(job);
                    Content::Loading
                }
            }
            // A foreign window cannot be part of a PNG.
            Kind::Handler(_) if crate::win::hub().is_invalid() => Content::Icon,
            Kind::Handler(clsid) => {
                let ext = e.ext().to_ascii_lowercase();
                let composed = self.composed;
                let h = self.host.get_or_insert_with(|| Host::new(composed));
                let c = |v: f32| (v * 255.0).round() as u32;
                h.shared.ground.store(c(self.ground.r) | c(self.ground.g) << 8 | c(self.ground.b) << 16, SeqCst);
                h.send(self.generation, Cmd::Show(Show { _held: Held::new(&self.path), id: self.id, generation: self.generation, clsid, ext, path: self.path.clone(), size: (self.place.right - self.place.left, self.place.bottom - self.place.top) }));
                crate::win::watch_pools();
                Content::Loading
            }
        };
        self.take(content);
    }

    fn accept(&mut self, a: Arrived) {
        if a.generation != self.generation {
            return;
        }
        let What::Made(m) = a.what else { return };
        self.take(m.content);
        self.seat();
    }

    fn take(&mut self, mut content: Content) {
        if let Content::Flow(doc) = &mut content {
            self.flow.set(std::mem::take(doc));
        }
        self.content = content;
    }

    pub fn cover(&mut self, on: bool) {
        if self.covered != on {
            self.covered = on;
            self.seat();
        }
    }

    fn seat(&self) {
        if let (Content::Handler, Some(h)) = (&self.content, &self.host) {
            h.attach(self.window, self.place, !self.covered);
            // It is told its new size now.
            crate::win::watch_pools();
        }
    }

    /// The area for a handler's preview, in the window's pixels.
    pub fn put(&mut self, r: RECT) {
        if self.place == r {
            return;
        }
        self.place = r;
        self.seat();
    }

    /// Gives up a handler that takes too long. True while there is something to watch.
    fn tick(&mut self) -> bool {
        let Some(h) = &self.host else { return false };
        // Its thread gave up a handler that hung with its file on show, and ended.
        if h.shared.left.load(SeqCst) {
            self.host = None;
            if matches!(self.content, Content::Loading) {
                self.start();
            }
            return true;
        }
        let Some((since, ext)) = h.shared.busy.lock().unwrap().clone() else { return matches!(self.content, Content::Loading) };
        if since.elapsed() < HANDLER_LIMIT {
            return true;
        }
        give_up_type(&ext);
        self.host = None;
        if matches!(self.content, Content::Loading | Content::Handler) {
            // Its own type, or one that waited behind it.
            self.start();
        }
        true
    }

    /// Draws text or a picture into `area`. False when there is nothing of that kind to draw.
    pub fn draw(&mut self, c: &mut Canvas, t: &Theme, area: Rect, pad: (f32, f32)) -> bool {
        match &self.content {
            Content::Image { w, h, data } => {
                if self.bmp.is_none() {
                    self.bmp = c.bitmap_from_bgra(*w, *h, data);
                }
                if let Some(b) = &self.bmp {
                    let (bw, bh) = (*w as f32 / c.scale, *h as f32 / c.scale);
                    let inner = area.inset(pad.0, pad.1);
                    let k = (inner.w / bw).min(inner.h / bh).min(1.0);
                    c.bitmap(b, inner.center(bw * k, bh * k).snap(c.scale), 1.0);
                }
                true
            }
            Content::Flow(_) => {
                c.push_clip(area);
                self.flow.draw(c, t, area, pad, &mut |_, _, _| {});
                c.pop_clip();
                true
            }
            _ => false,
        }
    }

    /// Scrolls text by `dy`. False when there is none.
    pub fn wheel(&mut self, dy: f32) -> bool {
        self.flow.by(0.0, dy);
        matches!(self.content, Content::Flow(_))
    }

    /// The scroll bars of what is inside the file.
    pub fn bars(&self) -> Vec<Bar> {
        match self.content {
            Content::Flow(_) => scroll::doc_bars(self.flow.area(), self.flow.place(), self.flow.across()),
            _ => Vec::new(),
        }
    }

    pub fn scroll_to(&mut self, area: Area, to: f32) {
        if area == Area::DocAcross { self.flow.to_x(to) } else { self.flow.to(to) }
    }

    /// The target the bitmap was made for is gone.
    pub fn forget_bitmap(&mut self) {
        self.bmp = None;
        self.flow.forget();
    }

    /// For `--dev-keys`.
    pub fn state(&self) -> &'static str {
        match self.content {
            Content::Nothing => "nothing",
            Content::Loading => "loading",
            Content::Image { .. } => "image",
            Content::Flow(_) => "text",
            Content::Handler => "handler",
            Content::Icon => "icon",
            Content::Cloud => "cloud",
            Content::Stuck => "stuck",
            Content::Internet => "internet",
        }
    }
}

// ---- preview handlers ----------------------------------------------------------------------------

/// Types whose handler did not answer. Not tried again until fm starts anew.
static STUCK_TYPES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn give_up_type(ext: &str) {
    let mut t = STUCK_TYPES.lock().unwrap();
    if !t.iter().any(|x| x == ext) {
        crate::prefs::log(&format!("the preview handler for .{ext} does not answer; not used again in this run"));
        t.push(ext.to_string());
    }
}

thread_local! {
    static LEFT: RefCell<Vec<Arc<HostState>>> = const { RefCell::new(Vec::new()) };
}

/// The drives whose files handlers have open or are about to open, one entry per preview.
static HELD: (Mutex<Vec<String>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());

struct Held(String);

impl Held {
    fn new(p: &Path) -> Option<Held> {
        let root = fsys::root_key(p)?;
        HELD.0.lock().unwrap().push(root.clone());
        Some(Held(root))
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut v = HELD.0.lock().unwrap();
        if let Some(i) = v.iter().position(|r| *r == self.0) {
            v.swap_remove(i);
        }
        HELD.1.notify_all();
    }
}

/// Waits until no handler has a file of the drive `root` open, but not longer than `limit`.
/// Not on the UI thread. The previews must have been told to end.
pub fn released(root: &str, limit: Duration) -> bool {
    let v = HELD.0.lock().unwrap();
    !HELD.1.wait_timeout_while(v, limit, |v| v.iter().any(|r| r == root)).unwrap().1.timed_out()
}

struct Show {
    /// Goes with it, once it was unloaded or passed over.
    _held: Option<Held>,
    id: usize,
    generation: u64,
    clsid: GUID,
    ext: String,
    path: PathBuf,
    size: (i32, i32),
}

enum Cmd {
    Show(Show),
    Clear,
    Quit,
}

struct HostState {
    /// The window handlers draw into. Made and pumped by the host's thread; the UI thread puts it
    /// into its windows and takes it out again, which stays quick even when prevhost hangs.
    hwnd: AtomicIsize,
    /// The newest generation wanted; older requests are skipped.
    wanted: AtomicU64,
    /// Its background (COLORREF).
    ground: AtomicU32,
    /// Nobody waits for this host any more: its thread ends as soon as it can.
    left: AtomicBool,
    /// The type at work and since when, while a call into a handler is under way.
    busy: Mutex<Option<(Instant, String)>>,
}

/// A thread with its own message loop that owns a window and one preview handler at a time.
struct Host {
    shared: Arc<HostState>,
    tx: Sender<Cmd>,
}

impl Host {
    fn new(composed: bool) -> Host {
        let shared = Arc::new(HostState { hwnd: AtomicIsize::new(0), wanted: AtomicU64::new(0), ground: AtomicU32::new(0), left: AtomicBool::new(false), busy: Mutex::new(None) });
        let (tx, rx) = channel();
        let s = shared.clone();
        std::thread::spawn(move || host_thread(&s, &rx, composed));
        Host { shared, tx }
    }

    fn hwnd(&self) -> HWND {
        HWND(self.shared.hwnd.load(SeqCst) as *mut c_void)
    }

    fn send(&self, generation: u64, cmd: Cmd) {
        self.shared.wanted.store(generation, SeqCst);
        let _ = self.tx.send(cmd);
        // Without a window yet, the thread looks into the channel once it has made it.
        if !self.hwnd().is_invalid() {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd()), WM_NULL, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn attach(&self, window: HWND, r: RECT, visible: bool) {
        let h = self.hwnd();
        unsafe {
            if GetAncestor(h, GA_PARENT) != window {
                SetWindowLongPtrW(h, GWL_STYLE, (WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS).0 as isize);
                let _ = SetParent(h, Some(window));
            }
            let _ = SetWindowPos(h, Some(HWND_TOP), r.left, r.top, (r.right - r.left).max(1), (r.bottom - r.top).max(1), SWP_NOACTIVATE | if visible { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW });
        }
    }

    fn detach(&self) {
        unsafe { detach(self.hwnd()) }
    }
}

/// Hides the host and takes it out of the window it is in.
unsafe fn detach(h: HWND) {
    unsafe {
        if h.is_invalid() || WINDOW_STYLE(GetWindowLongPtrW(h, GWL_STYLE) as u32) & WS_CHILD == WINDOW_STYLE(0) {
            return;
        }
        let _ = ShowWindow(h, SW_HIDE);
        let _ = SetParent(h, None);
        SetWindowLongPtrW(h, GWL_STYLE, (WS_POPUP | WS_CLIPCHILDREN).0 as isize);
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.shared.left.store(true, SeqCst);
        self.detach();
        self.send(u64::MAX, Cmd::Quit);
        if self.shared.busy.lock().unwrap().is_some() {
            LEFT.with(|l| l.borrow_mut().push(self.shared.clone()));
            crate::win::watch_pools();
        }
    }
}

unsafe extern "system" fn host_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCREATE => {
                SetWindowLongPtrW(h, GWLP_USERDATA, (*(l.0 as *const CREATESTRUCTW)).lpCreateParams as isize);
            }
            WM_ERASEBKGND => {
                // The state lives as long as the thread, and the thread as long as its window.
                let s = GetWindowLongPtrW(h, GWLP_USERDATA) as *const HostState;
                if let Some(s) = s.as_ref() {
                    let mut r = RECT::default();
                    let _ = GetClientRect(h, &mut r);
                    let b = CreateSolidBrush(COLORREF(s.ground.load(SeqCst)));
                    FillRect(HDC(w.0 as *mut c_void), &r, b);
                    let _ = DeleteObject(b.into());
                }
                return LRESULT(1);
            }
            _ => {}
        }
        DefWindowProcW(h, msg, w, l)
    }
}

fn host_thread(s: &HostState, rx: &Receiver<Cmd>, composed: bool) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | if composed { WS_EX_LAYERED } else { WINDOW_EX_STYLE(0) };
        let class = w!("FmPreviewHost");
        RegisterClassExW(&WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(host_proc), lpszClassName: class, ..Default::default() });
        let Ok(hwnd) = CreateWindowExW(ex, class, w!(""), WS_POPUP | WS_CLIPCHILDREN, 0, 0, 1, 1, None, None, None, Some((s as *const HostState).cast())) else { return };
        if composed {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        }
        s.hwnd.store(hwnd.0 as isize, SeqCst);
        let mut shown: Option<(IPreviewHandler, Show)> = None;
        let mut size = (0, 0);
        let mut asked = Instant::now();
        loop {
            while let Ok(cmd) = rx.try_recv() {
                if matches!(cmd, Cmd::Quit) {
                    shown = finish(s, shown);
                    debug_assert!(shown.is_none());
                    let _ = DestroyWindow(hwnd);
                    CoUninitialize();
                    return;
                }
                shown = finish(s, shown);
                let Cmd::Show(j) = cmd else { continue };
                if s.wanted.load(SeqCst) != j.generation {
                    continue;
                }
                let _ = SetWindowPos(hwnd, None, 0, 0, j.size.0.max(1), j.size.1.max(1), SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE);
                *s.busy.lock().unwrap() = Some((Instant::now(), j.ext.clone()));
                let internet = from_internet(&j.path);
                let made = if internet { None } else { make_handler(&j, hwnd) };
                *s.busy.lock().unwrap() = None;
                if s.left.load(SeqCst) {
                    // Given up meanwhile; what became of the handler is not asked.
                    std::mem::forget(made);
                    return;
                }
                let content = if internet { Content::Internet } else if made.is_some() { Content::Handler } else { Content::Icon };
                let (id, generation) = (j.id, j.generation);
                shown = made.map(|h| (h, j));
                size = client(hwnd);
                asked = Instant::now();
                SetTimer(Some(hwnd), 1, PING_EVERY, None);
                post(id, generation, What::Made(content.into()));
            }
            let mut msg = MSG::default();
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                return;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            let Some((h, j)) = &shown else {
                let _ = KillTimer(Some(hwnd), 1);
                continue;
            };
            // Its window was put somewhere, or that window was resized.
            if client(hwnd) != size {
                size = client(hwnd);
                *s.busy.lock().unwrap() = Some((Instant::now(), j.ext.clone()));
                let _ = h.SetRect(&RECT { left: 0, top: 0, right: size.0, bottom: size.1 });
                *s.busy.lock().unwrap() = None;
            }
            if asked.elapsed().as_millis() as u32 >= PING_EVERY {
                if !answers(hwnd, &j.path) {
                    // Out of fm's window at once: while it is in, the window it is in hangs too.
                    detach(hwnd);
                    give_up_type(&j.ext);
                    post(j.id, j.generation, What::Made(Content::Stuck.into()));
                    // Unloading would wait for it. This thread stays with its window, for a
                    // window that hangs cannot be destroyed either.
                    std::mem::forget(shown.take());
                    s.left.store(true, SeqCst);
                    return;
                }
                asked = Instant::now();
            }
        }
    }
}

fn client(h: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(h, &mut r);
    }
    (r.right, r.bottom)
}

/// Ends the preview shown, if any. Its handler lets go of the file.
fn finish(s: &HostState, shown: Option<(IPreviewHandler, Show)>) -> Option<(IPreviewHandler, Show)> {
    if let Some((h, j)) = shown {
        *s.busy.lock().unwrap() = Some((Instant::now(), j.ext));
        unsafe {
            let _ = h.Unload();
        }
        drop(h);
        *s.busy.lock().unwrap() = None;
    }
    None
}

/// Whether what the handler put into `host` still takes messages.
fn answers(host: HWND, path: &Path) -> bool {
    // Debug builds: `FM_FAKE_SILENT=<part of a name>`, a handler that hangs once its file is shown.
    if cfg!(debug_assertions) && std::env::var("FM_FAKE_SILENT").is_ok_and(|v| !v.is_empty() && path.to_string_lossy().contains(&v)) {
        return false;
    }
    unsafe {
        let mut next = GetWindow(host, GW_CHILD).ok();
        while let Some(h) = next {
            let limit = HANDLER_LIMIT.as_millis() as u32;
            if SendMessageTimeoutW(h, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, limit, None).0 == 0 && IsWindow(Some(h)).as_bool() {
                return false;
            }
            next = GetWindow(h, GW_HWNDNEXT).ok();
        }
        true
    }
}

/// The mark of a downloaded file, or a server Windows counts as the internet. A handler may follow
/// a link inside the file to a server by itself and sign in there with the user's name and password
/// hash; Explorer previews no such file either.
fn from_internet(path: &Path) -> bool {
    if fsys::hung(path) {
        return false;
    }
    use windows::Win32::System::Com::Urlmon::*;
    let (w, mut zone) = (wide(&path.to_string_lossy()), 0);
    let mut zones = None;
    unsafe {
        let _ = CoInternetCreateSecurityManager(None, &mut zones, 0);
        zones.is_some_and(|m| m.MapUrlToZone(PCWSTR(w.as_ptr()), &mut zone, MUTZ_ISFILE).is_ok()) && zone >= URLZONE_INTERNET.0 as u32
    }
}

/// The type's handler, out of process, showing the file in `host`.
fn make_handler(j: &Show, host: HWND) -> Option<IPreviewHandler> {
    if fsys::hung(&j.path) {
        return None;
    }
    crate::pool::maybe_fake_stuck(&j.path);
    unsafe {
        let h: IPreviewHandler = match CoCreateInstance(&j.clsid, None, CLSCTX_LOCAL_SERVER) {
            Ok(h) => h,
            Err(e) => {
                crate::prefs::log(&format!("preview handler for .{} not created: {e}", j.ext));
                return None;
            }
        };
        if !initialise(&h, &j.path) {
            crate::prefs::log(&format!("preview handler for .{} could not be initialised", j.ext));
            return None;
        }
        let (w, hh) = client(host);
        let r = RECT { left: 0, top: 0, right: w, bottom: hh };
        if let Err(e) = h.SetWindow(host, &r).and_then(|_| h.SetRect(&r)).and_then(|_| h.DoPreview()) {
            crate::prefs::log(&format!("preview handler for .{} failed: {e}", j.ext));
            let _ = h.Unload();
            return None;
        }
        Some(h)
    }
}

fn initialise(h: &IPreviewHandler, path: &Path) -> bool {
    unsafe {
        let w = wide(&path.to_string_lossy());
        if let Ok(init) = h.cast::<IInitializeWithItem>() {
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None) {
                if init.Initialize(&item, STGM_READ.0).is_ok() {
                    return true;
                }
            }
        }
        if let Ok(init) = h.cast::<IInitializeWithFile>() {
            if init.Initialize(PCWSTR(w.as_ptr()), STGM_READ.0).is_ok() {
                return true;
            }
        }
        if let Ok(init) = h.cast::<IInitializeWithStream>() {
            if let Ok(stream) = SHCreateStreamOnFileEx(PCWSTR(w.as_ptr()), STGM_READ.0 | STGM_SHARE_DENY_NONE.0, 0, false, None) {
                return init.Initialize(&stream, STGM_READ.0).is_ok();
            }
        }
        false
    }
}

// ---- reading pictures and text --------------------------------------------------------------------

/// A file to be read for one preview.
#[derive(Clone)]
pub struct Job {
    pub id: usize,
    pub generation: u64,
    pub path: PathBuf,
    #[allow(dead_code)] // For the readers to come.
    pub entry: Entry,
    /// Largest side of a decoded picture; 0 in the pane.
    max_px: u32,
    /// The user has hidden items shown.
    #[allow(dead_code)] // For the listing.
    pub hidden: bool,
    /// The preview's newest generation.
    newest: Arc<AtomicU64>,
    image: bool,
}

#[allow(dead_code)] // For the readers to come.
impl Job {
    /// Whether anybody still waits for it. The readers are two threads for all windows: whatever
    /// can take longer than 100 ms asks now and then, and ends when not.
    pub fn wanted(&self) -> bool {
        self.newest.load(SeqCst) == self.generation
    }

    /// For the small preview pane, not for Quick Look.
    pub fn in_pane(&self) -> bool {
        self.max_px == 0
    }
}

pub struct Arrived {
    id: usize,
    generation: u64,
    what: What,
}

/// The hub's window, for the threads that send it something.
static HUB: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static READERS: RefCell<Option<Pool<Job, Content>>> = const { RefCell::new(None) };
}

fn queue(job: Job) {
    READERS.with(|r| {
        let mut r = r.borrow_mut();
        let p = r.get_or_insert_with(|| {
            Pool::new(2, |j: &Job| j.path.as_path(), read, |j, content: Content| post(j.id, j.generation, What::Made(content.into())))
        });
        // Only the newest file of each preview is worth reading: holding an arrow key down through
        // a folder of photos must not decode them all.
        let id = job.id;
        p.replace(job, move |j| j.id == id);
    });
    crate::win::watch_pools();
}

/// Hands `what` to the preview a [`Job`] was for, from any thread. Too late, it is dropped.
pub fn post(id: usize, generation: u64, what: What) {
    let a = Box::into_raw(Box::new(Arrived { id, generation, what }));
    unsafe {
        if PostMessageW(Some(HWND(HUB.load(SeqCst) as *mut c_void)), WM_APP_PREVIEW, WPARAM(0), LPARAM(a as isize)).is_err() {
            drop(Box::from_raw(a));
        }
    }
}

fn read(j: &Job) -> Content {
    if fsys::hung(&j.path) {
        return Content::Icon;
    }
    crate::pool::maybe_fake_stuck(&j.path);
    if j.image {
        decode_image(&j.path, j.max_px).map_or(Content::Icon, |(w, h, data)| Content::Image { w, h, data })
    } else {
        read_text(j).content
    }
}

/// WM_APP_PREVIEW in the hub: to the preview it is for.
pub fn arrived(l: LPARAM) {
    let a = *unsafe { Box::from_raw(l.0 as *mut Arrived) };
    let id = a.id;
    let mut a = Some(a);
    each(|p| {
        let mine = p.id == id;
        if let Some(a) = a.take_if(|_| mine) {
            p.accept(a);
        }
        mine
    });
}

/// Runs `f` on every preview there is, and repaints what shows it when `f` says it changed.
fn each(mut f: impl FnMut(&mut Preview) -> bool) {
    crate::quicklook::with_preview(&mut f);
    crate::win::for_each_app(|a| {
        if f(&mut a.pane) {
            a.invalidate();
        }
    });
}

/// Gives up readers and handlers that take too long. True while any is at work.
pub fn watch() -> bool {
    let (late, mut busy) = READERS.with(|r| r.borrow().as_ref().map_or((Vec::new(), false), |p| (p.give_up(crate::pool::LIMIT), !p.idle())));
    each(|p| {
        let was = std::mem::discriminant(&p.content);
        if late.iter().any(|j| j.id == p.id && j.generation == p.generation) {
            p.content = Content::Stuck;
        }
        busy |= p.tick();
        was != std::mem::discriminant(&p.content)
    });
    // Handlers left behind by a closed preview while they were at work.
    LEFT.with(|l| {
        l.borrow_mut().retain(|s| match &*s.busy.lock().unwrap() {
            Some((since, ext)) if since.elapsed() >= HANDLER_LIMIT => {
                give_up_type(ext);
                false
            }
            b => b.is_some(),
        });
        busy |= !l.borrow().is_empty();
    });
    busy
}

/// A text file, coloured or set by what it is.
fn read_text(j: &Job) -> Made {
    match text_of(j) {
        Ok(Some((text, whole))) => {
            let mut doc = set_text(&j.entry.ext().to_ascii_lowercase(), &text);
            if let Some(size) = whole {
                doc.pieces.push(Piece::Text(Para::new(Look::Note, format!("Zobrazeno prvních {} z {}.", short_size(size.0), short_size(size.1)))));
            }
            Content::Flow(doc).into()
        }
        _ => Content::Icon.into(),
    }
}

/// „8 MB“, not „8,00 MB“, inside a sentence.
fn short_size(n: u64) -> String {
    let s = fsys::format_size(n);
    let (num, unit) = s.split_at(s.rfind(|c: char| c.is_ascii_digit()).map_or(0, |i| i + 1));
    let num = if num.contains([',', '.']) { num.trim_end_matches('0').trim_end_matches([',', '.']) } else { num };
    format!("{num}{unit}")
}

/// How much of a file was read, and how much there is.
type Cut = (u64, u64);

/// The text, and when it was not read to its end, how much of it this is. None: not a text.
fn text_of(j: &Job) -> std::io::Result<Option<(String, Option<Cut>)>> {
    use std::io::Read;
    let mut f = std::fs::File::open(&j.path)?;
    let size = f.metadata()?.len();
    let start = Instant::now();
    let mut b = Vec::new();
    while (b.len() as u64) < TEXT_MAX && start.elapsed() < TEXT_TIME && j.wanted() {
        let first = b.is_empty();
        if f.by_ref().take((TEXT_MAX - b.len() as u64).min(256 << 10)).read_to_end(&mut b)? == 0 {
            break;
        }
        // Its beginning tells, before a whole video is read.
        if first && decode_text(&b[..b.len().min(4096)]).is_none() {
            return Ok(None);
        }
    }
    let cut = (size > b.len() as u64).then_some((b.len() as u64, size));
    if cut.is_some() {
        whole_letters(&mut b);
    }
    Ok(decode_text(&b).map(|t| (t, cut)))
}

/// Takes away the letter that the limit cut in two.
fn whole_letters(b: &mut Vec<u8>) {
    if b.starts_with(&[0xFF, 0xFE]) || b.starts_with(&[0xFE, 0xFF]) {
        b.truncate(b.len() & !1);
        let high = if b[0] == 0xFF { b.len() - 1 } else { b.len() - 2 };
        // The first half of a pair (emoji).
        if b.len() > 2 && (0xD8..0xDC).contains(&b[high]) {
            b.truncate(b.len() - 2);
        }
    } else if let Err(e) = std::str::from_utf8(b)
        && e.error_len().is_none()
    {
        b.truncate(e.valid_up_to());
    }
}

/// The pieces of a text file with the extension `ext`.
fn set_text(ext: &str, text: &str) -> Doc {
    if matches!(ext, "md" | "markdown")
        && text.len() <= MARKDOWN
        && let Some(doc) = crate::markdown::read(text)
    {
        return doc;
    }
    let mut state = crate::highlight::State::default();
    let mut piece = |r: std::ops::Range<usize>| {
        let mut p = Para::new(Look::Mono, &text[r]);
        if text.len() <= COLOURED {
            (p.spans, state) = crate::highlight::spans(ext, &p.text, state);
        }
        Piece::Text(p)
    };
    Doc { pieces: crate::flow::blocks(text).into_iter().map(&mut piece).collect(), ..Default::default() }
}

/// UTF-8 (with or without BOM), UTF-16 LE/BE with BOM, else Windows-1250 (Czech ANSI).
/// Binary content (NULs in the first 4 KB without a UTF-16 BOM) is rejected.
pub fn decode_text(b: &[u8]) -> Option<String> {
    if b.starts_with(&[0xFF, 0xFE]) || b.starts_with(&[0xFE, 0xFF]) {
        let le = b[0] == 0xFF;
        let units: Vec<u16> = b[2..].chunks_exact(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        return Some(String::from_utf16_lossy(&units));
    }
    let b = b.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(b);
    if b.iter().take(4096).any(|&c| c == 0) {
        return None;
    }
    match std::str::from_utf8(b) {
        Ok(s) => Some(s.to_string()),
        // Only a multibyte sequence cut off by the size limit: still UTF-8.
        Err(e) if e.error_len().is_none() => Some(String::from_utf8_lossy(b).into_owned()),
        Err(_) => Some(cp1250(b)),
    }
}

fn cp1250(b: &[u8]) -> String {
    use windows::Win32::Globalization::*;
    unsafe {
        let n = MultiByteToWideChar(1250, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), b, None);
        let mut out = vec![0u16; n.max(0) as usize];
        MultiByteToWideChar(1250, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), b, Some(&mut out));
        String::from_utf16_lossy(&out)
    }
}

/// Decodes the first frame, applies EXIF orientation, scales to fit `max` px, premultiplied BGRA.
pub fn decode_image(path: &Path, max: u32) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let w = wide(&path.to_string_lossy());
        let dec = wic.CreateDecoderFromFilename(PCWSTR(w.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let (mut fw, mut fh) = (0, 0);
        frame.GetSize(&mut fw, &mut fh).ok()?;
        let orientation = crate::picture::orientation(&frame);
        let k = (max as f32 / fw.max(fh) as f32).min(1.0);
        let (sw, sh) = (((fw as f32 * k).round() as u32).max(1), ((fh as f32 * k).round() as u32).max(1));
        let scaler = wic.CreateBitmapScaler().ok()?;
        scaler.Initialize(&frame, sw, sh, WICBitmapInterpolationModeHighQualityCubic).ok()?;
        let mut src: IWICBitmapSource = scaler.cast().ok()?;
        if let Some(t) = orientation {
            let rot = wic.CreateBitmapFlipRotator().ok()?;
            rot.Initialize(&src, t).ok()?;
            src = rot.cast().ok()?;
        }
        let conv = wic.CreateFormatConverter().ok()?;
        conv.Initialize(&src, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let (mut ow, mut oh) = (0, 0);
        conv.GetSize(&mut ow, &mut oh).ok()?;
        let mut data = vec![0u8; (ow * oh * 4) as usize];
        conv.CopyPixels(std::ptr::null(), ow * 4, &mut data).ok()?;
        Some((ow, oh, data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(path: PathBuf) -> Job {
        let entry = crate::app::tests::test_entry(&path.file_name().unwrap().to_string_lossy());
        Job { id: 1, generation: 1, path, entry, max_px: 2560, hidden: false, newest: Arc::new(AtomicU64::new(1)), image: false }
    }

    fn pieces(m: Made) -> Vec<(Look, String)> {
        let Content::Flow(d) = m.content else { panic!("not a text") };
        d.pieces.into_iter().map(|p| if let Piece::Text(p) = p { (p.look, p.text) } else { panic!() }).collect()
    }

    #[test]
    fn a_text_is_read_up_to_its_limit_and_says_so() {
        let d = std::env::temp_dir().join(format!("fm-text-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let max = TEXT_MAX as usize;
        // Exactly at the limit: whole, without a note. One endless line.
        let f = d.join("presne.txt");
        std::fs::write(&f, vec![b'a'; max]).unwrap();
        let p = pieces(read_text(&job(f.clone())));
        assert!(p.iter().all(|p| p.0 == Look::Mono) && p.iter().map(|p| p.1.len()).sum::<usize>() == max);
        // Cut inside a letter: nothing broken at the end, and the note.
        let utf8 = "a".to_string() + &"ž".repeat(6 << 20);
        let utf16 = |s: &str| [0xFF, 0xFE].into_iter().chain(s.encode_utf16().flat_map(|u| u.to_le_bytes())).collect::<Vec<u8>>();
        let horses = utf16(&("a".to_string() + &"🐴".repeat(3 << 20)));
        for (name, bytes, letter) in [("utf8.txt", utf8.into_bytes(), 'ž'), ("utf16.txt", horses, '🐴'), ("1250.txt", [vec![b'a'], vec![0x9E; 12 << 20]].concat(), 'ž')] {
            let f = d.join(name);
            let size = bytes.len() as u64;
            std::fs::write(&f, bytes).unwrap();
            // A loaded machine may not come to the limit in two seconds; the note says how far.
            let (text, cut) = text_of(&job(f.clone())).unwrap().unwrap();
            assert_eq!(cut.map(|c| c.1), Some(size), "{name}");
            assert!(text.starts_with('a') && text.chars().skip(1).all(|c| c == letter), "{name}");
            let p = pieces(read_text(&job(f)));
            let (look, said) = (p.last().unwrap().0, p.last().unwrap().1.replace('\u{a0}', " "));
            assert!(look == Look::Note && said.starts_with("Zobrazeno prvních ") && said.ends_with(" MB."), "{name}: {said}");
        }
        // Not a text, and nobody waits any more.
        let f = d.join("film.ts");
        std::fs::write(&f, [0x47, 0, 0, 0x10]).unwrap();
        assert!(matches!(read_text(&job(f)).content, Content::Icon));
        let late = job(d.join("presne.txt"));
        late.newest.store(2, SeqCst);
        assert!(text_of(&late).unwrap().is_none_or(|t| t.0.is_empty()));
        std::fs::remove_dir_all(&d).unwrap();
        let sizes = [8 << 20, 12 << 20, 100 << 20, 1300 << 10].map(|n| short_size(n).replace(',', ".").replace('\u{a0}', " "));
        assert_eq!(sizes, ["8 MB", "12 MB", "100 MB", "1.27 MB"]);
    }

    #[test]
    fn a_drive_is_free_once_its_previews_ended() {
        let p = Path::new(r"R:\a.pdf");
        let root = fsys::root_key(p).unwrap();
        let (a, b) = (Held::new(p), Held::new(p));
        let _other = Held::new(Path::new(r"S:\a.pdf"));
        drop(a);
        assert!(!released(&root, Duration::from_millis(20)));
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(b);
        });
        assert!(released(&root, Duration::from_secs(5)));
    }

    #[test]
    fn a_downloaded_file_is_told_from_an_own_one() {
        let d = std::env::temp_dir().join(format!("fm-zone-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for (name, zone) in [("own.rtf", None), ("intranet.rtf", Some(1)), ("web.rtf", Some(3)), ("bad.rtf", Some(4))] {
            let f = d.join(name);
            std::fs::write(&f, "x").unwrap();
            if let Some(z) = zone {
                std::fs::write(format!("{}:Zone.Identifier", f.display()), format!("[ZoneTransfer]\r\nZoneId={z}\r\n")).unwrap();
            }
            let f2 = f.clone();
            let said = std::thread::spawn(move || {
                let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
                from_internet(&f2)
            });
            assert_eq!(said.join().unwrap(), zone.is_some_and(|z| z >= 3), "{name}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn text_decoding() {
        assert_eq!(decode_text("Žluťoučký kůň".as_bytes()).unwrap(), "Žluťoučký kůň");
        assert_eq!(decode_text(&[0xEF, 0xBB, 0xBF, b'a']).unwrap(), "a");
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain("Kůň".encode_utf16().flat_map(|u| u.to_le_bytes())).collect();
        assert_eq!(decode_text(&utf16).unwrap(), "Kůň");
        assert_eq!(decode_text(&[0x8A, b'k', 0x9E]).unwrap(), "Škž"); // Windows-1250
        assert!(decode_text(&[0, 1, 2, 3]).is_none());
        assert!(is_text("rs") && is_image("heic") && !is_text("pdf"));
    }
}
