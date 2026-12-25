//! Playing a video or a sound in Quick Look and in the preview pane. Another process plays it
//! (playhost.rs), one for each file, so a codec that crashes or hangs costs only that process. Here
//! are what the user sees and does, and the threads that start the process, lend it the file and
//! carry the lines there and the frames back: the UI thread waits for nobody.
//!
//! At most one file plays in all of fm. A file is freed by taking it back from the process, which
//! is ended and not waited for.
use crate::fileicons::Cat;
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::helper::{Child, Frame, Refused};
use crate::phosphor::{Ico, Weight};
use crate::playhost::{self as host, Problem};
use crate::preview::{self, BUSY, Hold, Job, NO_DRIVE, Part, Step, Value, What, hold, post, reason};
use crate::theme::{Color, Mode, Theme};
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use windows::Win32::{
    Foundation::*,
    Graphics::DirectComposition::*,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows::core::{PCWSTR, w};

/// Seconds (the watch asks once in each) until the process is given up: before it has said
/// anything about the file, and later while it owes something.
const START: u8 = 10;
const ANSWER: u8 = 5;
/// An arrow key in the position, in seconds, and in the volume, in percent.
const SKIP: f64 = 5.0;
const LOUDER: f32 = 5.0;
/// The line under a video that says what is missing.
const NOTE: f32 = 28.0;

const GONE: &str = "Přehrávač neodpovídá. Soubor můžete otevřít v jeho programu.";
const NO_DEVICE: &str = "Není připojené žádné zvukové zařízení.";

/// The sentence about a problem; `codec` may be unknown ("").
fn sentence(p: Problem, codec: &str) -> String {
    let named = |a: &str, b: &str| if codec.is_empty() { format!("{a}{b}") } else { format!("{a} ({codec}){b}") };
    match p {
        Problem::NoPlayer => "Ve Windows chybí součást pro přehrávání médií (Media Feature Pack).".into(),
        Problem::Unknown => "Windows tento soubor přehrát neumí. Můžete ho otevřít v jiném programu.".into(),
        Problem::Codec if codec.is_empty() => "Chybí potřebný kodek. Soubor můžete otevřít v jiném programu.".into(),
        Problem::Codec => format!("Chybí kodek pro {codec}. Soubor můžete otevřít v jiném programu."),
        Problem::CodecPicture => named("Chybí kodek pro obraz", ", hraje jen zvuk."),
        Problem::CodecSound => named("Chybí kodek pro zvuk", ", hraje jen obraz."),
        Problem::Damaged => "Soubor nelze přehrát. Může být poškozený.".into(),
        Problem::Protected => "Soubor je chráněný proti kopírování a v náhledu ho nelze přehrát.".into(),
        Problem::NoDevice => NO_DEVICE.into(),
        Problem::Silent => "Zvukové zařízení teď nelze použít.".into(),
        // (Its number says more: see `reason`.)
        Problem::Unread => String::new(),
    }
}

// ---- how loud ------------------------------------------------------------------------------------

thread_local! {
    /// For all players: in percent, and whether they are silent. Kept in the settings.
    static LOUD: Cell<(f32, bool)> = const { Cell::new((100.0, false)) };
    /// How loud it was before it was turned down to nothing.
    static HEARD: Cell<f32> = const { Cell::new(50.0) };
}

fn volume() -> f32 {
    LOUD.get().0
}

fn muted() -> bool {
    LOUD.get().1
}

/// Nothing is heard, whichever of the two it is.
fn silent() -> bool {
    muted() || volume() == 0.0
}

/// A volume the user has come to, not one on the way down to nothing.
fn heard() {
    if volume() > 0.0 {
        HEARD.set(volume());
    }
}

/// As it was saved, or as the user sets it.
pub fn set_loudness(volume: f32, muted: bool) {
    LOUD.set((volume, muted));
}

/// The hub was told that the user has set it ([`What::Loudness`]): a player knows no window's
/// settings.
pub fn save_loudness() {
    let mut saved = false;
    crate::win::for_each_app(|a| {
        // (What a file dialog changes is its own.)
        if a.pick.is_none() && !std::mem::replace(&mut saved, true) {
            crate::prefs::change(a, |p| (p.volume, p.muted) = (volume().round(), muted()));
        }
    });
}

/// What the process is told. Nobody hears a test.
fn loudness() -> [String; 2] {
    let v = if cfg!(test) || crate::win::dev_run() { 0.0 } else { volume() / 100.0 };
    [format!("volume {v}"), format!("mute {}", muted() as u8)]
}

// ---- the process ---------------------------------------------------------------------------------

/// One process with one file, for the threads that serve it and for whoever wants the file back.
struct Run {
    n: usize,
    /// Nobody wants it any more, and what holds the file until then.
    state: Mutex<(bool, Option<Hold>)>,
    over: Condvar,
}

impl Run {
    fn left(&self) -> bool {
        self.state.lock().unwrap().0
    }

    /// Frees the file, from any thread. A start that is under way finds out by [`Run::keep`].
    fn leave(&self) {
        let held = {
            let mut s = self.state.lock().unwrap();
            s.0 = true;
            s.1.take()
        };
        self.over.notify_all();
        // Not here: closing a file waits for the reading under way on a drive that hangs.
        if held.is_some() {
            std::thread::spawn(move || drop(held));
        }
    }

    /// The file is open and lent. False: too late.
    fn keep(&self, h: Hold) -> bool {
        let mut s = self.state.lock().unwrap();
        if !s.0 {
            s.1 = Some(h);
        }
        !s.0
    }
}

enum Do {
    Say(String),
    /// A handle of the process: the surface it draws the video on.
    Copy(usize),
}

/// What the playing side sends ([`What::Player`]), with the number of its run.
pub struct Event(usize, Said);

enum Said {
    Frame(Frame),
    Surface(OwnedHandle),
    /// It did not come to playing, and why.
    Not(Step),
    /// The process is gone.
    End,
    /// It owes an answer for too long.
    Silent,
}

fn tell(j: &Job, n: usize, s: Said) {
    post(j.id, j.generation, What::Player(Event(n, s)));
}

/// The thread of one run: starts the process and carries the lines, until nobody sends any more.
fn serve(run: &Arc<Run>, j: &Job, after: Duration, back: Sender<Do>, todo: Receiver<Do>) {
    let wait = run.state.lock().unwrap();
    if run.over.wait_timeout_while(wait, after, |s| !s.0).unwrap().0.0 {
        return;
    }
    let mut child = match open(run, j) {
        Ok(Some(c)) => c,
        Ok(None) => return,
        Err(why) => return tell(j, run.n, Said::Not(why)),
    };
    let (said, job, n) = (child.frames(), j.clone(), run.n);
    std::thread::spawn(move || {
        for f in said {
            match f {
                (host::SURFACE, b) => _ = back.send(Do::Copy(b.try_into().map_or(0, u64::from_le_bytes) as usize)),
                f => tell(&job, n, Said::Frame(f)),
            }
        }
        tell(&job, n, Said::End);
    });
    for d in todo {
        match d {
            // One that has ended is told of by the other thread.
            Do::Say(line) => _ = child.say(&line),
            Do::Copy(h) => {
                if let Some(s) = child.copy(h) {
                    tell(j, run.n, Said::Surface(s));
                }
            }
        }
    }
}

/// A process that has begun to open the file; None when it is not wanted any more.
fn open(run: &Arc<Run>, j: &Job) -> Result<Option<Child>, Step> {
    let no = |why: &str| Step::Failed(why.into());
    if crate::fsys::hung(&j.path) {
        return Err(no(NO_DRIVE));
    }
    let held = hold(&j.path, None).ok_or_else(|| no(BUSY))?;
    // It says numbers and the name of a codec.
    let mut child = Child::start("--play", None, 4096).map_err(|_| no(preview::FAILED))?;
    let (mut size, mut modified, mut tries) = (j.entry.size, j.entry.modified, 0);
    let lent = loop {
        match child.lend(&j.path, size, modified) {
            Ok(l) => break l,
            // It is still being written: the list is behind.
            Err(Refused::Changed) if tries < 3 => {
                use std::os::windows::fs::MetadataExt;
                // Of a link itself, as `lend` takes them.
                let m = std::fs::symlink_metadata(&j.path).map_err(|e| no(&reason(&j.path, &e)))?;
                (size, modified, tries) = (m.file_size(), m.last_write_time(), tries + 1);
            }
            Err(Refused::Changed) => return Err(no(preview::WRITTEN)),
            Err(Refused::Online) => return Err(Step::Cloud),
            Err(Refused::Unread(e)) => return Err(no(&reason(&j.path, &e))),
            Err(Refused::Ended) => return Err(no(GONE)),
        }
    };
    let handle = lent.handle();
    // Weak, for the run holds what holds this.
    let of = Arc::downgrade(run);
    held.freed_by(move || {
        lent.take_back();
        if let Some(r) = of.upgrade() {
            r.leave();
        }
    });
    if !run.keep(held) {
        return Ok(None);
    }
    let _ = child.say(&format!("open {handle} {size}"));
    if crate::pool::fakes_stuck(&j.path) {
        let _ = child.say("hang");
    }
    Ok(Some(child))
}

thread_local! {
    /// The one that plays, or is about to, and the window it is in.
    static NOW: RefCell<Option<(Arc<Run>, Sender<Do>, HWND)>> = const { RefCell::new(None) };
}

// ---- the picture ---------------------------------------------------------------------------------

/// A window with the video, above what the previewing window paints; the mouse goes through it.
struct View {
    hwnd: HWND,
    _shows: (IDCompositionDevice, IDCompositionTarget, IDCompositionVisual),
}

impl View {
    fn new(parent: HWND, surface: OwnedHandle) -> windows::core::Result<View> {
        unsafe extern "system" fn through(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            if msg == WM_NCHITTEST { LRESULT(HTTRANSPARENT as isize) } else { unsafe { DefWindowProcW(h, msg, w, l) } }
        }
        unsafe {
            let class = w!("FmVideo");
            RegisterClassExW(&WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(through), lpszClassName: class, ..Default::default() });
            let d: IDCompositionDevice = DCompositionCreateDevice(None)?;
            let v = d.CreateVisual()?;
            v.SetContent(&d.CreateSurfaceFromHandle(HANDLE(surface.as_raw_handle()))?)?;
            let hwnd = CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT, class, PCWSTR::null(), WS_CHILD | WS_CLIPSIBLINGS, 0, 0, 1, 1, Some(parent), None, None, None)?;
            let shown = d.CreateTargetForHwnd(hwnd, true).and_then(|t| {
                t.SetRoot(&v)?;
                d.Commit()?;
                Ok(t)
            });
            let t = shown.inspect_err(|_| _ = DestroyWindow(hwnd))?;
            Ok(View { hwnd, _shows: (d, t, v) })
        }
    }

    fn put(&self, r: RECT, on: bool) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | if on { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW });
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// As large as it can be inside, in the shape of `w` to `h`.
fn fit(r: Rect, w: f32, h: f32) -> Rect {
    let k = (r.w / w).min(r.h / h).max(0.0);
    r.center(w * k, h * k)
}

