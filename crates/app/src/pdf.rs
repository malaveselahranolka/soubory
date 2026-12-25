//! The pages of a PDF, drawn by Windows' own engine in a second process ([`engine`], helper.rs).
//! Each preview has a [`Desk`]: one thread with at most one such process, for one file after the
//! other. It lends the process the file for a single request, so between two of them nobody has the
//! file open and it can be renamed, deleted, replaced or its drive removed; during one an operation
//! of fm's takes it back (preview/hold.rs), which costs the process.
//!
//! Every frame names the one page most needed ([`Pages::ask`]) and one is drawn at a time, so
//! scrolling fast leaves no queue behind.
use crate::docread::{DAMAGED, LOCKED};
use crate::fsys;
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::helper::{Child, Frame, Refused};
use crate::preview::{self, Content, Job, Step, What, post};
use crate::theme::{Color, Theme, rgb};
pub use engine::serve;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    ops::Range,
    os::windows::fs::MetadataExt,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;

mod engine;
#[cfg(test)]
mod sample;

/// A page of so many pixels is drawn whole and stands 1:1. A larger one comes roughly, with one
/// sharp cut-out over the part in view: a plan that is enlarged would take gigabytes.
const WHOLE: f32 = 8e6;
const ROUGH: f32 = 2e6;
/// No side of a picture is longer: graphics devices take 16384 at most, some less.
const SIDE: f32 = 8192.0;
/// The longest side of a page in DIPs. PDF allows 200 inches, which is 19200.
const PAPER: f32 = 20_000.0;

/// How long opening may take, and one page. The machine that runs the tests may be busy for minutes.
const OPENING: Duration = Duration::from_secs(if cfg!(test) { 300 } else { 10 });
const DRAWING: Duration = Duration::from_secs(if cfg!(test) { 300 } else { 30 });
/// So much longer a request may take that nobody waits for: most are done by then, and a new
/// process takes longer to start.
const GRACE: Duration = Duration::from_millis(250);
/// The same for a page that was scrolled out of view while one in view waits.
const PASSED: Duration = Duration::from_secs(1);
/// After it an empty sheet says that it is being drawn.
const SLOW: Duration = Duration::from_secs(1);
/// The process ends when nothing was asked of it for so long, sooner when no PDF is shown.
const IDLE: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 60 });
const REST: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 5 });
/// A drive that takes longer to open a file does not hold up the next one.
const HELD_UP: Duration = Duration::from_secs(2);
/// So many times the process may crash or hang over one document.
const DEATHS: u8 = 3;
const MEMORY: usize = 2 << 30;

const MANY: &str = "Dokument má přes 100 000 stran, tolik jich náhled nezobrazí. Otevřete ho v jeho programu.";

/// On paper, which is white in every theme.
const INK: Color = rgb(0x5C5C5C);

// ---- in the window --------------------------------------------------------------------------------

/// What the reading side sends back ([`What::Page`]).
pub struct Answer(Got);

#[cfg(test)]
impl Answer {
    pub fn locked() -> Answer {
        Answer(Got::Locked)
    }
}

enum Got {
    Sizes(Vec<(f32, f32)>),
    Page(Wish, Vec<u8>),
    /// This page cannot be drawn.
    Bad(usize),
    /// Given up, because it was scrolled past.
    Passed,
    /// Only in the cloud by now.
    Online,
    Failed(String),
    /// Only its password would open it.
    Locked,
}

/// Page `n` enlarged to `w` by `h` pixels, of which `part` (left, top, right, bottom) is drawn.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Wish {
    n: usize,
    w: u32,
    h: u32,
    part: [u32; 4],
}

impl Wish {
    fn whole(&self) -> bool {
        self.part == [0, 0, self.w, self.h]
    }

    /// Where the snapping of its edges to pixels makes a page one pixel larger or smaller as it
    /// scrolls, the picture stays right.
    fn as_large_as(&self, w: u32, h: u32) -> bool {
        self.w.abs_diff(w) <= 1 && self.h.abs_diff(h) <= 1
    }
}

struct Shot {
    of: Wish,
    /// Until the first frame makes the bitmap of them.
    px: Vec<u8>,
    bmp: Option<ID2D1Bitmap>,
}

/// A page as it stands in the view: enlarged to so many pixels, of which these can be seen.
#[derive(Clone, Copy, Debug)]
struct Seen {
    n: usize,
    w: u32,
    h: u32,
    view: [u32; 4],
}

pub struct Pages {
    desk: Arc<Desk>,
    job: Job,
    /// Offscreen there is nobody to bring answers: the reading is done on the spot.
    now: Option<Reader>,
    sizes: Vec<(f32, f32)>,
    shots: Vec<Shot>,
    bad: HashSet<usize>,
    /// Since when a page has been an empty sheet.
    blank: HashMap<usize, Instant>,
    /// In the frame being painted.
    seen: Vec<Seen>,
    /// The page being drawn, until its answer is here.
    busy: Option<usize>,
    /// Nothing was needed at the last frame.
    settled: bool,
}

thread_local! {
    /// The desks of the window thread's previews, by [`Job::id`].
    static DESKS: RefCell<Vec<(usize, Arc<Desk>)>> = const { RefCell::new(Vec::new()) };
}

impl Pages {
    /// Starts reading; the pages' sizes come as [`Step::Sizes`], `offscreen` at once.
    pub fn open(job: Job, offscreen: bool) -> (Pages, Option<Step>) {
        if !offscreen {
            crate::win::watch_pools();
            return (Pages::start(job, |j, got| post(j.id, j.generation, What::Page(Answer(got)))), None);
        }
        let mut reader = Reader::default();
        let got = reader.answer(&Desk::default(), &job, Todo::Open);
        let mut p = Pages::new(job, Default::default(), Some(reader));
        let step = got.map(|g| p.accept(Answer(g)));
        (p, step)
    }

