//! What is inside a file, for Quick Look and the preview pane. A type has one or more ways to be
//! shown ([`ways`]): fm's own readers, a small pool, and the type's Windows preview handler. When
//! one fails the next one starts by itself, and only when none is left it is said why.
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
use crate::pdf::Pages;
use crate::player::Player;
use crate::pool::Pool;
use crate::scroll::{self, Area, Bar};
use crate::swap::Stamp;
use crate::theme::{Color, Theme};
pub use hold::{Hold, away, hold, let_go, reading, released};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ffi::c_void,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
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

mod controls;
pub(crate) mod hold;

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
const THUMBNAIL_KEY: &str = "{e357fccd-a995-4576-b01f-234630154e96}";
/// How long a handler may take to show a file, and then to answer when it is asked.
const HANDLER_LIMIT: Duration = Duration::from_secs(5);
const PING_EVERY: u32 = 2000;

pub enum Content {
    Nothing,
    Loading,
    Image(Picture),
    /// Text, tables, a listing or pages, on their way to [`Preview::flow`].
    Flow(Doc),
    /// Video or sound; the player is made when it is to play.
    Media,
    Handler,
    /// No preview for this type, or it failed.
    Icon,
    Cloud,
    /// The handler did not answer.
    Stuck,
    /// Marked as coming from the internet: another program's handler does not get it.
    Internet,
    /// Why it cannot be shown, a whole sentence.
    Cannot(String),
}

/// A picture as it was read and stands on show.
#[derive(Default)]
pub struct Picture {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
    /// How large the one in the file is, standing as this one does.
    pub full: (u32, u32),
    /// The file it was read from. None: fm has turned it since, it is about to be read again.
    pub was: Option<Stamp>,
    /// Turned right here, and not in the file, by so many quarters.
    pub turned: u8,
}

impl Content {
    /// For a way that failed: how much its reason says. fm's own reader knows best.
    fn failed(&self) -> Option<u8> {
        match self {
            Content::Cannot(_) => Some(3),
            Content::Internet => Some(2),
            Content::Stuck => Some(1),
            Content::Icon => Some(0),
            _ => None,
        }
    }
}

/// What a reader found: the content, and what to say about it next to the kind and the size
/// („strana 3 z 12“, „4 složky, 120 souborů“).
pub struct Made {
    pub content: Content,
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
    /// An operation needs these files and folders.
    Gone(HashSet<String>),
    /// It is done; whether they are still there.
    Back(HashMap<String, bool>),
    /// It has turned these pictures.
    Changed(HashSet<PathBuf>),
    /// A copy or a move is over.
    Over,
    /// „Prostý text“ was switched.
    Plain,
    /// The user has set how loud it plays.
    Loudness,
}

/// What the owner of such an answer has the preview do.
pub enum Step {
    Repaint,
    /// The sizes of the pages, in DIPs: they are laid out below one another.
    Sizes(Vec<(f32, f32)>),
    /// Why it cannot be shown, "" without a reason of its own. The type's next way comes.
    Failed(String),
    /// The same, and no other way can show more: somebody else's handler would hide the reason.
    Last(String),
    /// Only online by now: no other way is tried, it would download the file.
    Cloud,
}

impl Step {
    /// What it makes of the content; None: nothing changes.
    fn made(self) -> Option<Made> {
        Some(match self {
            Step::Repaint => return None,
            Step::Sizes(v) => Content::Flow(Doc { pieces: v.into_iter().map(|(w, h)| Piece::Page(w, h)).collect(), ..Default::default() }),
            Step::Failed(why) if why.is_empty() => Content::Icon,
            Step::Failed(why) | Step::Last(why) => Content::Cannot(why),
            Step::Cloud => Content::Cloud,
        })
        .map(Made::from)
    }
}

/// What can be pressed, set or scrolled in a preview, in Quick Look and in the pane.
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
    /// Its buttons for a picture, and what they are while it is cropped.
    TurnLeft,
    TurnRight,
    Crop,
    Frame,
    CropCancel,
    CropSave,
}

/// The state of a [`Part`], for painting and for screen readers.
#[derive(Clone, PartialEq, Debug)]
pub enum Value {
    Button,
    Toggle(bool),
    /// `text` is what is read aloud: „1:23 z 4:56“.
    Range { at: f64, max: f64, step: f64, text: String },
}

const INTERNET: &str = "Soubor je z internetu, náhled se proto neotevírá. Odblokujete ho ve Vlastnostech.";
pub const STUCK: &str = "Náhled neodpovídá. Soubor můžete otevřít v jeho programu.";
/// The reason when [`hold`] refuses. It ends the attempts: they begin anew after the operation.
pub const BUSY: &str = "Se souborem se právě pracuje.";
/// It was renamed, moved or deleted, and nothing else is selected now.
pub const GONE: &str = "Soubor tu už není.";
pub const EMPTY: &str = "Soubor je prázdný.";
pub const NO_DRIVE: &str = "Jednotka neodpovídá, náhled teď nelze zobrazit.";
/// Until [`written`].
const COPIED: &str = "Soubor se právě ";
const NO_TEXT: &str = "Soubor nelze přečíst jako text. Může být poškozený.";
const BAD_PICTURE: &str = "Obrázek nelze zobrazit. Může být poškozený.";
/// It changes faster than it can be opened.
pub const WRITTEN: &str = "Soubor se právě zapisuje.";
/// The reader gave up on it, or there is none: its process does not start.
pub const FAILED: &str = "Náhled nelze zobrazit. Soubor můžete otevřít v jeho programu.";

/// A way to show what is in a file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Way {
    /// Not one yet: the file is a link, and it is asked first where that leads.
    Link,
    Folder,
    Picture,
    Player,
    Archive,
    Text,
    Pdf,
    /// The type's Windows preview handler, another program's code.
    Handler,
    /// fm's simplified reading of Office and OpenDocument files.
    Office,
    /// Windows' text filter, for the old Office formats.
    Filter,
    /// An SVG file, when all that is in it can be drawn.
    Drawing,
}

/// How a file can be shown, by its type and size alone; the best way comes first.
fn ways(e: &Entry) -> Vec<Way> {
    let ext = e.ext().to_ascii_lowercase();
    if e.is_placeholder() || (e.full.is_none() && e.shell.is_some()) {
        return Vec::new();
    }
    match ext.as_str() {
        _ if e.is_dir => vec![Way::Folder],
        x if is_image(x) => vec![Way::Picture],
        // TypeScript or a video stream; what is not text is refused by the reader.
        "ts" => vec![Way::Text, Way::Player],
        x if is_media(x) => vec![Way::Player],
        x if is_archive(x) => vec![Way::Archive],
        x if is_text(x) => vec![Way::Text],
        "" if e.size < 64 * 1024 => vec![Way::Text],
        "" => Vec::new(),
        "pdf" => vec![Way::Pdf, Way::Handler],
        // An installed handler shows the real layout, fm's own reading is simplified.
        "docx" | "docm" | "dotx" | "xlsx" | "xlsm" | "pptx" | "pptm" | "ppsx" | "odt" | "ods" | "odp" => vec![Way::Handler, Way::Office],
        "doc" | "dot" | "xls" | "ppt" | "pps" | "rtf" => vec![Way::Handler, Way::Filter],
        "svg" => vec![Way::Handler, Way::Drawing, Way::Text],
        _ => vec![Way::Handler],
    }
}

/// Text to read, for which Quick Look takes the shape of a page.
pub fn reads(e: &Entry) -> bool {
    ways(e).iter().any(|w| matches!(w, Way::Text | Way::Pdf | Way::Office | Way::Filter))
}

fn is_media(ext: &str) -> bool {
    use crate::fileicons::{Cat, category};
    // Playlists name other files and servers, MIDI has no sound of its own.
    matches!(category(ext, ""), Cat::Audio | Cat::Video) && !matches!(ext, "m3u" | "m3u8" | "pls" | "mid" | "midi")
}