// ---- the player ----------------------------------------------------------------------------------

pub struct Player {
    job: Job,
    window: HWND,
    view: Option<View>,
    /// The first picture is on the surface.
    first: bool,
    /// The area for the picture in the window's pixels, whether something lies over it, and the size
    /// the process was told.
    place: RECT,
    covered: bool,
    size: (i32, i32),
    run: Arc<Run>,
    todo: Sender<Do>,
    /// It has a length (0: not known), a picture of this size, a sound.
    meta: Option<Meta>,
    /// Where it is, in seconds, and where it is to go on after a new start.
    at: f64,
    from: f64,
    playing: bool,
    ended: bool,
    /// The position is being dragged: the time stands still, and nothing is said of it.
    dragged: bool,
    /// A seek is under way, and the one that comes after it.
    seeking: bool,
    next: Option<(f64, bool)>,
    /// It was told something and has not answered, for so many asks of the watch.
    owes: bool,
    silent: u8,
    /// What is missing while it plays on.
    note: Option<String>,
    /// Set by the wheel, and not saved yet.
    unsaved: bool,
    parts: Vec<(Part, Rect)>,
}

#[derive(Clone, Copy, PartialEq, Default)]
struct Meta {
    long: f64,
    w: u32,
    h: u32,
    sound: bool,
}

impl Player {
    /// Plays the job's file in `window`, not before `after`: a held arrow key must not start fifty.
    pub fn new(job: Job, window: HWND, after: Duration) -> Player {
        // Also the one that was saved.
        heard();
        let (run, todo) = start(&job, window, after);
        let mut p = Player {
            job,
            window,
            view: None,
            first: false,
            place: RECT::default(),
            covered: false,
            size: (0, 0),
            run,
            todo,
            meta: None,
            at: 0.0,
            from: 0.0,
            playing: true,
            ended: false,
            dragged: false,
            seeking: false,
            next: None,
            owes: false,
            silent: 0,
            note: None,
            unsaved: false,
            parts: Vec::new(),
        };
        p.begin();
        p
    }

    /// As [`faked`] says; the reason when that is one for which nothing plays.
    pub fn fake(&mut self) -> Option<String> {
        let what = faked()?;
        let size = if self.video() && what != "3:HEVC" { [1280u32, 720] } else { [0, 0] };
        let (problem, codec) = what.split_once(':').unwrap_or((&what, ""));
        let mut said = vec![(host::META, [&296f64.to_le_bytes()[..], &size[0].to_le_bytes(), &size[1].to_le_bytes(), &[2]].concat()), (host::STATE, vec![(what != "paused") as u8]), (host::TIME, 83f64.to_le_bytes().to_vec())];
        said.extend(problem.parse().ok().map(|n: u8| (host::PROBLEM, [&[n], codec.as_bytes()].concat())));
        let n = self.run.n;
        said.into_iter().find_map(|f| if let Step::Failed(why) = self.accept(Event(n, Said::Frame(f))) { Some(why) } else { None })
    }