    fn new(job: Job, desk: Arc<Desk>, now: Option<Reader>) -> Pages {
        Pages { desk, job, now, sizes: Vec::new(), shots: Vec::new(), bad: HashSet::new(), blank: HashMap::new(), seen: Vec::new(), busy: None, settled: false }
    }

    fn start(job: Job, say: impl Fn(&Job, Got) + Send + 'static) -> Pages {
        let desk = DESKS.with(|d| {
            let mut d = d.borrow_mut();
            d.retain(|d| !d.1.lock().over);
            if let Some(d) = d.iter().find(|d| d.0 == job.id && d.1.give(&job)) {
                return d.1.clone();
            }
            let desk = Arc::new(Desk::default());
            desk.give(&job);
            d.retain(|d| d.0 != job.id);
            d.push((job.id, desk.clone()));
            let mine = desk.clone();
            std::thread::spawn(move || {
                let mut r = Reader::default();
                while let Some((job, todo)) = mine.next(&mut r) {
                    if let Some(got) = r.answer(&mine, &job, todo) {
                        say(&job, got);
                    }
                }
            });
            desk
        });
        Pages::new(job, desk, None)
    }

    pub fn accept(&mut self, a: Answer) -> Step {
        match a.0 {
            Got::Sizes(v) => {
                // The first time, or because it is another file by now.
                self.forget_bitmap();
                (self.busy, self.sizes) = (None, v.clone());
                self.bad.clear();
                return Step::Sizes(v);
            }
            Got::Page(of, px) => {
                self.busy = None;
                self.shots.retain(|s| s.of.n != of.n || s.of.whole() != of.whole());
                self.shots.push(Shot { of, px, bmp: None });
            }
            Got::Bad(n) => {
                self.busy = None;
                self.bad.insert(n);
            }
            Got::Passed => self.busy = None,
            Got::Online => return Step::Cloud,
            Got::Failed(why) => return Step::Failed(why),
            Got::Locked => return Step::Last(LOCKED.into()),
        }
        Step::Repaint
    }

    /// Page `n` (from 0) in `r`; only what is inside `clip` can be seen.
    pub fn page(&mut self, c: &mut Canvas, t: &Theme, n: usize, r: Rect, clip: Rect) {
        let px = |v: f32| (v * c.scale).round().max(0.0) as u32;
        let (w, h) = (px(r.w).max(1), px(r.h).max(1));
        let view = [px(clip.x - r.x), px(clip.y - r.y), px(clip.r() - r.x).min(w), px(clip.b() - r.y).min(h)];
        if view[0] >= view[2] || view[1] >= view[3] {
            return;
        }
        let seen = Seen { n, w, h, view };
        self.seen.push(seen);
        if let Some(mut reader) = self.now.take() {
            while !self.bad.contains(&n)
                && let Some(got) = seen.lacks(&self.shots).and_then(|w| reader.answer(&self.desk, &self.job, Todo::Page(w)))
            {
                self.accept(Answer(got));
            }
            self.now = Some(reader);
        }
        c.fill(r, rgb(0xFFFFFF));
        c.push_clip(r);
        let exact = self.shots.iter().any(|s| s.of.n == n && s.of.whole() && s.of.as_large_as(w, h));
        let mut drawn = false;
        // The sharp cut-out over the rough whole.
        for whole in [true, false] {
            // One of another enlargement would lie over the right picture.
            for s in self.shots.iter_mut().filter(|s| s.of.n == n && s.of.whole() == whole && (whole || !exact)) {
                if s.bmp.is_none() {
                    let [l, t, r, b] = s.of.part;
                    s.bmp = c.bitmap_from_bgra(r - l, b - t, &std::mem::take(&mut s.px));
                }
                let Some(b) = &s.bmp else { continue };
                // Its own size, or stretched until the right one comes.
                let (kx, ky) = if s.of.as_large_as(w, h) { (1.0 / c.scale, 1.0 / c.scale) } else { (r.w / s.of.w as f32, r.h / s.of.h as f32) };
                let [x0, y0, x1, y1] = s.of.part.map(|v| v as f32);
                c.bitmap(b, Rect::new(r.x + x0 * kx, r.y + y0 * ky, (x1 - x0) * kx, (y1 - y0) * ky), 1.0);
                drawn = true;
            }
        }
        if drawn {
            self.blank.remove(&n);
        } else {
            let since = *self.blank.entry(n).or_insert_with(Instant::now);
            let text = match self.bad.contains(&n) {
                true => format!("Stranu {} nelze zobrazit.", n + 1),
                false if since.elapsed() >= SLOW => "Načítá se…".into(),
                false => String::new(),
            };
            let [l, t, r1, b] = view.map(|v| v as f32 / c.scale);
            c.text(&text, Rect::new(r.x + l, r.y + (t + b) / 2.0 - 10.0, r1 - l, 20.0), Font::Small, INK, Align::Center);
        }
        c.pop_clip();
        c.round_stroke(r, 0.0, t.edge, 0.0);
    }

    /// After every frame: the pages in view. Has the one most needed drawn.
    pub fn ask(&mut self, shown: Range<usize>) {
        let seen = std::mem::take(&mut self.seen);
        let near = shown.start.saturating_sub(1)..shown.end + 1;
        self.shots.retain(|s| near.contains(&s.of.n));
        self.blank.retain(|n, _| near.contains(n));
        if self.now.is_some() {
            return;
        }
        let need = self.need(seen, &shown);
        self.settled = need.is_none();
        match (self.busy, need) {
            (Some(n), Some(w)) => self.desk.passed(!near.contains(&n) && shown.contains(&w.n)),
            (None, Some(w)) => {
                self.busy = Some(w.n);
                self.desk.todo(Todo::Page(w));
                crate::win::watch_pools();
            }
            (_, None) => {}
        }
    }

