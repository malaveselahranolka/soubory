//! Finder's "Rename N Items": replace text, add text, or a name with a running number, shown as a
//! sheet over the file list with a live example. Checked before anything is renamed (invalid
//! names, two items ending up with one name, an existing item in the way), then undone in one
//! step.
use crate::app::{App, Hit, Loc};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::theme::{Color, Mode as ThemeMode, Theme};
use crate::shell::ops::{self, Fact, Item, Kind, Report};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::core::HRESULT;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Replace,
    Add,
    Format,
}

pub struct Batch {
    pub mode: Mode,
    pub a: String,
    pub b: String,
    /// Add mode: the text goes before the name.
    pub before: bool,
    pub items: Vec<PathBuf>,
    pub dirs: Vec<bool>,
    /// The control with the keyboard; the text fields have the window's focus themselves.
    pub focus: Control,
    /// Lower-case paths already in the items' folders, once they were listed off the UI thread.
    taken: Option<HashSet<String>>,
    /// The plan for what the sheet says now: painting asks for it all the time.
    plan: RefCell<Option<(Key, std::rc::Rc<Plan>)>>,
}

type Key = (Mode, String, String, bool, bool);
type Plan = Result<Vec<(PathBuf, PathBuf)>, String>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Control {
    Modes,
    A,
    B,
    Cancel,
    Ok,
}
pub const TABS: [Control; 5] = [Control::Modes, Control::A, Control::B, Control::Cancel, Control::Ok];

impl Batch {
    fn plan(&self) -> std::rc::Rc<Plan> {
        let key: Key = (self.mode, self.a.clone(), self.b.clone(), self.before, self.taken.is_some());
        let mut c = self.plan.borrow_mut();
        if let Some((k, p)) = &*c {
            if *k == key {
                return p.clone();
            }
        }
        let none = HashSet::new();
        let p = std::rc::Rc::new(plan(&self.items, &self.dirs, self.mode, &self.a, &self.b, self.before, self.taken.as_ref().unwrap_or(&none)));
        *c = Some((key, p.clone()));
        p
    }
}

pub const MODE: [(&str, Mode); 3] = [("Nahradit text", Mode::Replace), ("Přidat text", Mode::Add), ("Formát", Mode::Format)];
pub const C_CANCEL: u8 = 20;
pub const C_OK: u8 = 21;
pub const C_POS: u8 = 10;

const W: f32 = 500.0;
const PAD: f32 = 20.0;
const ROW: f32 = 28.0;
const LABEL_W: f32 = 120.0;

pub struct Parts {
    pub sheet: Rect,
    pub title: Rect,
    pub modes: [Rect; 3],
    pub row_a: Rect,
    pub row_b: Rect,
    pub field_a: Rect,
    pub field_b: Rect,
    pub pos: [Rect; 2],
    pub example: Rect,
    pub cancel: Rect,
    pub ok: Rect,
}

pub fn parts(app: &App) -> Parts {
    let b = app.lay.body;
    let h = PAD + 22.0 + 12.0 + ROW + 18.0 + ROW + 10.0 + ROW + 14.0 + 18.0 + 18.0 + ROW + PAD;
    let w = W.min(b.w - 16.0);
    // A small window lifts it until its buttons fit.
    let sheet = Rect::new(b.cx() - w / 2.0, (b.y + 10.0).min(app.h - h - 8.0).max(0.0), w, h);
    let inner = sheet.inset(PAD, PAD);
    let mut y = inner.y;
    let title = Rect::new(inner.x, y, inner.w, 22.0);
    y += 22.0 + 12.0;
    let seg_w = (inner.w / 3.0).floor();
    let modes = [0, 1, 2].map(|k| Rect::new(inner.x + seg_w * k as f32, y, seg_w, ROW));
    y += ROW + 18.0;
    let row_a = Rect::new(inner.x, y, inner.w, ROW);
    y += ROW + 10.0;
    let row_b = Rect::new(inner.x, y, inner.w, ROW);
    y += ROW + 14.0;
    let example = Rect::new(inner.x, y, inner.w, 18.0);
    let field = |r: Rect| Rect::new(r.x + LABEL_W + 10.0, r.y, r.w - LABEL_W - 10.0, r.h);
    let fb = field(row_b);
    let half = (fb.w / 2.0).floor();
    let ok = Rect::new(inner.r() - 120.0, inner.b() - ROW, 120.0, ROW);
    Parts {
        sheet,
        title,
        modes,
        row_a,
        row_b,
        field_a: field(row_a),
        field_b: fb,
        pos: [Rect::new(fb.x, fb.y, half, ROW), Rect::new(fb.x + half, fb.y, half, ROW)],
        example,
        cancel: Rect::new(ok.x - 8.0 - 100.0, ok.y, 100.0, ROW),
        ok,
    }
}

/// Where the text fields go (the window's EDITs sit inside these, inset like the search field).
pub fn edit_rect(app: &App, which: usize) -> Rect {
    let p = parts(app);
    let f = if which == 0 { p.field_a } else { p.field_b };
    f.inset(if app.theme.glass.is_some() { 14.0 } else { 8.0 }, 5.0)
}

/// Whether field B is a text field in this mode (Add uses a before/after switch instead).
pub fn has_b(mode: Mode) -> bool {
    mode != Mode::Add
}