    fn begin(&mut self) {
        loudness().into_iter().for_each(|l| self.say(l));
        if self.from == 0.0 {
            self.say("play");
        }
    }

    /// Once more, after another file has played: from where it stood.
    fn again(&mut self) {
        (self.run, self.todo) = start(&self.job, self.window, Duration::ZERO);
        self.from = if self.ended { 0.0 } else { self.at };
        (self.at, self.meta, self.playing, self.ended) = (self.from, None, true, false);
        (self.first, self.size) = (false, (0, 0));
        (self.seeking, self.next, self.owes, self.silent, self.note) = (false, None, false, 0, None);
        self.begin();
    }

    /// It plays, and was not ended from elsewhere meanwhile.
    fn on(&self) -> bool {
        self.playing && !self.run.left()
    }

    fn say(&self, line: impl Into<String>) {
        let _ = self.todo.send(Do::Say(line.into()));
    }

    /// Something that is answered: the watch looks after it.
    fn ask(&mut self, line: impl Into<String>) {
        self.say(line);
        (self.owes, self.silent) = (true, 0);
        crate::win::watch_pools();
    }

    pub fn accept(&mut self, e: Event) -> Step {
        let had = self.note.is_some();
        let step = self.took(e);
        // What Quick Look says a screen reader hears by itself.
        let news = if let Step::Failed(why) = &step { Some(why) } else { self.note.as_ref().filter(|_| !had) };
        if let Some(why) = news.filter(|_| self.job.in_pane()) {
            crate::uia::say(self.window, why);
        }
        step
    }