    /// The picture most needed: of a page in view without any, of one in view in another size, of
    /// the next page, of the one before.
    fn need(&self, mut seen: Vec<Seen>, shown: &Range<usize>) -> Option<Wish> {
        seen.retain(|s| !self.bad.contains(&s.n));
        // The page that fills most of the view comes first.
        seen.sort_by_key(|s| std::cmp::Reverse(u64::from(s.view[2] - s.view[0]) * u64::from(s.view[3] - s.view[1])));
        let blank = seen.iter().find(|s| !self.shots.iter().any(|x| x.of.n == s.n && x.of.whole()));
        if let Some(w) = blank.or(seen.iter().find(|s| s.lacks(&self.shots).is_some())).and_then(|s| s.lacks(&self.shots)) {
            return Some(w);
        }
        // Pixels for each DIP of paper, by the longer side: that is closer.
        let s = seen.first()?;
        let (w, h) = *self.sizes.get(s.n)?;
        let k = if w > h { s.w as f32 / w } else { s.h as f32 / h };
        [Some(shown.end), shown.start.checked_sub(1)].into_iter().flatten().filter(|n| !self.bad.contains(n)).find_map(|n| {
            let (w, h) = *self.sizes.get(n)?;
            // Only what a page in view lacks first: none of it is seen, so no part is sharper.
            let all = Seen { n, w: ((w * k).round() as u32).max(1), h: ((h * k).round() as u32).max(1), view: [0; 4] };
            all.lacks(&self.shots).filter(Wish::whole)
        })
    }

    /// The device the pictures were made for is gone.
    pub fn forget_bitmap(&mut self) {
        self.shots.clear();
        self.blank.clear();
    }

    /// Its thread is at work, or about to be. Painted again then: an empty sheet says after a
    /// while that it is being drawn.
    pub fn at_work(&self) -> bool {
        let w = self.desk.lock();
        w.at_work || w.todo.is_some()
    }

    /// The drive does not even open the file.
    pub fn stuck(&self) -> bool {
        self.desk.lock().held_up(OPENING)
    }

    /// `--dev-keys`.
    pub fn state(&self) -> &'static str {
        if self.busy.is_some() {
            "drawing"
        } else if self.settled {
            "drawn"
        } else {
            "opening"
        }
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        let mut w = self.desk.lock();
        if w.job.as_ref().is_some_and(|j| j.generation == self.job.generation) {
            (w.job, w.todo) = (None, None);
        }
        w.over |= self.job.over() || w.held_up(HELD_UP);
        drop(w);
        self.desk.bell.notify_all();
    }
}

impl Seen {
    /// How it is to be drawn: whole, or roughly with a sharp part.
    fn plan(&self) -> (Wish, Option<Wish>) {
        let (w, h) = (self.w as f32, self.h as f32);
        let whole = |w: u32, h: u32| Wish { n: self.n, w, h, part: [0, 0, w, h] };
        if w * h <= WHOLE && w.max(h) <= SIDE {
            return (whole(self.w, self.h), None);
        }
        let k = (ROUGH / (w * h)).sqrt().min(SIDE / w.max(h));
        let [l, t, r, b] = self.view;
        // With a margin, for the next steps of scrolling.
        let (x, y) = if ((r - l) * (b - t)) as f32 * 2.25 <= WHOLE { ((r - l) / 4, (b - t) / 4) } else { (0, 0) };
        let part = [l.saturating_sub(x), t.saturating_sub(y), (r + x).min(self.w), (b + y).min(self.h)];
        (whole(((w * k) as u32).max(1), ((h * k) as u32).max(1)), Some(Wish { n: self.n, w: self.w, h: self.h, part }))
    }

    /// What is to be drawn next for it: any picture at all, the sharp part, the right size.
    fn lacks(&self, shots: &[Shot]) -> Option<Wish> {
        let (all, part) = self.plan();
        let mut mine = shots.iter().map(|s| &s.of).filter(|w| w.n == self.n);
        let Some(whole) = mine.clone().find(|w| w.whole()) else { return Some(all) };
        let [l, t, r, b] = self.view;
        let covers = |w: &Wish| w.as_large_as(self.w, self.h) && w.part[0] <= l && w.part[1] <= t && w.part[2] >= r && w.part[3] >= b;
        match part {
            None => (!whole.as_large_as(self.w, self.h)).then_some(all),
            Some(p) if !mine.any(covers) => Some(p),
            // Under the sharp part it may be larger than it has to be.
            Some(_) => (whole.w * 10 < all.w * 9).then_some(all),
        }
    }
}

// ---- the desk ---------------------------------------------------------------------------------------

#[derive(Default)]
struct Desk {
    work: Mutex<Work>,
    bell: Condvar,
}

#[derive(Default)]
struct Work {
    /// The document on show.
    job: Option<Job>,
    todo: Option<Todo>,
    at_work: bool,
    /// Since when the page under way has been out of view while one in view waits.
    passed: Option<Instant>,
    /// Since when the drive has been asked for the file.
    lending: Option<Instant>,
    /// The process, and whether it has the file.
    #[cfg(test)]
    child: (u32, bool),
    /// The thread is gone or ends as soon as it can.
    over: bool,
}

#[derive(Clone, Copy)]
enum Todo {
    Open,
    Page(Wish),
}