pub fn labels(mode: Mode) -> (&'static str, &'static str) {
    match mode {
        Mode::Replace => ("Najít:", "Nahradit za:"),
        Mode::Add => ("Text:", "Umístit:"),
        Mode::Format => ("Název:", "Čísla od:"),
    }
}

/// F2 or the menu with several items selected.
pub fn open(app: &mut App) {
    if app.sheet_open() || app.refuses() {
        return;
    }
    let t = app.tab();
    if !matches!(t.loc, Loc::Folder(_) | Loc::Search { .. } | Loc::Recents | Loc::Tag(_) | Loc::Usage { .. } | Loc::Shelf) {
        return;
    }
    let mut idx = t.sel.indices();
    idx.retain(|&i| !t.bin_row(i));
    if idx.len() < 2 {
        return;
    }
    let items: Vec<PathBuf> = idx.iter().map(|&i| t.path_of(i)).collect();
    let folders: HashSet<PathBuf> = items.iter().filter_map(|p| p.parent().map(Path::to_path_buf)).collect();
    let dirs = idx.iter().map(|&i| t.entries[i].is_dir).collect();
    app.batch = Some(Batch { mode: Mode::Replace, a: String::new(), b: String::new(), before: false, items, dirs, focus: Control::A, taken: None, plan: RefCell::default() });
    crate::win::batch_fields(app);
    app.invalidate();
    // Which names are taken is known a moment later; nothing is ever overwritten in any case.
    crate::bg::run(
        app,
        move || {
            let mut all = HashSet::new();
            for d in folders {
                all.extend(crate::shell::names(&d).into_iter().map(|n| lower(&d.join(n))));
            }
            all
        },
        |app, all| {
            if let Some(b) = app.batch.as_mut() {
                b.taken = Some(all);
                app.invalidate();
            }
        },
    );
}

fn lower(p: &Path) -> String {
    ops::key(p)
}

/// Moves the keyboard to a control: a text field takes the window's focus.
fn focus(app: &mut App, to: Control) {
    let Some(b) = app.batch.as_mut() else { return };
    b.focus = to;
    app.kb = true;
    crate::win::batch_focus(app);
    app.invalidate();
}

/// Tab and Shift+Tab, from a text field or from the other controls.
pub fn tab(app: &mut App, back: bool) {
    let Some(b) = &app.batch else { return };
    let at = TABS.iter().position(|&c| c == b.focus).unwrap_or(0);
    focus(app, TABS[(at + if back { TABS.len() - 1 } else { 1 }) % TABS.len()]);
}

/// The window's keys while the sheet is open and no text field has the focus.
pub fn key(app: &mut App, vk: VIRTUAL_KEY, shift: bool) {
    let Some(b) = &app.batch else { return };
    let (at, mode) = (b.focus, b.mode);
    let step = match vk {
        VK_LEFT | VK_UP => -1i32,
        VK_RIGHT | VK_DOWN => 1,
        _ => 0,
    };
    match (vk, at) {
        (VK_ESCAPE, _) => close(app),
        (VK_TAB, _) => tab(app, shift),
        (VK_RETURN | VK_SPACE, Control::Cancel) => close(app),
        (VK_RETURN, _) | (VK_SPACE, Control::Ok) => apply(app),
        (_, Control::Modes) if step != 0 => {
            let k = MODE.iter().position(|m| m.1 == mode).unwrap_or(0) as i32;
            set_mode(app, MODE[(k + step).clamp(0, 2) as usize].1);
            focus(app, Control::Modes);
        }
        (_, Control::B) if step != 0 || vk == VK_SPACE => {
            if let Some(b) = app.batch.as_mut() {
                b.before = if vk == VK_SPACE { !b.before } else { step > 0 };
            }
            app.invalidate();
        }
        _ => {}
    }
}

pub fn close(app: &mut App) {
    app.batch = None;
    crate::win::batch_fields(app);
    app.invalidate();
}

pub fn set_mode(app: &mut App, mode: Mode) {
    let Some(b) = app.batch.as_mut() else { return };
    if b.mode == mode {
        return;
    }
    b.mode = mode;
    (b.a, b.b) = match mode {
        Mode::Format => ("Soubor".into(), "1".into()),
        _ => (String::new(), String::new()),
    };
    crate::win::batch_fields(app);
    app.invalidate();
}

pub fn click(app: &mut App, code: u8) {
    match code {
        0..=2 => set_mode(app, MODE[code as usize].1),
        C_POS | 11 => {
            if let Some(b) = app.batch.as_mut() {
                // The first half says "Za název".
                b.before = code != C_POS;
            }
            app.invalidate();
        }
        C_CANCEL => close(app),
        C_OK => apply(app),
        _ => {}
    }
}

/// The sheet's controls for screen readers: code, name, place, and whether it is the picked one
/// of a set.
pub fn controls(app: &App) -> Vec<(u8, &'static str, Rect, Option<bool>)> {
    let Some(b) = &app.batch else { return Vec::new() };
    let p = parts(app);
    let mut v: Vec<_> = MODE.iter().enumerate().map(|(k, m)| (k as u8, m.0, p.modes[k], Some(m.1 == b.mode))).collect();
    if b.mode == Mode::Add {
        v.extend(["Za název", "Před název"].iter().enumerate().map(|(k, s)| (C_POS + k as u8, *s, p.pos[k], Some(b.before == (k == 1)))));
    }
    v.extend([(C_CANCEL, "Zrušit", p.cancel, None), (C_OK, "Přejmenovat", p.ok, None)]);
    v
}