    fn took(&mut self, Event(n, said): Event) -> Step {
        if n != self.run.n {
            return Step::Repaint;
        }
        self.silent = 0;
        let (kind, b) = match said {
            Said::Frame(f) => f,
            Said::Surface(s) => match View::new(self.window, s) {
                Ok(v) => {
                    self.view = Some(v);
                    self.seat();
                    return Step::Repaint;
                }
                Err(e) => {
                    crate::prefs::log(&format!("no window for a video: {e}"));
                    return Step::Failed(GONE.into());
                }
            },
            Said::Not(why) => return why,
            Said::Silent => return Step::Failed(preview::silent(&self.job.path, GONE).into()),
            // Another file plays now; or it crashed.
            Said::End if self.run.left() => {
                (self.playing, self.owes, self.view) = (false, false, None);
                return Step::Repaint;
            }
            Said::End => return Step::Failed(GONE.into()),
        };
        let number = |at: usize| b.get(at..at + 8).map_or(0.0, |b| f64::from_le_bytes(b.try_into().unwrap()));
        let whole = |at: usize| b.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()));
        match kind {
            host::META => {
                let first = self.meta.is_none();
                self.meta = Some(Meta { long: number(0), w: whole(8), h: whole(12), sound: b.get(16).is_some_and(|t| t & 2 != 0) });
                if first && self.from > 0.0 {
                    self.seek(self.from, true);
                    // Not when it was paused meanwhile.
                    if self.playing {
                        self.ask("play");
                    }
                }
                self.seat();
            }
            host::PICTURE => {
                self.first = true;
                self.seat();
            }
            host::TIME if !self.seeking => self.at = number(0),
            host::STATE => {
                let s = b.first();
                (self.playing, self.ended, self.owes) = (s == Some(&1), s == Some(&2), self.seeking);
                if self.ended {
                    self.at = self.long();
                }
            }
            host::SOUGHT => {
                (self.seeking, self.owes) = (false, false);
                match self.next.take() {
                    Some((to, exact)) => self.seek(to, exact),
                    None => self.at = number(0),
                }
            }
            host::PROBLEM => {
                let (p, codec) = (b.first().and_then(|n| Problem::of(*n)), String::from_utf8_lossy(b.get(1..).unwrap_or_default()));
                let p = p.unwrap_or(Problem::Damaged);
                if p == Problem::Unread {
                    let e = std::io::Error::from_raw_os_error(codec.parse().unwrap_or(0));
                    return Step::Failed(reason(&self.job.path, &e));
                }
                // It plays on, as far as it can.
                let on = matches!(p, Problem::CodecPicture | Problem::CodecSound) || matches!(p, Problem::NoDevice | Problem::Silent) && self.meta.is_some_and(|m| m.w > 0);
                if !on {
                    return Step::Failed(sentence(p, &codec));
                }
                self.note = Some(sentence(p, &codec));
                self.seat();
            }
            _ => {}
        }
        Step::Repaint
    }

    fn long(&self) -> f64 {
        self.meta.map_or(0.0, |m| m.long)
    }

    /// One at a time: while the position is dragged there would be hundreds.
    fn seek(&mut self, to: f64, exact: bool) {
        if self.run.left() {
            self.from = to;
        } else if self.seeking {
            self.next = Some((to, exact));
        } else {
            self.seeking = true;
            self.ask(format!("seek {to:.3} {}", exact as u8));
        }
    }

    /// Whether it is a video; its name says so until the process does.
    fn video(&self) -> bool {
        self.meta.map_or_else(|| crate::fileicons::category(&crate::fileicons::ext_of(&self.job.entry), &self.job.entry.name) == Cat::Video, |m| m.w > 0)
    }

    /// The part of the area that is the video's: Quick Look says below it what is missing.
    fn above_note(&self, area: Rect, scale: f32) -> Rect {
        if self.note.is_some() && !self.job.in_pane() { area.cut_bottom((NOTE * scale).min(area.h)) } else { area }
    }

    /// Puts the video where it belongs, in its size.
    fn seat(&mut self) {
        let (Some(m), p) = (self.meta.filter(|m| m.w > 0 && m.h > 0), self.place) else { return };
        let all = Rect::new(p.left as f32, p.top as f32, (p.right - p.left) as f32, (p.bottom - p.top) as f32);
        let r = fit(self.above_note(all, crate::win::scale_of(self.window, None)), m.w as f32, m.h as f32);
        let r = RECT { left: r.x.round() as i32, top: r.y.round() as i32, right: r.r().round() as i32, bottom: r.b().round() as i32 };
        let size = (r.right - r.left, r.bottom - r.top);
        if size != self.size && size.0 > 0 && size.1 > 0 {
            self.size = size;
            self.say(format!("size {} {}", size.0, size.1));
        }
        if let Some(v) = &self.view {
            v.put(r, self.first && !self.covered);
        }
    }

    /// What is painted below the video: its thumbnail, seen until the first picture and wherever the
    /// video is covered. False: there is none, or it is a sound.
    pub fn picture(&self, c: &mut Canvas, t: &Theme, area: Rect) -> bool {
        // The pane draws it itself, also for what does not play.
        if !self.video() || self.job.in_pane() {
            return false;
        }
        let e = &self.job.entry;
        let thumb = crate::thumbs::image(c, &self.job.path, e.modified, e.attrs, 256.0, true).filter(|i| i.3);
        if thumb.is_none() && !self.first {
            return false;
        }
        let r = self.above_note(area, 1.0);
        if let Some((b, w, h, _)) = thumb {
            // In the exact shape of the video, so that nothing moves when it comes; Windows makes some
            // thumbnails (turned videos, pixels that are not square) in another one.
            let (w, h) = self.meta.map(|m| (m.w as f32, m.h as f32)).filter(|m| (m.0 / m.1 * h / w - 1.0).abs() < 0.02).unwrap_or((w, h));
            c.bitmap(&b, fit(r, w, h).snap(c.scale), 1.0);
        }
        if let Some(note) = self.note.as_ref().filter(|_| r.h < area.h) {
            c.text(note, area.bottom(area.h - r.h), Font::Small, t.ink2, Align::Center);
        }
        true
    }

    /// The controls, in `strip`; the picture has a window of its own over `area` ([`Player::put`]).
    pub fn draw(&mut self, c: &mut Canvas, t: &Theme, _area: Rect, strip: Rect, hover: Option<Part>, focus: Option<Part>) {
        let pane = self.job.in_pane();
        if !pane {
            c.fill(strip, t.chrome);
            c.hline(strip.x, strip.r(), strip.y, t.edge);
        }
        let time = self.time(pane);
        // As wide as it will be at the end, or the slider would shake.
        let room = c.measure(&if pane { clock(self.long()) } else { format!("{0} / {0}", clock(self.long())) }, Font::Small).ceil() + 2.0;
        let (parts, at) = layout(strip, pane, self.long() > 0.0, room.max(c.measure(&time, Font::Small)));
        c.text(&time, at, Font::Small, t.ink2, Align::End);
        self.parts = parts;
        let ink = if t.mode == Mode::HighContrast { t.accent } else { t.accent_glyph };
        for &(p, r) in &self.parts {
            let hot = hover == Some(p);
            let ico = match p {
                Part::Play if self.on() => Ico::Pause,
                Part::Play => Ico::Play,
                Part::Mute if silent() => Ico::SpeakerX,
                Part::Mute => Ico::SpeakerHigh,
                Part::Seek => {
                    slider(c, t, r, self.at / self.long(), hot || focus == Some(p), ink);
                    continue;
                }
                _ => {
                    slider(c, t, r, volume() as f64 / 100.0, hot || focus == Some(p), if muted() { t.ink4 } else { ink });
                    continue;
                }
            };
            if hot {
                c.round(r, t.round(6.0, r.h), t.hover);
            }
            c.icon(ico, if p == Part::Play { Weight::Fill } else { Weight::Bold }, r, 16.0, t.ink2);
        }
    }

    /// „1:23 / 4:56“; the pane has room for the first of them.
    fn time(&self, pane: bool) -> String {
        let at = clock(self.at);
        if pane || self.long() == 0.0 { at } else { format!("{at} / {}", clock(self.long())) }
    }

    /// The controls as drawn last, in the order of Tab.
    pub fn parts(&self) -> Vec<(Part, Rect)> {
        self.parts.clone()
    }

    pub fn state(&self, p: Part) -> Value {
        match p {
            Part::Seek => Value::Range { at: self.at, max: self.long(), step: SKIP, text: format!("{} z {}", clock(self.at), clock(self.long())) },
            Part::Volume => Value::Range { at: volume() as f64, max: 100.0, step: LOUDER as f64, text: format!("{:.0} %", volume()) },
            Part::Mute => Value::Toggle(silent()),
            _ => Value::Button,
        }
    }

    /// Its name and its key in Quick Look.
    pub fn label(&self, p: Part) -> (String, &'static str) {
        let (name, key) = match p {
            Part::Play => (if self.on() { "Pozastavit" } else { "Přehrát" }, "K"),
            Part::Mute => (if silent() { "Zapnout zvuk" } else { "Ztlumit" }, "M"),
            Part::Seek => ("Pozice", ""),
            _ => ("Hlasitost", ""),
        };
        (name.into(), key)
    }

    pub fn press(&mut self, p: Part) {
        match p {
            Part::Play if self.on() => self.pause(),
            Part::Play if self.run.left() => self.again(),
            Part::Play => {
                if self.ended {
                    (self.at, self.ended) = (0.0, false);
                }
                self.playing = true;
                self.ask("play");
            }
            Part::Mute => {
                set_loudness(if volume() == 0.0 { HEARD.get() } else { volume() }, !silent());
                self.loud(true);
            }
            _ => {}
        }
    }

    /// A slider to `v`, within the limits [`Player::state`] gives. `last`: let go, not dragged on.
    pub fn set(&mut self, p: Part, v: f64, last: bool) {
        match p {
            Part::Seek => {
                (self.at, self.ended, self.dragged) = (v, false, !last);
                self.seek(v, last);
            }
            Part::Volume => {
                // Who sets it wants to hear it.
                set_loudness(v as f32, false);
                self.loud(last);
            }
            _ => {}
        }
    }

    /// The process hears of it at once, the settings when the user is done.
    fn loud(&mut self, done: bool) {
        NOW.with_borrow(|now| {
            if let Some((_, todo, _)) = now {
                loudness().into_iter().for_each(|l| _ = todo.send(Do::Say(l)));
            }
        });
        if done {
            keep();
        }
    }

    /// Notches of the wheel over a control, up is positive. False: not for this one.
    pub fn wheel(&mut self, p: Part, notches: f32) -> bool {
        let mine = matches!(p, Part::Mute | Part::Volume);
        if mine {
            self.set(Part::Volume, (volume() + notches * LOUDER).clamp(0.0, 100.0) as f64, false);
            // A touchpad turns it sixty times a second.
            self.unsaved = true;
            crate::win::watch_pools();
        }
        mine
    }

    /// A key of Quick Look. False: not one of the player's.
    pub fn key(&mut self, vk: VIRTUAL_KEY, shift: bool) -> bool {
        let by = |v: f64| (v * SKIP, v * LOUDER as f64);
        match vk {
            VK_K => self.press(Part::Play),
            VK_M => self.press(Part::Mute),
            VK_LEFT | VK_RIGHT if shift => {
                if self.long() > 0.0 {
                    self.set(Part::Seek, (self.at + by(if vk == VK_LEFT { -1.0 } else { 1.0 }).0).clamp(0.0, self.long()), true);
                }
            }
            VK_UP | VK_DOWN if shift => self.set(Part::Volume, (volume() as f64 + by(if vk == VK_DOWN { -1.0 } else { 1.0 }).1).clamp(0.0, 100.0), true),
            _ => return false,
        }
        true
    }

    /// The area of the picture, in the window's pixels.
    pub fn put(&mut self, r: RECT) {
        self.place = r;
        self.seat();
    }

    /// Something is drawn over the preview.
    pub fn cover(&mut self, on: bool) {
        self.covered = on;
        self.seat();
    }

    pub fn pause(&mut self) {
        if self.on() {
            self.playing = false;
            self.ask("pause");
        }
    }

    /// Now and then, for what takes too long. True while it wants to be asked again.
    pub fn tick(&mut self) -> bool {
        if std::mem::take(&mut self.unsaved) {
            keep();
        }
        if self.run.left() || !(self.meta.is_none() || self.owes || self.playing && !self.dragged) {
            return false;
        }
        self.silent += 1;
        if self.silent > if self.meta.is_none() { START } else { ANSWER } {
            crate::prefs::log(&format!("the player does not answer: {}", self.job.path.display()));
            self.run.leave();
            let (job, n) = (self.job.clone(), self.run.n);
            std::thread::spawn(move || {
                crate::fsys::ask_drive(&job.path);
                tell(&job, n, Said::Silent);
            });
        }
        true
    }

    /// `--dev-keys`: whether it plays, where, and what else there is to know.
    pub fn dev(&self) -> String {
        let s = if self.run.left() { "left" } else if self.meta.is_none() { "opens" } else if self.ended { "ended" } else if self.playing { "plays" } else { "paused" };
        let picture = if self.view.is_none() { "" } else if !self.first || self.covered { " hidden" } else { " shown" };
        format!("run {} {s} at {:.1} of {:.1}, volume {:.0}{}, picture {}x{}{picture}", self.run.n, self.at, self.long(), volume(), if muted() { " muted" } else { "" }, self.size.0, self.size.1)
    }

    /// The second line of the card: title and artist, or what does not work.
    pub fn says(&self) -> Option<String> {
        self.note.clone().or_else(|| if self.video() || self.job.in_pane() { None } else { crate::media::song(&self.job.path, &self.job.entry) })
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.run.leave();
        // Its thread goes with the last who could send it something.
        let _ = NOW.try_with(|now| now.borrow_mut().take_if(|(run, ..)| run.n == self.run.n));
        if self.unsaved {
            keep();
        }
    }
}