impl Work {
    fn held_up(&self, limit: Duration) -> bool {
        self.lending.is_some_and(|t| t.elapsed() >= limit)
    }
}

impl Desk {
    fn lock(&self) -> MutexGuard<'_, Work> {
        self.work.lock().unwrap()
    }

    /// The next document. False: this desk's thread is of no use any more.
    fn give(&self, job: &Job) -> bool {
        let mut w = self.lock();
        w.over |= w.held_up(HELD_UP);
        if !w.over {
            (w.job, w.todo, w.passed) = (Some(job.clone()), Some(Todo::Open), None);
        }
        self.bell.notify_all();
        !w.over
    }

    fn todo(&self, t: Todo) {
        let mut w = self.lock();
        (w.todo, w.passed) = (Some(t), None);
        self.bell.notify_all();
    }

    fn passed(&self, yes: bool) {
        let mut w = self.lock();
        w.passed = w.passed.filter(|_| yes).or(yes.then(Instant::now));
    }

    /// Waits for work. None: the preview is gone, or has shown no PDF for a while.
    fn next(&self, r: &mut Reader) -> Option<(Job, Todo)> {
        let mut w = self.lock();
        w.at_work = false;
        while !w.over {
            if let Some(job) = w.job.clone()
                && let Some(todo) = w.todo.take()
            {
                w.at_work = true;
                return Some((job, todo));
            }
            let limit = if w.job.is_some() { IDLE } else { REST };
            let (back, t) = self.bell.wait_timeout(w, limit).unwrap();
            w = back;
            if t.timed_out() && w.todo.is_none() {
                w.over |= w.job.is_none();
                drop(w);
                r.lose();
                w = self.lock();
            }
        }
        None
    }
}

// ---- reading ------------------------------------------------------------------------------------------

/// The thread's side: the process and what it has open.
#[derive(Default)]
struct Reader {
    child: Option<Child>,
    /// The process has the document of this job open.
    open: bool,
    generation: u64,
    /// Size and date of the file when it was opened first.
    known: Option<(u64, u64)>,
    /// The window has the sizes of its pages.
    told: bool,
    deaths: u8,
}

/// Why a request brought nothing.
enum Fault {
    /// It ends the preview; the sentence is for the user, "" for none.
    Why(String),
    Online,
    /// Another file is there now, or this one was written to.
    Changed,
    /// Nobody waits for it, or an operation of fm's has the file and has told the preview.
    Quiet,
    Passed,
    /// The process crashed, or took too long.
    Died { late: bool },
    /// It was gone already, so the page asked for is not to blame.
    Ended,
}

impl Reader {
    /// Ends the process.
    fn lose(&mut self) {
        (self.child, self.open) = (None, false);
    }

    /// What `todo` brought. None: nobody waits for it.
    fn answer(&mut self, desk: &Desk, job: &Job, todo: Todo) -> Option<Got> {
        if self.generation != job.generation {
            (self.generation, self.open, self.known, self.told, self.deaths) = (job.generation, false, None, false, 0);
        }
        while job.wanted() {
            // Opened again after a rest or a crash: what the process had open went with it.
            let page = if let Todo::Page(w) = todo { Some(w).filter(|_| self.open) } else { None };
            let fault = match (self.request(desk, job, page), page) {
                (Ok((engine::OK, b)), Some(w)) => match picture(b, &w) {
                    Some(px) => return Some(Got::Page(w, px)),
                    None => nonsense(),
                },
                (Ok(_), Some(w)) => return Some(Got::Bad(w.n)),
                (Ok((engine::OK, b)), None) => match sizes(&b) {
                    Some(v) => {
                        self.open = true;
                        if !std::mem::replace(&mut self.told, true) {
                            return Some(Got::Sizes(v));
                        }
                        continue;
                    }
                    None => nonsense(),
                },
                (Ok((status, b)), None) => return Some(refused(status, &b)),
                (Err(f), _) => f,
            };
            match fault {
                Fault::Why(s) => return Some(Got::Failed(s)),
                Fault::Online => return Some(Got::Online),
                Fault::Quiet => return None,
                Fault::Passed => return Some(Got::Passed),
                Fault::Changed => {
                    (self.open, self.known, self.told) = (false, None, false);
                    // Somebody may be writing it.
                    std::thread::sleep(Duration::from_millis(50));
                }
                f @ (Fault::Died { .. } | Fault::Ended) => {
                    self.lose();
                    self.deaths += 1;
                    let late = matches!(f, Fault::Died { late: true });
                    // An opening that hangs would hang again.
                    if self.deaths == DEATHS || late && page.is_none() {
                        return Some(Got::Failed(if late { preview::STUCK } else { DAMAGED }.into()));
                    }
                    if let (Some(w), Fault::Died { .. }) = (page, f) {
                        return Some(Got::Bad(w.n));
                    }
                }
            }
        }
        None
    }