/// The control with the keyboard, for screen readers; None: a text field, which says so itself.
pub fn focused(app: &App) -> Option<u8> {
    let b = app.batch.as_ref()?;
    match b.focus {
        Control::Modes => MODE.iter().position(|m| m.1 == b.mode).map(|k| k as u8),
        Control::B if b.mode == Mode::Add => Some(C_POS + b.before as u8),
        Control::A | Control::B => None,
        Control::Cancel => Some(C_CANCEL),
        Control::Ok => Some(C_OK),
    }
}

pub fn hit(app: &App, x: f32, y: f32) -> Hit {
    let Some(b) = &app.batch else { return Hit::None };
    let p = parts(app);
    if !p.sheet.contains(x, y) {
        return Hit::None;
    }
    for (k, r) in p.modes.iter().enumerate() {
        if r.contains(x, y) {
            return Hit::Batch(k as u8);
        }
    }
    if b.mode == Mode::Add {
        for (k, r) in p.pos.iter().enumerate() {
            if r.contains(x, y) {
                return Hit::Batch(C_POS + k as u8);
            }
        }
    }
    if p.cancel.contains(x, y) {
        return Hit::Batch(C_CANCEL);
    }
    if p.ok.contains(x, y) {
        return Hit::Batch(C_OK);
    }
    Hit::Batch(99)
}

fn split(name: &str, dir: bool) -> (&str, &str) {
    match name.rfind('.') {
        Some(k) if k > 0 && !dir => (&name[..k], &name[k..]),
        _ => (name, ""),
    }
}

/// The new names, in the same order. Extensions are kept.
pub fn new_names(names: &[String], dirs: &[bool], mode: Mode, a: &str, b: &str, before: bool) -> Vec<String> {
    let start: u64 = b.trim().parse().unwrap_or(1);
    names
        .iter()
        .zip(dirs)
        .enumerate()
        .map(|(i, (n, &dir))| {
            let (stem, ext) = split(n, dir);
            let stem = match mode {
                Mode::Replace if a.is_empty() => stem.to_string(),
                Mode::Replace => stem.replace(a, b),
                Mode::Add if before => format!("{a}{stem}"),
                Mode::Add => format!("{stem}{a}"),
                Mode::Format if a.trim().is_empty() => format!("{}", start + i as u64),
                Mode::Format => format!("{} {}", a.trim_end(), start + i as u64),
            };
            format!("{stem}{ext}")
        })
        .collect()
}

/// What would happen, or why it cannot. `taken`: lower-case paths in the items' folders.
fn plan(items: &[PathBuf], dirs: &[bool], mode: Mode, a: &str, b: &str, before: bool, taken: &HashSet<String>) -> Plan {
    let names: Vec<String> = items.iter().map(|p| ops::name(p)).collect();
    let new = new_names(&names, dirs, mode, a, b, before);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let own: HashSet<String> = items.iter().map(|p| lower(p)).collect();
    for ((p, old), n) in items.iter().zip(&names).zip(&new) {
        if let Err(e) = fm_fs::validate_name(n) {
            return Err(format!("„{n}“: {e}"));
        }
        let Some(parent) = p.parent() else { continue };
        let target = crate::fsys::named(&parent.join(n));
        let key = lower(&target);
        if !seen.insert(key.clone()) {
            return Err(format!("Dvě položky by se jmenovaly „{n}“."));
        }
        if n == old {
            continue;
        }
        if taken.contains(&key) && !own.contains(&key) {
            return Err(format!("Položka „{n}“ už v té složce je."));
        }
        out.push((p.clone(), target));
    }
    Ok(out)
}

/// The renames one by one, in an order that never meets a name still in use: an item inside a
/// folder before the folder, b → c before a → b, and only a true circle (a ↔ b) goes through a
/// temporary name. At each depth all circles are opened first and closed last (`at_once`).
fn steps(mut plan: Vec<(PathBuf, PathBuf)>, tag: u32) -> Vec<(PathBuf, PathBuf)> {
    let depth = |f: &Path| f.components().count();
    plan.sort_by_key(|(f, _)| std::cmp::Reverse(depth(f)));
    let at: HashMap<String, usize> = plan.iter().enumerate().map(|(i, (f, _))| (lower(f), i)).collect();
    let mut done = vec![false; plan.len()];
    let mut out = Vec::new();
    let (mut opened, mut moved, mut closed) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..plan.len() {
        if i > 0 && depth(&plan[i].0) != depth(&plan[i - 1].0) {
            for v in [&mut opened, &mut moved, &mut closed] {
                out.append(v);
            }
        }
        if done[i] {
            continue;
        }
        // Whoever has the name this one wants goes first.
        let mut chain = vec![i];
        let mut aside = None;
        while let Some(&j) = at.get(&lower(&plan[chain[chain.len() - 1]].1)) {
            if done[j] || j == chain[chain.len() - 1] {
                break;
            }
            if j == i {
                let tmp = plan[i].0.with_file_name(format!(".fm-rename-{tag}-{i}"));
                opened.push((plan[i].0.clone(), tmp.clone()));
                aside = Some(tmp);
                break;
            }
            chain.push(j);
        }
        for &k in chain.iter().rev() {
            done[k] = true;
            match aside.take_if(|_| k == i) {
                Some(tmp) => closed.push((tmp, plan[k].1.clone())),
                None => moved.push((plan[k].0.clone(), plan[k].1.clone())),
            }
        }
    }
    for v in [&mut opened, &mut moved, &mut closed] {
        out.append(v);
    }
    out
}