/// Another tab comes in `window`: what this one played ends, in its pane or in the Quick Look it
/// opened. The controls can start it again. What another window plays goes on.
pub fn stop(window: HWND) {
    NOW.with_borrow(|now| {
        if let Some((run, _, at)) = now
            && (*at == window || unsafe { GetWindow(*at, GW_OWNER) }.is_ok_and(|o| o == window))
        {
            run.leave();
        }
    });
}

/// A new run in place of the one that plays now, if any does.
fn start(job: &Job, window: HWND, after: Duration) -> (Arc<Run>, Sender<Do>) {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let run = Arc::new(Run { n: NEXT.fetch_add(1, SeqCst), state: Mutex::new((false, None)), over: Condvar::new() });
    let (tx, rx) = channel();
    if let Some((old, ..)) = NOW.replace(Some((run.clone(), tx.clone(), window))) {
        old.leave();
    }
    // Nothing plays in an offscreen render or in a test.
    if !crate::win::hub().is_invalid() {
        let (r, j, back) = (run.clone(), job.clone(), tx.clone());
        std::thread::spawn(move || serve(&r, &j, after, back, rx));
        crate::win::watch_pools();
        return (run, tx);
    }
    #[cfg(test)]
    tests::LINES.set(Some(rx));
    (run, tx)
}

/// Debug builds: `FM_FAKE_PLAYER` is what a picture of the window (`--render`) shows, where nothing
/// plays: `playing`, `paused` or a [`Problem`] by its number, with the codec: `3:HEVC`.
pub fn faked() -> Option<String> {
    std::env::var("FM_FAKE_PLAYER").ok().filter(|_| cfg!(debug_assertions))
}

/// Has the hub save how loud it plays.
fn keep() {
    heard();
    #[cfg(test)]
    tests::KEPT.with(|k| k.set(k.get() + 1));
    post(0, 0, What::Loudness);
}

fn clock(seconds: f64) -> String {
    crate::media::clock(seconds.max(0.0) as u64)
}

/// The controls in the order of Tab and the place of the time; in a narrow Quick Look the volume
/// goes first, then the time. `seeks`: its length is known.
fn layout(strip: Rect, pane: bool, seeks: bool, time: f32) -> (Vec<(Part, Rect)>, Rect) {
    let (edge, button) = if pane { (0.0, 28.0) } else { (16.0, 32.0) };
    let r = strip.center(strip.w - 2.0 * edge, 28.0);
    let mut parts = vec![(Part::Play, r.left(button))];
    let mut right = r.r();
    let mut take = |w: f32, gap: f32| {
        right -= w;
        let at = Rect::new(right, r.y, w, r.h);
        right -= gap;
        at
    };
    let volume = (!pane && strip.w >= 420.0).then(|| take(80.0, 8.0));
    let mute = take(button, 8.0);
    let time = if pane || strip.w >= 300.0 { take(time, 12.0) } else { Rect::default() };
    if seeks {
        let x = r.x + button + 12.0;
        parts.push((Part::Seek, Rect::new(x, r.y, (right - x).max(0.0), r.h)));
    }
    parts.push((Part::Mute, mute));
    parts.extend(volume.map(|v| (Part::Volume, v)));
    (parts, time)
}

