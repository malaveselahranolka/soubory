//! „Sloučit do PDF“: a sheet over the file list, as the one for another size, that lists the selected
//! pictures and PDFs, says how many pages each has and lets the user order them; then the merge itself,
//! and „Vytvořit PDF“ of one picture, which needs no sheet. The document is made by `pdfmerge.rs`.
use super::{Files, ask, by, checked, far_question, is_picture, only_online};
use crate::app::{App, Hit};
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
    /// When a file was last read, for [`patient`].
    pub heard: Instant,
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

    pub fn line(&self) -> String {
        String::new()
    }

    /// Those that can be merged, in their order, or why it cannot be done yet.
    fn usable(&self) -> Result<Vec<PathBuf>, &'static str> {
        if self.rows.iter().any(|r| r.is == Is::Loading) {
            return Err(WAIT);
        }
        let v: Vec<_> = self.rows.iter().filter(|r| matches!(r.is, Is::Pages(_))).map(|r| r.path.clone()).collect();
        if v.len() > 1 { Ok(v) } else { Err(FEW) }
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
    let Some(items) = checked(app, fits, "Nejdřív vyberte obrázky nebo PDF.") else { return };
    if items.len() < 2 {
        return app.fail(FEW);
    }
    let Some(fetch) = allowed(app, &items) else { return };
    // Closes an open rename or path field (their focus loss does it).
    crate::win::focus_window(app);
    let rows = items.into_iter().map(|(path, _)| Row { path, is: Is::Loading, size: 0 }).collect();
    app.merge = Some(Merge { rows, picked: 0, scroll: 0.0, focus: Control::List, fetch, stop: Arc::default(), heard: Instant::now() });
    app.invalidate();
    load(app);
}

/// Whether some of them have to be downloaded, which the user has allowed. None: he has not.
fn allowed(app: &App, items: &Files) -> Option<bool> {
    let far = items.iter().filter(|f| f.1).count();
    (far == 0 || ask(app, &far_question(far))).then_some(far > 0)
}

pub const PATIENCE: Duration = Duration::from_secs(30);