/// How many of the steps can be one operation of the shell's: it looks every item up before it
/// starts, so one that an earlier step names (or the folder it is in) goes to the next.
fn at_once(steps: &[(PathBuf, PathBuf)]) -> usize {
    let mut made: HashSet<String> = HashSet::new();
    for (n, (from, to)) in steps.iter().enumerate() {
        if from.ancestors().any(|a| made.contains(&lower(a))) {
            return n;
        }
        made.insert(lower(to));
    }
    steps.len()
}

pub fn is_aside(p: &Path) -> bool {
    ops::name(p).starts_with(".fm-rename-")
}

/// An item that could not be taken back from its temporary name, for the message.
pub fn left_aside<'a>(steps: impl IntoIterator<Item = &'a (PathBuf, PathBuf)>) -> Option<String> {
    steps.into_iter().find_map(|(a, b)| {
        let (item, tmp) = if is_aside(b) { (a, b) } else { (b, a) };
        (is_aside(tmp) && ops::there(tmp)).then(|| format!("„{}“ se teď jmenuje „{}“", ops::name(item), ops::name(tmp)))
    })
}

/// Runs the renames on a worker. All or nothing: when one fails (after the shell offered an
/// administrator or another try), the finished ones are taken back.
pub fn rename_all(owner: HWND, steps: &[(PathBuf, PathBuf)]) -> Report {
    // All at once: who is let back into one before the last is done finds nothing there.
    let _away = crate::preview::let_go(steps.iter().map(|s| &*s.0));
    let journal = steps.iter().any(|s| is_aside(&s.1)).then(|| Journal::write(steps)).flatten();
    let mut r = Report::default();
    for (i, (from, to)) in steps.iter().enumerate() {
        let one = match crate::shell::rename_raw(from, to) {
            Ok(()) => Report { facts: vec![Fact::Moved(from.clone(), to.clone())], ..Default::default() },
            // No rights here: the rest goes to the shell, with an administrator's prompt for each
            // operation (one, or two when names are swapped).
            Err(hr) if hr.0 as u32 & 0xFFFF == 5 => {
                by_shell(&steps[i..], &mut r, |items| ops::run(owner, Kind::Rename, items));
                break;
            }
            Err(_) => crate::shell::rename_now(owner, from, to.file_name().unwrap_or_default()),
        };
        if one.facts.is_empty() {
            r.failed = one.failed;
            r.cancelled = true;
            break;
        }
        r.facts.extend(one.facts);
    }
    if r.cancelled {
        while let Some(Fact::Moved(from, to)) = r.facts.last() {
            if crate::shell::rename_raw(to, from).is_err() {
                break; // What is left stays on record, for Ctrl+Z.
            }
            r.facts.pop();
        }
    }
    r.made = steps.iter().filter(|s| !is_aside(&s.1)).map(|s| s.1.clone()).collect();
    if let Some(j) = journal.filter(|_| r.facts.iter().all(|f| !matches!(f, Fact::Moved(_, to) if is_aside(to) && ops::there(to)))) {
        let _ = std::fs::remove_file(j.0);
    }
    r
}

fn by_shell(mut rest: &[(PathBuf, PathBuf)], r: &mut Report, run: impl Fn(Vec<Item>) -> Report) {
    while !rest.is_empty() && !r.cancelled {
        let (now, later) = rest.split_at(at_once(rest));
        let mut all = run(now.iter().map(|(f, t)| Item { src: f.clone(), name: t.file_name().map(Into::into), dir: None }).collect());
        r.cancelled = all.cancelled || all.facts.len() < now.len();
        r.facts.append(&mut all.facts);
        r.failed = all.failed;
        rest = later;
    }
}

/// The renames under way, on the disk before the first one: after a crash the temporary names
/// can be told apart (`recover`). Each batch has its own: one that is still needed is never
/// written over.
struct Journal(PathBuf);

/// Where the journals are. Unit tests keep away from the user's.
fn journals() -> PathBuf {
    if cfg!(test) { std::env::temp_dir().join("fm-test-journals") } else { crate::prefs::data_dir() }
}

impl Journal {
    fn write(steps: &[(PathBuf, PathBuf)]) -> Option<Journal> {
        use std::io::Write;
        let text: Vec<String> = steps.iter().map(|(a, b)| format!("{}\t{}", a.display(), b.display())).collect();
        let _ = std::fs::create_dir_all(journals());
        let (mut f, p) = (0..1000).find_map(|n| {
            let p = journals().join(format!("rename-{}-{n}.journal", std::process::id()));
            Some((std::fs::File::create_new(&p).ok()?, p))
        })?;
        if f.write_all(text.join("\n").as_bytes()).and_then(|_| f.sync_all()).is_err() {
            // Half of a journal would name things wrongly.
            drop(f);
            let _ = std::fs::remove_file(&p);
            return None;
        }
        Some(Journal(p))
    }
}