/// `at`: 0 to 1. `lit`: under the pointer or with the keyboard.
fn slider(c: &mut Canvas, t: &Theme, r: Rect, at: f64, lit: bool, ink: Color) {
    let high = t.mode == Mode::HighContrast;
    let track = r.center(r.w, if high { 6.0 } else { 4.0 });
    // The thumb stays inside at both ends.
    let x = track.x + 6.0 + (track.w - 12.0).max(0.0) * at.clamp(0.0, 1.0) as f32;
    c.round(track, track.h / 2.0, if high { t.card } else { t.edge });
    // Only up to the thumb: the ink of a silent one is see-through.
    c.round(Rect::new(track.x, track.y, x - 5.0 - track.x, track.h), track.h / 2.0, ink);
    if high {
        c.round_stroke(track, track.h / 2.0, t.ink, 1.0);
    }
    c.circle(x, track.cy(), if lit { 7.0 } else { 6.0 }, ink);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::Preview;

    thread_local! {
        /// How often the volume was given to be saved.
        pub static KEPT: Cell<usize> = const { Cell::new(0) };
        /// The lines for the last run's process, which is not started in a test.
        pub static LINES: RefCell<Option<Receiver<Do>>> = const { RefCell::new(None) };
    }

    fn lines() -> Vec<String> {
        LINES.with_borrow(|l| l.as_ref().unwrap().try_iter().filter_map(|d| if let Do::Say(l) = d { Some(l) } else { None }).collect())
    }

    fn player(name: &str, pane: bool) -> Player {
        Player::new(preview::tests::to_play(name, pane), HWND::default(), Duration::ZERO)
    }

    fn frame(p: &mut Player, kind: u8, b: &[&[u8]]) -> Step {
        p.accept(Event(p.run.n, Said::Frame((kind, b.concat()))))
    }

    /// Its length, a picture or not, a sound.
    fn meta(p: &mut Player, long: f64, size: u32) {
        frame(p, host::META, &[&long.to_le_bytes(), &size.to_le_bytes(), &size.to_le_bytes(), &[2 | (size > 0) as u8]]);
    }

    fn at(p: &mut Player, kind: u8, seconds: f64) {
        frame(p, kind, &[&seconds.to_le_bytes()]);
    }

    fn name(p: &Player, part: Part) -> String {
        p.label(part).0
    }

    fn paint(mut f: impl FnMut(&mut Canvas, &Theme)) {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let out = std::env::temp_dir().join(format!("fm-player-{}-{:?}.png", std::process::id(), std::thread::current().id()));
        let t = Theme::light(&crate::theme::AccentPalette::default());
        crate::gfx::Gfx::new().unwrap().render_png(&out, 900.0, 44.0, 1.0, |c| f(c, &t)).unwrap();
        let _ = std::fs::remove_file(out);
    }

    #[test]
    fn the_controls_give_way_in_their_order() {
        let of = |w: f32, pane: bool| layout(Rect::new(20.0, 100.0, w, if pane { 32.0 } else { 44.0 }), pane, true, 70.0);
        for (w, pane, parts, time) in [
            (900.0, false, &[Part::Play, Part::Seek, Part::Mute, Part::Volume][..], true),
            (420.0, false, &[Part::Play, Part::Seek, Part::Mute, Part::Volume], true),
            (419.0, false, &[Part::Play, Part::Seek, Part::Mute], true),
            (300.0, false, &[Part::Play, Part::Seek, Part::Mute], true),
            (299.0, false, &[Part::Play, Part::Seek, Part::Mute], false),
            (200.0, false, &[Part::Play, Part::Seek, Part::Mute], false),
            (240.0, true, &[Part::Play, Part::Seek, Part::Mute], true),
        ] {
            let (got, at) = of(w, pane);
            assert_eq!(got.iter().map(|p| p.0).collect::<Vec<_>>(), parts, "{w}");
            assert_eq!(at.w > 0.0, time, "{w}");
            // From left to right without touching, inside the strip.
            let mut all: Vec<Rect> = got.iter().map(|p| p.1).chain((at.w > 0.0).then_some(at)).collect();
            all.sort_by(|a, b| a.x.total_cmp(&b.x));
            assert!(all[0].x >= 20.0 && all.last().unwrap().r() <= 20.0 + w && all.windows(2).all(|p| p[0].r() < p[1].x), "{w} {all:?}");
            assert!(got.iter().all(|p| p.1.w >= 28.0 && p.1.h == 28.0), "{w} {got:?}");
        }
        // A stream without a length has no place to go to.
        assert_eq!(layout(Rect::new(0.0, 0.0, 900.0, 44.0), false, false, 70.0).0.len(), 3);
    }

    #[test]
    fn it_plays_pauses_and_goes_where_it_is_told() {
        let mut p = player("a.mp3", false);
        // Silent, whatever the settings say, and at once.
        assert_eq!(lines(), ["volume 0", "mute 0", "play"]);
        assert_eq!((name(&p, Part::Play).as_str(), p.label(Part::Play).1), ("Pozastavit", "K"));
        meta(&mut p, 296.0, 0);
        frame(&mut p, host::STATE, &[&[1]]);
        at(&mut p, host::TIME, 83.4);
        assert_eq!(p.state(Part::Seek), Value::Range { at: 83.4, max: 296.0, step: 5.0, text: "1:23 z 4:56".into() });
        assert_eq!(p.time(false), "1:23 / 4:56");
        assert!(p.key(VK_K, false) && !p.key(VK_LEFT, false) && !p.key(VK_SPACE, false));
        assert_eq!((lines(), name(&p, Part::Play).as_str()), (vec!["pause".to_string()], "Přehrát"));
        // Dragged: one place after the other, and the last one exactly.
        for (v, last) in [(10.0, false), (20.0, false), (30.0, false), (40.0, true)] {
            p.set(Part::Seek, v, last);
        }
        assert_eq!(lines(), ["seek 10.000 0"]);
        // What is shown is where the pointer is, not where the engine has got to.
        at(&mut p, host::TIME, 9.0);
        at(&mut p, host::SOUGHT, 9.5);
        assert_eq!((lines(), p.at), (vec!["seek 40.000 1".to_string()], 40.0));
        at(&mut p, host::SOUGHT, 40.0);
        assert!(p.key(VK_RIGHT, true) && p.key(VK_RIGHT, true));
        assert_eq!((lines(), p.at), (vec!["seek 45.000 1".to_string()], 50.0));
        at(&mut p, host::SOUGHT, 45.0);
        at(&mut p, host::SOUGHT, 50.0);
        // To the end, and from the beginning again.
        frame(&mut p, host::STATE, &[&[2]]);
        assert_eq!((p.time(false).as_str(), name(&p, Part::Play).as_str()), ("4:56 / 4:56", "Přehrát"));
        p.press(Part::Play);
        assert_eq!((p.at, lines().last().unwrap().as_str()), (0.0, "play"));
        // Not past either end.
        p.key(VK_LEFT, true);
        assert_eq!(p.at, 0.0);
    }

    #[test]
    fn only_one_plays_and_the_other_goes_on_later() {
        let mut a = player("a.mp3", true);
        meta(&mut a, 60.0, 0);
        at(&mut a, host::TIME, 12.0);
        let mut b = player("b.mp3", false);
        assert!(a.run.left() && !b.run.left());
        a.accept(Event(a.run.n, Said::End));
        assert_eq!(name(&a, Part::Play), "Přehrát");
        // From where it stood, also when that was moved meanwhile.
        a.set(Part::Seek, 30.0, true);
        a.press(Part::Play);
        assert!(b.run.left() && !a.run.left());
        assert_eq!(lines(), ["volume 0", "mute 0"]);
        meta(&mut a, 60.0, 0);
        assert_eq!((lines(), a.at), (vec!["seek 30.000 1".to_string(), "play".into()], 30.0));
        // What the ended one still had to say counts for nothing.
        let old = a.run.n - 2;
        assert!(matches!(a.accept(Event(old, Said::End)), Step::Repaint));
        let run = a.run.clone();
        drop(a);
        assert!(run.left() && matches!(b.accept(Event(b.run.n, Said::End)), Step::Repaint));
        assert!(NOW.with_borrow(Option::is_none), "nothing is left of it");
        // A drive that is to be removed gets its file back, another one does not matter.
        let mut p = Preview::new(HWND::default(), false, 2560);
        p.show(std::path::Path::new(r"Q:\a.mp3"), &crate::app::tests::test_entry("a.mp3"));
        let run = NOW.with_borrow(|now| now.as_ref().unwrap().0.clone());
        // Nor does it matter that the file grows meanwhile.
        p.show(std::path::Path::new(r"Q:\a.mp3"), &crate::fsys::Entry { size: 1 << 20, ..crate::app::tests::test_entry("a.mp3") });
        p.leave("R:\\");
        assert!(p.plays() && !run.left());
        p.leave("Q:\\");
        assert!(!p.plays() && run.left());
    }

    /// The same words as in the previews that read a file themselves.
    #[test]
    fn a_file_it_does_not_get_is_told_of_as_elsewhere() {
        let d = crate::links::tests::Dir::new("play-why");
        let path = d.0.join("a.mp3");
        let said = || {
            let mut j = preview::tests::to_play("a.mp3", true);
            j.path = path.clone();
            let p = Player::new(j.clone(), HWND::default(), Duration::from_secs(3600));
            open(&p.run, &j).err().map(|s| if let Step::Failed(why) = s { why } else { "cloud".into() })
        };
        assert_eq!(said().as_deref(), Some(preview::GONE));
        std::fs::write(&path, "0123456789").unwrap();
        preview::tests::offline(&path);
        assert_eq!(said().as_deref(), Some("cloud"));
    }

    #[test]
    fn it_says_what_does_not_work() {
        let why = |name: &str, problem: Problem, codec: &str, size: u32| {
            let mut p = player(name, false);
            meta(&mut p, 9.0, size);
            match frame(&mut p, host::PROBLEM, &[&[problem as u8], codec.as_bytes()]) {
                Step::Failed(why) => (why, false),
                _ => (p.says().unwrap(), true),
            }
        };
        let codec = "Soubor můžete otevřít v jiném programu.";
        for (problem, name, size, text, on) in [
            (Problem::Codec, "ProRes", 0, format!("Chybí kodek pro ProRes. {codec}"), false),
            (Problem::Codec, "", 0, format!("Chybí potřebný kodek. {codec}"), false),
            (Problem::CodecPicture, "HEVC", 0, "Chybí kodek pro obraz (HEVC), hraje jen zvuk.".into(), true),
            (Problem::CodecPicture, "", 0, "Chybí kodek pro obraz, hraje jen zvuk.".into(), true),
            (Problem::CodecSound, "AC-3", 9, "Chybí kodek pro zvuk (AC-3), hraje jen obraz.".into(), true),
            (Problem::NoDevice, "", 9, "Není připojené žádné zvukové zařízení.".into(), true),
            (Problem::NoDevice, "", 0, "Není připojené žádné zvukové zařízení.".into(), false),
            (Problem::Silent, "", 9, "Zvukové zařízení teď nelze použít.".into(), true),
            (Problem::Silent, "", 0, "Zvukové zařízení teď nelze použít.".into(), false),
            (Problem::Unknown, "", 0, "Windows tento soubor přehrát neumí. Můžete ho otevřít v jiném programu.".into(), false),
            (Problem::Damaged, "", 0, "Soubor nelze přehrát. Může být poškozený.".into(), false),
            (Problem::Protected, "", 0, "Soubor je chráněný proti kopírování a v náhledu ho nelze přehrát.".into(), false),
            (Problem::NoPlayer, "", 0, "Ve Windows chybí součást pro přehrávání médií (Media Feature Pack).".into(), false),
            (Problem::Unread, "33", 9, "Soubor nelze přečíst: používá ho jiný program.".into(), false),
            (Problem::Unread, "433", 9, "Soubor nelze přečíst: zařízení už není připojené.".into(), false),
        ] {
            assert_eq!(why("a.mp4", problem, name, size), (text, on), "{problem:?}");
        }
        // The process ended by itself, and one that hangs.
        let mut p = player("a.mp4", false);
        assert!(matches!(p.accept(Event(p.run.n, Said::End)), Step::Failed(w) if w == GONE));
        for (known, asks) in [(false, START), (true, ANSWER)] {
            let mut p = player("a.mp4", false);
            if known {
                meta(&mut p, 9.0, 9);
                frame(&mut p, host::STATE, &[&[1]]);
            }
            assert!((0..asks).all(|_| p.tick() && !p.run.left()));
            // Every word counts.
            at(&mut p, host::TIME, 1.0);
            assert!((0..asks).all(|_| p.tick() && !p.run.left()));
            p.tick();
            assert!(p.run.left() && !p.tick());
            assert!(matches!(p.accept(Event(p.run.n, Said::Silent)), Step::Failed(w) if w == GONE));
        }
        // Paused, nobody waits for it.
        let mut p = player("a.mp4", false);
        meta(&mut p, 9.0, 9);
        frame(&mut p, host::STATE, &[&[1]]);
        p.pause();
        assert!(p.tick());
        frame(&mut p, host::STATE, &[&[0]]);
        assert!((0..100).all(|_| !p.tick()) && !p.run.left());
    }

    /// The process stops the time while the position is dragged and says nothing of it: held still
    /// for a minute, the slider is no reason to give up a player that is well.
    #[test]
    fn a_slider_held_still_is_not_a_player_that_hangs() {
        let mut p = player("a.mp4", false);
        meta(&mut p, 60.0, 9);
        frame(&mut p, host::STATE, &[&[1]]);
        p.set(Part::Seek, 10.0, false);
        // The answer is waited for.
        assert!(p.tick());
        at(&mut p, host::SOUGHT, 10.0);
        assert!((0..60).all(|_| !p.tick()) && !p.run.left());
        // Let go it plays on, and is watched again.
        p.set(Part::Seek, 11.0, true);
        at(&mut p, host::SOUGHT, 11.0);
        frame(&mut p, host::STATE, &[&[1]]);
        assert!((0..=ANSWER).all(|_| p.tick()) && p.run.left());
    }

    /// Paused (also by a minimised window) while the process still opens the file again.
    #[test]
    fn a_pause_during_the_start_counts() {
        let mut a = player("a.mp3", true);
        meta(&mut a, 60.0, 0);
        at(&mut a, host::TIME, 12.0);
        let _b = player("b.mp3", false);
        a.press(Part::Play);
        a.pause();
        lines();
        meta(&mut a, 60.0, 0);
        // The place is found, but nothing plays, and nobody waits for a word about it.
        assert_eq!((lines(), name(&a, Part::Play).as_str()), (vec!["seek 12.000 1".to_string()], "Přehrát"));
        at(&mut a, host::SOUGHT, 12.0);
        assert!((0..60).all(|_| !a.tick()) && !a.run.left());
        a.press(Part::Play);
        assert_eq!(lines(), ["play"]);
    }

    #[test]
    fn a_drive_that_hangs_is_not_the_players_fault() {
        crate::fsys::pretend_dead("U:\\");
        for (path, why) in [(r"U:\a.mp4", NO_DRIVE), (r"Q:\a.mp4", GONE)] {
            let mut p = Player::new(preview::tests::to_play(path, false), HWND::default(), Duration::ZERO);
            assert!((0..=START).all(|_| p.tick()) && p.run.left());
            assert!(matches!(p.accept(Event(p.run.n, Said::Silent)), Step::Failed(w) if w == why), "{path}");
        }
        // Not even when it answers after all.
        let mut p = Player::new(preview::tests::to_play(r"U:\a.mp4", false), HWND::default(), Duration::ZERO);
        assert!(matches!(frame(&mut p, host::PROBLEM, &[&[Problem::Unread as u8], b"1117"]), Step::Failed(w) if w == NO_DRIVE));
    }

    /// Turned down to nothing is silent too, and the button brings the sound back.
    #[test]
    fn no_volume_is_silent_and_the_button_ends_it() {
        let mut p = player("a.mp3", true);
        // As it was saved by an earlier run.
        set_loudness(0.0, false);
        assert_eq!((name(&p, Part::Mute).as_str(), p.state(Part::Mute)), ("Zapnout zvuk", Value::Toggle(true)));
        p.press(Part::Mute);
        assert!(volume() > 0.0 && !muted() && p.state(Part::Mute) == Value::Toggle(false));
        // As loud as before it was turned down, notch by notch.
        set_loudness(70.0, false);
        p.press(Part::Mute);
        p.press(Part::Mute);
        while volume() > 0.0 {
            p.wheel(Part::Mute, -1.0);
        }
        assert_eq!(name(&p, Part::Mute), "Zapnout zvuk");
        p.press(Part::Mute);
        assert_eq!((volume(), name(&p, Part::Mute).as_str()), (70.0, "Ztlumit"));
    }

    /// Also the volume that was saved by an earlier run is one to go back to.
    #[test]
    fn the_saved_volume_is_brought_back() {
        set_loudness(80.0, false);
        let mut p = player("a.mp3", true);
        p.set(Part::Volume, 0.0, true);
        p.press(Part::Mute);
        assert_eq!((volume(), muted()), (80.0, false));
    }

    /// It ends with its own tab and window, not with what happens in others.
    #[test]
    fn another_tab_or_window_does_not_end_it() {
        use crate::app::{App, Loc};
        let window = |n: isize| {
            let mut a = App::new(Loc::Computer);
            (a.offscreen, a.hwnd) = (true, HWND(n as _));
            (a.w, a.h, a.preview_on) = (1200.0, 700.0, true);
            a.new_tab(Loc::Computer);
            a.pane.in_window(a.hwnd);
            a
        };
        let (mut a, mut b) = (window(1), window(2));
        a.pane.show(std::path::Path::new(r"Q:\a.mp3"), &crate::app::tests::test_entry("a.mp3"));
        a.pane.press(Part::Play);
        let run = NOW.with_borrow(|now| now.as_ref().unwrap().0.clone());
        b.switch_tab(0);
        b.new_tab(Loc::Computer);
        b.close_tab(0);
        assert!(!run.left(), "another window");
        assert_eq!(a.cur, 1);
        a.close_tab(0);
        assert!(!run.left(), "a tab behind it");
        a.new_tab(Loc::Computer);
        assert!(run.left());
        for close in [false, true] {
            a.pane.press(Part::Play);
            let run = NOW.with_borrow(|now| now.as_ref().unwrap().0.clone());
            assert!(!run.left());
            if close { a.close_tab(a.cur) } else { a.switch_tab(0) }
            assert!(run.left(), "{close}");
            if !close {
                a.new_tab(Loc::Computer);
            }
        }
    }

    #[test]
    fn a_video_has_its_shape_and_its_size_in_pixels() {
        let near = |r: Rect, x: f32, y: f32, w: f32, h: f32| [(r.x, x), (r.y, y), (r.w, w), (r.h, h)].iter().all(|(a, b)| (a - b).abs() < 0.01);
        assert!(near(fit(Rect::new(0.0, 10.0, 160.0, 160.0), 16.0, 9.0), 0.0, 45.0, 160.0, 90.0));
        assert!(near(fit(Rect::new(0.0, 0.0, 160.0, 160.0), 9.0, 16.0), 35.0, 0.0, 90.0, 160.0));
        let hwnd = unsafe { CreateWindowExW(Default::default(), w!("STATIC"), PCWSTR::null(), WS_POPUP, 0, 0, 9, 9, None, None, None, None) }.unwrap();
        let mut p = player("a.mp4", false);
        p.window = hwnd;
        lines();
        let window = |w, h| RECT { left: 0, top: 44, right: w, bottom: 44 + h };
        // Before it is known how large the video is there is nothing to say.
        p.put(window(900, 600));
        assert!(p.video() && lines().is_empty());
        frame(&mut p, host::META, &[&9f64.to_le_bytes(), &1280u32.to_le_bytes(), &720u32.to_le_bytes(), &[3]]);
        assert_eq!(lines(), ["size 900 506"]);
        // Once for each size, and none for a window without room.
        p.put(window(900, 600));
        p.cover(true);
        p.put(window(900, 0));
        assert!(lines().is_empty());
        p.put(window(320, 600));
        assert_eq!(lines(), ["size 320 180"]);
        // The line that says what is missing takes its room from the picture.
        p.put(window(320, 180));
        frame(&mut p, host::PROBLEM, &[&[Problem::CodecSound as u8], b"AC-3"]);
        let high = 180.0 - NOTE * crate::win::scale_of(hwnd, None);
        assert_eq!(lines(), [format!("size {:.0} {}", (160.0 + high * 8.0 / 9.0).round() - (160.0 - high * 8.0 / 9.0).round(), high.round())]);
        // A sound has no picture, whatever its name says.
        meta(&mut p, 9.0, 0);
        assert!(!p.video());
        let _ = unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn the_volume_is_saved_when_it_is_let_go() {
        let kept = || KEPT.replace(0);
        let mut p = Preview::new(HWND::default(), false, 2560);
        p.show(std::path::Path::new(r"Q:\a.mp3"), &crate::app::tests::test_entry("a.mp3"));
        paint(|c, t| p.draw_strip(c, t, Rect::new(0.0, 0.0, 900.0, 44.0), (None, None)));
        let r = p.rect(Part::Volume).unwrap();
        let now = |p: &Preview| if let Value::Range { at, text, .. } = p.value(Part::Volume) { (at.round(), text) } else { panic!() };
        set_loudness(100.0, true);
        p.down(r.x + 20.0, r.cy());
        // Louder is not silent.
        assert_eq!((now(&p), p.value(Part::Mute)), ((25.0, "25 %".into()), Value::Toggle(false)));
        for i in 20..60 {
            assert!(p.drag(r.x + i as f32, r.cy()));
        }
        assert_eq!(kept(), 0);
        p.up(r.x + 40.0, r.cy());
        assert_eq!((now(&p), kept()), ((50.0, "50 %".into()), 1));
        // Somebody else takes the mouse, and then the button comes up.
        p.down(r.x + 40.0, r.cy());
        p.drag(r.x + 60.0, r.cy());
        p.let_loose();
        p.up(r.x, r.cy());
        assert_eq!((now(&p).0, kept()), (75.0, 1));
        // Keys, one after the other; the wheel after it has come to rest.
        assert!(p.key(VK_DOWN, false, true) && p.key_on(Part::Volume, VK_UP));
        assert_eq!((now(&p).0, kept()), (75.0, 2));
        assert!((0..10).all(|_| p.wheel(r.cx(), r.cy(), 0.5, (0.0, 0.0))));
        assert_eq!((now(&p).0, kept()), (100.0, 0));
        assert!(!p.wheel(450.0, r.cy(), 1.0, (0.0, 0.0)));
        drop(p);
        assert_eq!(kept(), 1);
        // The mute button and its key.
        let mut p = player("b.mp3", false);
        p.press(Part::Mute);
        assert_eq!((name(&p, Part::Mute).as_str(), kept(), lines().last().unwrap().as_str()), ("Zapnout zvuk", 1, "mute 1"));
        assert!(p.key(VK_M, false));
        assert_eq!((name(&p, Part::Mute).as_str(), kept()), ("Ztlumit", 1));
        assert!(lines().iter().all(|l| !l.starts_with("volume") || l == "volume 0"));
    }
}