    /// Lends the file for one request: a page, or opening the document.
    fn request(&mut self, desk: &Desk, job: &Job, page: Option<Wish>) -> Result<Frame, Fault> {
        if self.child.is_none() {
            self.start(desk)?;
        }
        let Some(child) = &mut self.child else { return Err(Fault::Quiet) };
        if !job.wanted() {
            return Err(Fault::Quiet);
        }
        if fsys::hung(&job.path) {
            return Err(Fault::Why(preview::NO_DRIVE.into()));
        }
        let held = preview::hold(&job.path, None).ok_or_else(|| Fault::Why(preview::BUSY.into()))?;
        desk.lock().lending = Some(Instant::now());
        let lent = lend(child, job, &mut self.known);
        desk.lock().lending = None;
        let lent = lent?;
        let file = lent.handle();
        let line = match page {
            // Debug builds: the process is told to hang where FM_FAKE_STUCK names the file, or one
            // of its pages („a.pdf\\strana 3“).
            p if crate::pool::fakes_stuck(&p.map_or(job.path.clone(), |w| job.path.join(format!("strana {}", w.n + 1)))) => "hang".into(),
            None => format!("open {file}"),
            Some(Wish { n, w, h, part: [l, t, r, b] }) => format!("page {file} {n} {w} {h} {l} {t} {r} {b}"),
        };
        let taken = Arc::new(AtomicBool::new(false));
        held.freed_by({
            let taken = taken.clone();
            move || {
                taken.store(true, SeqCst);
                lent.take_back();
            }
        });
        #[cfg(test)]
        {
            desk.lock().child.1 = true;
        }
        let start = Instant::now();
        let left = Cell::new(None);
        let limit = if page.is_some() { DRAWING } else { OPENING };
        let r = child.ask(&line, limit, || {
            let w = desk.lock();
            if job.wanted() {
                return !w.passed.is_some_and(|t| t.elapsed() >= PASSED);
            }
            let since = left.get().unwrap_or_else(Instant::now);
            left.set(Some(since));
            !w.over && since.elapsed() < GRACE
        });
        // Closes the file, before anybody hears that it is free. After an answer the process goes on.
        held.freed_by(|| ());
        drop(held);
        #[cfg(test)]
        {
            desk.lock().child.1 = false;
        }
        if let Ok(frame) = r {
            return Ok(frame);
        }
        let late = start.elapsed() >= limit;
        let fault = if taken.load(SeqCst) || !job.wanted() {
            Fault::Quiet
        } else if desk.lock().passed.is_some() {
            Fault::Passed
        } else {
            log(&format!("ended while it {} (exit code {:#x}, too long: {late})", if page.is_some() { "drew a page" } else { "opened a document" }, child.exit_code().unwrap_or(0)));
            Fault::Died { late }
        };
        // `ask` has ended it.
        self.lose();
        Err(fault)
    }

    /// A process ready to draw. Not cut short for a file nobody waits for any more: with an arrow
    /// key held down there would never be one.
    fn start(&mut self, desk: &Desk) -> Result<(), Fault> {
        #[cfg(not(test))]
        let made = Child::start("--read-pdf", Some(MEMORY));
        #[cfg(test)]
        let made = Child::start_exe(&crate::helper::fm_beside_tests(), "--read-pdf", Some(MEMORY));
        let mut child = made.map_err(|e| {
            log(&format!("does not start: {e}"));
            Fault::Why(String::new())
        })?;
        let start = Instant::now();
        if child.ask("ready", OPENING, || !desk.lock().over).is_err() {
            if desk.lock().over {
                return Err(Fault::Quiet);
            }
            let late = start.elapsed() >= OPENING;
            log(&format!("cannot work (exit code {:#x}, too long: {late})", child.exit_code().unwrap_or(0)));
            return Err(Fault::Why(if late { preview::STUCK } else { "" }.into()));
        }
        #[cfg(test)]
        {
            desk.lock().child = (child.id(), false);
        }
        self.child = Some(child);
        Ok(())
    }
}

/// Its answer cannot be: it is not asked again.
fn nonsense() -> Fault {
    log("answered what cannot be");
    Fault::Died { late: false }
}

fn log(what: &str) {
    crate::prefs::log(&format!("the reader of PDF {what}"));
}

fn lend(child: &Child, job: &Job, known: &mut Option<(u64, u64)>) -> Result<crate::helper::Lent, Fault> {
    let unread = |e: &std::io::Error| Fault::Why(if e.kind() == std::io::ErrorKind::NotFound { preview::GONE.into() } else { said(preview::unread(e)) });
    let (size, date) = match *known {
        Some(k) => k,
        // Not the list's: that one may come from the index, or have none.
        None => {
            let m = std::fs::symlink_metadata(&job.path).map_err(|e| unread(&e))?;
            if m.is_file() && m.file_size() == 0 {
                return Err(Fault::Why(preview::EMPTY.into()));
            }
            (m.file_size(), m.last_write_time())
        }
    };
    let lent = child.lend(&job.path, size, date).map_err(|e| match e {
        Refused::Online => Fault::Online,
        Refused::Changed => Fault::Changed,
        Refused::Unread(e) => unread(&e),
        Refused::Ended => Fault::Ended,
    })?;
    *known = Some((size, date));
    Ok(lent)
}

fn said(m: preview::Made) -> String {
    if let Content::Cannot(why) = m.content { why } else { String::new() }
}

/// Why it was not opened.
fn refused(status: u8, payload: &[u8]) -> Got {
    Got::Failed(match (status, payload.try_into().map(i32::from_le_bytes)) {
        (engine::PASSWORD, _) => return Got::Locked,
        // The type's handler may know it.
        (engine::ENCRYPTED, _) => LOCKED.into(),
        (engine::MANY, _) => MANY.into(),
        (engine::UNREAD, Ok(code)) => said(preview::unread(&std::io::Error::from_raw_os_error(code))),
        _ => DAMAGED.into(),
    })
}

// The answers of a process that reads other people's files are not trusted.

fn sizes(b: &[u8]) -> Option<Vec<(f32, f32)>> {
    let side = |b: &[u8]| Some(f32::from_le_bytes(b.try_into().ok()?)).filter(|v| v.is_finite() && *v > 0.0);
    let one = |b: &[u8]| {
        let (w, h) = (side(&b[..4])?, side(&b[4..])?);
        let k = (PAPER / w.max(h)).min(1.0);
        Some(((w * k).max(1.0), (h * k).max(1.0)))
    };
    if b.len() > engine::PAGES as usize * 8 {
        return None;
    }
    let v: Option<Vec<_>> = b.chunks(8).map(|b| if b.len() == 8 { one(b) } else { None }).collect();
    v.filter(|v| !v.is_empty())
}