/// At start: a batch rename that a crash cut off under temporary names is finished.
pub fn recover() {
    std::thread::spawn(|| {
        for e in std::fs::read_dir(journals()).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let Some(pid) = n.strip_prefix("rename-").and_then(|n| n.strip_suffix(".journal")).and_then(|n| n.split('-').next()?.parse::<u32>().ok()) else { continue };
            if !alive(pid) {
                if let Ok(t) = std::fs::read_to_string(e.path()) {
                    if finish(&t) {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
            }
        }
    });
}

fn alive(pid: u32) -> bool {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let _ = windows::Win32::Foundation::CloseHandle(h);
        true
    }
}

/// Gives every item left under a temporary name its new name, or its old one when that is taken.
fn finish(journal: &str) -> bool {
    let steps: Vec<(&Path, &Path)> = journal.lines().filter_map(|l| l.split_once('\t')).map(|(a, b)| (Path::new(a), Path::new(b))).collect();
    let mut all = true;
    for (old, tmp) in steps.iter().filter(|s| is_aside(s.1) && ops::there(s.1)) {
        let new = steps.iter().find(|s| s.0 == *tmp).map(|s| s.1);
        let ok = new.is_some_and(|n| crate::shell::rename_raw(tmp, n).is_ok()) || crate::shell::rename_raw(tmp, old).is_ok();
        crate::prefs::log(&format!("batch rename recovery: {} ok={ok}", tmp.display()));
        all &= ok;
    }
    all
}

pub fn apply(app: &mut App) {
    let Some(b) = &app.batch else { return };
    let plan = match &*b.plan() {
        Ok(p) => p.clone(),
        Err(e) => {
            app.fail(e);
            return;
        }
    };
    if let Some(why) = crate::progress::no_rename(&b.items) {
        return app.fail(&why);
    }
    close(app);
    if plan.is_empty() {
        return;
    }
    let n = ops::items(plan.len());
    let steps = steps(plan, std::process::id());
    app.note("Přejmenovávám…");
    crate::undo::run_quick(app, format!("hromadné přejmenování ({n})"), move |h| rename_all(h, &steps), Box::new(move |app, r| {
        let Some(app) = app else { return };
        match (r.cancelled, r.failed.first()) {
            (false, _) => app.note(&format!("Přejmenováno: {n}")),
            (true, Some(f)) => {
                let rest = if r.facts.is_empty() { "nic se nepřejmenovalo" } else { "hotové vrátí Ctrl+Z" };
                let pairs: Vec<_> = r.facts.iter().filter_map(|f| if let Fact::Moved(a, b) = f { Some((a.clone(), b.clone())) } else { None }).collect();
                let left = left_aside(&pairs).map(|l| format!(" {l}.")).unwrap_or_default();
                app.fail(&format!("„{}“: {}, {rest}.{left}", ops::name(&f.src), ops::reason(HRESULT(f.hr))));
            }
            (true, None) => app.fail("Nic se nepřejmenovalo."),
        }
        if app.tab().loc.folder().is_some() && !r.cancelled {
            crate::shell::show(app, r.made.clone(), false);
        } else {
            app.reload(None);
        }
    }));
}