fn is_archive(ext: &str) -> bool {
    matches!(ext, "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "tbz" | "tbz2" | "xz" | "txz" | "zst" | "cab" | "jar" | "war" | "apk" | "aab" | "nupkg" | "whl")
}

pub fn is_text(ext: &str) -> bool {
    matches!(
        ext,
        "txt" | "md" | "markdown" | "log" | "ini" | "cfg" | "conf" | "toml" | "yaml" | "yml" | "json" | "jsonc" | "xml" | "csv" | "tsv" | "rs" | "c" | "h" | "cpp" | "hpp" | "cs" | "java" | "kt" | "go" | "py" | "rb" | "php" | "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" | "css" | "scss" | "less" | "html" | "htm" | "vue" | "svelte" | "sh" | "bash" | "ps1" | "psm1" | "bat" | "cmd" | "sql" | "lua" | "swift" | "dart" | "gitignore" | "editorconfig" | "env" | "reg" | "srt" | "vtt" | "nfo" | "properties" | "gradle" | "lock" | "diff" | "patch"
    )
}

pub fn is_image(ext: &str) -> bool {
    matches!(ext, "jpg" | "jpeg" | "jfif" | "png" | "gif" | "bmp" | "dib" | "tif" | "tiff" | "ico" | "webp" | "heic" | "heif" | "avif" | "jxr" | "wdp" | "dds")
}

thread_local! {
    static KNOWN: RefCell<HashMap<(String, &'static str), Option<GUID>>> = RefCell::default();
}

/// What the type has under `key`: its preview handler, or who makes its thumbnails. From the registry
/// once per type.
fn handler_for(ext: &str, key: &'static str) -> Option<GUID> {
    KNOWN.with(|k| {
        *k.borrow_mut().entry((ext.to_string(), key)).or_insert_with(|| unsafe {
            let mut buf = [0u16; 64];
            let mut len = buf.len() as u32;
            let (e, key) = (wide(&format!(".{ext}")), wide(key));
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
    /// The process that reads documents for it, one after the other.
    docs: Arc<crate::docread::Desk>,
    path: PathBuf,
    entry: Option<Entry>,
    pub content: Content,
    /// What the reader says about it ([`Made::note`]).
    note: String,
    /// The way tried now, those left (the next one last), and the best reason so far.
    way: Option<Way>,
    left: Vec<Way>,
    why: Content,
    /// Asked for the reason why there is no thumbnail ([`Preview::no_thumbnail`]).
    bare: bool,
    /// While it is [`GONE`].
    missing: Option<hold::Missing>,
    /// Another file was shown here before: a held arrow key may be going through a folder.
    moved: bool,
    /// The user has hidden items shown.
    pub hidden: bool,
    /// What a folder was read with ([`Preview::with`]).
    listed: (bool, bool),
    /// The reading whose links the window knows ([`Preview::fresh`]).
    seen: u64,
    /// Largest side of a decoded picture; 0: pictures are left to thumbnails.
    max_px: u32,
    bmp: Option<ID2D1Bitmap>,
    /// The picture on show is the one from before, its file is being read again.
    rereads: bool,
    pub flow: Flow,
    pages: Option<Pages>,
    player: Option<Player>,
    /// Where the content was painted last, without the player's strip.
    picture: Rect,
    /// The button that starts a player in the pane, where views.rs draws it.
    pub play: Option<Rect>,
    grab: Option<controls::Grab>,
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
            docs: Default::default(),
            path: PathBuf::new(),
            entry: None,
            content: Content::Nothing,
            note: String::new(),
            way: None,
            left: Vec::new(),
            why: Content::Icon,
            bare: false,
            missing: None,
            moved: false,
            hidden: false,
            listed: (false, false),
            seen: 0,
            max_px,
            bmp: None,
            rereads: false,
            flow: Flow::default(),
            pages: None,
            player: None,
            picture: Rect::default(),
            play: None,
            grab: None,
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

    /// Which items of a folder are shown: hidden ones, and Windows' own files.
    fn with(&self) -> (bool, bool) {
        (self.hidden, fsys::SHOW_PROTECTED.load(SeqCst))
    }

    /// Whether `path` is shown as it is now. The size of a folder says nothing about that, it is
    /// counted later; which items the user wants to see does.
    pub fn has(&self, path: &Path, e: &Entry) -> bool {
        let same = |o: &Entry| (o.is_dir, o.modified, o.attrs) == (e.is_dir, e.modified, e.attrs) && (e.is_dir || o.size == e.size);
        self.path == path && self.entry.as_ref().is_some_and(same) && (!e.is_dir || self.listed == self.with())
    }

    /// Shows `path`; nothing happens when it is shown already and has not changed.
    pub fn show(&mut self, path: &Path, e: &Entry) {
        HUB.store(crate::win::hub().0 as isize, SeqCst);
        if self.has(path, e) {
            return;
        }
        // Playing goes on while the file grows (a download, a recording).
        if self.path == path && self.player.is_some() {
            self.entry = Some(e.clone());
            return;
        }
        let other = self.path != path;
        self.moved = self.entry.is_some() && other;
        // The same file again (it changed): stay where the reader was, e.g. a growing log.
        if other {
            self.content = Content::Nothing;
            self.flow = Flow::default();
        }
        self.path = path.to_path_buf();
        self.entry = Some(e.clone());
        self.listed = self.with();
        self.anew();
    }

    /// The picture on show.
    pub fn image(&self) -> Option<&Picture> {
        if let Content::Image(p) = &self.content { Some(p) } else { None }
    }


    /// Shows the picture turned right by so many quarters from how it is in the file.
    pub fn turn_to(&mut self, quarters: u8) {
        let Content::Image(p) = &mut self.content else { return };
        let q = (quarters + 4 - p.turned) % 4;
        if q == 0 {
            return;
        }
        let size = crate::png::Size { w: p.w as usize, h: p.h as usize, bits: 32 };
        let Some((to, data)) = crate::png::turn_pixels(size, &p.data, q) else { return };
        (p.w, p.h, p.data, p.turned) = (to.w as u32, to.h as u32, data, quarters % 4);
        if q % 2 == 1 {
            p.full = (p.full.1, p.full.0);
        }
        self.bmp = None;
    }

    /// The file is turned by so many quarters now, as the picture here already was.
    pub fn written(&mut self, quarters: u8) {
        if let Content::Image(p) = &mut self.content {
            (p.turned, p.was) = ((p.turned + 4 - quarters % 4) % 4, None);
        }
    }

    /// Where the picture lies in `area`: whole, and never enlarged.
    pub fn fitted(&self, area: Rect, pad: (f32, f32), scale: f32) -> Rect {
        let (w, h) = self.image().map_or((1.0, 1.0), |p| (p.w as f32 / scale, p.h as f32 / scale));
        let inner = area.inset(pad.0, pad.1);
        let k = (inner.w / w).min(inner.h / h).min(1.0);
        // (Of a very wide one a line is left.)
        inner.center((w * k).max(1.0 / scale), (h * k).max(1.0 / scale)).snap(scale)
    }

    /// The pane has no thumbnail for its picture: the reader finds out why.
    pub fn no_thumbnail(&mut self) {
        if !self.bare && matches!(self.content, Content::Icon) && self.entry.as_ref().is_some_and(|e| ways(e) == [Way::Picture]) {
            self.bare = true;
            self.left.push(Way::Picture);
            self.next();
        }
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
        if crate::links::on(&self.path, root) {
            self.clear();
            // At once: a reader may take a moment more for a file that is only passed over.
            self.newest.store(u64::MAX, SeqCst);
        }
    }

    /// What was asked for before does not count any more.
    fn renew(&mut self) {
        self.generation += 1;
        self.newest.store(self.generation, SeqCst);
    }

    fn reset(&mut self) {
        self.renew();
        (self.bmp, self.rereads) = (None, false);
        self.content = Content::Nothing;
        (self.pages, self.player, self.grab, self.missing) = (None, None, None, None);
        (self.way, self.why, self.bare) = (None, Content::Icon, false);
        self.left.clear();
        self.note.clear();
        if let Some(h) = &self.host {
            h.detach();
            h.send(self.generation, Cmd::Clear);
        }
    }

    fn start(&mut self) {
        let Some(e) = &self.entry else { return };
        let link = !e.is_dir && crate::links::is(e);
        self.left = ways(e);
        self.left.reverse();
        if link && !self.left.is_empty() {
            self.left.push(Way::Link);
        }
        if e.is_placeholder() {
            self.content = Content::Cloud;
        } else if e.size == 0 && !e.is_dir && !self.left.is_empty() && !(e.attrs == 0 && e.shell.is_none()) && !link {
            // (Not a row of which only the path is known, fsys::entries_of, nor a link, which has no
            // size of its own: `read` finds out.)
            self.content = Content::Cannot(EMPTY.into());
        } else if hold::away(&self.path) {
            self.content = Content::Cannot(BUSY.into());
        } else if !self.left.is_empty() && fsys::hung(&self.path) {
            self.content = Content::Cannot(NO_DRIVE.into());
        } else {
            self.next();
        }
    }

    /// Starts the next way, or says why there is nothing to be seen.
    fn next(&mut self) {
        while let Some(way) = self.left.pop() {
            self.renew();
            self.way = Some(way);
            let m = self.begin(way);
            if !self.came(m) {
                return;
            }
        }
        self.way = None;
        self.content = std::mem::replace(&mut self.why, Content::Icon);
        if self.why() == Some(GONE) {
            self.missing = Some(hold::missing(&self.path));
        }
    }

    /// Takes what a way brought. True when it failed: its reason is kept, if it says more than
    /// those before.
    fn came(&mut self, mut m: Made) -> bool {
        // Whoever tried: neither the file nor its reader is to blame for a drive that is silent.
        if m.content.failed().is_some() && fsys::hung(&self.path) {
            m = cannot(NO_DRIVE);
        }
        // Half a file is neither damaged nor in the hands of another program. (Nor does it ask for a password.)
        let half = matches!(&m.content, Content::Cannot(why) if ![crate::docread::LOCKED, crate::listing::NAMES].contains(&why.as_str()));
        let written = if half { crate::progress::writes(&self.path) } else { None };
        if let Some(does) = written {
            m = cannot(format!("{COPIED}{does}, náhled bude k dispozici potom."));
        }
        if !m.note.is_empty() {
            self.note = m.note;
        }
        (self.bmp, self.rereads) = (None, false);
        let failed = m.content.failed();
        if let Some(n) = failed {
            let last = written.is_some() || matches!(&m.content, Content::Cannot(why) if [BUSY, GONE, NO_DRIVE, crate::links::SERVER].contains(&why.as_str()));
            if last {
                self.left.clear();
            }
            if last || Some(n) > self.why.failed() {
                self.why = m.content;
            }
            (self.pages, self.player) = (None, None);
            self.content = Content::Loading;
            return true;
        }
        self.content = m.content;
        if let Content::Flow(doc) = &mut self.content {
            self.flow.set(std::mem::take(doc));
        }
        false
    }

    fn job(&self, way: Way) -> Option<Job> {
        let (id, generation, path, entry) = (self.id, self.generation, self.path.clone(), self.entry.clone()?);
        Some(Job { id, generation, path, entry, max_px: self.max_px, hidden: self.hidden, newest: self.newest.clone(), docs: self.docs.clone(), way })
    }

    fn begin(&mut self, way: Way) -> Made {
        let Some(job) = self.job(way) else { return Content::Icon.into() };
        let offscreen = crate::win::hub().is_invalid();
        match way {
            // The pane leaves pictures to the thumbnail above the facts.
            Way::Picture if job.in_pane() && !self.bare => Content::Icon.into(),
            Way::Player => {
                // The pane never plays by itself.
                if !job.in_pane() || offscreen && crate::player::faked().is_some() {
                    self.play(Duration::from_millis(if self.moved { 250 } else { 0 }));
                }
                if let Some(why) = self.player.as_mut().filter(|_| offscreen).and_then(Player::fake) {
                    return cannot(why);
                }
                Content::Media.into()
            }
            Way::Pdf => {
                let (pages, first) = Pages::open(job, offscreen);
                self.pages = Some(pages);
                first.and_then(Step::made).unwrap_or(Content::Loading.into())
            }
            Way::Handler => self.ask_handler(&job, offscreen).into(),
            // Its thumbnail says more than its source.
            Way::Text if job.entry.ext().eq_ignore_ascii_case("svg") && handler_for("svg", THUMBNAIL_KEY).is_some() => Content::Icon.into(),
            // Offscreen renders show the final state.
            _ if offscreen => read(&job),
            _ => {
                queue(job);
                Content::Loading.into()
            }
        }
    }

    fn ask_handler(&mut self, j: &Job, offscreen: bool) -> Content {
        let ext = j.entry.ext().to_ascii_lowercase();
        if STUCK_TYPES.lock().unwrap().contains(&ext) {
            return Content::Stuck;
        }
        // A foreign window cannot be part of a PNG.
        let Some(clsid) = handler_for(&ext, HANDLER_KEY).filter(|_| !offscreen) else { return Content::Icon };
        let composed = self.composed;
        let h = self.host.get_or_insert_with(|| Host::new(composed));
        let stop = Arc::new(AtomicBool::new(false));
        let (s, state) = (stop.clone(), h.shared.clone());
        let free = move || {
            s.store(true, SeqCst);
            state.wake();
        };
        let Some(held) = hold(&j.path, Some(Box::new(free))) else { return Content::Cannot(BUSY.into()) };
        let c = |v: f32| (v * 255.0).round() as u32;
        h.shared.ground.store(c(self.ground.r) | c(self.ground.g) << 8 | c(self.ground.b) << 16, SeqCst);
        h.send(j.generation, Cmd::Show(Show { _held: held, stop, id: j.id, generation: j.generation, clsid, ext, path: j.path.clone(), size: (self.place.right - self.place.left, self.place.bottom - self.place.top) }));
        crate::win::watch_pools();
        Content::Loading
    }

    fn accept(&mut self, a: Arrived) {
        if a.generation != self.generation {
            return;
        }
        let step = match a.what {
            What::Made(m) => return self.made(m),
            What::Page(a) => self.pages.as_mut().map(|p| p.accept(a)),
            What::Player(e) => self.player.as_mut().map(|p| p.accept(e)),
            What::Gone(_) | What::Back(_) | What::Changed(_) | What::Over | What::Plain | What::Loudness => None,
        };
        if matches!(step, Some(Step::Last(_))) {
            self.left.clear();
        }
        if let Some(m) = step.and_then(Step::made) {
            self.made(m);
        }
    }

    fn made(&mut self, m: Made) {
        if self.came(m) {
            self.next();
            // The operation may be over by now, and its `back` came before this refusal.
            if self.why() == Some(BUSY) && !hold::away(&self.path) {
                self.back(true);
            }
        }
        self.seat();
    }

    /// What an operation says of its files, to every preview. True: it was about this one's.
    fn hears(&mut self, what: &What) -> bool {
        match what {
            What::Gone(paths) => hold::part_of(&self.path, |k| paths.get(k)).is_some() && self.gone(),
            What::Back(paths) => hold::part_of(&self.path, |k| paths.get(k)).is_some_and(|&there| self.back(there)),
            What::Changed(paths) => paths.contains(&self.path) && self.anew(),
            _ => false,
        }
    }

    /// An operation needs its file, open for this preview or about to be. False: it is not.
    fn gone(&mut self) -> bool {
        let open = matches!(self.content, Content::Loading | Content::Handler) || self.pages.is_some() || self.player.is_some();
        if open {
            self.reset();
            self.content = Content::Cannot(BUSY.into());
        } else if self.rereads {
            // Its answer does not count any more: `back` has it read once more.
            self.renew();
        }
        open
    }

    /// The operation is done. A renamed one is `there` under another name, which the list brings.
    /// One that was gone may be there again after a later one, by undo.
    fn back(&mut self, there: bool) -> bool {
        let was = self.why() == Some(BUSY) || self.rereads || there && self.missing.is_some();
        if was {
            self.reset();
            if there {
                self.start();
            } else {
                self.lost();
            }
        }
        was
    }

    /// There is no such file any more.
    pub fn lost(&mut self) {
        self.reset();
        self.content = Content::Cannot(GONE.into());
        self.missing = Some(hold::missing(&self.path));
    }

    /// The file is another one now, whatever its row says. A picture stays until the new one is there.
    pub fn anew(&mut self) -> bool {
        let old = self.image().is_some().then(|| (std::mem::replace(&mut self.content, Content::Nothing), self.bmp.take()));
        self.reset();
        self.start();
        if let (Some(old), Content::Loading) = (old, &self.content) {
            (self.content, self.bmp) = old;
            self.rereads = true;
        }
        true
    }

    /// Something else is about to be shown: worth a moment, instead of blinking.
    pub fn waits(&self) -> bool {
        matches!(self.content, Content::Loading) || matches!(self.why(), Some(BUSY | GONE))
    }

    /// The file is only being read again, or an operation has it: its parts come back.
    pub fn returns(&self) -> bool {
        matches!(self.content, Content::Loading) || self.why() == Some(BUSY)
    }

    /// Why nothing of the file is shown; None when it is, or when there is just no preview for it.
    pub fn why(&self) -> Option<&str> {
        match &self.content {
            Content::Internet => Some(INTERNET),
            Content::Stuck => Some(STUCK),
            Content::Cannot(why) => Some(why),
            _ => None,
        }
    }

    /// What stands before the kind and the size: „strana 3 z 12“, „4 složky, 120 souborů“.
    pub fn status(&self) -> String {
        self.flow.page_now().filter(|_| matches!(self.content, Content::Flow(_))).map_or_else(|| self.note.clone(), |(n, of)| format!("strana {n} z {of}"))
    }

    pub fn cover(&mut self, on: bool) {
        if self.covered != on {
            self.covered = on;
            if let Some(p) = &mut self.player {
                p.cover(on);
            }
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
        if let Some(p) = &mut self.player {
            p.put(r);
        }
        self.seat();
    }

    /// Its reader has said nothing for too long, and that comes as its answer. The drive is asked first,
    /// for it may be the one that does not answer ([`Preview::came`]).
    fn silence(&self) {
        let (id, generation, path) = (self.id, self.generation, self.path.clone());
        std::thread::spawn(move || {
            fsys::ask_drive(&path);
            post(id, generation, What::Made(Content::Stuck.into()));
        });
    }

    /// Gives up a handler that takes too long. True while there is something to watch.
    fn tick(&mut self) -> bool {
        let Some(h) = &self.host else { return false };
        // Its thread gave up a handler that hung with its file on show, and ended.
        if h.shared.left.load(SeqCst) {
            self.host = None;
            if self.way == Some(Way::Handler) && matches!(self.content, Content::Loading) {
                self.again();
            }
            return true;
        }
        let Some((since, ext)) = h.shared.busy.lock().unwrap().clone() else { return matches!(self.content, Content::Loading) };
        if since.elapsed() < HANDLER_LIMIT {
            return true;
        }
        give_up_type(&ext);
        self.host = None;
        if self.way == Some(Way::Handler) && matches!(self.content, Content::Loading | Content::Handler) {
            // Its own type, or one that waited behind it.
            self.again();
        }
        true
    }

    /// Asks the handler anew, with another host.
    fn again(&mut self) {
        self.left.push(Way::Handler);
        self.content = Content::Loading;
        self.next();
    }

    /// Draws text or a picture into `area`. False when there is nothing of that kind to draw.
    pub fn draw(&mut self, c: &mut Canvas, t: &Theme, area: Rect, pad: (f32, f32)) -> bool {
        self.picture = area;
        match &self.content {
            Content::Image(p) => {
                if self.bmp.is_none() {
                    self.bmp = c.bitmap_from_bgra(p.w, p.h, &p.data);
                }
                if let Some(b) = &self.bmp {
                    c.bitmap(b, self.fitted(area, pad, c.scale), 1.0);
                }
                true
            }
            Content::Flow(_) => {
                c.push_clip(area);
                let pages = &mut self.pages;
                self.flow.draw(c, t, area, pad, &mut |c, n, r| {
                    if let Some(p) = pages {
                        p.page(c, t, n, r, area);
                    } else {
                        // Only the pages of `FM_FAKE_DOC` have nobody to draw them.
                        c.fill(r, crate::theme::rgb(0xFFFFFF));
                        c.round_stroke(r, 0.0, t.edge, 0.0);
                    }
                });
                c.pop_clip();
                if let Some(p) = pages {
                    p.ask(self.flow.shown());
                }
                true
            }
            Content::Media => self.player.as_ref().is_some_and(|p| p.picture(c, t, area)),
            _ => false,
        }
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

    /// The player's controls. `on`: under the pointer, and with the keyboard.
    pub fn draw_strip(&mut self, c: &mut Canvas, t: &Theme, strip: Rect, on: (Option<Part>, Option<Part>)) {
        if let Some(p) = &mut self.player {
            p.draw(c, t, self.picture, strip, on.0, on.1);
        }
    }

    /// The second line of the card: title and artist, or what does not work.
    pub fn says(&self) -> Option<String> {
        self.player.as_ref()?.says()
    }

    /// The target the bitmap was made for is gone.
    pub fn forget_bitmap(&mut self) {
        self.bmp = None;
        self.flow.forget();
        if let Some(p) = &mut self.pages {
            p.forget_bitmap();
        }
    }

    /// For `--dev-keys`.
    pub fn state(&self) -> &str {
        match &self.content {
            Content::Nothing => "nothing",
            Content::Loading => "loading",
            Content::Image(_) => "image",
            Content::Flow(_) => "text",
            Content::Handler => "handler",
            Content::Icon => "icon",
            Content::Cloud => "cloud",
            Content::Stuck => "stuck",
            Content::Internet => "internet",
            Content::Media => "media",
            Content::Cannot(why) => why,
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

struct Show {
    /// Goes with it, once it was unloaded or passed over.
    _held: Hold,
    /// An operation needs the file.
    stop: Arc<AtomicBool>,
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

impl HostState {
    /// Has the thread look at what is asked of it. Without a window yet, it looks into the channel
    /// once it has made it.
    fn wake(&self) {
        let h = HWND(self.hwnd.load(SeqCst) as *mut c_void);
        if !h.is_invalid() {
            unsafe {
                let _ = PostMessageW(Some(h), WM_NULL, WPARAM(0), LPARAM(0));
            }
        }
    }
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
        self.shared.wake();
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
                if s.wanted.load(SeqCst) != j.generation || j.stop.load(SeqCst) {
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
            if shown.as_ref().is_some_and(|s| s.1.stop.load(SeqCst)) {
                shown = finish(s, shown);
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
    let (w, mut zone) = (fsys::wide_os(path), 0);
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
        let w = fsys::wide_os(path);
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
    pub entry: Entry,
    /// Largest side of a decoded picture; 0 in the pane.
    pub max_px: u32,
    /// The user has hidden items shown.
    pub hidden: bool,
    /// The preview's newest generation.
    newest: Arc<AtomicU64>,
    pub docs: Arc<crate::docread::Desk>,
    pub way: Way,
}

impl Job {
    /// Whether anybody still waits for it. The readers are two threads for all windows: whatever
    /// can take longer than 100 ms asks now and then, and ends when not.
    pub fn wanted(&self) -> bool {
        self.newest.load(SeqCst) == self.generation
    }

    /// The preview itself is gone.
    pub fn over(&self) -> bool {
        self.newest.load(SeqCst) == u64::MAX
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
    static READERS: RefCell<Option<Pool<Job, Made>>> = const { RefCell::new(None) };
}

fn queue(job: Job) {
    READERS.with(|r| {
        let mut r = r.borrow_mut();
        let p = r.get_or_insert_with(|| {
            Pool::new(2, |j: &Job| j.path.as_path(), read, |j, made| post(j.id, j.generation, What::Made(made)))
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
    send(Arrived { id, generation, what });
}

fn send(a: Arrived) {
    let a = Box::into_raw(Box::new(a));
    unsafe {
        if PostMessageW(Some(HWND(HUB.load(SeqCst) as *mut c_void)), WM_APP_PREVIEW, WPARAM(0), LPARAM(a as isize)).is_err() {
            drop(Box::from_raw(a));
        }
    }
}

/// fm has turned these pictures. Their rows may still have the old times, where nothing watches them
/// (results of a search), so whoever shows one of them reads it once more.
pub fn changed(paths: &HashSet<&Path>) {
    if !paths.is_empty() {
        send(Arrived { id: 0, generation: 0, what: What::Changed(paths.iter().map(|p| p.to_path_buf()).collect()) });
    }
}

/// A copy or a move is over: what waited for it is whole now.
pub fn written() {
    send(Arrived { id: 0, generation: 0, what: What::Over });
}

fn read(j: &Job) -> Made {
    safely(|| read_one(j))
}

/// A reader that panics has an answer too: the preview would wait for ever.
fn safely(read: impl FnOnce() -> Made) -> Made {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(read)).unwrap_or_else(|_| cannot(FAILED))
}

fn read_one(j: &Job) -> Made {
    if fsys::hung(&j.path) {
        return cannot(NO_DRIVE);
    }
    if j.way == Way::Link {
        return crate::links::barred(&j.path).map_or(Content::Icon.into(), cannot);
    }
    // Not `wanted` any more, unless the preview asked for something else meanwhile.
    let (newest, mine) = (j.newest.clone(), j.generation);
    let stop = move || {
        let _ = newest.compare_exchange(mine, u64::MAX, SeqCst, SeqCst);
    };
    let Some(_held) = hold(&j.path, Some(Box::new(stop))) else { return cannot(BUSY) };
    crate::pool::maybe_fake_stuck(&j.path);
    if j.entry.size == 0 && !j.entry.is_dir && std::fs::metadata(&j.path).is_ok_and(|m| m.is_file() && m.len() == 0) {
        return cannot(EMPTY);
    }
    let m = match j.way {
        Way::Folder => crate::listing::folder(j),
        Way::Archive => crate::listing::archive(j),
        Way::Office | Way::Filter => crate::docread::read(j),
        Way::Drawing => crate::docread::drawing(j),
        Way::Text => read_text(j),
        Way::Picture => match std::fs::File::open(&j.path) {
            Err(e) => unread(&e),
            // (The time first: who saves over it while it is read has made another file.)
            Ok(f) => match (f.metadata().and_then(|m| Ok((m.len(), m.modified()?))).ok(), decode(&j.path, j.max_px)) {
                (_, None) => cannot(BAD_PICTURE),
                // Only asked whether it can be read.
                (_, Some(_)) if j.in_pane() => Content::Icon.into(),
                (was, Some(p)) => Content::Image(Picture { was, ..p }).into(),
            },
        },
        Way::Link | Way::Player | Way::Pdf | Way::Handler => Content::Icon.into(),
    };
    // Whoever still waits hears whose fault it is.
    if matches!(m.content, Content::Stuck) && j.wanted() {
        fsys::ask_drive(&j.path);
    }
    // Undo may bring it back.
    let gone = m.content.failed().is_some() && !fsys::hung(&j.path) && std::fs::symlink_metadata(&j.path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    if gone { cannot(GONE) } else { m }
}

pub fn cannot(why: impl Into<String>) -> Made {
    Content::Cannot(why.into()).into()
}

/// The file could not be read at all.
pub fn unread(e: &std::io::Error) -> Made {
    // The reasons speak of an item, „položka“.
    cannot(format!("Soubor nelze přečíst: {}.", crate::app::io_reason(e).replace("používá ji", "používá ho")))
}

/// The same as a sentence, for those who read in another process (pdf.rs, player.rs). Whose fault it
/// is gets decided here: the file is not damaged when its drive or another program is in the way.
pub fn reason(path: &Path, e: &std::io::Error) -> String {
    match unread(e).content {
        _ if fsys::hung(path) => NO_DRIVE.into(),
        _ if e.kind() == std::io::ErrorKind::NotFound => GONE.into(),
        Content::Cannot(why) => why,
        _ => String::new(),
    }
}

/// Nothing came for too long: `why`, unless the drive does not answer.
pub fn silent(path: &Path, why: &'static str) -> &'static str {
    if fsys::hung(path) { NO_DRIVE } else { why }
}

/// WM_APP_PREVIEW in the hub: to the preview it is for.
pub fn arrived(l: LPARAM) {
    let a = *unsafe { Box::from_raw(l.0 as *mut Arrived) };
    match &a.what {
        What::Gone(_) | What::Back(_) | What::Changed(_) => return each(|p| p.hears(&a.what)),
        What::Over => return each(|p| p.why().is_some_and(|w| w.starts_with(COPIED)) && p.anew()),
        What::Plain => return each(Preview::reread),
        What::Loudness => return crate::player::save_loudness(),
        _ => {}
    }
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
            p.silence();
        }
        if p.pages.take_if(|g| g.stuck()).is_some() {
            p.silence();
        }
        let drawing = p.pages.as_ref().is_some_and(Pages::at_work);
        busy |= drawing || p.pages.as_ref().is_some_and(Pages::waits);
        busy |= p.tick();
        busy |= p.player.as_mut().is_some_and(Player::tick);
        busy |= p.docs.rest(matches!(p.way, Some(Way::Office | Way::Filter)));
        drawing || was != std::mem::discriminant(&p.content)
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
        // Debug builds: `FM_FAKE_DOC` puts one of each kind of piece in place of any text,
        // `FM_FAKE_DOC=pages` some pages.
        #[cfg(debug_assertions)]
        Ok(Some(_)) if std::env::var_os("FM_FAKE_DOC").is_some() => match std::env::var("FM_FAKE_DOC").as_deref() {
            Ok("pages") => Content::Flow(Doc { pieces: vec![Piece::Page(794.0, 1123.0); 12], ..Default::default() }).into(),
            _ => Content::Flow(crate::flow::sample()).into(),
        },
        Ok(Some((text, whole))) => {
            let mut doc = set_text(&j.entry.ext().to_ascii_lowercase(), &text);
            if let Some(size) = whole {
                doc.pieces.push(Piece::Text(Para::new(Look::Note, format!("Zobrazeno prvních {} z {}.", short_size(size.0), short_size(size.1)))));
            }
            Content::Flow(doc).into()
        }
        // („ts“ may be a video, and that comes next.)
        Ok(None) if is_text(&j.entry.ext().to_ascii_lowercase()) && !j.entry.ext().eq_ignore_ascii_case("ts") => cannot(NO_TEXT),
        Ok(None) => Content::Icon.into(),
        Err(e) => unread(&e),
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
    if !controls::plain_text()
        && controls::is_markdown(ext)
        && text.len() <= MARKDOWN
        && let Some(doc) = crate::markdown::read(text)
    {
        return doc;
    }
    let lang = if text.len() <= COLOURED { ext } else { "" };
    Doc { pieces: crate::highlight::pieces(Look::Mono, lang, text), ..Default::default() }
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
        // Only a multibyte sequence cut off by the size limit: still UTF-8. (Without another one before it
        // rather a word that ends in an ANSI letter.)
        Err(e) if e.error_len().is_none() && !b[..e.valid_up_to()].is_ascii() => Some(String::from_utf8_lossy(b).into_owned()),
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
    decode(path, max).map(|p| (p.w, p.h, p.data))
}

fn decode(path: &Path, max: u32) -> Option<Picture> {
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let w = fsys::wide_os(path);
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
            // It asks for the rows of its source again and again: a photo of 12 megapixels took minutes.
            let kept = wic.CreateBitmapFromSource(&src, WICBitmapCacheOnLoad).ok()?;
            let rot = wic.CreateBitmapFlipRotator().ok()?;
            rot.Initialize(&kept, t).ok()?;
            src = rot.cast().ok()?;
        }
        let conv = wic.CreateFormatConverter().ok()?;
        conv.Initialize(&src, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let (mut ow, mut oh) = (0, 0);
        conv.GetSize(&mut ow, &mut oh).ok()?;
        let mut data = vec![0u8; (ow * oh * 4) as usize];
        conv.CopyPixels(std::ptr::null(), ow * 4, &mut data).ok()?;
        let lies = orientation.is_some_and(|t| t.0 & WICBitmapTransformRotate90.0 != 0);
        Some(Picture { w: ow, h: oh, data, full: if lies { (fh, fw) } else { (fw, fh) }, ..Default::default() })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A file to play, that is not there.
    pub fn to_play(name: &str, pane: bool) -> Job {
        Job { max_px: if pane { 0 } else { 2560 }, way: Way::Player, ..job(Path::new(r"Q:\").join(name)) }
    }

    pub fn job(path: PathBuf) -> Job {
        let entry = crate::app::tests::test_entry(&path.file_name().unwrap().to_string_lossy());
        Job { id: 1, generation: 1, path, entry, max_px: 2560, hidden: false, newest: Arc::new(AtomicU64::new(1)), docs: Default::default(), way: Way::Text }
    }

    /// What the same preview shows after `j`; None: it is closed.
    pub fn next_job(j: &Job, path: Option<PathBuf>) -> Job {
        let generation = if path.is_some() { j.generation + 1 } else { u64::MAX };
        j.newest.store(generation, SeqCst);
        Job { generation, path: path.unwrap_or_default(), ..j.clone() }
    }

    fn pieces(m: Made) -> Vec<(Look, String)> {
        let Content::Flow(d) = m.content else { panic!("not a text") };
        d.pieces.into_iter().map(|p| if let Piece::Text(p) = p { (p.look, p.text) } else { panic!() }).collect()
    }

    /// Without an answer the preview would say that it is reading for ever.
    #[test]
    fn a_reader_that_panics_has_an_answer() {
        assert!(matches!(safely(|| panic!("for a test")).content, Content::Cannot(why) if why == FAILED));
        assert!(matches!(safely(|| cannot(BUSY)).content, Content::Cannot(why) if why == BUSY));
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

    fn entry(name: &str, size: u64) -> Entry {
        Entry { size, ..crate::app::tests::test_entry(name) }
    }

    #[test]
    fn every_type_has_its_ways() {
        use Way::*;
        let w = |n: &str| ways(&entry(n, 100_000));
        let table: &[(&[Way], &str)] = &[
            (&[Picture], "a.jpg a.HEIC a.webp a.ico"),
            (&[Player], "a.mp3 a.flac a.mp4 a.MKV a.mov a.wav"),
            (&[Text, Player], "a.ts"),
            (&[Archive], "a.zip a.7z a.rar a.tar a.gz a.tgz a.bz2 a.tbz a.tbz2 a.xz a.txz a.zst a.cab a.jar a.war a.apk a.aab a.nupkg a.whl"),
            (&[Text], "a.txt a.md a.rs a.HTML a.json a.diff a.patch a.lock"),
            (&[Pdf, Handler], "a.pdf"),
            (&[Handler, Office], "a.docx a.docm a.dotx a.xlsx a.xlsm a.pptx a.pptm a.ppsx a.odt a.ods a.odp"),
            (&[Handler, Filter], "a.doc a.dot a.xls a.ppt a.pps a.rtf"),
            (&[Handler, Drawing, Text], "a.svg A.SVG"),
            (&[Handler], "a.exe a.msg a.m3u a.m3u8 a.pls a.mid a.midi a.iso"),
            (&[], "Makefile .gitignore"),
        ];
        for (want, names) in table {
            for n in names.split(' ') {
                assert_eq!(w(n), *want, "{n}");
            }
        }
        // Without an extension: a small one may be text.
        assert_eq!(ways(&entry("Makefile", 65_535)), [Text]);
        let dir = Entry { is_dir: true, attrs: 0x10, ..entry("Složka.zip", 0) };
        assert_eq!(ways(&dir), [Folder]);
        let online = Entry { attrs: fm_fs::attrs::RECALL_ON_DATA_ACCESS, ..entry("a.txt", 9) };
        assert!(ways(&online).is_empty());
        assert!(reads(&entry("a.pdf", 1)) && reads(&entry("a.docx", 1)) && !reads(&entry("a.png", 1)));
    }

    /// A preview as Quick Look has it, without a window: readers answer at once.
    fn quick(name: &str, size: u64) -> Preview {
        let mut p = Preview::new(HWND::default(), false, 2560);
        p.path = PathBuf::from(name);
        p.entry = Some(entry(name, size));
        p
    }

    #[test]
    fn a_way_that_fails_gives_the_next_its_turn() {
        let mut p = quick("a.docx", 9);
        p.left = vec![Way::Handler, Way::Handler, Way::Handler, Way::Handler];
        // The best reason wins: fm's own over the internet, that over a handler that hung.
        for c in [Content::Icon, Content::Stuck, Content::Internet, Content::Cannot("První.".into()), Content::Cannot("Druhý.".into()), Content::Stuck] {
            assert!(p.came(c.into()));
            assert!(matches!(p.content, Content::Loading), "still waiting");
        }
        let was = p.generation;
        p.next();
        assert_eq!((p.why(), p.left.len(), p.way), (Some("První."), 0, None));
        assert!(p.generation >= was + 4, "each way has a generation of its own");
        // An answer of a way given up changes nothing.
        p.accept(Arrived { id: p.id, generation: was, what: What::Made(Content::Flow(Doc::default()).into()) });
        assert_eq!(p.why(), Some("První."));
        for (c, said) in [(Content::Icon, None), (Content::Stuck, Some(STUCK)), (Content::Internet, Some(INTERNET))] {
            let mut p = quick("a.docx", 9);
            p.made(c.into());
            assert_eq!(p.why(), said);
        }
        // A type whose handler hung is not given to it again; what comes after it still is.
        give_up_type("fmhung");
        let mut p = quick("a.fmhung", 9);
        p.start();
        assert_eq!(p.why(), Some(STUCK));
        // The pages find no file: no handler is asked for it, undo may bring it back.
        let mut p = quick("není tu.pdf", 9);
        p.start();
        assert!(p.pages.is_none() && p.why() == Some(GONE) && p.missing.is_some());
        // An empty file is known from the list, a link to one is not.
        for (attrs, why) in [(0x20, EMPTY), (0x420 | crate::overlay::LINK, GONE)] {
            let mut p = quick("není tu.pdf", 0);
            p.entry.as_mut().unwrap().attrs = attrs;
            p.start();
            assert_eq!(p.why(), Some(why));
        }
        // Only the password would help: the handler does not get its turn.
        (p.left, p.pages) = (vec![Way::Handler], Some(Pages::open(job("není tu.pdf".into()), true).0));
        p.accept(Arrived { id: p.id, generation: p.generation, what: What::Page(crate::pdf::Answer::locked()) });
        assert!(p.left.is_empty() && p.why().is_some_and(|w| w.contains("heslem")));
    }

    /// The reading of a document may go on for a while when it is only passed over.
    #[test]
    fn a_drive_that_is_removed_ends_what_is_read_from_it() {
        let mut p = Preview::new(HWND::default(), false, 2560);
        (p.path, p.entry) = (PathBuf::from(r"Q:\a.docx"), Some(entry("a.docx", 9)));
        p.renew();
        let j = p.job(Way::Office).unwrap();
        p.leave("R:\\");
        assert!(j.wanted());
        p.leave("Q:\\");
        assert!(j.over() && p.job(Way::Office).is_none());
        // What is shown after that is read again.
        (p.path, p.entry) = (PathBuf::from(r"R:\a.docx"), Some(entry("a.docx", 9)));
        p.renew();
        assert!(p.job(Way::Office).unwrap().wanted() && !j.over());
    }

    #[test]
    fn a_preview_steps_back_for_an_operation_and_returns() {
        let d = std::env::temp_dir().join(format!("fm-busy-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("a.txt");
        std::fs::write(&f, "text").unwrap();
        let mut p = Preview::new(HWND::default(), false, 2560);
        let mut e = entry("a.txt", 4);
        p.show(&f, &e);
        assert!(!p.gone() && p.state() == "text", "read already: nothing to give back");
        // Asked for while it is away.
        let away = let_go([&*d]);
        e.modified += 1;
        p.show(&f, &e);
        assert!(p.why() == Some(BUSY) && p.waits());
        assert!(matches!(read(&p.job(Way::Text).unwrap()).content, Content::Cannot(w) if w == BUSY));
        drop(away);
        assert!(p.back(true) && p.state() == "text" && !p.back(true));
        // On its way when the operation came: what it brings later does not count.
        p.content = Content::Loading;
        let was = p.generation;
        assert!(p.gone() && p.why() == Some(BUSY));
        p.accept(Arrived { id: p.id, generation: was, what: What::Made(Content::Flow(Doc::default()).into()) });
        assert_eq!(p.why(), Some(BUSY));
        assert!(p.back(false) && p.why() == Some(GONE) && p.waits());
        // A refusal in the middle of the ways ends them, and counts more than a reason before it.
        let mut p = quick("a.docx", 9);
        (p.why, p.left) = (Content::Cannot("Jiný.".into()), vec![Way::Office]);
        let _away = let_go([&*p.path]);
        p.made(cannot(BUSY));
        assert_eq!(p.why(), Some(BUSY));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The file of the picture on show is being read again, until [`Preview::anew`].
    pub fn reads_again(p: &mut Preview) {
        p.rereads = true;
    }

    /// Gives `p` what operations have to say once they are done (there is no hub: it waits in this
    /// thread's queue).
    pub fn told(p: &mut Preview) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW};
        let (mut m, mut any) = (MSG::default(), false);
        while unsafe { PeekMessageW(&mut m, None, WM_APP_PREVIEW, WM_APP_PREVIEW, PM_REMOVE) }.as_bool() {
            let a = *unsafe { Box::from_raw(m.lParam.0 as *mut Arrived) };
            any |= !matches!(a.what, What::Gone(_)) && p.hears(&a.what);
        }
        any
    }

    /// The same through the door the hub uses, to every preview there is.
    pub fn deliver() {
        use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW};
        let mut m = MSG::default();
        while unsafe { PeekMessageW(&mut m, None, WM_APP_PREVIEW, WM_APP_PREVIEW, PM_REMOVE) }.as_bool() {
            arrived(m.lParam);
        }
    }

    #[test]
    fn a_preview_is_not_left_behind_by_an_operation() {
        let d = std::env::temp_dir().join(format!("fm-left-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (f, g) = (d.join("a.txt"), d.join("b.txt"));
        std::fs::write(&f, "text").unwrap();
        let mut p = Preview::new(HWND::default(), false, 2560);
        let mut e = entry("a.txt", 4);
        p.show(&f, &e);
        // The reader is refused, but its answer comes only after the news that the file is free.
        p.content = Content::Loading;
        let away = let_go([&*f]);
        let refused = read(&p.job(Way::Text).unwrap());
        drop(away);
        assert!(!told(&mut p) && matches!(&refused.content, Content::Cannot(w) if w == BUSY));
        p.accept(Arrived { id: p.id, generation: p.generation, what: What::Made(refused) });
        assert_eq!((p.why(), p.state()), (None, "text"));
        // Moved away, and later brought back by undo: nothing else was looked at meanwhile.
        let away = let_go([&*f]);
        e.modified += 1;
        p.show(&f, &e);
        std::fs::rename(&f, &g).unwrap();
        drop(away);
        assert!(told(&mut p) && p.why() == Some(GONE));
        drop(let_go([&*d.join("c.txt")]));
        assert!(!told(&mut p) && p.why() == Some(GONE), "another operation");
        let away = let_go([&*g]);
        std::fs::rename(&g, &f).unwrap();
        drop(away);
        assert!(told(&mut p));
        assert_eq!((p.why(), p.state()), (None, "text"));
        drop(let_go([&*g]));
        assert!(!told(&mut p));
        // Both at once: the news that it was moved away comes before the reader's refusal.
        p.content = Content::Loading;
        let away = let_go([&*f]);
        let refused = read(&p.job(Way::Text).unwrap());
        std::fs::rename(&f, &g).unwrap();
        drop(away);
        assert!(!told(&mut p));
        p.accept(Arrived { id: p.id, generation: p.generation, what: What::Made(refused) });
        assert_eq!(p.why(), Some(GONE));
        let away = let_go([&*g]);
        std::fs::rename(&g, &f).unwrap();
        drop(away);
        assert!(told(&mut p));
        assert_eq!((p.why(), p.state()), (None, "text"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The file is on the drive its folder leads to, and that one waits for it.
    #[test]
    fn a_drive_that_is_removed_gets_back_what_was_read_through_a_link() {
        let d = crate::links::tests::Dir::new("away");
        let link = d.0.join("jinam");
        crate::links::tests::junction(&link, r"N:\nic");
        assert!(crate::links::leaves(&link));
        let file = link.join("a.mp3");
        let held = hold(&file, None).unwrap();
        let mut p = quick("a.mp3", 9);
        p.path = file;
        assert!(!released(r"N:\", Duration::ZERO) && released(r"M:\", Duration::ZERO));
        drop(held);
        assert!(released(r"N:\", Duration::ZERO));
        p.leave(r"M:\");
        assert!(p.entry.is_some());
        p.leave(r"N:\");
        assert!(p.entry.is_none());
    }

    /// As a file looks that OneDrive has only online.
    pub fn offline(p: &Path) {
        use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_OFFLINE, SetFileAttributesW};
        unsafe { SetFileAttributesW(&windows::core::HSTRING::from(p.as_os_str()), FILE_ATTRIBUTE_OFFLINE).unwrap() };
    }

    /// Whoever reads a file, the same thing in its way is said in the same words.
    #[test]
    fn one_reason_has_one_sentence() {
        use std::os::windows::fs::OpenOptionsExt;
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let d = crate::links::tests::Dir::new("why");
        let readers = ["a.docx", "a.doc", "a.zip", "a.pdf", "a.txt", "a.png"];
        let shown = |dir: &Path, name: &str| {
            let mut p = Preview::new(HWND::default(), false, 2560);
            p.show(&dir.join(name), &Entry { attrs: 0x20, ..entry(name, 5) });
            p.why().unwrap_or(p.state()).to_string()
        };
        let all = |dir: &Path| readers.map(|n| shown(dir, n));
        assert_eq!(all(&d.0), readers.map(|_| GONE));
        // (The .doc begins as one: what does not is a web page with a wrong name, for all fm knows.)
        readers.iter().for_each(|n| std::fs::write(d.0.join(n), if *n == "a.doc" { b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1nic" } else { &b"nic z toho"[..] }).unwrap());
        assert_eq!(all(&d.0), ["Dokument nelze přečíst. Může být poškozený.", "Dokument nelze přečíst. Může být poškozený.", "Archiv nelze přečíst. Může být poškozený.", "Dokument nelze přečíst. Může být poškozený.", "text", BAD_PICTURE]);
        let held = readers.map(|n| std::fs::OpenOptions::new().read(true).share_mode(0).open(d.0.join(n)).unwrap());
        assert_eq!(all(&d.0), readers.map(|_| "Soubor nelze přečíst: používá ho jiný program."));
        drop(held);
        // Moved to the cloud since it was listed.
        for n in ["a.docx", "a.doc", "a.zip", "a.pdf"] {
            offline(&d.0.join(n));
            assert_eq!(shown(&d.0, n), "cloud", "{n}");
        }
        // Its drive went silent: the same, whether that was known or a reader found out. No other way
        // is tried, a handler of the type would only hang too.
        fsys::pretend_dead(r"P:\");
        assert_eq!(all(Path::new(r"P:\")), readers.map(|_| NO_DRIVE));
        for c in [Content::Icon, Content::Stuck, Content::Internet, Content::Cannot("Něco jiného.".into())] {
            let mut p = quick("a.docx", 5);
            (p.path, p.left) = (r"P:\a.docx".into(), vec![Way::Handler]);
            p.made(c.into());
            assert_eq!((p.why(), p.left.len()), (Some(NO_DRIVE), 0));
        }
    }

    #[test]
    fn what_cannot_be_read_says_why() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let d = std::env::temp_dir().join(format!("fm-why-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let why = |name: &str, size: u64| {
            let mut p = Preview::new(HWND::default(), false, 2560);
            p.show(&d.join(name), &Entry { attrs: 0x20, ..entry(name, size) });
            (p.why().map(str::to_string), p.state().to_string())
        };
        assert_eq!(why("nic.txt", 0).0.unwrap(), "Soubor je prázdný.");
        assert_eq!(why("neni.txt", 5).0.unwrap(), GONE);
        // A row that is only a path (its drive does not answer the list yet) says nothing of a size.
        let bare = |name: &str, text: &str| {
            std::fs::write(d.join(name), text).unwrap();
            let mut p = Preview::new(HWND::default(), false, 2560);
            p.show(&d.join(name), &Entry { full: Some(d.join(name)), ..entry(name, 0) });
            p.state().to_string()
        };
        assert_eq!((bare("cesta.txt", "text"), bare("cesta2.txt", "")), ("text".into(), "Soubor je prázdný.".into()));
        assert_eq!(why("neni.png", 5).0.unwrap(), GONE);
        std::fs::write(d.join("zlom.png"), "toto není obrázek").unwrap();
        assert_eq!(why("zlom.png", 5).0.unwrap(), BAD_PICTURE);
        use std::os::windows::fs::OpenOptionsExt;
        let f = d.join("zamcen.txt");
        std::fs::write(&f, "text").unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&f).unwrap();
        assert_eq!(why("zamcen.txt", 4).0.unwrap(), "Soubor nelze přečíst: používá ho jiný program.");
        drop(held);
        assert_eq!(why("zamcen.txt", 4), (None, "text".into()));
        // The type can be shown, only not what is in this file; the other kind of file with this ending
        // is a video. Without an ending nobody has said that it is a text.
        std::fs::write(d.join("data.log"), [0x47, 0, 0, 1]).unwrap();
        std::fs::write(d.join("popis.md"), [0x47, 0, 0, 1]).unwrap();
        std::fs::write(d.join("film.ts"), [0x47, 0, 0, 1]).unwrap();
        std::fs::write(d.join("data"), [0x47, 0, 0, 1]).unwrap();
        assert_eq!((why("data.log", 4).0.as_deref(), why("popis.md", 4).0.as_deref()), (Some(NO_TEXT), Some(NO_TEXT)));
        assert_eq!((why("data", 4), why("film.ts", 4)), ((None, "icon".into()), (None, "media".into())));
        // In the pane a picture is the thumbnail's matter, until there is none.
        std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/wizard-small-100.png"), d.join("dobry.png")).unwrap();
        for (name, reason) in [("zlom.png", Some(BAD_PICTURE)), ("dobry.png", None), ("neznamy.qqz", None)] {
            let mut p = Preview::new(HWND::default(), true, 0);
            p.show(&d.join(name), &entry(name, 5));
            assert_eq!((p.why(), p.state()), (None, "icon"));
            p.no_thumbnail();
            assert_eq!((p.why(), p.state()), (reason, reason.unwrap_or("icon")), "{name}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// `makes`: whether this computer has a program for thumbnails of SVG files.
    pub(crate) fn svg_thumbnails(makes: bool) {
        KNOWN.with(|k| k.borrow_mut().insert(("svg".into(), THUMBNAIL_KEY), makes.then_some(GUID::zeroed())));
    }

    /// Where the shell has a picture of it, the source is not shown in its place.
    #[test]
    fn an_svg_with_a_thumbnail_does_not_show_its_source() {
        assert!(handler_for("jpg", THUMBNAIL_KEY).is_some() && handler_for("qqz", THUMBNAIL_KEY).is_none());
        let d = crate::swap::tests::Dir::new("svg-thumb");
        let f = d.file("a.svg", b"<svg xmlns=\"http://www.w3.org/2000/svg\"><text>a</text></svg>");
        let shown = |makes| {
            svg_thumbnails(makes);
            let mut p = quick("", 0);
            p.show(&f, &entry("a.svg", 60));
            p.state().to_string()
        };
        assert_eq!([shown(false), shown(true)], ["text", "icon"]);
    }

    /// Half of a file that fm copies is locked by fm, or looks damaged: neither is said of it.
    #[test]
    fn a_file_that_is_being_copied_says_so() {
        use crate::progress::{self, Plan};
        let plan = Plan { kind: Some(crate::shell::ops::Kind::Copy), sources: vec![r"C:\z\film.mp4".into(), r"C:\z\Složka".into()], target: Some(r"C:\do".into()), ..Default::default() };
        let locked = || unread(&std::io::Error::from_raw_os_error(32));
        let says = |path: &str, m: Made| {
            let mut p = quick(path, 9);
            p.left = vec![Way::Handler];
            p.made(m);
            p.why().map(str::to_string)
        };
        let used = Some("Soubor nelze přečíst: používá ho jiný program.".to_string());
        assert_eq!(says(r"C:\do\film.mp4", locked()), used);
        let op = progress::begin(HWND::default(), "kopírování 2 položek".into(), None, plan);
        op.runs();
        let copied = Some("Soubor se právě kopíruje, náhled bude k dispozici potom.".to_string());
        for (path, want) in [(r"c:\DO\Film.mp4", &copied), (r"C:\do\složka\uvnitř\a.pdf", &copied), (r"C:\do\jiný.mp4", &used), (r"C:\z\film.mp4", &used), (r"C:\dole\film.mp4", &used)] {
            assert_eq!(&says(path, locked()), want, "{path}");
        }
        assert_eq!(says(r"C:\do\film.mp4", cannot(BAD_PICTURE)), copied);
        // Half a file does not ask for a password: this one is another program's or whole.
        assert_eq!(says(r"C:\do\film.mp4", cannot(crate::docread::LOCKED)).unwrap(), crate::docread::LOCKED);
        progress::end(&op);
        assert_eq!(says(r"C:\do\film.mp4", locked()), used);
    }

    /// Neither a folder nor a file behind a link to a server is read for being selected. And the
    /// size of a link says nothing of the file.
    #[test]
    fn a_link_is_not_the_file_it_leads_to() {
        use crate::links::{SERVER, tests::{Dir, NOWHERE, junction}};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let d = Dir::new("preview");
        let shows = |name: &str, is_dir| {
            let mut p = Preview::new(HWND::default(), false, 2560);
            p.show(&d.0.join(name), &Entry { is_dir, attrs: 0x420 | crate::overlay::LINK, ..entry(name, 0) });
            p.state().to_string()
        };
        for (name, is_dir) in [("složka", true), ("a.txt", false), ("a.png", false), ("a.mp4", false), ("a.pdf", false), ("a.zip", false), ("a.docx", false)] {
            junction(&d.0.join(name), NOWHERE);
            assert_eq!(shows(name, is_dir), SERVER, "{name}");
        }
        std::fs::write(d.0.join("b.txt"), "text").unwrap();
        std::fs::write(d.0.join("c.txt"), "").unwrap();
        assert_eq!([shows("b.txt", false), shows("c.txt", false)], ["text", EMPTY]);
    }

    /// The list of what is in a folder is read again once that may have changed, and not because its
    /// size was counted.
    #[test]
    fn a_folder_that_changed_is_read_again() {
        let d = std::env::temp_dir().join(format!("fm-again-{}", std::process::id()));
        std::fs::create_dir_all(d.join("složka")).unwrap();
        let mut p = Preview::new(HWND::default(), false, 2560);
        let mut again = |hidden: bool, name: &str, e: Entry| {
            let was = p.stamp();
            p.hidden = hidden;
            p.show(&d.join(name), &e);
            p.stamp() > was
        };
        let dir = Entry { is_dir: true, modified: 5, attrs: 0x10, ..entry("složka", 0) };
        assert!(again(false, "složka", dir.clone()) && !again(false, "složka", dir.clone()));
        let sized = Entry { size: 9, sized: true, ..dir };
        assert!(!again(false, "složka", sized.clone()), "only its size is known now");
        let newer = Entry { modified: 6, ..sized };
        assert!(again(false, "složka", newer.clone()), "something was added");
        assert!(again(true, "složka", newer.clone()) && !again(true, "složka", newer), "hidden items are shown");
        let file = Entry { modified: 5, attrs: 0x20, ..entry("a.txt", 4) };
        assert!(again(true, "a.txt", file.clone()) && !again(false, "a.txt", file.clone()), "a file has none");
        assert!(again(false, "a.txt", Entry { size: 5, ..file }));
        std::fs::remove_dir_all(&d).unwrap();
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
        assert_eq!(decode_text(b"pomeran\xE8").unwrap(), "pomeranč");
        assert!(decode_text(b"p\xC5\x99\xC3\xAD\xC5").unwrap().starts_with("pří"), "cut in the middle of a letter");
        assert!(decode_text(&[0, 1, 2, 3]).is_none());
        assert!(is_text("rs") && is_image("heic") && !is_text("pdf"));
    }
}
