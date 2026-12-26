//! „Sloučit do PDF“: a sheet over the file list, as the one for another size, that lists the selected
//! pictures and PDFs, says how many pages each has and lets the user order them; then the merge itself,
//! and „Vytvořit PDF“ of one picture, which needs no sheet. The document is made by `pdfmerge.rs`.
use super::{Files, ask, by, checked, far_question, is_picture, only_online};
use crate::app::{App, Focus, Hit, Loc};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::pdfmerge::{self, Failed, notes};
use crate::progress::{self, Plan};
use crate::shell::{self, ops::{self, Fact, Item, Kind, Report}};
use crate::theme::{Color, Mode as ThemeMode, Theme};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{E_FAIL, HWND};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::core::HRESULT;

pub struct Merge {
    pub rows: Vec<Row>,
    pub picked: usize,
    scroll: f32,
    pub focus: Control,
    /// What is only online may be downloaded: the user was asked.
    fetch: bool,
    /// Ends the reading once the sheet is gone; also tells this sheet from the next one.
    stop: Arc<AtomicBool>,
    /// The place it was opened in: the new file goes there.
    loc: Loc,
    /// Drives that kept silent to the end: their other files do not wait for them again.
    pub silent: HashSet<String>,
}

pub struct Row {
    pub path: PathBuf,
    pub is: Is,
    /// Known once it was read.
    pub size: u64,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Is {
    /// Not read yet.
    Loading,
    Pages(usize),
    /// It stays out, and why.
    Out(&'static str),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Control {
    List,
    Up,
    Down,
    Cancel,
    Ok,
}
pub const TABS: [Control; 5] = [Control::List, Control::Up, Control::Down, Control::Cancel, Control::Ok];

// Codes in Hit::Merge: the buttons, the sheet itself, then the rows.
pub const C_UP: usize = 0;
pub const C_DOWN: usize = 1;
pub const C_CANCEL: usize = 2;
pub const C_OK: usize = 3;
const C_SHEET: usize = 4;
pub const C_ROW: usize = 10;

const FEW: &str = "Ke sloučení jsou potřeba aspoň dva soubory.";
const WAIT: &str = "Soubory se ještě načítají.";
const LARGE: &str = "Soubory jsou dohromady příliš velké, sloučit jde nejvýš 1 GB.";

const W: f32 = 500.0;
const PAD: f32 = 20.0;
const ROW: f32 = 28.0;
/// Of the list's rows within its ground.
const IN: f32 = 4.0;
const ROWS_MAX: usize = 10;

/// What can be a page of the new document.
pub fn fits(p: &Path) -> bool {
    is_picture(p) || super::ext(p) == "pdf"
}

/// 1 soubor, 3 soubory, 12 souborů.
fn files(n: usize) -> String {
    format!("{} {}", crate::search::thousands(n), by(n, "soubor", "soubory", "souborů"))
}

impl Drop for Merge {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

impl Row {
    fn says(&self) -> String {
        match self.is {
            Is::Loading => "Načítá se…".into(),
            Is::Out(why) => why.into(),
            Is::Pages(1) if is_picture(&self.path) => "obrázek".into(),
            Is::Pages(n) => format!("{} {}", crate::search::thousands(n), by(n, "stránka", "stránky", "stránek")),
        }
    }
}

impl Merge {
    pub fn title(&self) -> String {
        format!("Sloučit do PDF: {}", files(self.rows.len()))
    }

    /// Beside the title, for the rows are not all in view: why it cannot be done, or what stays out.
    pub fn line(&self) -> String {
        match self.rows.iter().filter(|r| matches!(r.is, Is::Out(_))).count() {
            _ if self.too_large() => "Příliš velké, nejvýš 1 GB".into(),
            0 => String::new(),
            n => format!("{} se nesloučí", files(n)),
        }
    }

    fn too_large(&self) -> bool {
        self.rows.iter().filter(|r| matches!(r.is, Is::Pages(_))).map(|r| r.size).sum::<u64>() > pdfmerge::ALL_MAX as u64
    }

    /// Those that can be merged, in their order, or why it cannot be done yet.
    fn usable(&self) -> Result<Vec<PathBuf>, &'static str> {
        if self.rows.iter().any(|r| r.is == Is::Loading) {
            return Err(WAIT);
        }
        let v: Vec<_> = self.rows.iter().filter(|r| matches!(r.is, Is::Pages(_))).map(|r| r.path.clone()).collect();
        if v.len() < 2 { Err(FEW) } else if self.too_large() { Err(LARGE) } else { Ok(v) }
    }

    fn enabled(&self, code: usize) -> bool {
        match code {
            C_UP => self.picked > 0,
            C_DOWN => self.picked + 1 < self.rows.len(),
            C_OK => self.usable().is_ok(),
            _ => true,
        }
    }
}

pub struct Parts {
    pub sheet: Rect,
    title: Rect,
    list: Rect,
    /// Within the list's ground; the rows scroll in it.
    view: Rect,
    up: Rect,
    down: Rect,
    cancel: Rect,
    ok: Rect,
}

pub fn parts(app: &App) -> Parts {
    let b = app.lay.body;
    let n = app.merge.as_ref().map_or(0, |m| m.rows.len());
    let rest = PAD + 22.0 + 12.0 + 16.0 + ROW + PAD;
    // Whole rows only: of a cut one just the accents would be seen.
    let fit = ((app.h - 16.0 - rest - 2.0 * IN) / ROW).floor().max(1.0);
    let list_h = fit.min(n.min(ROWS_MAX) as f32) * ROW + 2.0 * IN;
    let h = rest + list_h;
    // Beside a wide sidebar in a small window it goes over that too: it must stay readable.
    let w = W.min(app.w - 16.0);
    let x = (b.cx() - w / 2.0).min(app.w - w - 8.0).max(8.0);
    let sheet = Rect::new(x, (b.y + 10.0).min(app.h - h - 8.0).max(0.0), w, h);
    let inner = sheet.inset(PAD, PAD);
    let list = Rect::new(inner.x, inner.y + 22.0 + 12.0, inner.w, list_h);
    let y = inner.b() - ROW;
    let ok = Rect::new(inner.r() - 96.0, y, 96.0, ROW);
    let up = Rect::new(inner.x, y, 80.0, ROW);
    Parts {
        sheet,
        title: Rect::new(inner.x, inner.y, inner.w, 22.0),
        list,
        view: list.inset(IN, IN),
        up,
        down: Rect::new(up.r() + 8.0, y, 72.0, ROW),
        cancel: Rect::new(ok.x - 8.0 - 84.0, y, 84.0, ROW),
        ok,
    }
}

/// How far the rows are scrolled: a window that has grown shows more of them.
fn scroll(m: &Merge, view: Rect) -> f32 {
    m.scroll.min((m.rows.len() as f32 * ROW - view.h).max(0.0))
}

fn row_rect(m: &Merge, view: Rect, i: usize) -> Rect {
    Rect::new(view.x, view.y + i as f32 * ROW - scroll(m, view), view.w, ROW)
}

/// „Sloučit do PDF…“ on the selected pictures and PDFs.
pub fn open(app: &mut App) {
    if app.sheet_open() {
        return;
    }
    let Some(items) = checked(app, fits, "obrázky nebo PDF", "obrázky a PDF") else { return };
    if items.len() < 2 {
        return app.fail(FEW);
    }
    let Some(fetch) = allowed(app, &items) else { return };
    // Closes an open rename or path field (their focus loss does it).
    crate::win::focus_window(app);
    let rows = items.into_iter().map(|(path, _)| Row { path, is: Is::Loading, size: 0 }).collect();
    let loc = app.tab().loc.clone();
    app.merge = Some(Merge { rows, picked: 0, scroll: 0.0, focus: Control::List, fetch, stop: Arc::default(), loc, silent: HashSet::new() });
    app.invalidate();
    load(app);
}

/// Whether some of them have to be downloaded, which the user has allowed. None: he has not.
fn allowed(app: &App, items: &Files) -> Option<bool> {
    let far = items.iter().filter(|f| f.1).count();
    (far == 0 || ask(app, &far_question(far))).then_some(far > 0)
}

const PATIENCE: Duration = Duration::from_secs(30);
/// How often a drive is asked while a file is being read from it.
const LOOK: Duration = Duration::from_secs(3);

/// Waits for the drive of `p` while it does not answer: a busy one may only take a break, and a file must
/// not stay out for that.
fn patient(p: &Path, limit: Duration, stopped: &dyn Fn() -> bool) {
    let since = Instant::now();
    while crate::fsys::hung(p) && since.elapsed() < limit && !stopped() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Its pages and its size.
type Seen = Result<(usize, u64), Failed>;

/// Reads a row. Files may be slow, so what is given up is a drive that is silent for so long, also in the
/// middle of the file: its thread is left to it.
fn see(path: &Path, limit: Duration, fetch: bool, stop: &Arc<AtomicBool>, #[cfg(test)] stuck: bool) -> Seen {
    const SILENT: Seen = Err(Failed::Unfit("nejde přečíst", "the drive"));
    crate::fsys::ask_drive(path);
    patient(path, limit, &|| stop.load(Relaxed));
    if crate::fsys::hung(path) {
        return SILENT;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let left = Arc::<AtomicBool>::default();
    let (its, ends) = (path.to_path_buf(), [stop.clone(), left.clone()]);
    std::thread::spawn(move || {
        let stopped = || ends.iter().any(|e| e.load(Relaxed));
        // Whatever is in the file, the other rows have to be read.
        let seen = crate::bg::in_com(|| {
            #[cfg(test)]
            while stuck && !stopped() {
                std::thread::sleep(Duration::from_millis(50));
            }
            if fetch {
                download(&its, &stopped);
            }
            pdfmerge::look(&its, &stopped).map(|n| (n, std::fs::metadata(&its).map_or(0, |m| m.len())))
        });
        let _ = tx.send(seen.unwrap_or(Err(Failed::Stopped)));
    });
    let patience = PATIENCE;
    #[cfg(test)]
    let patience = if stuck { Duration::ZERO } else { patience };
    #[cfg(test)]
    crate::fsys::HANGS.set(if stuck { usize::MAX } else { 0 });
    let mut heard = Instant::now();
    while !stop.load(Relaxed) {
        if let Ok(seen) = rx.recv_timeout(LOOK) {
            return seen;
        }
        crate::fsys::ask_drive(path);
        if !crate::fsys::hung(path) {
            heard = Instant::now();
        } else if heard.elapsed() >= patience {
            left.store(true, Relaxed);
            #[cfg(test)]
            crate::fsys::HANGS.set(0);
            return SILENT;
        }
    }
    Err(Failed::Stopped)
}

/// Reads the next row, and then the one after it: a large file is all in memory meanwhile.
pub fn load(app: &mut App) {
    let Some(m) = &app.merge else { return };
    let Some(r) = m.rows.iter().find(|r| r.is == Is::Loading) else {
        let line = m.line();
        if !line.is_empty() {
            crate::uia::say(app.hwnd, &line);
        }
        return;
    };
    let drive = crate::links::key(&r.path);
    let limit = if drive.as_ref().is_some_and(|d| m.silent.contains(d)) { Duration::ZERO } else { PATIENCE };
    let (path, of, fetch, stop, mine) = (r.path.clone(), r.path.clone(), m.fetch, m.stop.clone(), m.stop.clone());
    #[cfg(test)]
    let stuck = tests::STUCK.take();
    let read = move || see(&path, limit, fetch, &stop, #[cfg(test)] stuck);
    crate::bg::run(app, read, move |app, seen| {
        let Some(m) = app.merge.as_mut().filter(|m| Arc::ptr_eq(&m.stop, &mine)) else { return };
        if let Some(d) = drive {
            // Also what cannot be used was read.
            if matches!(seen, Err(Failed::Unfit(_, "the drive"))) { m.silent.insert(d) } else { m.silent.remove(&d) };
        }
        // The user may have moved it.
        if let Some(r) = m.rows.iter_mut().find(|r| r.path == of) {
            (r.is, r.size) = match seen {
                Ok((n, size)) => (Is::Pages(n), size),
                Err(Failed::Unfit(why, _)) => (Is::Out(why), 0),
                Err(_) => (Is::Out("nejde přečíst"), 0),
            };
        }
        app.invalidate();
        load(app);
    });
}

/// Reading a file that is only online downloads it. What goes wrong is found by whoever reads it next.
fn download(p: &Path, stopped: &dyn Fn() -> bool) {
    use std::io::Read;
    if !only_online(p) {
        return;
    }
    let Ok(mut f) = std::fs::File::open(p) else { return };
    let mut b = vec![0; 1 << 20];
    while !stopped() && f.read(&mut b).is_ok_and(|n| n > 0) {}
}

/// Picks a row and brings it into view.
fn pick(app: &mut App, i: usize) {
    let view = parts(app).view;
    let Some(m) = app.merge.as_mut() else { return };
    m.picked = i.min(m.rows.len() - 1);
    let top = m.picked as f32 * ROW;
    m.scroll = scroll(m, view).min(top).max(top + ROW - view.h);
    app.invalidate();
}

/// Swaps the picked row with the one above or below it.
fn shift(app: &mut App, up: bool) {
    let Some(m) = app.merge.as_mut().filter(|m| m.enabled(if up { C_UP } else { C_DOWN })) else { return };
    let to = if up { m.picked - 1 } else { m.picked + 1 };
    m.rows.swap(m.picked, to);
    pick(app, to);
}

/// The window's keys while the sheet is open.
pub fn key(app: &mut App, vk: VIRTUAL_KEY, ctrl: bool, shifted: bool) {
    let Some(m) = &app.merge else { return };
    let (at, picked, last) = (m.focus, m.picked, m.rows.len() - 1);
    let next = |by: usize| TABS[(TABS.iter().position(|&c| c == at).unwrap_or(0) + by) % TABS.len()];
    match (vk, at) {
        (VK_ESCAPE, _) | (VK_RETURN | VK_SPACE, Control::Cancel) => close(app),
        (VK_TAB, _) => {
            let to = next(if shifted { TABS.len() - 1 } else { 1 });
            app.merge.iter_mut().for_each(|m| m.focus = to);
        }
        (VK_RETURN | VK_SPACE, Control::Up) => shift(app, true),
        (VK_RETURN | VK_SPACE, Control::Down) => shift(app, false),
        (VK_RETURN, _) | (VK_SPACE, Control::Ok) => apply(app),
        (VK_UP, _) if ctrl => shift(app, true),
        (VK_DOWN, _) if ctrl => shift(app, false),
        (VK_UP, Control::List) => pick(app, picked.saturating_sub(1)),
        (VK_DOWN, Control::List) => pick(app, picked + 1),
        (VK_HOME, Control::List) => pick(app, 0),
        (VK_END, Control::List) => pick(app, last),
        _ => return,
    }
    app.kb = true;
    app.invalidate();
}

pub fn wheel(app: &mut App, delta: f32) {
    let view = parts(app).view;
    let Some(m) = app.merge.as_mut() else { return };
    m.scroll = (scroll(m, view) - delta / 120.0 * 3.0 * ROW).max(0.0);
    app.invalidate();
}

pub fn close(app: &mut App) {
    app.merge = None;
    app.invalidate();
}

pub fn click(app: &mut App, code: usize) {
    match code {
        C_UP => shift(app, true),
        C_DOWN => shift(app, false),
        C_CANCEL => close(app),
        C_OK => apply(app),
        C_SHEET => {}
        _ => {
            app.merge.iter_mut().for_each(|m| m.focus = Control::List);
            pick(app, code - C_ROW);
        }
    }
}

pub fn apply(app: &mut App) {
    let items = match app.merge.as_ref().map(|m| m.usable()) {
        Some(Ok(v)) => v,
        Some(Err(why)) => return app.note(why),
        None => return,
    };
    let Some(m) = app.merge.take() else { return };
    app.invalidate();
    let Some(dir) = crate::archive::pack_dir(&m.loc, &items) else { return };
    // The root of a drive has no name.
    let name = dir.file_name().map_or_else(|| "Sloučeno".into(), |n| n.to_string_lossy());
    let name = format!("{name}.pdf");
    let few = (2..=4).contains(&items.len());
    let title = format!("{} se {}", if few { "Slučují" } else { "Slučuje" }, files(items.len()));
    let what = format!("sloučení {} souborů do PDF", items.len());
    start(app, Job { what, title, dir, name, items, fetch: m.fetch }, Some(m));
}

/// „Vytvořit PDF“ of the selected picture, beside it.
pub fn one(app: &mut App) {
    let Some(items) = super::ready(app) else { return };
    let [(p, _)] = &items[..] else { return app.fail("Nejdřív vyberte jeden obrázek.") };
    let (p, Some(dir)) = (p.clone(), p.parent().map(Path::to_path_buf)) else { return };
    let Some(fetch) = allowed(app, &items) else { return };
    let (name, of) = (format!("{}.pdf", p.file_stem().unwrap_or_default().to_string_lossy()), ops::name(&p));
    start(app, Job { what: format!("vytvoření PDF z „{of}“"), title: format!("Vytváří se PDF z „{of}“"), dir, name, items: vec![p], fetch }, None);
}

// ---- the work ------------------------------------------------------------------------------------

struct Job {
    /// For undo, and for the panel.
    what: String,
    title: String,
    dir: PathBuf,
    name: String,
    items: Vec<PathBuf>,
    fetch: bool,
}

/// The sheet, and those whose merge is under way, go along with folders and files that fm renames or moves.
pub fn follow(app: &mut App, ways: &crate::follow::Ways) {
    for m in app.merge.iter_mut().chain(&mut app.merging) {
        ways.loc(&mut m.loc);
        for r in &mut m.rows {
            ways.path(&r.path).into_iter().for_each(|p| r.path = p);
        }
    }
}

/// What there is to say at the end.
#[derive(Default)]
struct Told {
    /// Rows of the sheet that stayed out, and why.
    out: Vec<String>,
    /// Words for [`notes::note`], each with its files.
    left: Vec<(&'static str, Vec<String>)>,
    /// Why there is no new file.
    failed: Option<String>,
    /// The file that is the cause of it, as its row says it.
    bad: Option<(PathBuf, &'static str)>,
}

/// `sheet`: the one that asked for it. It comes back when there is no new file.
fn start(app: &mut App, job: Job, sheet: Option<Merge>) {
    let out = sheet.iter().flat_map(|m| &m.rows).filter_map(|r| if let Is::Out(why) = r.is { Some(format!("„{}“ ({why})", ops::name(&r.path))) } else { None }).collect();
    let told = Arc::new(Mutex::new(Told { out, ..Default::default() }));
    let plan = Plan { sources: job.items.clone(), target: Some(job.dir.clone()), ..Default::default() };
    let (theirs, since) = (told.clone(), Instant::now());
    let mine = sheet.as_ref().map(|m| m.stop.clone());
    app.merging.extend(sheet);
    crate::undo::run_here(app, job.what.clone(), plan, move |owner| work(owner, &job, &mut theirs.lock().unwrap()), Box::new(move |mut app, r| {
        let sheet = app.as_mut().and_then(|a| a.merging.extract_if(.., |m| mine.as_ref().is_some_and(|s| Arc::ptr_eq(s, &m.stop))).next());
        over(app, r, &told.lock().unwrap_or_else(|e| e.into_inner()), since, sheet)
    }));
}

fn work(owner: HWND, job: &Job, told: &mut Told) -> Report {
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    progress::own(&job.title);
    if job.fetch {
        for p in &job.items {
            // It may take long: it has to be seen, and to have its „Zrušit“.
            progress::step(0, job.items.len(), &ops::name(p));
            download(p, &progress::stopped);
        }
    }
    let mut made = write(job, &job.dir);
    // No rights for the folder: it is made elsewhere and moved there by the engine, which can ask for
    // an administrator.
    let apart = std::env::temp_dir().join(format!("fm-pdf-{}-{}", std::process::id(), RUNS.fetch_add(1, Relaxed)));
    let denied = matches!(made, Err((_, Failed::Target(5))));
    if denied {
        made = match std::fs::create_dir(&apart) {
            Ok(()) => write(job, &apart),
            Err(e) => Err((job.items.len(), e.into())),
        };
    }
    let end = match made {
        Ok(m) => {
            for &(i, word) in &m.left {
                let name = format!("„{}“", ops::name(&job.items[i]));
                match told.left.iter_mut().find(|l| l.0 == word) {
                    Some(l) => l.1.push(name),
                    None => told.left.push((word, vec![name])),
                }
            }
            if denied {
                let r = ops::run(owner, Kind::Move, vec![Item::onto(m.path, &shell::free(&job.dir, &job.name, &HashSet::new()))]);
                Report { facts: r.facts.into_iter().map(|f| if let Fact::Moved(_, to) = f { Fact::Created(to) } else { f }).collect(), ..r }
            } else {
                shell::notify_created(&m.path, false);
                Report { facts: vec![Fact::Created(m.path.clone())], made: vec![m.path], ..Default::default() }
            }
        }
        // Whatever it stood at when the user cancelled it.
        Err((_, e)) if e == Failed::Stopped || progress::cancelled() => {
            // So many files read are no result: „Zastaveno.“ is all there is to say.
            progress::step(0, 0, "");
            Report { cancelled: true, ..Default::default() }
        }
        Err((i, e)) => {
            let hr = if let Failed::Target(e) = e { HRESULT::from_win32(e as u32) } else { E_FAIL };
            let src = job.items.get(i).cloned().unwrap_or_else(|| job.dir.join(&job.name));
            told.failed = Some(reason(job, i, e));
            // The others have no fault of their own.
            told.bad = if let Failed::Unfit(why, what) = e && what != "all files" && what != "the drive" { job.items.get(i).map(|p| (p.clone(), why)) } else { None };
            ops::failed(src, None, hr)
        }
    };
    if denied {
        let _ = std::fs::remove_dir_all(&apart);
    }
    end
}

fn write(job: &Job, dir: &Path) -> Result<pdfmerge::Made, (usize, Failed)> {
    #[cfg(test)]
    if ops::there(&dir.join("bez práv")) {
        return Err((job.items.len(), Failed::Target(5)));
    }
    #[cfg(test)]
    assert!(!ops::there(&dir.join("pád")), "for a test");
    let before = super::before(true);
    let step = |i: usize, all: usize, name: &str| {
        if let Some(p) = job.items.get(i) {
            super::after(&before, p, |why| progress::step(i, all, why));
        }
        progress::step(i, all, name);
        #[cfg(test)]
        if i == 1 && ops::there(&dir.join("dost")) {
            progress::tests::cancel_mine();
            crate::fsys::HANGS.set(if ops::there(&dir.join("ticho")) { usize::MAX } else { 0 });
        }
        // In the end the drive of the new file, which may be busy writing it.
        patient(job.items.get(i).map_or(dir, |p| p), PATIENCE, &progress::stopped);
    };
    pdfmerge::write(&job.items, &dir.join(&job.name), &step, &progress::stopped)
}

/// Why there is no new file.
fn reason(job: &Job, i: usize, e: Failed) -> String {
    let why = match (e, job.items.get(i)) {
        (Failed::Target(e), _) => ops::reason(HRESULT::from_win32(e as u32)),
        (Failed::Unfit(_, "the drive"), None) => "jednotka neodpovídá".into(),
        (Failed::Unfit(_, "all files"), _) => "soubory jsou dohromady příliš velké".into(),
        (Failed::Unfit("příliš velké", _), None) => "bylo by příliš velké".into(),
        (Failed::Unfit(why, _), Some(p)) => format!("„{}“ – {why}", ops::name(p)),
        _ => return "PDF se nepodařilo vytvořit.".into(),
    };
    format!("PDF se nepodařilo vytvořit: {why}.")
}

/// „a.pdf“, „b.pdf“ a 3 další: the first `most` of them.
fn names(v: &[String], most: usize) -> String {
    match v {
        [front @ .., last] if v.len() <= most => if front.is_empty() { last.clone() } else { format!("{} a {last}", front.join(", ")) },
        _ => {
            let more = v.len() - most;
            format!("{} a {more} {}", v[..most].join(", "), by(more, "další", "další", "dalších"))
        }
    }
}

/// What is not in the new file, a sentence for each kind. No kind names more than `most` files.
fn lost(told: &Told, most: usize) -> Vec<String> {
    let out = match told.out.len() {
        0 => None,
        1 => Some(format!("V PDF chybí {}.", told.out[0])),
        n => Some(format!("V PDF chybí {}: {}.", files(n), names(&told.out, most))),
    };
    out.into_iter().chain(told.left.iter().filter_map(|(word, v)| notes::note(word, v.len(), &names(v, most)))).collect()
}

/// Once it is done, in the window that asked. When that has closed, one that is left says it.
fn over(app: Option<&mut App>, r: &Report, told: &Told, since: Instant, sheet: Option<Merge>) {
    let asked = app.is_some();
    let left = if asked { None } else { crate::win::windows().last().and_then(|h| crate::win::app_at(*h)) };
    let Some(app) = app.or(left) else { return };
    let rename = sheet.is_some();
    // (It broke down: nobody has said why.)
    let broken = (r.unsure && r.made.is_empty()).then(|| "PDF se nepodařilo vytvořit.".to_string());
    if let Some(why) = told.failed.as_ref().or(broken.as_ref()) {
        if let Some(m) = sheet.filter(|_| asked) {
            again(app, m, &told.bad);
        }
        return app.fail(why);
    }
    // It was stopped, or the engine has said why it is not there.
    let Some(made) = r.made.first() else { return };
    let dir = made.parent();
    let place = if crate::panes::with_folder(app, dir).is_none() {
        Some(format!("Uloženo do složky „{}“.", dir.map(crate::fsys::display_name).unwrap_or_default()))
    } else if asked && !app.busy() && !app.sheet_open() && since.elapsed() < shell::SOON {
        // Only a merge has no name yet that says what it is.
        shell::show(app, vec![made.clone()], rename);
        None
    } else {
        Some(format!("Vytvořeno „{}“.", ops::name(made)))
    };
    if lost(told, 1).is_empty() {
        return place.into_iter().for_each(|s| app.note(&s));
    }
    // What an earlier one has left out and the user has not seen yet stays above it.
    let was = app.kept().map(|n| n.text.clone());
    // As many names as leave a part of the list in sight.
    for most in [usize::MAX, 30, 10, 3, 1] {
        app.keep(&was.iter().chain(&place).cloned().chain(lost(told, most)).collect::<Vec<_>>().join("\n"));
        if crate::paint::note_rect(app).is_none_or(|n| n.h < crate::panes::bodies(app).h * 0.7) {
            break;
        }
    }
}

/// The sheet as it was, with the row that made the merge fail left out: the order is the user's work. Not
/// when the user is at something else, or in another place.
fn again(app: &mut App, mut m: Merge, bad: &Option<(PathBuf, &'static str)>) {
    if app.tab().loc != m.loc || app.busy() || app.sheet_open() || app.focus == Focus::Search || crate::win::path_editing(app) {
        return;
    }
    if let Some((p, why)) = bad && let Some(i) = m.rows.iter().position(|r| r.path == *p) {
        (m.rows[i].is, m.picked) = (Is::Out(why), i);
    }
    m.focus = Control::List;
    let at = m.picked;
    app.merge = Some(m);
    pick(app, at);
}

// ---- the sheet on screen -------------------------------------------------------------------------

/// One control for screen readers: its name, its place, whether it is the picked row, and whether it
/// can be used.
pub struct Reads {
    pub code: usize,
    pub name: String,
    pub at: Rect,
    pub picked: Option<bool>,
    pub on: bool,
}

/// The rows in view, then the buttons.
pub fn controls(app: &App) -> Vec<Reads> {
    let Some(m) = &app.merge else { return Vec::new() };
    let p = parts(app);
    let n = m.rows.len();
    let mut v = Vec::new();
    for (i, r) in m.rows.iter().enumerate() {
        let full = row_rect(m, p.view, i);
        let (top, end) = (full.y.max(p.view.y), full.b().min(p.view.b()));
        if end - top >= 1.0 {
            let name = format!("{} z {n}, {}, {}", i + 1, ops::name(&r.path), r.says());
            v.push(Reads { code: C_ROW + i, name, at: Rect::new(full.x, top, full.w, end - top), picked: Some(i == m.picked), on: true });
        }
    }
    for (code, name, at) in [(C_UP, "Nahoru", p.up), (C_DOWN, "Dolů", p.down), (C_CANCEL, "Zrušit", p.cancel), (C_OK, "Sloučit", p.ok)] {
        v.push(Reads { code, name: name.into(), at, picked: None, on: m.enabled(code) });
    }
    v
}

pub fn control(app: &App, code: usize) -> Option<Reads> {
    controls(app).into_iter().find(|c| c.code == code)
}

/// The control with the keyboard, for screen readers.
pub fn focused(app: &App) -> Option<usize> {
    let m = app.merge.as_ref()?;
    Some(match m.focus {
        Control::List => C_ROW + m.picked,
        Control::Up => C_UP,
        Control::Down => C_DOWN,
        Control::Cancel => C_CANCEL,
        Control::Ok => C_OK,
    })
}

pub fn hit(app: &App, x: f32, y: f32) -> Hit {
    if !parts(app).sheet.contains(x, y) {
        return Hit::None;
    }
    Hit::Merge(controls(app).iter().find(|c| c.at.contains(x, y)).map_or(C_SHEET, |c| c.code))
}

/// The name of a file that is left out, on the selected row or another. In the glass look the ground of
/// the selected one is too near the faint ink.
pub fn out_ink(t: &Theme, on: bool) -> Color {
    if on && t.glass.is_some() { t.ink2 } else { t.ink3 }
}

pub fn paint(app: &App, c: &mut Canvas, t: &Theme) {
    let Some(m) = &app.merge else { return };
    let p = parts(app);
    let glass = t.glass.is_some();
    if glass {
        crate::paint::popover(c, t, p.sheet);
    } else {
        for (grow, a) in [(8.0, 0.06), (3.0, 0.10)] {
            c.round(p.sheet.inset(-grow, -grow).offset(0.0, grow / 2.0), 12.0 + grow, Color { r: 0.0, g: 0.0, b: 0.0, a });
        }
        c.round(p.sheet, 12.0, t.card);
        c.round_stroke(p.sheet, 12.0, t.edge, 0.0);
    }
    let line = m.line();
    let w = if line.is_empty() { 0.0 } else { c.measure(&line, Font::Small).ceil() + 13.0 };
    c.text(&m.title(), p.title.cut_right(w), Font::BodyStrong, t.ink, Align::Start);
    c.text(&line, p.title, Font::Small, t.danger, Align::End);

    let r6 = t.round(6.0, ROW);
    let hot = |h: usize| app.hover == Hit::Merge(h) && m.enabled(h);
    let down = |h: usize| hot(h) && app.pressed == Hit::Merge(h);
    let ring = |c: &mut Canvas, on: Control, at: Rect, rad: f32| {
        if app.kb && m.focus == on {
            c.round_stroke(at.inset(-3.0, -3.0), rad + 3.0, t.focus, 2.0);
        }
    };

    // The list. Its corners go round those of the rows.
    let (row_r, list_r) = (t.round(5.0, ROW).min(10.0), t.round(5.0, ROW).min(10.0) + IN);
    match &t.glass {
        Some(g) => {
            c.round(p.list, list_r, if t.is_dark() { g.control } else { t.field });
            c.round_stroke(p.list, list_r, g.seam, 0.0);
        }
        None => {
            c.round(p.list, list_r, crate::paint::over(t.field, t.card));
            c.round_stroke(p.list, list_r, t.edge, 0.0);
        }
    }
    let all = m.rows.len() as f32 * ROW;
    let thumb = if all > p.view.h { 10.0 } else { 0.0 };
    let digits = c.measure(&m.rows.len().to_string(), Font::Small).ceil();
    c.push_clip(p.view);
    for (i, r) in m.rows.iter().enumerate() {
        let at = row_rect(m, p.view, i).cut_right(thumb);
        if at.b() <= p.view.y || at.y >= p.view.b() {
            continue;
        }
        let on = i == m.picked;
        let used = on && (m.focus == Control::List || t.mode == ThemeMode::HighContrast);
        if on {
            c.round(at, row_r, if used { t.accent } else { t.sel_inactive });
        } else if hot(C_ROW + i) {
            c.round(at, row_r, t.hover);
        }
        let out = matches!(r.is, Is::Out(_));
        let (ink, ink2) = if used { (t.on_accent, t.on_accent) } else if out { (out_ink(t, on), t.ink2) } else { (t.ink, t.ink3) };
        let mut at = at.inset(10.0, 0.0);
        c.text(&(i + 1).to_string(), Rect::new(at.x, at.y, digits, at.h), Font::Small, ink2, Align::End);
        at = at.cut_left(digits + 10.0);
        let says = r.says();
        let w = c.measure(&says, Font::Small).ceil() + 1.0;
        c.text(&says, at, Font::Small, ink2, Align::End);
        c.text(&ops::name(&r.path), at.cut_right(w + 12.0), Font::Body, ink, Align::Start);
    }
    c.pop_clip();
    if thumb > 0.0 {
        let h = (p.view.h * p.view.h / all).max(24.0);
        c.round(Rect::new(p.view.r() - 5.0, p.view.y + (p.view.h - h) * scroll(m, p.view) / (all - p.view.h), 4.0, h), 2.0, t.ink4);
    }
    ring(c, Control::List, p.list, list_r);

    for (at, code, name, on) in [(p.up, C_UP, "Nahoru", Control::Up), (p.down, C_DOWN, "Dolů", Control::Down), (p.cancel, C_CANCEL, "Zrušit", Control::Cancel), (p.ok, C_OK, "Sloučit", Control::Ok)] {
        let can = m.enabled(code);
        let default = code == C_OK && can;
        if default {
            c.round(at, r6, t.accent);
            if hot(code) {
                c.round(at, r6, Color { a: if glass && down(code) { 0.22 } else { 0.12 }, ..t.on_accent });
            }
        } else if glass {
            crate::paint::glass_button(c, t, at, hot(code), down(code));
        } else {
            c.round(at, 6.0, if hot(code) { t.hover } else { crate::paint::over(t.field, t.card) });
            c.round_stroke(at, 6.0, t.edge, 0.0);
        }
        let font = if code == C_OK { Font::BodyStrong } else { Font::Body };
        c.text(name, at, font, if default { t.on_accent } else if can { t.ink } else { t.ink4 }, Align::Center);
        ring(c, on, at, r6);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    thread_local! {
        /// The read of the next row never ends.
        pub static STUCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    fn job() -> Job {
        Job { what: String::new(), title: String::new(), dir: r"C:\x".into(), name: "x.pdf".into(), items: vec![r"C:\x\a.pdf".into(), r"C:\x\b.pdf".into()], fetch: false }
    }

    #[test]
    fn what_went_wrong_is_said() {
        let bad = "nejde přečíst";
        for (i, e, text) in [
            (0, Failed::Unfit("zabezpečené", "Encrypt"), "PDF se nepodařilo vytvořit: „a.pdf“ – zabezpečené."),
            // Whichever file it was that was too much.
            (1, Failed::Unfit("příliš velké", "all files"), "PDF se nepodařilo vytvořit: soubory jsou dohromady příliš velké."),
            (1, Failed::Target(112), "PDF se nepodařilo vytvořit: na disku není dost místa."),
            (2, Failed::Target(39), "PDF se nepodařilo vytvořit: na disku není dost místa."),
            (2, Failed::Target(5), "PDF se nepodařilo vytvořit: chybí oprávnění."),
            (2, Failed::Unfit("příliš velké", "the new file"), "PDF se nepodařilo vytvořit: bylo by příliš velké."),
            (2, Failed::Unfit(bad, "the new file"), "PDF se nepodařilo vytvořit."),
            (2, Failed::Unfit(bad, "the drive"), "PDF se nepodařilo vytvořit: jednotka neodpovídá."),
        ] {
            assert_eq!(reason(&job(), i, e), text);
        }
    }

    /// Later the next key is meant for something else, so the name does not open for it.
    #[test]
    fn what_took_long_is_only_told() {
        let _com = crate::picture::tests::com();
        let d = crate::swap::tests::Dir::new("merge-late");
        let made = d.file("nový.pdf", b"");
        d.file("starý.txt", b"");
        let mut app = App::new(crate::app::Loc::Folder(d.0.clone()));
        app.offscreen = true;
        app.reload(None);
        let r = Report { made: vec![made], ..Default::default() };
        let late = Instant::now().checked_sub(shell::SOON).unwrap();
        let sheet = |app: &App, n: usize| Merge { rows: (0..n).map(|k| Row { path: d.0.join(format!("{k}.pdf")), is: Is::Pages(1), size: 1 }).collect(), picked: 0, scroll: 0.0, focus: Control::Ok, fetch: false, stop: Arc::default(), loc: app.tab().loc.clone(), silent: HashSet::new() };
        let some = |n: usize| Told { out: (1..=n).map(|k| format!("„{k}“")).collect(), left: vec![("OutputIntents", vec!["„b“".into()])], ..Default::default() };
        for (told, since, note, kept, picked) in [
            (some(0), late, "Vytvořeno „nový.pdf“.", false, None),
            (some(1), late, "Vytvořeno „nový.pdf“.\nV PDF chybí „1“.", true, None),
            (some(3), Instant::now(), "V PDF chybí 3 soubory: „1“, „2“ a „3“.", true, Some("nový.pdf")),
            (Told { left: vec![("Sig", vec!["„a“".into(), "„b“".into()]), ("CO", vec!["„b“".into()])], ..some(5) }, Instant::now(), "V PDF chybí 5 souborů: „1“, „2“, „3“, „4“ a „5“.\nPodpisy 2 souborů po sloučení neplatí, originály zůstaly: „a“ a „b“.\nAutomatické výpočty ve formuláři „b“ po sloučení nefungují.", true, Some("nový.pdf")),
        ] {
            app.tab_mut().sel.clear();
            let m = sheet(&app, 2);
            over(Some(&mut app), &r, &told, since, Some(m));
            let n = app.status_note.take().unwrap();
            assert_eq!((n.text.as_str(), n.kept, app.tab().focused_name().as_deref(), app.merge.is_none()), (note, kept, picked, true));
        }
        // More names than fit leave the list in sight.
        for (w, h) in [(1000.0, 700.0), (420.0, 320.0)] {
            (app.w, app.h) = (w, h);
            app.relayout();
            let out = (1..=400).map(|k| format!("„Faktura číslo {k}.pdf“ (nejde přečíst)")).collect();
            over(Some(&mut app), &r, &Told { out, ..Default::default() }, late, None);
            let (n, all) = (crate::paint::note_rect(&app).unwrap(), crate::panes::bodies(&app));
            let text = app.status_note.take().unwrap().text;
            assert!(n.h < all.h * 0.7 && text.contains("V PDF chybí 400 souborů: „Faktura číslo 1.pdf“") && text.ends_with(" dalších."), "{} of {}: {text}", n.h, all.h);
        }
        assert_eq!(names(&some(40).out, 2), "„1“, „2“ a 38 dalších");
        assert_eq!(names(&some(3).out, 1), "„1“ a 2 další");
        // It failed: the sheet comes back in its order, however long it took, unless the user types or has gone elsewhere.
        let back = Some(vec![Is::Pages(1), Is::Out("zabezpečené"), Is::Pages(1)]);
        for (typing, moved, rows) in [(false, false, back), (true, false, None), (false, true, None)] {
            app.focus = if typing { Focus::Search } else { Focus::Content };
            let mut m = sheet(&app, 3);
            if moved {
                m.loc = Loc::Computer;
            }
            let (m, bad) = (m, Some((d.0.join("1.pdf"), "zabezpečené")));
            over(Some(&mut app), &Report::default(), &Told { failed: Some("Ne.".into()), bad, ..Default::default() }, late, Some(m));
            assert_eq!(app.status_note.take().map(|n| (n.text, n.bad, n.kept)), Some(("Ne.".into(), true, false)));
            assert_eq!(app.merge.take().map(|m| { assert_eq!((m.picked, m.focus), (1, Control::List)); m.rows.iter().map(|r| r.is).collect::<Vec<_>>() }), rows);
        }
        // No window is left: there is nobody to tell.
        over(None, &r, &some(1), late, None);
    }

    /// The folder moved while the merge was at work, which failed for it: the order comes back all the same,
    /// with nothing left out that is fine where it is now.
    #[test]
    fn a_sheet_that_is_merged_goes_along_with_its_folder() {
        let mut app = App::new(crate::app::Loc::Folder(r"X:\a".into()));
        app.offscreen = true;
        let rows = ["2.pdf", "1.pdf"].map(|n| Row { path: Path::new(r"X:\a").join(n), is: Is::Pages(1), size: 1 }).into();
        app.merging.push(Merge { rows, picked: 0, scroll: 0.0, focus: Control::Ok, fetch: false, stop: Arc::default(), loc: app.tab().loc.clone(), silent: HashSet::new() });
        crate::follow::done(Some(&mut app), &crate::shell::ops::Report::of(&[Fact::Moved(r"X:\a".into(), r"X:\b".into())]));
        let m = app.merging.pop();
        let told = Told { failed: Some("Ne.".into()), bad: Some((r"X:\a\2.pdf".into(), "nejde přečíst")), ..Default::default() };
        over(Some(&mut app), &Report::default(), &told, Instant::now(), m);
        let m = app.merge.take().unwrap();
        assert_eq!(m.rows.iter().map(|r| (r.path.to_str().unwrap(), r.is)).collect::<Vec<_>>(), [(r"X:\b\2.pdf", Is::Pages(1)), (r"X:\b\1.pdf", Is::Pages(1))]);
    }

    /// Its window has closed meanwhile: one that is left says what went wrong or stays out.
    #[test]
    fn how_it_ended_is_said_in_a_window_that_is_left() {
        let mut app = Box::new(App::new(crate::app::Loc::Computer));
        app.offscreen = true;
        crate::win::stand_in(&mut app);
        let gone = Report { made: vec![r"C:\x\x.pdf".into()], ..Default::default() };
        over(None, &gone, &Told { left: vec![("Sig", vec!["„a“".into()])], ..Default::default() }, Instant::now(), None);
        assert_eq!(app.status_note.take().map(|n| (n.text, n.kept)), Some(("Uloženo do složky „x“.\nPodpis v „a“ po sloučení neplatí, originál zůstal.".into(), true)));
        over(None, &Report::default(), &Told { failed: Some("Ne.".into()), ..Default::default() }, Instant::now(), None);
        assert_eq!(app.status_note.take().map(|n| (n.text, n.bad)), Some(("Ne.".into(), true)));
    }

    /// Two at once in one folder: each gets a file of its own.
    #[test]
    fn a_second_merge_meanwhile() {
        let d = crate::swap::tests::Dir::new("merge-twice");
        let jpg = crate::picture::tests::jpeg(None, 40, 24);
        let job = Job { dir: d.0.clone(), items: vec![d.file("a.jpg", &jpg), d.file("b.jpg", &jpg)], ..job() };
        let mut made = std::thread::scope(|s| {
            let one = || {
                let _com = crate::picture::tests::com();
                write(&job, &job.dir).unwrap().path
            };
            [s.spawn(one), s.spawn(one)].map(|t| t.join().unwrap())
        });
        made.sort();
        assert_eq!(made.map(|p| ops::name(&p)), ["x (2).pdf", "x.pdf"]);
        assert_eq!(d.names(), ["a.jpg", "b.jpg", "x (2).pdf", "x.pdf"]);
    }

    /// The pictures are taken as the user has seen them: turned, though that is still being written.
    #[test]
    fn a_merge_waits_for_the_turns_of_its_pictures() {
        let _com = crate::picture::tests::com();
        let d = crate::swap::tests::Dir::new("merge-turns");
        let jpg = crate::picture::tests::jpeg(None, 40, 24);
        let job = Job { dir: d.0.clone(), items: vec![d.file("a.jpg", &jpg), d.file("b.jpg", &jpg)], ..job() };
        for turns in [true, false] {
            let long = progress::begin(HWND::default(), "dlouhé".into(), None, Plan { sources: vec![job.items[1].clone()], turns, ..Default::default() });
            progress::hook_next(|o| if progress::tests::said(o).contains("čeká, až doběhne dlouhé") { progress::tests::cancel_mine() });
            let op = progress::begin(HWND::default(), "sloučení".into(), None, Plan { sources: job.items.clone(), ..Default::default() });
            let r = progress::work(&op, |h| work(h, &job, &mut Told::default()));
            progress::end(&op);
            assert_eq!((r.cancelled, r.made.len()), (turns, !turns as usize));
            progress::end(&long);
        }
    }

    /// Esc, a merge and a closed window all end the reading.
    #[test]
    fn the_reading_ends_with_the_sheet() {
        let mut app = App::new(crate::app::Loc::Folder(r"C:\x".into()));
        app.offscreen = true;
        let stop = Arc::<AtomicBool>::default();
        app.merge = Some(Merge { rows: vec![Row { path: r"C:\x\a.pdf".into(), is: Is::Loading, size: 0 }], picked: 0, scroll: 0.0, focus: Control::List, fetch: false, stop: stop.clone(), loc: app.tab().loc.clone(), silent: HashSet::new() });
        close(&mut app);
        assert!(stop.load(Relaxed));
        // Of a large file no more than its first block is read: to its end it would be no PDF.
        let d = crate::swap::tests::Dir::new("merge-end");
        let (large, asked) = (d.file("a.pdf", &vec![b' '; 5 << 20]), std::cell::Cell::new(0));
        assert_eq!(pdfmerge::look(&large, &|| asked.replace(asked.get() + 1) == 0), Err(Failed::Stopped));
        assert_eq!(asked.get(), 1);
    }
}