pub fn paint(app: &App, c: &mut Canvas, t: &Theme) {
    let Some(b) = &app.batch else { return };
    let p = parts(app);
    if t.glass.is_some() {
        crate::paint::popover(c, t, p.sheet);
    } else {
        // Lift the sheet with a soft two-step shadow (Finder does not dim the window behind it).
        for (grow, a) in [(8.0, 0.06), (3.0, 0.10)] {
            c.round(p.sheet.inset(-grow, -grow).offset(0.0, grow / 2.0), 12.0 + grow, Color { r: 0.0, g: 0.0, b: 0.0, a });
        }
        c.round(p.sheet, 12.0, t.card);
        c.round_stroke(p.sheet, 12.0, t.edge, 0.0);
    }
    let n = b.items.len();
    let count = ops::items(n);
    c.text(&format!("Přejmenovat {count}"), p.title, Font::BodyStrong, t.ink, Align::Start);

    let glass = t.glass.is_some();
    // A control's corners.
    let (r7, r6) = (t.round(7.0, ROW), t.round(6.0, ROW));
    // Mode switch (segmented, like the view switcher).
    let seg = Rect::new(p.modes[0].x, p.modes[0].y, p.modes[2].r() - p.modes[0].x, ROW);
    let ground = |c: &mut Canvas, seg: Rect| {
        if glass { crate::paint::track(c, t, seg) } else { c.round(seg, 7.0, crate::paint::over(t.field, t.card)) }
        if t.mode == ThemeMode::HighContrast {
            c.round_stroke(seg, 7.0, t.edge, 0.0);
        }
    };
    ground(c, seg);
    for (k, r) in p.modes.iter().enumerate() {
        let on = MODE[k].1 == b.mode;
        if on && glass {
            crate::paint::raised(c, t, r.inset(2.0, 2.0));
        } else if on {
            c.round(r.inset(2.0, 2.0), 5.0, if t.mode == ThemeMode::HighContrast { t.accent } else { t.card });
            c.round_stroke(r.inset(2.0, 2.0), 5.0, t.edge, 0.0);
        } else if app.hover == Hit::Batch(k as u8) {
            c.round(r.inset(2.0, 2.0), t.round(5.0, ROW - 4.0), t.hover);
        }
        let ink = if on && t.mode == ThemeMode::HighContrast { t.on_accent } else if on { t.ink } else { t.ink2 };
        c.text(MODE[k].0, *r, Font::Small, ink, Align::Center);
    }

    let ring = |c: &mut Canvas, on: Control, r: Rect, rad: f32| {
        if app.kb && b.focus == on {
            c.round_stroke(r.inset(-3.0, -3.0), rad + 3.0, t.focus, 2.0);
        }
    };
    ring(c, Control::Modes, seg, r7);

    let (la, lb) = labels(b.mode);
    let label = |c: &mut Canvas, r: Rect, s: &str| c.text(s, Rect::new(r.x, r.y, LABEL_W, r.h), Font::Body, t.ink2, Align::End);
    label(c, p.row_a, la);
    label(c, p.row_b, lb);
    let field = |c: &mut Canvas, r: Rect| {
        // Solid in both looks: the text box in it cannot be see-through.
        c.round(r, r6, crate::win::field_ground(t, t.card));
        c.round_stroke(r, r6, t.edge, 0.0);
    };
    field(c, p.field_a);
    if has_b(b.mode) {
        field(c, p.field_b);
    } else {
        let seg = p.field_b;
        ground(c, seg);
        for (k, (r, s)) in p.pos.iter().zip(["Za název", "Před název"]).enumerate() {
            let on = b.before == (k == 1);
            if on && glass {
                crate::paint::raised(c, t, r.inset(2.0, 2.0));
            } else if on {
                c.round(r.inset(2.0, 2.0), 5.0, t.card);
                c.round_stroke(r.inset(2.0, 2.0), 5.0, t.edge, 0.0);
            } else if app.hover == Hit::Batch(C_POS + k as u8) {
                c.round(r.inset(2.0, 2.0), t.round(5.0, ROW - 4.0), t.hover);
            }
            c.text(s, *r, Font::Small, if on { t.ink } else { t.ink2 }, Align::Center);
        }
        ring(c, Control::B, seg, r7);
    }

    // Live example (or what is wrong).
    let first = b.items.first().map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let (text, ink) = match &*b.plan() {
        Err(e) => (e.clone(), t.danger),
        Ok(_) => {
            let ex = first
                .map(|f| new_names(&[f], &b.dirs[..1], b.mode, &b.a, &b.b, b.before).remove(0))
                .unwrap_or_default();
            (format!("Příklad: {ex}"), t.ink3)
        }
    };
    let ex = c.fit_path(&text, Font::Small, p.example.w);
    c.text(&ex, p.example, Font::Small, ink, Align::Start);

    // Buttons: Cancel, then the accent default.
    let hot = |h: u8| app.hover == Hit::Batch(h);
    let down = |h: u8| app.pressed == Hit::Batch(h);
    if glass {
        crate::paint::glass_button(c, t, p.cancel, hot(C_CANCEL), down(C_CANCEL));
    } else {
        c.round(p.cancel, 6.0, if hot(C_CANCEL) { t.hover } else { crate::paint::over(t.field, t.card) });
        c.round_stroke(p.cancel, 6.0, t.edge, 0.0);
    }
    c.text("Zrušit", p.cancel, Font::Body, t.ink, Align::Center);
    c.round(p.ok, r6, t.accent);
    if hot(C_OK) {
        c.round(p.ok, r6, Color { a: if glass && down(C_OK) { 0.22 } else { 0.12 }, ..t.on_accent });
    }
    c.text("Přejmenovat", p.ok, Font::BodyStrong, t.on_accent, Align::Center);
    ring(c, Control::Cancel, p.cancel, r6);
    ring(c, Control::Ok, p.ok, r6);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn names() {
        let names = n(&["IMG_001.jpg", "IMG_002.JPG", "Složka"]);
        let dirs = [false, false, true];
        assert_eq!(new_names(&names, &dirs, Mode::Replace, "IMG_", "Léto ", false), n(&["Léto 001.jpg", "Léto 002.JPG", "Složka"]));
        assert_eq!(new_names(&names, &dirs, Mode::Add, "2024 ", "", true), n(&["2024 IMG_001.jpg", "2024 IMG_002.JPG", "2024 Složka"]));
        assert_eq!(new_names(&names, &dirs, Mode::Add, " (kopie)", "", false), n(&["IMG_001 (kopie).jpg", "IMG_002 (kopie).JPG", "Složka (kopie)"]));
        assert_eq!(new_names(&names, &dirs, Mode::Format, "Dovolená", "7", false), n(&["Dovolená 7.jpg", "Dovolená 8.JPG", "Dovolená 9"]));
        assert_eq!(new_names(&n(&[".gitignore"]), &[false], Mode::Add, "x", "", true), n(&["x.gitignore"]));
    }

    /// The path of an item that Windows takes for another one is written in another way.
    #[test]
    fn two_items_of_one_folder_do_not_get_one_name() {
        let items = [r"\\?\C:\x\a.", r"C:\x\b"].map(PathBuf::from);
        let of = |to: &str, taken: &[&str]| plan(&items, &[true, true], Mode::Replace, "a.", to, false, &taken.iter().map(|p| lower(Path::new(p))).collect());
        assert_eq!(of("c", &[]), Ok(vec![(items[0].clone(), r"C:\x\c".into())]));
        assert!(of("b", &[]).unwrap_err().contains("Dvě položky") && of("c", &[r"C:\x\c"]).unwrap_err().contains("už v té složce je"));
    }

    /// A pane that stands in one of the folders is not watched again before all of them have their names: its
    /// tab is led there only then. On the way back it is the same.
    #[test]
    fn no_folder_is_watched_until_the_last_one_has_its_name() {
        use crate::preview::hold;
        let d = dir("watched");
        let steps: Vec<(PathBuf, PathBuf)> = ["a", "b", "c"].iter().map(|n| (d.join(n), d.join(format!("{n}2")))).collect();
        steps.iter().for_each(|s| std::fs::create_dir_all(s.0.join("sub")).unwrap());
        // When the last one is asked for, is the first one still where it was?
        let asked = |last: PathBuf, first: PathBuf| {
            let (tx, rx) = std::sync::mpsc::channel();
            let held = hold::watch_folder(&last.join("sub"), move || _ = tx.send(first.is_dir())).unwrap();
            std::thread::spawn(move || {
                let first = rx.recv().unwrap();
                drop(held);
                first
            })
        };
        let t = asked(d.join("c"), d.join("a"));
        let mut app = App::new(crate::app::Loc::Folder(d.clone()));
        app.offscreen = true;
        crate::undo::run_quick(&mut app, "x".into(), move |h| rename_all(h, &steps), Box::new(|_, r| assert_eq!(r.facts.len(), 3)));
        assert!(t.join().unwrap(), "asked for one by one");
        let t = asked(d.join("a2"), d.join("c2"));
        crate::undo::undo(&mut app);
        assert!(t.join().unwrap(), "asked for one by one on the way back");
        assert!(d.join("a").is_dir() && d.join("c").is_dir());
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fm-batch-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_position_switch_does_what_it_says() {
        let mut app = App::new(crate::app::Loc::Folder(r"C:\x".into()));
        app.batch = Some(Batch { mode: Mode::Add, a: "2024 ".into(), b: String::new(), before: false, items: vec![r"C:\x\a.txt".into()], dirs: vec![false], focus: Control::A, taken: None, plan: RefCell::default() });
        for (name, want) in [("Před název", "2024 a.txt"), ("Za název", "a2024 .txt")] {
            let code = controls(&app).iter().find(|c| c.1 == name).unwrap().0;
            click(&mut app, code);
            assert_eq!(controls(&app).iter().filter(|c| c.0 >= C_POS && c.3 == Some(true)).map(|c| c.1).collect::<Vec<_>>(), [name]);
            let plan = app.batch.as_ref().unwrap().plan();
            assert_eq!(plan.as_ref().as_ref().unwrap()[0].1, PathBuf::from(r"C:\x").join(want));
        }
    }

    /// High contrast has lines where the other looks have tints: without one the parts that are not picked
    /// are loose words.
    #[test]
    fn in_high_contrast_the_switches_have_a_frame() {
        let mut app = App::new(crate::app::Loc::Folder(r"C:\x".into()));
        app.batch = Some(Batch { mode: Mode::Add, a: String::new(), b: String::new(), before: false, items: vec![r"C:\x\a.txt".into()], dirs: vec![false], focus: Control::A, taken: None, plan: RefCell::default() });
        let (p, t) = (parts(&app), Theme::high_contrast());
        let (w, h) = (app.w as u32, app.h as u32);
        let px = crate::gfx::tests::drawn((w, h), |c| {
            c.fill(Rect::new(0.0, 0.0, w as f32, h as f32), t.card);
            paint(&app, c, &t);
        });
        for r in [p.modes[2], p.pos[1]] {
            let at = |y: f32| px[((y as u32 * w + r.cx() as u32) * 4) as usize..][..3].to_vec();
            assert_ne!(at(r.y.round()), at(r.y.round() + 3.0), "{r:?}");
        }
    }

    #[test]
    fn plan_rejects_collisions() {
        let dir = PathBuf::from(r"C:\x");
        let taken: HashSet<String> = ["a.txt", "b.txt", "keep.txt"].iter().map(|n| lower(&dir.join(n))).collect();
        let items = vec![dir.join("a.txt"), dir.join("b.txt")];
        let plan = |mode, a: &str, b: &str| plan(&items, &[false, false], mode, a, b, false, &taken);
        assert!(plan(Mode::Format, "keep", "").is_ok()); // "keep 1", "keep 2"
        assert!(plan(Mode::Replace, "a", "keep").unwrap_err().contains("už v té složce"));
        assert!(plan(Mode::Replace, "b", "a").unwrap_err().contains("Dvě položky"));
        assert!(plan(Mode::Add, "?", "").is_err());
        assert_eq!(plan(Mode::Format, "", "1").unwrap().len(), 2);
    }

    #[test]
    fn steps_never_meet_a_used_name() {
        let p = |v: &[(&str, &str)]| -> Vec<(PathBuf, PathBuf)> { v.iter().map(|(a, b)| (PathBuf::from(r"C:\x").join(a), PathBuf::from(r"C:\x").join(b))).collect() };
        // A shift needs no temporary name, only the right order.
        assert_eq!(steps(p(&[("1", "2"), ("2", "3"), ("3", "4")]), 7), p(&[("3", "4"), ("2", "3"), ("1", "2")]));
        // A circle needs exactly one.
        assert_eq!(steps(p(&[("a", "b"), ("b", "a")]), 7), p(&[("a", ".fm-rename-7-0"), ("b", "a"), (".fm-rename-7-0", "b")]));
        // Only the case changes; an item goes before the folder it is in.
        assert_eq!(steps(p(&[("d", "e"), (r"d\f", r"d\g"), ("k", "K")]), 7), p(&[(r"d\f", r"d\g"), ("d", "e"), ("k", "K")]));
        // Two circles are opened together and closed together: two operations of the shell's.
        let two = steps(p(&[("a", "b"), ("b", "a"), ("c", "d"), ("d", "c")]), 7);
        assert_eq!(two, p(&[("a", ".fm-rename-7-0"), ("c", ".fm-rename-7-2"), ("b", "a"), ("d", "c"), (".fm-rename-7-0", "b"), (".fm-rename-7-2", "d")]));
        assert_eq!((at_once(&two), at_once(&two[4..])), (4, 2));
        // An item in a folder that is renamed just before it.
        assert_eq!(at_once(&p(&[("d", "e"), ("x", "y"), (r"e\f", r"e\g")])), 2);
    }

    /// In a folder where only an administrator may write, the shell does the work: a source that
    /// an earlier step of the same operation makes is not found.
    #[test]
    fn swapped_names_go_to_the_shell_in_two_operations() {
        let d = dir("shell");
        for n in ["1", "2", "3", "4"] {
            std::fs::write(d.join(n), n).unwrap();
        }
        let d = crate::shell::long_form(&d);
        let _ = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
        let plan: Vec<_> = [("1", "2"), ("2", "1"), ("3", "4"), ("4", "3")].map(|(a, b)| (d.join(a), d.join(b))).to_vec();
        let steps = steps(plan, 5);
        let runs = std::cell::Cell::new(0);
        let shell = |items: Vec<Item>| {
            runs.set(runs.get() + 1);
            ops::silent(Kind::Rename, &items, 0)
        };
        // All in one, as it used to be: the last step finds nothing.
        let one = shell(steps.iter().map(|(f, t)| Item { src: f.clone(), name: Some(ops::name(t).into()), dir: None }).collect());
        assert_eq!(one.facts.len(), 4);
        assert!(d.join(".fm-rename-5-0").exists());
        let mut r = Report::default();
        by_shell(&steps[4..], &mut r, shell);
        assert_eq!((r.facts.len(), r.cancelled), (2, false));
        // The way back, whole.
        let back: Vec<_> = steps.iter().rev().map(|(a, b)| (b.clone(), a.clone())).collect();
        runs.set(0);
        let mut r = Report::default();
        by_shell(&back, &mut r, shell);
        assert_eq!((r.facts.len(), r.cancelled, runs.get()), (6, false, 2));
        for n in ["1", "2", "3", "4"] {
            assert_eq!(std::fs::read_to_string(d.join(n)).unwrap(), n);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn every_batch_has_a_journal_of_its_own() {
        let s = [(PathBuf::from(r"C:\x\a"), PathBuf::from(r"C:\x\.fm-rename-1-0"))];
        let (a, b) = (Journal::write(&s).unwrap(), Journal::write(&s).unwrap());
        assert_ne!(a.0, b.0);
        assert!(a.0.starts_with(std::env::temp_dir().join("fm-test-journals")), "never among the user's: {:?}", a.0);
        assert_eq!(std::fs::read_to_string(&a.0).unwrap(), "C:\\x\\a\tC:\\x\\.fm-rename-1-0");
        for j in [a, b] {
            std::fs::remove_file(j.0).unwrap();
        }
    }

    #[test]
    fn a_failed_batch_takes_back_what_it_did() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = dir("fail");
        for n in 1..=5 {
            std::fs::write(d.join(format!("{n}.txt")), n.to_string()).unwrap();
        }
        let plan: Vec<_> = (1..=5).map(|n| (d.join(format!("{n}.txt")), d.join(format!("{}.txt", n % 5 + 1)))).collect();
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(d.join("3.txt")).unwrap();
        let r = rename_all(HWND::default(), &steps(plan.clone(), 9));
        assert!(r.cancelled && r.facts.is_empty());
        assert_eq!(crate::shell::names(&d).len(), 5);
        for n in 1..=5 {
            assert_eq!(std::fs::read_to_string(d.join(format!("{n}.txt"))).unwrap(), n.to_string());
        }
        drop(held);
        let r = rename_all(HWND::default(), &steps(plan, 9));
        assert!(!r.cancelled);
        assert_eq!(std::fs::read_to_string(d.join("1.txt")).unwrap(), "5");
        assert_eq!(std::fs::read_to_string(d.join("4.txt")).unwrap(), "3");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_cut_off_batch_is_finished() {
        let d = dir("crash");
        std::fs::write(d.join(".fm-rename-9-0"), "a").unwrap();
        std::fs::write(d.join("b"), "b").unwrap();
        let line = |a: &str, b: &str| format!("{}\t{}", d.join(a).display(), d.join(b).display());
        // Its new name is still taken by b: it gets the old one back.
        assert!(finish(&[line("a", ".fm-rename-9-0"), line("b", "a"), line(".fm-rename-9-0", "b")].join("\n")));
        assert_eq!(std::fs::read_to_string(d.join("a")).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(d.join("b")).unwrap(), "b");
        let _ = std::fs::remove_dir_all(&d);
    }
}