/// The pixels of an answer to `of`.
fn picture(mut b: Vec<u8>, of: &Wish) -> Option<Vec<u8>> {
    let side = |k: usize| Some(u32::from_le_bytes(b.get(k..k + 4)?.try_into().ok()?));
    let [l, t, r, bottom] = of.part;
    let (w, h) = (side(0)?, side(4)?);
    if (w, h) != (r - l, bottom - t) || b.len() as u64 != 8 + u64::from(w) * u64::from(h) * 4 {
        return None;
    }
    b.drain(..8);
    Some(b)
}

#[cfg(test)]
mod tests {
    use super::sample::{QUARTER, pdf, slow};
    use super::*;
    use crate::preview::tests::{job, next_job};
    use std::{
        path::PathBuf,
        sync::mpsc::{Receiver, channel},
    };

    /// For what must come: this machine may be busy with other work for minutes.
    const LONG: Duration = Duration::from_secs(300);

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("fm-pages-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
        fn file(&self, name: &str, b: &[u8]) -> PathBuf {
            let p = self.0.join(name);
            std::fs::write(&p, b).unwrap();
            p
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The pages of a new preview without a window: what its desk says comes here.
    fn start(j: &Job) -> (Pages, Receiver<Got>) {
        DESKS.with(|d| d.borrow_mut().clear());
        let (tx, rx) = channel();
        (Pages::start(j.clone(), move |_, got| _ = tx.send(got)), rx)
    }

    /// So many equal pages.
    fn many(n: usize) -> Vec<u8> {
        pdf(&vec![(200, 200, QUARTER); n], "")
    }

    fn seen(n: usize) -> Seen {
        Seen { n, w: 100, h: 100, view: [0, 0, 100, 100] }
    }

    impl Pages {
        /// A frame that shows page `n`.
        fn frame(&mut self, n: usize) {
            self.seen.push(seen(n));
            self.ask(n..n + 1);
        }
    }

    fn whole(n: usize, w: u32, h: u32) -> Wish {
        Wish { n, w, h, part: [0, 0, w, h] }
    }

    fn shot(of: Wish) -> Shot {
        Shot { of, px: Vec::new(), bmp: None }
    }

    #[test]
    fn answers_that_cannot_be_are_refused() {
        let b = |v: &[f32]| v.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        assert_eq!(sizes(&b(&[794.0, 1123.0, 10.0, 0.5])), Some(vec![(794.0, 1123.0), (10.0, 1.0)]));
        // 200 inches fit, more is made smaller.
        assert_eq!(sizes(&b(&[19_200.0, 100.0, 40_000.0, 400.0])), Some(vec![(19_200.0, 100.0), (20_000.0, 200.0)]));
        for bad in [&[][..], &[1.0], &[f32::NAN, 1.0], &[1.0, f32::INFINITY], &[0.0, 5.0], &[5.0, -5.0], &[5.0, 5.0, 5.0]] {
            assert_eq!(sizes(&b(bad)), None, "{bad:?}");
        }
        assert_eq!(sizes(&[1; 13]), None);
        // The window lays out every one of them.
        assert_eq!([0, 1].map(|more| sizes(&b(&[5.0, 5.0]).repeat(engine::PAGES as usize + more)).map(|v| v.len())), [Some(100_000), None]);
        let of = Wish { n: 0, w: 100, h: 100, part: [10, 20, 12, 23] };
        let answer = |w: u32, h: u32, n: usize| [&w.to_le_bytes()[..], &h.to_le_bytes(), &vec![7; n]].concat();
        assert_eq!(picture(answer(2, 3, 24), &of), Some(vec![7; 24]));
        for bad in [answer(2, 3, 23), answer(2, 3, 25), answer(2, 3, 0), answer(3, 2, 24), answer(1 << 30, 1 << 30, 0), vec![2, 0, 0], Vec::new()] {
            assert_eq!(picture(bad, &of), None);
        }
    }

    #[test]
    fn a_large_page_comes_roughly_with_a_sharp_part() {
        // A page as wide as a window is drawn as it is.
        let a4 = Seen { n: 3, w: 1200, h: 1697, view: [0, 300, 1200, 1100] };
        assert_eq!(a4.plan(), (whole(3, 1200, 1697), None));
        let near = Seen { n: 3, w: 9000, h: 12_000, view: [4000, 5000, 5200, 5800] };
        let (all, part) = near.plan();
        assert!(all.whole() && (all.w * all.h) as f32 <= ROUGH && all.w * 12 / all.h == 9, "{all:?}");
        assert_eq!(part, Some(Wish { n: 3, w: 9000, h: 12_000, part: [3700, 4800, 5500, 6000] }));
        // At the edge of the page, and a strip longer than a picture may be.
        let end = Seen { view: [0, 11_500, 1200, 12_000], ..near };
        assert_eq!(end.plan().1.unwrap().part, [0, 11_375, 1500, 12_000]);
        let strip = Seen { n: 0, w: 20_000, h: 100, view: [0, 0, 1000, 100] };
        assert!(strip.plan().0.w <= SIDE as u32 && strip.plan().1.is_some());

        // First anything, then the sharp part, and that again only when it is left.
        let mut shots = Vec::new();
        assert_eq!(near.lacks(&shots), Some(all));
        shots.push(shot(all));
        assert_eq!(near.lacks(&shots), part);
        shots.push(shot(part.unwrap()));
        assert_eq!(near.lacks(&shots), None);
        assert_eq!(Seen { view: [4100, 5100, 5300, 5900], ..near }.lacks(&shots), None);
        assert!(Seen { view: [4400, 5000, 5600, 5800], ..near }.lacks(&shots).is_some());
        // Its edges snapped to pixels otherwise is no reason, another size is.
        let shots = [shot(whole(3, 1200, 1697))];
        assert_eq!(Seen { w: 1201, h: 1696, ..a4 }.lacks(&shots), None);
        assert_eq!(Seen { w: 1210, h: 1711, ..a4 }.lacks(&shots), Some(whole(3, 1210, 1711)));
    }

    #[test]
    fn the_page_most_needed_comes_first() {
        let mut p = Pages::new(job(PathBuf::from("a.pdf")), Default::default(), None);
        p.sizes = vec![(100.0, 100.0), (100.0, 100.0), (100.0, 100.0), (50.0, 200.0), (100.0, 100.0)];
        let at = |n: usize, top: u32, bottom: u32| Seen { n, w: 200, h: 200, view: [0, top, 200, bottom] };
        let view = || vec![at(1, 150, 200), at(2, 0, 180)];
        // The one that covers most of the view, the other one, the next, the one before.
        for want in [whole(2, 200, 200), whole(1, 200, 200), whole(3, 100, 400), whole(0, 200, 200)] {
            assert_eq!(p.need(view(), &(1..3)), Some(want));
            p.shots.push(shot(want));
        }
        assert_eq!(p.need(view(), &(1..3)), None);
        // Enlarged: a page without any picture before those that are only of another size.
        let near = vec![Seen { n: 2, w: 400, h: 400, view: [0, 0, 400, 390] }, Seen { n: 4, w: 400, h: 400, view: [0, 0, 400, 10] }];
        assert_eq!(p.need(near.clone(), &(2..5)).unwrap().n, 4);
        // One that failed is not asked for again.
        p.bad.insert(4);
        assert_eq!(p.need(near, &(2..5)).unwrap().n, 2);
    }

    #[test]
    fn pages_come_and_the_process_rests() {
        let d = Dir::new("rest");
        let j = job(d.file("a.pdf", &many(5)));
        let (mut p, rx) = start(&j);
        let Ok(Got::Sizes(v)) = rx.recv_timeout(LONG) else { panic!() };
        assert_eq!(v.len(), 5);
        p.accept(Answer(Got::Sizes(v)));
        for n in [0, 1] {
            // The next one is drawn ahead.
            p.frame(0);
            let Ok(Got::Page(w, px)) = rx.recv_timeout(LONG) else { panic!() };
            assert_eq!((w, px.len()), (whole(n, 100, 100), 40_000));
            assert!(px[90 * 400 + 40..][..4] == [0, 0, 0, 255] && px[..4] == [255; 4]);
            p.accept(Answer(Got::Page(w, px)));
        }
        p.frame(0);
        assert_eq!(p.state(), "drawn");
        // It ended after a while. The document is opened again for a page, and nobody is told.
        std::thread::sleep(IDLE + Duration::from_secs(1));
        p.frame(4);
        assert!(matches!(rx.recv_timeout(LONG), Ok(Got::Page(w, _)) if w.n == 4));
        // The thread, and with it the process, ends with the preview.
        let desk = Arc::downgrade(&p.desk);
        next_job(&j, None);
        drop(p);
        DESKS.with(|d| d.borrow_mut().clear());
        let t = Instant::now();
        while desk.strong_count() > 0 {
            assert!(t.elapsed() < LONG);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn going_through_a_folder_keeps_one_reader() {
        let d = Dir::new("arrow");
        let mut j = job(d.file("0.pdf", &many(1)));
        let (first, rx) = start(&j);
        let (desk, mut last) = (first.desk.clone(), first);
        for n in 1..30 {
            j = next_job(&j, Some(d.file(&format!("{n}.pdf"), &many(n + 1))));
            // The new preview is there before the old one is dropped.
            last = Pages::start(j.clone(), |_, _| ());
            assert!(Arc::ptr_eq(&desk, &last.desk));
            std::thread::sleep(Duration::from_millis(10));
        }
        // Whoever was first may have been answered, the last one is.
        let sizes = |g| if let Got::Sizes(v) = g { v.len() } else { panic!() };
        while sizes(rx.recv_timeout(LONG).unwrap()) != 30 {}
        drop(last);
    }

    /// Its first page takes seconds and is being drawn.
    fn slow_page(d: &Dir) -> (Pages, Receiver<Got>) {
        let slow = slow();
        let p = d.file("a.pdf", &pdf(&[(600, 600, &slow), (200, 200, QUARTER), (600, 600, &slow), (600, 600, &slow), (200, 200, "")], ""));
        let (mut p, rx) = start(&job(p));
        let Ok(Got::Sizes(v)) = rx.recv_timeout(LONG) else { panic!() };
        p.accept(Answer(Got::Sizes(v)));
        draw_slowly(&mut p, 0);
        (p, rx)
    }

    fn draw_slowly(p: &mut Pages, n: usize) {
        p.seen.push(Seen { n, w: 2400, h: 2400, view: [0, 0, 1000, 1000] });
        p.ask(n..n + 1);
        let t = Instant::now();
        while !p.desk.lock().child.1 {
            assert!(t.elapsed() < LONG);
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    #[test]
    fn an_operation_takes_the_file_while_a_page_is_drawn() {
        let d = Dir::new("taken");
        let (mut p, rx) = slow_page(&d);
        let (path, moved) = (p.job.path.clone(), d.0.join("b.pdf"));
        let t = Instant::now();
        let away = preview::let_go([path.as_path()]);
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        // Nobody has it open, not even for reading.
        drop(std::os::windows::fs::OpenOptionsExt::share_mode(std::fs::File::options().read(true).write(true), 0).open(&path).unwrap());
        std::fs::rename(&path, &moved).unwrap();
        // The preview is told by the operation, not by the reader; asked again it says why not.
        p.busy = None;
        p.frame(1);
        assert!(matches!(rx.recv_timeout(LONG), Ok(Got::Failed(why)) if why == preview::BUSY));
        std::fs::rename(&moved, &path).unwrap();
        drop(away);
        p.busy = None;
        p.frame(1);
        assert!(matches!(rx.recv_timeout(LONG), Ok(Got::Page(w, _)) if w.n == 1));
    }

    #[test]
    fn another_file_in_its_place_is_opened_anew() {
        let d = Dir::new("replaced");
        let (mut p, rx) = start(&job(d.file("a.pdf", &many(3))));
        assert!(matches!(rx.recv_timeout(LONG), Ok(Got::Sizes(v)) if v.len() == 3));
        // As programs save: a new file takes the name.
        std::fs::rename(d.file("new.tmp", &many(7)), &p.job.path).unwrap();
        p.frame(0);
        assert!(matches!(rx.recv_timeout(LONG), Ok(Got::Sizes(v)) if v.len() == 7));
        p.busy = None;
        p.frame(6);
        assert!(matches!(rx.recv_timeout(LONG), Ok(Got::Page(w, _)) if w.n == 6));
        // Gone.
        std::fs::remove_file(&p.job.path).unwrap();
        p.busy = None;
        p.frame(2);
        assert!(matches!(rx.recv_timeout(LONG), Ok(Got::Failed(why)) if why == preview::GONE));
    }

    fn kill(p: &Pages) {
        use windows::Win32::{Foundation::CloseHandle, System::Threading::*};
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, false, p.desk.lock().child.0).unwrap();
            TerminateProcess(h, 0xC0000005).unwrap();
            let _ = CloseHandle(h);
        }
    }

    #[test]
    fn a_crash_costs_one_page_and_three_the_preview() {
        let d = Dir::new("crash");
        let (mut p, rx) = slow_page(&d);
        kill(&p);
        let Ok(got @ Got::Bad(0)) = rx.recv_timeout(LONG) else { panic!() };
        p.accept(Answer(got));
        p.frame(1);
        assert!(matches!(rx.recv_timeout(LONG), Ok(Got::Page(w, _)) if w.n == 1));
        // Killed between two pages it is only started again: the page is not to blame.
        p.busy = None;
        kill(&p);
        std::thread::sleep(Duration::from_millis(500));
        p.frame(4);
        assert!(matches!(rx.recv_timeout(LONG), Ok(Got::Page(w, _)) if w.n == 4));
        p.busy = None;
        draw_slowly(&mut p, 2);
        kill(&p);
        assert!(matches!(rx.recv_timeout(LONG), Ok(Got::Failed(why)) if why == DAMAGED));
    }

    /// The page under way was scrolled past: another one does not wait for it.
    #[test]
    fn a_page_scrolled_past_is_given_up() {
        let d = Dir::new("passed");
        let (mut p, rx) = slow_page(&d);
        p.frame(4);
        assert_eq!(p.busy, Some(0));
        let Ok(got @ Got::Passed) = rx.recv_timeout(LONG) else { panic!() };
        p.accept(Answer(got));
        p.frame(4);
        assert!(matches!(rx.recv_timeout(LONG), Ok(Got::Page(w, _)) if w.n == 4));
    }

    #[test]
    fn files_that_cannot_be_shown_say_why() {
        let d = Dir::new("why");
        for (name, b, want) in [("prázdný.pdf", Vec::new(), preview::EMPTY), ("půl.pdf", many(3)[..400].to_vec(), DAMAGED)] {
            let (_p, rx) = start(&job(d.file(name, &b)));
            assert!(matches!(rx.recv_timeout(LONG), Ok(Got::Failed(why)) if why == want), "{name}");
        }
        // Moved away after its first page was drawn: that is no error of reading, undo brings it back.
        let f = d.file("pryč.pdf", &many(3));
        let (mut p, rx) = start(&job(f.clone()));
        assert!(matches!(rx.recv_timeout(LONG), Ok(Got::Sizes(_))));
        std::fs::remove_file(&f).unwrap();
        p.seen = vec![seen(2)];
        p.ask(2..3);
        assert!(matches!(rx.recv_timeout(LONG), Ok(Got::Failed(why)) if why == preview::GONE));
        let why = |status, code: i32| if let Got::Failed(why) = refused(status, &code.to_le_bytes()) { why } else { String::new() };
        assert!(matches!(refused(engine::PASSWORD, &[]), Got::Locked) && why(engine::ENCRYPTED, 0) == LOCKED && why(engine::MANY, 0) == MANY);
        assert!(why(engine::UNREAD, 21).starts_with("Soubor nelze přečíst: "));
    }

    /// A drive that does not answer costs one thread, not the previews after it.
    #[test]
    fn a_desk_held_up_by_a_drive_is_left() {
        let j = job(PathBuf::from("a.pdf"));
        let desk = Desk::default();
        assert!(desk.give(&j));
        desk.lock().lending = Some(Instant::now());
        assert!(desk.give(&j));
        desk.lock().lending = Instant::now().checked_sub(HELD_UP);
        assert!(!desk.give(&j) && desk.lock().over);
        assert!(desk.next(&mut Reader::default()).is_none());
    }
}