/// Waits for the drive of `p` while it does not answer: a busy one may only take a break, and a file must
/// not stay out for that. Nothing was heard of it since `heard`.
fn patient(p: &Path, heard: Instant, stopped: &dyn Fn() -> bool) {
    while crate::fsys::hung(p) && heard.elapsed() < PATIENCE && !stopped() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Reads the next row, and then the one after it: a large file is all in memory meanwhile.
pub fn load(app: &mut App) {
    let Some(m) = &app.merge else { return };
    let Some(r) = m.rows.iter().find(|r| r.is == Is::Loading) else { return };
    let (path, of, fetch, stop, mine, heard) = (r.path.clone(), r.path.clone(), m.fetch, m.stop.clone(), m.stop.clone(), m.heard);
    #[cfg(test)]
    let stuck = tests::STUCK.take();
    let read = move || {
        let stopped = || stop.load(Relaxed);
        #[cfg(test)]
        if stuck {
            std::thread::sleep(Duration::from_secs(20));
        }
        // One that never answers must not hold up the rows from other drives.
        crate::fsys::ask_drive(&path);
        patient(&path, heard, &stopped);
        if fetch {
            download(&path, &stopped);
        }
        // Whatever is in the file, the other rows have to be read.
        std::panic::catch_unwind(|| pdfmerge::look(&path, &|| stop.load(Relaxed))).unwrap_or(Err(Failed::Stopped))
    };
    crate::bg::run(app, read, move |app, seen| {
        let Some(m) = app.merge.as_mut().filter(|m| Arc::ptr_eq(&m.stop, &mine)) else { return };
        // Also what cannot be used was read.
        if !matches!(seen, Err(Failed::Unfit(_, "the drive"))) {
            m.heard = Instant::now();
        }
        // The user may have moved it.
        if let Some(r) = m.rows.iter_mut().find(|r| r.path == of) {
            r.is = match seen {
                Ok(n) => Is::Pages(n),
                Err(Failed::Unfit(why, _)) => Is::Out(why),
                Err(_) => Is::Out("nejde přečíst"),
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
        (VK_RETURN, _) | (VK_SPACE, Control::Ok) => apply(app),
        (VK_SPACE, Control::Up) => shift(app, true),
        (VK_SPACE, Control::Down) => shift(app, false),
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
    let Some(m) = &app.merge else { return };
    let (items, fetch) = match m.usable() {
        Ok(v) => (v, m.fetch),
        Err(why) => return app.note(why),
    };
    close(app);
    let Some(dir) = crate::archive::pack_dir(&app.tab().loc, &items) else { return };
    // The root of a drive has no name.
    let name = dir.file_name().map_or_else(|| "Sloučeno".into(), |n| n.to_string_lossy());
    let name = format!("{name}.pdf");
    let few = (2..=4).contains(&items.len());
    let title = format!("{} se {}", if few { "Slučují" } else { "Slučuje" }, files(items.len()));
    let what = format!("sloučení {} souborů do PDF", items.len());
    start(app, Job { what, title, dir, name, items, fetch });
}

/// „Vytvořit PDF“ of the selected picture, beside it.
pub fn one(app: &mut App) {
    let Some(items) = super::ready(app) else { return };
    let [(p, _)] = &items[..] else { return };
    let (p, Some(dir)) = (p.clone(), p.parent().map(Path::to_path_buf)) else { return };
    let Some(fetch) = allowed(app, &items) else { return };
    let (name, of) = (format!("{}.pdf", p.file_stem().unwrap_or_default().to_string_lossy()), ops::name(&p));
    start(app, Job { what: format!("vytvoření PDF z „{of}“"), title: format!("Vytváří se PDF z „{of}“"), dir, name, items: vec![p], fetch });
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

fn start(app: &mut App, job: Job) {
    // What went wrong, or what else is to be said.
    let told = Arc::new(Mutex::new(Ok(Vec::new())));
    let plan = Plan { sources: job.items.clone(), target: Some(job.dir.clone()), kind: None };
    // Only a merge has no name yet that says what it is.
    let (theirs, since, rename) = (told.clone(), Instant::now(), job.items.len() > 1);
    crate::undo::run_here(app, job.what.clone(), plan, move |owner| {
        let (r, said) = work(owner, &job);
        *theirs.lock().unwrap() = said;
        r
    }, Box::new(move |app, r| over(app, r, &told.lock().unwrap(), since, rename)));
}

type Told = Result<Vec<String>, String>;

fn work(owner: HWND, job: &Job) -> (Report, Told) {
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    progress::own(&job.title);
    if job.fetch {
        job.items.iter().for_each(|p| download(p, &progress::stopped));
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
            let r = if denied {
                let r = ops::run(owner, Kind::Move, vec![Item::onto(m.path, &shell::free(&job.dir, &job.name, &HashSet::new()))]);
                Report { facts: r.facts.into_iter().map(|f| if let Fact::Moved(_, to) = f { Fact::Created(to) } else { f }).collect(), ..r }
            } else {
                shell::notify_created(&m.path, false);
                Report { facts: vec![Fact::Created(m.path.clone())], made: vec![m.path], ..Default::default() }
            };
            (r, Ok(m.left.iter().filter_map(|&(i, word)| notes::note(word, &ops::name(&job.items[i]))).collect()))
        }
        Err((_, Failed::Stopped)) => {
            // So many files read are no result: „Zastaveno.“ is all there is to say.
            progress::step(0, 0, "");
            (Report { cancelled: true, ..Default::default() }, Ok(Vec::new()))
        }
        Err((i, e)) => {
            let hr = if let Failed::Target(e) = e { HRESULT::from_win32(e as u32) } else { E_FAIL };
            let src = job.items.get(i).cloned().unwrap_or_else(|| job.dir.join(&job.name));
            (ops::failed(src, None, hr), Err(reason(job, i, e)))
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
    let step = |i: usize, all: usize, name: &str| {
        progress::step(i, all, name);
        #[cfg(test)]
        if i == 1 && ops::there(&dir.join("dost")) {
            progress::tests::cancel_mine();
            crate::fsys::HANGS.set(if ops::there(&dir.join("ticho")) { usize::MAX } else { 0 });
        }
        patient(&job.items[i], Instant::now(), &progress::stopped);
    };
    pdfmerge::write(&job.items, &dir.join(&job.name), &step, &progress::stopped)
}

/// Why there is no new file.
fn reason(job: &Job, i: usize, e: Failed) -> String {
    let why = match (e, job.items.get(i)) {
        (Failed::Target(e), _) => ops::reason(HRESULT::from_win32(e as u32)),
        (Failed::Unfit(_, "all files"), _) => "soubory jsou dohromady příliš velké".into(),
        (Failed::Unfit("příliš velké", _), None) => "bylo by příliš velké".into(),
        (Failed::Unfit(why, _), Some(p)) => format!("„{}“ – {why}", ops::name(p)),
        _ => return "PDF se nepodařilo vytvořit.".into(),
    };
    format!("PDF se nepodařilo vytvořit: {why}.")
}

/// In the window that asked, once it is done.
fn over(app: Option<&mut App>, r: &Report, told: &Told, since: Instant, rename: bool) {
    let Some(app) = app else { return };
    let mut said = match told {
        Ok(v) => v.clone(),
        Err(why) => return app.fail(why),
    };
    // It was stopped, or the engine has said why it is not there.
    let Some(made) = r.made.first() else { return };
    let dir = made.parent();
    let shown = crate::panes::with_folder(app, dir).is_some();
    if said.len() > 3 {
        let more = said.split_off(2).len();
        said.push(format!("A ještě {more} upozornění."));
    }
    if !shown {
        said.push(format!("Uloženo do složky „{}“.", dir.map(crate::fsys::display_name).unwrap_or_default()));
    } else if !app.busy() && !app.sheet_open() && since.elapsed() < shell::SOON {
        shell::show(app, vec![made.clone()], rename);
    } else {
        said.insert(0, format!("Vytvořeno „{}“.", ops::name(made)));
    }
    if !said.is_empty() {
        app.note(&said.join(" "));
    }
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
    c.text(&m.title(), p.title, Font::BodyStrong, t.ink, Align::Start);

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
        let (ink, ink2) = if used { (t.on_accent, t.on_accent) } else if out { (t.ink3, t.ink2) } else { (t.ink, t.ink3) };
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
        let d = crate::swap::tests::Dir::new("merge-late");
        let made = d.file("nový.pdf", b"");
        d.file("starý.txt", b"");
        let mut app = App::new(crate::app::Loc::Folder(d.0.clone()));
        app.offscreen = true;
        app.reload(None);
        let r = Report { made: vec![made], ..Default::default() };
        let late = Instant::now().checked_sub(shell::SOON).unwrap();
        let some = |n: usize| Ok((1..=n).map(|k| format!("{k}.")).collect());
        for (told, since, note, picked) in [
            (Err("Ne.".into()), Instant::now(), "Ne.", None),
            (some(0), late, "Vytvořeno „nový.pdf“.", None),
            (some(3), late, "Vytvořeno „nový.pdf“. 1. 2. 3.", None),
            (some(3), Instant::now(), "1. 2. 3.", Some("nový.pdf")),
            (some(40), Instant::now(), "1. 2. A ještě 38 upozornění.", Some("nový.pdf")),
        ] {
            app.tab_mut().sel.clear();
            over(Some(&mut app), &r, &told, since, true);
            assert_eq!((app.status_note.take().unwrap().text.as_str(), app.tab().focused_name().as_deref()), (note, picked));
        }
        // The window is gone: there is nobody to tell.
        over(None, &r, &some(1), late, true);
    }

    /// Its window has closed meanwhile: one that is left says what went wrong or stays out.
    #[test]
    fn how_it_ended_is_said_in_a_window_that_is_left() {
        let mut app = Box::new(App::new(crate::app::Loc::Computer));
        app.offscreen = true;
        crate::win::stand_in(&mut app);
        over(None, &Report::default(), &Err("Ne.".into()), Instant::now(), true);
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

    /// Esc, a merge and a closed window all end the reading.
    #[test]
    fn the_reading_ends_with_the_sheet() {
        let mut app = App::new(crate::app::Loc::Folder(r"C:\x".into()));
        app.offscreen = true;
        let stop = Arc::<AtomicBool>::default();
        app.merge = Some(Merge { rows: vec![Row { path: r"C:\x\a.pdf".into(), is: Is::Loading, size: 0 }], picked: 0, scroll: 0.0, focus: Control::List, fetch: false, stop: stop.clone(), heard: Instant::now() });
        close(&mut app);
        assert!(stop.load(Relaxed));
        // Of a large file no more than its first block is read: to its end it would be no PDF.
        let d = crate::swap::tests::Dir::new("merge-end");
        let (large, asked) = (d.file("a.pdf", &vec![b' '; 5 << 20]), std::cell::Cell::new(0));
        assert_eq!(pdfmerge::look(&large, &|| asked.replace(asked.get() + 1) == 0), Err(Failed::Stopped));
        assert_eq!(asked.get(), 1);
    }
}
