//! Undo (Ctrl+Z) and redo (Ctrl+Y) for what fm itself did: renames, new folders, copies, moves,
//! drops, shortcuts and moving to the Recycle Bin. A step holds what the shell reported for each
//! item (`ops::Fact`), so undo touches exactly those items; what cannot be taken back (replaced
//! files, permanent deletion, work the shell did by itself) is said instead of guessed.
//! Shared by all windows, like Explorer's.
use crate::app::App;
use crate::fsys::Ways;
use crate::progress::{self, Op, Plan};
use crate::shell::ops::{self, Fact, Item, Kind, Report};
use crate::trace::Id;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HLOCAL, HWND, LPARAM, LocalFree, WPARAM},
    Security::{ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorControl, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED, UNPROTECTED_DACL_SECURITY_INFORMATION},
    Storage::FileSystem::GetVolumeInformationW,
    System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize},
    UI::WindowsAndMessaging::{IsWindow, PostMessageW},
};
use windows::core::{HRESULT, PCWSTR};

pub const DEPTH: usize = 100;

/// One Ctrl+Z.
#[derive(Clone, Debug, Default)]
struct Step {
    /// What the shelf knows it by, all its parts and also when it is undone and done again.
    id: u64,
    /// "přesun „a.txt“", for the notes.
    what: String,
    facts: Vec<Fact>,
    /// What of it cannot be taken back.
    lost: Option<String>,
    /// It was asked for once and nothing of it could be done.
    tried: bool,
    /// Deleted items it made copies of.
    of: Vec<PathBuf>,
    /// Never done again (`Report::once`).
    once: bool,
    /// See [`Report::other`].
    other: HashMap<String, PathBuf>,
    /// See [`disks`].
    disks: HashMap<String, u32>,
}

#[derive(Default)]
struct Stacks {
    undo: Vec<Step>,
    redo: Vec<Step>,
}

thread_local! {
    static S: RefCell<Stacks> = RefCell::new(Stacks::default());
}

/// The number of a new step.
fn number() -> u64 {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    LAST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// Runs in the window that asked (None when it has closed), once the operation is over.
pub type After = Box<dyn FnOnce(Option<&mut App>, &Report) + Send>;

enum Goal {
    New,
    /// Undo (true) or redo of this step.
    Back(bool, Step),
}

/// A finished operation on its way to the UI thread.
pub struct Done {
    owner: isize,
    op: Arc<Op>,
    goal: Goal,
    report: Report,
    /// What of it Ctrl+Z will take back.
    facts: Vec<Fact>,
    disks: HashMap<String, u32>,
    /// Undo: what could not be taken back, and why.
    kept: Vec<Fact>,
    why: Vec<String>,
    after: After,
}

/// Runs `work` on a thread of its own and records what it did as one step called `what`.
pub fn run(owner: HWND, what: String, work: impl FnOnce(HWND) -> Report + Send + 'static, after: After) {
    run_plan(owner, what, Plan::default(), work, after);
}

/// `run` for work whose files are known before it starts: a later operation may have to wait for it.
pub fn run_plan(owner: HWND, what: String, plan: Plan, work: impl FnOnce(HWND) -> Report + Send + 'static, after: After) {
    if let Some(d) = spawn(progress::begin(owner, what, None, plan), owner, Goal::New, move |h| (work(h), Vec::new(), Vec::new()), after, Duration::ZERO) {
        finish(*d, None);
    }
}

/// `run_plan` for the window that asks. (Without a message loop, in tests, the result comes right away.)
pub fn run_here(app: &mut App, what: String, plan: Plan, work: impl FnOnce(HWND) -> Report + Send + 'static, after: After) {
    if let Some(d) = spawn(progress::begin(app.hwnd, what, None, plan), app.hwnd, Goal::New, move |h| (work(h), Vec::new(), Vec::new()), after, Duration::ZERO) {
        finish(*d, Some(app));
    }
}

/// `run` for what is mostly instant (a rename, a new folder): the result is used right away when
/// it comes within a moment, and only a slow disk or a question takes the longer way.
pub fn run_quick(app: &mut App, what: String, work: impl FnOnce(HWND) -> Report + Send + 'static, after: After) {
    if let Some(d) = spawn(progress::begin(app.hwnd, what, None, Plan::default()), app.hwnd, Goal::New, move |h| (work(h), Vec::new(), Vec::new()), after, MOMENT) {
        finish(*d, Some(app));
    }
}

/// How long the UI thread waits for something that is mostly instant.
const MOMENT: Duration = Duration::from_millis(150);

type Outcome = (Report, Vec<Fact>, Vec<String>);

/// Where the worker leaves its result: with the waiting UI thread, or posted to the hub.
#[derive(Default)]
struct Slot {
    done: Option<Box<Done>>,
    late: bool,
}

/// Starts the worker. A result that comes within `wait` is returned, a later one is posted.
fn spawn(op: Arc<Op>, owner: HWND, goal: Goal, work: impl FnOnce(HWND) -> Outcome + Send + 'static, after: After, wait: Duration) -> Option<Box<Done>> {
    let hub = crate::win::hub();
    let guard = crate::win::OpGuard::new();
    let (owner, hub) = (owner.0 as isize, hub.0 as isize);
    // Tests have no message loop: the result is waited for.
    let wait = if hub == 0 { Duration::from_secs(600) } else { wait };
    let slot = Arc::new((Mutex::new(Slot { late: wait.is_zero(), ..Default::default() }), Condvar::new()));
    let theirs = slot.clone();
    std::thread::spawn(move || unsafe {
        let _guard = guard;
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let began = Some(Instant::now());
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| progress::work(&op, work)));
        let (report, kept, why) = r.unwrap_or_else(|e| {
            crate::prefs::log(&format!("panic in a file operation: {}", crate::win::panic_text(&e)));
            // What was done of an undo is not known: the step stays, each item is looked at again.
            let (kept, other) = if let Goal::Back(_, s) = &goal { (s.facts.clone(), s.other.clone()) } else { Default::default() };
            (Report { unsure: true, other, ..Default::default() }, kept, Vec::new())
        });
        CoUninitialize();
        let facts = to_reverse(&report.facts);
        let disks = if matches!(goal, Goal::New) { disks(&facts) } else { HashMap::new() };
        let done = Box::new(Done { owner, op, goal, report: Report { began, ..report }, facts, disks, kept, why, after });
        let mut s = theirs.0.lock().unwrap();
        if s.late {
            let b = Box::into_raw(done);
            let hub = HWND(hub as *mut _);
            // A full queue (the UI thread stands still) must not lose the record.
            while PostMessageW(Some(hub), crate::win::WM_APP_OPDONE, WPARAM(0), LPARAM(b as isize)).is_err() {
                if !IsWindow(Some(hub)).as_bool() {
                    drop(Box::from_raw(b));
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        } else {
            s.done = Some(done);
            theirs.1.notify_one();
        }
    });
    if wait.is_zero() {
        return None;
    }
    let until = Instant::now() + wait;
    let mut s = slot.0.lock().unwrap();
    while s.done.is_none() && Instant::now() < until {
        s = slot.1.wait_timeout(s, until - Instant::now()).unwrap().0;
    }
    let d = s.done.take();
    s.late = d.is_none();
    d
}

/// WM_APP_OPDONE in the hub: an operation ended.
pub fn done(d: Box<Done>) {
    finish(*d, None);
}

/// `asking`: the window that waited for it. The others are looked up.
fn finish(d: Done, asking: Option<&mut App>) {
    let here = asking.as_ref().map_or(HWND::default(), |a| a.hwnd);
    let mut app = if asking.is_some() { asking } else { window(d.owner) };
    // It may have been handed to another window meanwhile.
    let home = progress::end(&d.op);
    if !progress::running() {
        crate::win::windows().into_iter().for_each(|h| {
            let _ = unsafe { ShutdownBlockReasonDestroy(h) };
        });
    }
    // In the bin an item keeps its tags under its name there: a new file at the old path starts
    // without them, and they come back with the item, from wherever it is brought back.
    // (What an undo recycled has them already, `run_back`.)
    let new = matches!(d.goal, Goal::New);
    let moved: Vec<(PathBuf, PathBuf)> = d.report.facts.iter().filter(|f| new || matches!(f, Fact::Moved(..))).filter_map(tagged_move).collect();
    crate::tags::moved(&moved);
    if new {
        crate::tags::gone(&d.report.nuked);
    }
    let (id, back) = if let Goal::Back(back, step) = &d.goal { (step.id, Some(*back)) } else { (number(), None) };
    crate::usage::changed(&d.report);
    let turned = d.report.facts.iter().filter_map(|f| if let Fact::Turned { path, .. } = f { Some(&**path) } else { None }).collect();
    crate::thumbs::forget(&turned);
    crate::media::forget(&turned);
    crate::preview::changed(&turned);
    if d.report.facts.iter().any(|f| matches!(f, Fact::Recycled(..))) {
        crate::trace::deleted();
    }
    crate::follow::done(app.as_deref_mut(), &d.report.facts, d.report.began);
    match d.goal {
        Goal::New => {
            let (lost, facts) = (lost(&d.report), d.facts);
            if !facts.is_empty() || lost.is_some() {
                let of = d.op.sources().into_iter().filter(|p| crate::tags::binned(p)).collect();
                push(Step { id, what: d.op.what.clone(), facts, lost, of, tried: false, once: d.report.once, other: d.report.other.clone(), disks: d.disks });
            }
            if let Some(text) = progress::last_word(&d.op, &d.report) {
                // A file that is missing now is no quiet news.
                let say = |a: &mut App| if d.report.torn.is_empty() && d.report.half.is_empty() { a.note(&text) } else { a.fail(&text) };
                if let Some(a) = app.as_deref_mut().filter(|a| a.hwnd == home) {
                    say(a);
                } else if let Some(a) = window(home.0 as isize) {
                    say(a);
                }
            } else if let Some(text) = progress::end_in_words(&d.op, &d.report) {
                crate::uia::say(home, &text);
            }
        }
        Goal::Back(back, step) => {
            let whole = d.kept.is_empty() && d.report.failed.is_empty() && (d.why.is_empty() || !d.report.facts.is_empty() || !d.report.nuked.is_empty());
            let text = settle_back(back, step, &d.report, d.kept, &d.why);
            // The window that asked, or else the one that has the operation now.
            let mut heir = if app.is_none() { window(home.0 as isize) } else { None };
            if let Some(a) = app.as_deref_mut().or(heir.as_deref_mut()) {
                if whole { a.note(&text) } else { a.fail(&text) }
                crate::quicklook::undone(a, &text, !whole, &d.report);
            }
        }
    }
    let owner = app.as_ref().map_or(here, |a| a.hwnd);
    (d.after)(app.as_deref_mut(), &d.report);
    // After it: it says what was moved from the shelf.
    crate::shelf::follow(app.as_deref_mut(), id, back, &d.report);
    // Recents, tag places and searches outside the index have no folder watcher: they follow every
    // operation, in every window (hidden tabs when they are shown).
    if let Some(app) = app {
        refresh(app);
    }
    crate::win::for_each_other_app(owner, refresh);
}

const ENDSESSION_CRITICAL: u32 = 0x4000_0000;
windows_core::link!("user32.dll" "system" fn ShutdownBlockReasonCreate(hwnd: HWND, reason: windows::core::PCWSTR) -> windows::core::BOOL);
windows_core::link!("user32.dll" "system" fn ShutdownBlockReasonDestroy(hwnd: HWND) -> windows::core::BOOL);

/// WM_QUERYENDSESSION in a window: while an operation runs, Windows asks the user before it logs
/// off or shuts down, and says what is under way and for how long. (A forced shutdown does not ask;
/// with no window open nobody does, and Windows' own progress lets the operation be cut off.)
pub fn holds_shutdown(hwnd: HWND, l: LPARAM) -> bool {
    let Some(text) = progress::holds_shutdown().filter(|_| l.0 as u32 & ENDSESSION_CRITICAL == 0) else { return false };
    let text = crate::fsys::wide(&text);
    let _ = unsafe { ShutdownBlockReasonCreate(hwnd, windows::core::PCWSTR(text.as_ptr())) };
    true
}

/// The facts of a step: a deleted folder that was emptied into another one is never made again. On the
/// worker.
fn to_reverse(facts: &[Fact]) -> Vec<Fact> {
    let gone: HashSet<&Path> = facts.iter().filter_map(|f| if let Fact::DirGone(p) = f { Some(&**p) } else { None }).filter(|p| deleted(p) && crate::tags::real_bin(p)).collect();
    facts.iter().filter(|f| !matches!(f, Fact::DirGone(p) if crate::tags::bin_item(p).is_some_and(|i| gone.contains(&*i)))).cloned().collect()
}

/// What was at `was` goes back into the bin as a deleted item of its own: the bin's names are nobody
/// else's to give. Only a deleted folder that is still there takes back what was in it. (What was in
/// the backup of an old disk's bin goes back to its place, like anything else.)
fn goes_to_bin(was: &Path) -> bool {
    crate::tags::bin_item(was).is_some_and(|i| i == was || !ops::there(&i)) && crate::tags::real_bin(was)
}

/// What of an operation no undo brings back.
fn lost(r: &Report) -> Option<String> {
    let mut v = Vec::new();
    if !r.replaced.is_empty() {
        v.push("nahrazené soubory vrátit nejde");
    }
    if !r.torn.is_empty() {
        v.push("co v cíli chybí, vrátit nejde");
    }
    if !r.half.is_empty() {
        v.push("co je v cíli přepsané jen zčásti, vrátit nejde");
    }
    if !r.nuked.is_empty() {
        v.push("trvale odstraněné položky vrátit nejde");
    }
    if r.unsure {
        v.push("udělal to systém Windows sám");
    }
    (!v.is_empty()).then(|| v.join(", "))
}

fn window<'a>(owner: isize) -> Option<&'a mut App> {
    let h = HWND(owner as *mut _);
    if !crate::win::windows().contains(&h) {
        return None;
    }
    unsafe { crate::win::app_of(h).as_mut() }
}

pub(crate) fn refresh(a: &mut App) {
    let cur = a.cur;
    let busy = a.busy();
    let mut now = false;
    for (k, t) in a.tabs.iter_mut().enumerate() {
        if t.loc.lists_paths() {
            if k == cur && !busy { now = true } else { t.stale = true }
        }
        t.cols_left.iter_mut().filter(|p| p.place.is_some()).for_each(|p| p.due = true);
    }
    if now {
        a.reload(None);
    }
    crate::search::after_operation(a);
    a.invalidate();
}

fn push(step: Step) {
    S.with(|s| {
        let mut s = s.borrow_mut();
        // A new action clears redo (as everywhere).
        s.redo.clear();
        s.undo.push(step);
        if s.undo.len() > DEPTH {
            s.undo.remove(0);
        }
    });
}

/// Records what was already done on the spot (no worker).
pub fn record(what: String, report: Report) {
    crate::usage::changed(&report);
    let (id, lost) = (number(), lost(&report));
    // (New files and folders change no row, so no window has to know.)
    crate::shelf::follow(None, id, None, &report);
    let facts = report.facts.clone();
    let disks = crate::bg::within(MOMENT, move || disks(&facts)).unwrap_or_default();
    push(Step { id, what, facts: report.facts, lost, disks, ..Default::default() });
}

/// The shell did something by itself (virtual files, an archive, a program's drop): Ctrl+Z must
/// not reach past it to an older step without a word.
pub fn barrier(what: &str) {
    push(Step { what: what.into(), lost: Some("udělal to systém Windows sám".into()), ..Default::default() });
}

/// What Ctrl+Z (`back`) or Ctrl+Y would act on, for menus.
pub fn next(back: bool) -> Option<String> {
    S.with(|s| {
        let s = s.borrow();
        if back { s.undo.last() } else { s.redo.last() }.map(|s| s.what.clone())
    })
}

pub fn undo(app: &mut App) {
    step(Some(app), true);
}

pub fn redo(app: &mut App) {
    step(Some(app), false);
}

/// It was asked for in time, but no window is left by now.
pub fn undo_alone() {
    step(None, true);
}

fn step(mut app: Option<&mut App>, back: bool) {
    if let Some(why) = progress::no_undo() {
        app.iter_mut().for_each(|a| a.fail(&why));
        return;
    }
    let (step, next) = S.with(|s| {
        let mut s = s.borrow_mut();
        let from = if back { &mut s.undo } else { &mut s.redo };
        (from.pop(), from.last().map(|s| s.what.clone()))
    });
    let Some(step) = step else {
        app.iter_mut().for_each(|a| a.note(if back { "Není co vrátit." } else { "Není co opakovat." }));
        return;
    };
    if step.facts.is_empty() {
        let next = next.map(|n| format!(" Další Ctrl+Z vrátí {n}.")).unwrap_or_default();
        app.iter_mut().for_each(|a| a.fail(&format!("Nejde vrátit {} ({}).{next}", step.what, step.lost.as_deref().unwrap_or_default())));
        return;
    }
    let (facts, of, other, disks) = (step.facts.clone(), step.of.clone(), step.other.clone(), step.disks.clone());
    let owner = app.as_ref().map_or(HWND::default(), |a| a.hwnd);
    let op = progress::begin(owner, step.what.clone(), Some(back), Plan::default());
    let since = Instant::now();
    // The engine says itself what it reads.
    op.reads(step.facts.iter().filter_map(|f| if let Fact::Turned { path, .. } = f { Some(path.clone()) } else { None }).collect());
    let after: After = Box::new(move |app, r| select_back(app, r, since));
    if let Some(d) = spawn(op, owner, Goal::Back(back, step), move |h| reverse_there(h, &facts, &of, other, &disks), after, MOMENT) {
        finish(*d, app);
    }
}

/// What an undo or a redo that began at `since` put back is selected, so that its preview is back
/// too. Not when it took long: the user is at something else, and Delete would go to these files.
pub fn select_back(app: Option<&mut App>, r: &Report, since: Instant) {
    let Some(app) = app.filter(|a| !a.busy()) else { return };
    let back: Vec<PathBuf> = r.facts.iter().filter_map(|f| if let Fact::Moved(_, b) | Fact::Turned { path: b, .. } = f { Some(b.clone()) } else { None }).collect();
    let pane = crate::panes::with_folder(app, back.first().and_then(|p| p.parent())).filter(|_| since.elapsed() < crate::shell::SOON);
    if pane.is_some() {
        crate::shell::show(app, back, false);
    }
    if pane != Some(app.cur) {
        app.reload(None);
    }
}

/// After an undo or redo: what really happened goes to the other stack, what did not stays here.
fn settle_back(back: bool, step: Step, r: &Report, kept: Vec<Fact>, why: &[String]) -> String {
    let some = !r.facts.is_empty();
    // Nothing at all went back: the step waits for one more try (a file may only be open now),
    // then it goes, or it would stand in front of all the older ones for ever.
    let in_vain = !kept.is_empty() && !some && r.nuked.is_empty() && !r.cancelled;
    let dropped = in_vain && step.tried;
    let next = S.with(|s| {
        let mut s = s.borrow_mut();
        let Stacks { undo, redo } = &mut *s;
        // (A pair may be split over two of its parts.)
        undo.iter_mut().chain(&mut *redo).filter(|s| s.id == step.id).for_each(|s| follow(&mut s.other, &r.facts));
        let (from, to) = if back { (undo, redo) } else { (redo, undo) };
        if !kept.is_empty() && !dropped {
            from.push(Step { id: step.id, what: step.what.clone(), facts: kept.clone(), lost: step.lost.clone(), of: step.of.clone(), tried: in_vain || step.tried && !some, once: step.once, other: r.other.clone(), disks: step.disks.clone() });
        }
        if some && !step.once {
            to.push(Step { id: step.id, what: step.what.clone(), facts: r.facts.clone(), lost: step.lost.clone(), of: step.of.clone(), tried: false, once: false, other: r.other.clone(), disks: step.disks.clone() });
        }
        from.last().map(|s| s.what.clone())
    });
    let mut notes: Vec<&str> = why.iter().map(String::as_str).take(2).collect();
    let all = if back { "Vráceno" } else { "Opakováno" };
    let part = if back { "Vráceno jen zčásti" } else { "Opakováno jen zčásti" };
    let head = match (some || !r.nuked.is_empty(), r.failed.is_empty() && kept.is_empty()) {
        (true, true) => all,
        (true, false) => part,
        (false, true) if why.is_empty() => all,
        _ if back => "Vrátit se nepodařilo",
        _ => "Zopakovat se nepodařilo",
    };
    if back && some {
        notes.extend(step.lost.as_deref());
    }
    let skip = match (dropped, next) {
        (false, _) => String::new(),
        (_, None) => ". Znovu se to už zkoušet nebude.".into(),
        (_, Some(n)) if back => format!(". Další Ctrl+Z vrátí {n}."),
        (_, Some(n)) => format!(". Další Ctrl+Y zopakuje {n}."),
    };
    if notes.is_empty() { format!("{head}: {}{skip}", step.what) } else { format!("{head}: {} ({}){skip}", step.what, notes.join(", ")) }
}

// ---- taking facts back ---------------------------------------------------------------------------

/// Where what a fact is about lies now.
fn at(f: &Fact) -> &Path {
    match f {
        Fact::Moved(_, p) | Fact::Recycled(_, p) | Fact::Created(p) | Fact::NewDir(p) | Fact::DirGone(p) | Fact::Turned { path: p, .. } => p,
    }
}

/// Whether `o`, the other version of the one at `p`, is there. (In the very same place: that one was gone, and
/// the one at `p` came there instead.)
fn is_there(o: &Path, p: &Path) -> bool {
    !ops::same(o, p) && ops::there(o)
}

/// Of the two versions of a file (`Report::other`) one was moved.
fn follow(other: &mut HashMap<String, PathBuf>, facts: &[Fact]) {
    for (from, to) in facts.iter().filter_map(|f| if let Fact::Moved(a, b) | Fact::Recycled(a, b) = f { Some((a, b)) } else { None }) {
        if let Some(o) = other.remove(&ops::key(from)) {
            other.insert(ops::key(&o), to.clone());
            other.insert(ops::key(to), o);
        }
    }
}

/// Old versions that came back at once, by their place in the bin.
type Came = Rc<RefCell<HashMap<String, Back>>>;
struct Back {
    to: PathBuf,
    /// Where the new one went. None: it stayed, and the old one could not go back into the bin.
    its: Option<PathBuf>,
    /// It still waits beside its place, for this reason.
    stuck: Option<HRESULT>,
}
/// Versions whose other one turned out to be gone.
type Late = Rc<RefCell<HashSet<String>>>;

/// Reverses `facts`, last first. Returns what was done (as facts of its own, for the way
/// forward), the facts that still hold, and why. `of`, `other`: see [`Step`].
fn reverse(owner: HWND, facts: &[Fact], of: &[PathBuf], other: HashMap<String, PathBuf>) -> Outcome {
    let mut out = Report { other, ..Default::default() };
    let mut kept: Vec<Fact> = Vec::new();
    let mut why: Vec<String> = Vec::new();
    // The version there is the only one left where the other one is not in the bin any more: it stays.
    let mut ways = Ways::default();
    let leaves = |f: &&Fact| matches!(f, Fact::Created(_)) || matches!(f, Fact::Moved(a, _) if goes_to_bin(a));
    let lone: HashSet<String> = facts.iter().filter(leaves).map(at).filter(|p| out.other.get(&ops::key(p)).is_some_and(|o| ways.blocked(o).is_none() && !is_there(o, p)) && ops::there(p)).map(ops::key).collect();
    let is_of = |f: &Fact, set: &HashSet<String>, other: &HashMap<String, PathBuf>| {
        let k = ops::key(at(f));
        set.contains(&k) || other.get(&k).is_some_and(|o| set.contains(&ops::key(o)))
    };
    let mut rev: Vec<&Fact> = facts.iter().rev().filter(|f| !is_of(f, &lone, &out.other)).collect();
    // Those of which that turned out later: the bin may be emptied while its disk is waited for, or in a pause.
    let late = Late::default();
    let came = Came::default();
    let mut i = 0;
    while i < rev.len() {
        if out.cancelled {
            kept.extend(rev[i..].iter().map(|f| (*f).clone()));
            break;
        }
        match rev[i] {
            Fact::NewDir(p) => {
                match ops::remove_empty(p) {
                    Ok(()) => {
                        crate::shell::notify_removed(p);
                        out.facts.push(Fact::DirGone(p.clone()));
                    }
                    Err(_) if !ops::there(p) => {
                        if let Some(text) = away(p, &mut Ways::default()) {
                            kept.push(rev[i].clone());
                            why.push(text);
                        }
                    }
                    Err(_) => {
                        kept.push(rev[i].clone());
                        why.push(format!("složka „{}“ zůstala, něco v ní je", ops::name(p)));
                    }
                }
                i += 1;
            }
            Fact::DirGone(p) => {
                if !goes_to_bin(p) {
                    make_dirs(p, &mut out.facts);
                }
                i += 1;
            }
            Fact::Turned { path, quarters, stamp, before } => {
                progress::step(i, rev.len(), &ops::name(path));
                if progress::stopped() {
                    out.cancelled = true;
                    continue;
                }
                if let Some(text) = away(path, &mut ways) {
                    kept.push(rev[i].clone());
                    why.push(text);
                    i += 1;
                    continue;
                }
                match crate::actions::turn_back(path, *quarters, *stamp, *before) {
                    Ok(f) => out.facts.push(f),
                    Err((again, text)) => {
                        kept.extend(again.then(|| rev[i].clone()));
                        why.push(text);
                    }
                }
                i += 1;
            }
            Fact::Moved(a, b) if a.parent() == b.parent() => {
                let n = rev[i..].iter().take_while(|f| matches!(f, Fact::Moved(x, y) if x.parent() == y.parent())).count();
                let aside = |f: &&Fact| matches!(f, Fact::Moved(x, y) if crate::batch::is_aside(x) || crate::batch::is_aside(y));
                if rev[i..i + n].iter().any(aside) {
                    swap_back(owner, &rev[i..i + n], &mut out, &mut kept, &mut why);
                    i += n;
                } else {
                    rename_back(owner, b, a, &mut out, &mut kept, &mut why);
                    i += 1;
                }
            }
            first => {
                // A run of the same kind is one shell operation with one progress window.
                let n = rev[i..].iter().take_while(|f| same_kind(f, first)).count();
                // When the bin was emptied since, a copy is all that is left.
                let to_bin = match first {
                    Fact::Moved(a, _) => goes_to_bin(a),
                    // Nor may a full bin throw out for it what the same step put there and has yet to
                    // bring back. (Or has brought back already: it waits beside the new one.)
                    Fact::Created(p) => out.other.contains_key(&ops::key(p)) || of.iter().any(|p| !ops::there(p)) || rev[i..].iter().copied().chain(&kept).any(|f| matches!(f, Fact::Recycled(..))),
                    _ => false,
                };
                let run = &rev[i..i + n];
                if to_bin {
                    let (other, gone, came_back) = (out.other.clone(), late.clone(), came.clone());
                    let has_other = move |p: &Path| {
                        let k = ops::key(p);
                        let there = other.get(&k).is_none_or(|o| is_there(came_back.borrow().get(&ops::key(o)).map_or(o, |b| &b.to), p));
                        gone.borrow_mut().extend((!there).then_some(k));
                        there
                    };
                    ops::only_if(has_other, || run_back(owner, run, Some((&rev[i + n..], &late)), &came, &mut out, &mut kept, &mut why));
                } else {
                    run_back(owner, run, None, &came, &mut out, &mut kept, &mut why);
                }
                i += n;
                // Also after a cancel: these are back.
                let (back, rest): (Vec<_>, Vec<_>) = rev.split_off(i).into_iter().partition(|f| came.borrow().contains_key(&ops::key(at(f))));
                rev.extend(rest);
                if !back.is_empty() {
                    run_back(owner, &back, None, &came, &mut out, &mut kept, &mut why);
                }
            }
        }
    }
    let mut late = late.take();
    // (On a disk that is out it may still be there.)
    let mut ways = Ways::default();
    late.retain(|k| out.other.get(k).is_some_and(|o| ways.blocked(o).is_none()));
    kept.retain(|f| !is_of(f, &late, &out.other));
    match lone.len() + late.len() {
        0 => {}
        1 => why.insert(0, "1 položka zůstává, druhá verze už v koši není".into()),
        n => why.insert(0, format!("{} {}, druhé verze už v koši nejsou", ops::items(n), if n < 5 { "zůstávají" } else { "zůstává" })),
    }
    kept.reverse();
    (out, kept, why)
}

/// From where to where an item took its tags.
fn tagged_move(f: &Fact) -> Option<(PathBuf, PathBuf)> {
    if let Fact::Moved(a, b) | Fact::Recycled(a, b) = f { Some((a.clone(), b.clone())) } else { None }
}

fn same_kind(a: &Fact, b: &Fact) -> bool {
    match (a, b) {
        (Fact::Moved(x, y), Fact::Moved(first, _)) => x.parent() != y.parent() && goes_to_bin(x) == goes_to_bin(first),
        (Fact::Created(_), Fact::Created(_)) | (Fact::Recycled(..), Fact::Recycled(..)) => true,
        _ => false,
    }
}

fn make_dirs(p: &Path, facts: &mut Vec<Fact>) {
    let mut missing: Vec<&Path> = p.ancestors().take_while(|d| !ops::there(d)).collect();
    missing.reverse();
    for d in missing {
        if crate::shell::make_dir(d).is_err() {
            return;
        }
        facts.push(Fact::NewDir(d.to_path_buf()));
    }
}

/// Tests: these folders stand for drives, with this serial number.
#[cfg(test)]
pub static DISKS: Mutex<Vec<(PathBuf, u32)>> = Mutex::new(Vec::new());

/// The drive of `p`, for [`disks`].
fn drive(p: &Path) -> Option<String> {
    #[cfg(test)]
    if let Some(d) = DISKS.lock().unwrap().iter().find(|d| p.starts_with(&d.0)) {
        return Some(d.0.to_string_lossy().into_owned());
    }
    crate::links::key(p).filter(|k| !crate::fsys::is_remote(Path::new(k)))
}

/// What Windows calls the volume on the drive `key`, from when it was formatted.
fn serial(key: &str) -> Option<u32> {
    #[cfg(test)]
    if let Some(d) = DISKS.lock().unwrap().iter().find(|d| d.0 == Path::new(key)) {
        return Some(d.1);
    }
    let (root, mut n) = (crate::fsys::wide(&format!("{}\\", key.trim_end_matches('\\'))), 0);
    unsafe { GetVolumeInformationW(PCWSTR(root.as_ptr()), None, Some(&mut n), None, None, None) }.is_ok().then_some(n)
}

/// Which disks the facts are about, for sticks take turns under one letter. Servers have none, nor has what
/// is out or silent. On a worker.
fn disks(facts: &[Fact]) -> HashMap<String, u32> {
    let mut ways = Ways::default();
    let mut all = HashMap::new();
    for p in facts.iter().flat_map(both) {
        let Some(k) = drive(p).filter(|k| !all.contains_key(k)) else { continue };
        let n = if ways.blocked(p).is_none() { serial(&k) } else { None };
        all.insert(k, n);
    }
    all.into_iter().filter_map(|(k, n)| Some((k, n?))).collect()
}

/// The paths a fact names.
fn both(f: &Fact) -> impl Iterator<Item = &Path> {
    let from = if let Fact::Moved(p, _) | Fact::Recycled(p, _) = f { Some(&**p) } else { None };
    from.into_iter().chain([at(f)])
}

/// [`reverse`] of what is on the same `disks` as then. On another one the files are others, whatever their
/// names: like what is on a drive that is out, its part stays.
fn reverse_there(owner: HWND, facts: &[Fact], of: &[PathBuf], other: HashMap<String, PathBuf>, then: &HashMap<String, u32>) -> Outcome {
    // (As in `batch::rename_all`.)
    let _away = crate::preview::let_go(facts.iter().filter_map(|f| if let Fact::Moved(a, b) = f { Some(&**b).filter(|_| a.parent() == b.parent()) } else { None }));
    let now = disks(facts);
    let strange = |p: &Path| drive(p).filter(|k| then.get(k).zip(now.get(k)).is_some_and(|(a, b)| a != b));
    let Some(k) = facts.iter().flat_map(both).find_map(strange) else { return reverse(owner, facts, of, other) };
    // (Folders alone are not made or removed for the rest.)
    let stays = |f: &Fact| matches!(f, Fact::NewDir(_) | Fact::DirGone(_)) || both(f).any(|p| strange(p).is_some());
    let (mut kept, here): (Vec<Fact>, Vec<Fact>) = facts.iter().cloned().partition(stays);
    let (r, left, mut why) = reverse(owner, &here, of, other);
    kept.extend(left);
    why.insert(0, format!("v jednotce {} je teď jiný disk", k.trim_end_matches('\\').to_uppercase()));
    (r, kept, why)
}

/// Why `p` cannot be reached now. What is on a drive that is out is not gone: the step stays for one more
/// try (`settle_back`).
fn away(p: &Path, ways: &mut Ways) -> Option<String> {
    ways.blocked(p).map(|c| format!("„{}“: {}", ops::name(p), ops::reason(HRESULT::from_win32(c))))
}

/// A rename taken back in its place; never over another item.
fn rename_back(owner: HWND, now: &Path, was: &Path, out: &mut Report, kept: &mut Vec<Fact>, why: &mut Vec<String>) {
    let fact = Fact::Moved(was.to_path_buf(), now.to_path_buf());
    if !ops::there(now) {
        let away = away(now, &mut Ways::default());
        kept.extend(away.is_some().then_some(fact));
        why.push(away.unwrap_or_else(|| format!("„{}“ tu už není", ops::name(now))));
        return;
    }
    let r = crate::shell::rename_now(owner, now, was.file_name().unwrap_or_default());
    if r.facts.is_empty() {
        kept.push(fact);
        why.extend(r.failed.first().map(|f| format!("„{}“: {}", ops::name(now), ops::reason(HRESULT(f.hr)))));
    }
    out.cancelled |= r.cancelled;
    out.facts.extend(r.facts);
}

/// A batch rename in which items swapped names, `run` last step first. All or nothing, as it was
/// made: a step on its own would leave an item under its temporary name.
fn swap_back(owner: HWND, run: &[&Fact], out: &mut Report, kept: &mut Vec<Fact>, why: &mut Vec<String>) {
    let mut ways = Ways::default();
    if let Some(text) = run.iter().find_map(|f| if let Fact::Moved(_, now) = f { away(now, &mut ways).filter(|_| !ops::there(now)) } else { None }) {
        kept.extend(run.iter().map(|f| (*f).clone()));
        return why.push(text);
    }
    let mut steps: Vec<(PathBuf, PathBuf)> = Vec::new();
    for f in run {
        let Fact::Moved(was, now) = f else { continue };
        if ops::there(now) || steps.iter().any(|s| s.1 == *now) {
            steps.push((now.clone(), was.clone()));
        } else if !crate::batch::is_aside(now) {
            why.push(format!("„{}“ tu už není", ops::name(now)));
        }
    }
    let r = crate::batch::rename_all(owner, &steps);
    kept.extend(steps.iter().filter(|(now, was)| !r.facts.contains(&Fact::Moved(now.clone(), was.clone()))).map(|(now, was)| Fact::Moved(was.clone(), now.clone())));
    why.extend(r.failed.first().map(|f| format!("„{}“: {}", ops::name(&f.src), ops::reason(HRESULT(f.hr)))));
    why.extend(crate::batch::left_aside(&steps));
    out.facts.extend(r.facts);
}

/// Whether the deleted item `bin` is there, and is what was at `was`. (Its note may be damaged or lost.)
fn is_ours(bin: &Path, was: &Path) -> bool {
    ops::there(bin) && info_record(bin).is_none_or(|(p, _)| ops::same(&crate::shell::long_form(&p), was))
}

/// For `ops::run_exchange`: brings the other version of a file out of the bin, one of `rest`. It waits beside the
/// file until that has gone; when that stays, it goes back.
fn bring_back(rest: &[&Fact], other: &HashMap<String, PathBuf>, came: &Came, late: &Late) -> impl Fn(&Path) -> Result<ops::End, (PathBuf, HRESULT)> + 'static {
    let of = |f: &&Fact| if let Fact::Recycled(was, bin) = f { Some((ops::key(other.get(&ops::key(bin))?), (bin.clone(), was.clone()))) } else { None };
    let old: HashMap<String, (PathBuf, PathBuf)> = rest.iter().filter_map(of).collect();
    let (came, late) = (came.clone(), late.clone());
    // At once: a listing meanwhile would find the old one out of the bin by itself (`trace`).
    let tags = |a: &Path, b: &Path| if crate::tags::mask(a) != 0 { crate::tags::moved(&[(a.to_path_buf(), b.to_path_buf())]) };
    move |p| {
        let Some((bin, was)) = old.get(&ops::key(p)).cloned() else { return Ok(Box::new(|_| 0)) };
        // (Another try: it may wait there from the one before.)
        let had = came.borrow().get(&ops::key(&bin)).map(|b| b.to.clone());
        if !had.as_ref().map_or_else(|| is_ours(&bin, &was), |to| ops::there(to)) {
            late.borrow_mut().insert(ops::key(p));
            return Err((bin, HRESULT(ops::IGNORED)));
        }
        let size = std::fs::symlink_metadata(&bin).map_or(0, |m| m.len());
        let (dir, name) = (was.parent().unwrap_or(&was).to_path_buf(), ops::name(&was));
        let waits = had.clone().unwrap_or_else(|| crate::shell::aside(&dir, &name));
        if had.is_none() {
            rename_bin(&bin, &waits).map_err(|hr| (bin.clone(), hr))?;
            tags(&bin, &waits);
        }
        let (p, came) = (p.to_path_buf(), came.clone());
        Ok(Box::new(move |its| {
            // (Gone, and nobody knows where: then the old one is all there is.)
            let its = its.or_else(|| (!ops::there(&p) && ops::there(&dir)).then_some(&*p));
            let mut stuck = None;
            let Some(its) = its else {
                if crate::compare::patiently(|| rename_bin(&waits, &bin).map_err(|hr| stuck = Some(hr)).is_ok()) {
                    tags(&waits, &bin);
                    came.borrow_mut().remove(&ops::key(&bin));
                } else {
                    // (Its note stays, another try may bring it back there.)
                    came.borrow_mut().insert(ops::key(&bin), Back { to: waits, its: None, stuck });
                }
                return 0;
            };
            tags(&p, its);
            let mut to = waits.clone();
            // Its name, or the next free one. (In the worst case it keeps the one it has.)
            crate::compare::patiently(|| {
                let new = crate::shell::rename_raw(&waits, &was).map(|_| was.clone()).or_else(|_| crate::shell::settle(&waits, &dir, &name));
                stuck = new.map(|new| to = new).err().map(|e| HRESULT::from_win32(e.raw_os_error().unwrap_or(0) as u32));
                stuck.is_none()
            });
            tags(&waits, &to);
            drop_record(&bin);
            came.borrow_mut().insert(ops::key(&bin), Back { to, its: Some(its.to_path_buf()), stuck });
            size
        }))
    }
}

/// `to_bin`: these came out of the bin and are the only ones there are, or have another version there, which
/// is among those facts that are still to come, or turns out to be gone. `came`: what is back already.
fn run_back(owner: HWND, run: &[&Fact], to_bin: Option<(&[&Fact], &Late)>, came: &Came, out: &mut Report, kept: &mut Vec<Fact>, why: &mut Vec<String>) {
    let mut asked: Vec<(&Fact, Item)> = Vec::new();
    let mut gone: Vec<&Path> = Vec::new();
    let (mut items, mut back) = (Vec::new(), Vec::new());
    let mut ways = Ways::default();
    let mut blocked = None;
    // What could not be taken away again keeps its place: what it had replaced waits with it.
    let stay: HashSet<String> = kept.iter().filter(|f| !matches!(f, Fact::Recycled(..))).map(|f| ops::key(at(f))).collect();
    for f in run {
        let item = match f {
            Fact::Moved(_, p) if to_bin.is_some() => Item::new(p),
            Fact::Moved(a, b) => Item::onto(b, a),
            Fact::Created(p) => Item::new(p),
            Fact::Recycled(a, bin) => Item::onto(bin, a),
            _ => continue,
        };
        if let Some(b) = came.borrow().get(&ops::key(&item.src)) {
            // (The new one may be gone from the bin by now.)
            if let Some(its) = &b.its {
                out.other.insert(ops::key(&item.src), its.clone());
            }
            back.push(Fact::Moved(item.src.clone(), b.to.clone()));
            // What is left of its way back is one renaming.
            if let (Fact::Recycled(was, _), true) = (f, b.stuck.is_some()) {
                kept.push(Fact::Moved(was.clone(), b.to.clone()));
            }
            asked.push((f, item));
            continue;
        }
        if matches!(f, Fact::Recycled(_, bin) if out.other.get(&ops::key(bin)).is_some_and(|o| stay.contains(&ops::key(o)))) {
            kept.push((*f).clone());
            continue;
        }
        let ours = match f {
            Fact::Recycled(a, bin) => is_ours(bin, a),
            _ => ops::there(&item.src),
        };
        if ours {
            // The folder it came from may have been deleted since.
            if let Some(d) = &item.dir {
                make_dirs(d, &mut out.facts);
            }
            items.push(item.clone());
            asked.push((f, item));
        } else if let Some(text) = away(&item.src, &mut ways) {
            kept.push((*f).clone());
            blocked.get_or_insert(text);
        } else {
            gone.push(match f {
                Fact::Recycled(a, _) => a,
                Fact::Moved(_, b) => b,
                Fact::Created(p) => p,
                _ => continue,
            });
        }
    }
    why.extend(blocked);
    let from_bin = matches!(run[0], Fact::Recycled(..));
    match &gone[..] {
        [] => {}
        [p] => why.push(format!("„{}“ {}", ops::name(p), if from_bin { "už v koši není" } else { "tu už není" })),
        v => why.push(format!("{} už {}", ops::items(v.len()), if from_bin { "v koši není" } else { "tu není" })),
    }
    if asked.is_empty() {
        return;
    }
    let kind = if matches!(run[0], Fact::Created(_)) { Kind::Recycle } else { Kind::Move };
    let tagged = if from_bin { crate::tags::under(&asked.iter().map(|a| a.1.src.clone()).collect::<Vec<_>>()) } else { Vec::new() };
    let mut r = match to_bin {
        Some((rest, late)) => ops::run_exchange(owner, items, bring_back(rest, &out.other, came, late)),
        None if items.is_empty() => Report::default(),
        None => ops::run_back(owner, kind, items),
    };
    r.facts.extend(back);
    if let left @ [first, ..] = &r.no_bin[..] {
        let what = if left.len() == 1 { format!("„{}“", ops::name(first)) } else { ops::items(left.len()) };
        let stays = if (2..5).contains(&left.len()) { "zůstávají" } else { "zůstává" };
        let dir = first.ancestors().skip(1).find(|d| left.iter().all(|p| p.starts_with(d))).unwrap_or(first);
        why.push(format!("{what} nejde bezpečně dát do koše, {stays} v „{}“", dir.display()));
    }
    // Where the other version is in its place by now (its tags too).
    let changed = |p: &Path| out.other.get(&ops::key(p)).is_some_and(|o| came.borrow().get(&ops::key(o)).is_some_and(|b| b.its.is_some()));
    // Now, before an older version comes back to the same path with tags of its own.
    crate::tags::moved(&r.facts.iter().filter(|f| matches!(f, Fact::Recycled(p, _) if !changed(p))).filter_map(tagged_move).collect::<Vec<_>>());
    crate::tags::gone(&r.nuked.iter().filter(|p| !changed(p)).cloned().collect::<Vec<_>>());
    let mut ways = Ways::default();
    // By their paths: there may be thousands.
    let (mut went, mut failed) = (HashMap::new(), HashMap::new());
    for d in &r.facts {
        match d {
            Fact::Moved(from, to) => went.entry(ops::key(from)).or_insert(Some(to)),
            Fact::Recycled(from, _) => went.entry(ops::key(from)).or_insert(None),
            _ => continue,
        };
    }
    for x in &r.failed {
        failed.entry(ops::key(&x.src)).or_insert(x.hr);
    }
    for (i, (f, item)) in asked.iter().enumerate() {
        match went.get(&ops::key(&item.src)) {
            Some(Some(to)) => {
                if from_bin {
                    drop_record(&item.src);
                    let its = tagged.iter().filter(|t| t.0 == i);
                    crate::tags::came_back(its.map(|(_, tail, mask)| (crate::tags::at(&item.src, tail), crate::tags::at(to, tail), *mask)).collect());
                }
                if let (Some(d), Some(n)) = (&item.dir, &item.name) {
                    if !ops::same(to, &d.join(n)) {
                        let stuck = came.borrow().get(&ops::key(&item.src)).and_then(|b| b.stuck).filter(|_| !ops::there(&d.join(n)));
                        let because = stuck.map_or("to jméno už tu bylo".into(), |hr| format!("přejmenovat ji nešlo: {}", ops::reason(hr)));
                        why.push(format!("„{}“ je teď „{}“, {because}", ops::name(Path::new(n)), ops::name(to)));
                    }
                }
            }
            Some(None) => {}
            None if changed(&item.src) => {}
            None if ways.blocked(&item.src).is_some() || ops::there(&item.src) => {
                kept.push((*f).clone());
                if let Some(&hr) = failed.get(&ops::key(&item.src)) {
                    why.push(format!("„{}“: {}", ops::name(item.name.as_ref().map(Path::new).unwrap_or(&item.src)), ops::reason(HRESULT(hr))));
                }
            }
            None => {}
        }
    }
    if !r.nuked.is_empty() {
        why.push("trvale odstraněno, opakovat to nepůjde".into());
    }
    follow(&mut out.other, &r.facts);
    out.nuked.extend(r.nuked);
    out.cancelled |= r.cancelled;
    out.facts.extend(r.facts);
}

/// An item of the bin (`X:\$Recycle.Bin\<user>\$R…`), by the path alone.
pub fn deleted(p: &Path) -> bool {
    crate::tags::bin_item(p).is_some_and(|i| i == p)
}

/// The name it had before it was deleted. None: no deleted item, or not in the bin any more.
pub fn name_before(p: &Path) -> Option<std::ffi::OsString> {
    Some(info_record(p).filter(|_| deleted(p))?.0.file_name()?.to_os_string())
}

/// `f` moves deleted items elsewhere as an operation of fm's: they have exactly the tags they waited
/// with, and nothing is left behind.
pub fn from_bin(items: &[Item], f: impl FnOnce() -> Report) -> Report {
    let (items, to): (Vec<PathBuf>, Vec<PathBuf>) = items.iter().filter(|i| deleted(&i.src)).filter_map(|i| Some((i.src.clone(), i.target(Kind::Move)?))).unzip();
    if items.is_empty() {
        return f();
    }
    let tagged: Vec<(PathBuf, u8)> = crate::tags::under(&items).into_iter().map(|(i, tail, mask)| (crate::tags::at(&items[i], &tail), mask)).collect();
    let r = f();
    let mut back = Vec::new();
    for (a, b) in r.facts.iter().filter_map(|f| if let Fact::Moved(a, b) = f { Some((a, b)) } else { None }) {
        // One without tags must not get those of a file it replaces.
        back.push((a.clone(), b.clone(), 0));
        back.extend(tagged.iter().filter_map(|(p, mask)| Some((p.clone(), crate::tags::at(b, p.strip_prefix(a).ok()?), *mask))));
    }
    // A folder that joined another gives it its tags.
    for a in r.facts.iter().filter_map(|f| if let Fact::DirGone(a) = f { Some(a) } else { None }) {
        let Some((_, mask)) = tagged.iter().find(|t| t.0 == *a) else { continue };
        let Some(b) = items.iter().zip(&to).find_map(|(bin, to)| Some(crate::tags::at(to, a.strip_prefix(bin).ok()?))) else { continue };
        let both = mask | crate::tags::mask(&b);
        back.push((a.clone(), b, both));
    }
    crate::tags::came_back(back);
    items.iter().for_each(|bin| drop_record(bin));
    r
}

/// The bin's note about an item (`$I…`) once the item itself is out: nothing else removes it.
fn drop_record(bin: &Path) {
    let name = ops::name(bin);
    if let (Some(rest), false, true) = (name.strip_prefix("$R"), ops::there(bin), crate::tags::real_bin(bin)) {
        let _ = std::fs::remove_file(bin.with_file_name(format!("$I{rest}")));
    }
}

/// Takes a deleted item out of the bin, or back into it, by renaming. What Windows puts into the bin loses the
/// rights its folder gave it and gets those of the bin, and a mere renaming leaves it with them: nobody else
/// could open a file of a shared folder any more. So it gets those of the folder it comes to, as from the
/// shell's engine. Its own stay.
fn rename_bin(from: &Path, to: &Path) -> Result<(), HRESULT> {
    crate::shell::rename_raw(from, to)?;
    // (Of a link Windows would change the file it leads to.)
    let e = if to.is_symlink() { 0 } else { unsafe { inherit(to) } };
    if e != 0 {
        crate::prefs::log(&format!("rights of a file from the bin: error {e}"));
    }
    Ok(())
}

windows_core::link!("advapi32.dll" "system" fn GetNamedSecurityInfoW(name: windows::core::PCWSTR, kind: i32, what: u32, owner: *mut PSID, group: *mut PSID, dacl: *mut *mut ACL, sacl: *mut *mut ACL, sd: *mut PSECURITY_DESCRIPTOR) -> u32);
windows_core::link!("advapi32.dll" "system" fn SetNamedSecurityInfoW(name: windows::core::PCWSTR, kind: i32, what: u32, owner: PSID, group: PSID, dacl: *const ACL, sacl: *const ACL) -> u32);

/// Windows works out anew what `p` inherits. Not for one that inherits nothing.
unsafe fn inherit(p: &Path) -> u32 {
    use std::ptr::null_mut;
    const FILE_OBJECT: i32 = 1;
    let (w, mut acl, mut sd) = (crate::fsys::wide_path(p), null_mut(), PSECURITY_DESCRIPTOR::default());
    let w = windows::core::PCWSTR(w.as_ptr());
    let (mut control, mut revision) = (0, 0);
    unsafe {
        let mut e = GetNamedSecurityInfoW(w, FILE_OBJECT, DACL_SECURITY_INFORMATION.0, null_mut(), null_mut(), &mut acl, null_mut(), &mut sd);
        // (No list at all: a disk without rights.)
        if e == 0 && !acl.is_null() && GetSecurityDescriptorControl(sd, &mut control, &mut revision).is_ok() && control & SE_DACL_PROTECTED.0 == 0 {
            e = SetNamedSecurityInfoW(w, FILE_OBJECT, (DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION).0, PSID::default(), PSID::default(), acl, std::ptr::null());
        }
        LocalFree(Some(HLOCAL(sd.0)));
        e
    }
}

/// A deleted item is back where it was at once, never over another one. Its tags have not left yet.
pub fn put_back(bin: &Path, was: &Path) -> bool {
    let back = rename_bin(bin, was).is_ok();
    drop_record(bin);
    back
}

/// `f` lets Windows take deleted items (`$R…`) out of the bin, to where they were or into `dir`:
/// their tags go with them, whatever Windows does about a taken name, and nothing is left behind.
pub fn out_of_bin<R>(items: &[PathBuf], dir: Option<&Path>, f: impl FnOnce() -> R) -> R {
    struct Out {
        bin: PathBuf,
        id: Id,
        mask: u8,
        to: PathBuf,
        /// What was there before.
        taken: Option<Id>,
    }
    let mut tagged = crate::tags::under(items);
    // One without tags must not get those of a file it replaces.
    tagged.extend((0..items.len()).filter(|i| !tagged.iter().any(|t| t.0 == *i && t.1.as_os_str().is_empty())).map(|i| (i, PathBuf::new(), 0)).collect::<Vec<_>>());
    let out = |(i, tail, mask): (usize, PathBuf, u8)| {
        let was = crate::shell::long_form(&info_record(&items[i])?.0);
        let to = crate::tags::at(&dir.map_or(Some(was.clone()), |d| Some(d.join(was.file_name()?)))?, &tail);
        let bin = crate::tags::at(&items[i], &tail);
        Some(Out { id: Id::of(&bin)?, taken: Id::of(&to), bin, mask, to })
    };
    let outs: Vec<Out> = tagged.into_iter().filter_map(out).collect();
    let mut before = HashMap::new();
    for d in outs.iter().filter(|o| o.taken.is_some()).filter_map(|o| o.to.parent()) {
        before.entry(d.to_path_buf()).or_insert_with(|| crate::shell::names(d));
    }
    let r = f();
    items.iter().for_each(|bin| drop_record(bin));
    let back = outs.into_iter().filter(|o| !ops::there(&o.bin)).filter_map(|o| {
        let on = o.bin.ancestors().find(|d| ops::there(d))?;
        if let Ok(Some(to)) = o.id.find(&o.to, on) {
            return Some((o.bin, to, o.mask));
        }
        // A folder was merged into the one there. On another disk the item is a new file, under
        // its name or under another one if that was taken.
        if o.taken.is_some() && o.to.is_dir() {
            let mask = o.mask | crate::tags::mask(&o.to);
            return Some((o.bin, o.to, mask));
        }
        let now = Id::of(&o.to);
        if now.is_some() && now != o.taken {
            return Some((o.bin, o.to, o.mask));
        }
        let dir = o.to.parent()?;
        let names = before.get(dir)?;
        let new = |p: &PathBuf| !names.contains(&ops::name(p).to_lowercase()) && Id::of(p).is_some_and(|i| i.looks_like(&o.id));
        let to = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(new)?;
        Some((o.bin, to, o.mask))
    });
    let back: Vec<(PathBuf, PathBuf, u8)> = back.collect();
    crate::shelf::news(crate::shelf::News::Restored(back.iter().map(|b| (b.0.clone(), b.1.clone())).collect()));
    crate::tags::came_back(back);
    r
}

/// The bin keeps each item as `$R…` next to a `$I…` record: version, size, deletion time,
/// then the original path (version 2: length-prefixed; version 1: fixed 260 chars).
pub fn info_record(r_path: &Path) -> Option<(PathBuf, u64)> {
    let name = r_path.file_name()?.to_string_lossy().into_owned();
    let rest = name.strip_prefix("$R")?;
    let data = std::fs::read(r_path.with_file_name(format!("$I{rest}"))).ok()?;
    parse_info(&data)
}

fn parse_info(d: &[u8]) -> Option<(PathBuf, u64)> {
    let u64_at = |o: usize| d.get(o..o + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
    let version = u64_at(0)?;
    let when = u64_at(16)?;
    let units: Vec<u16> = match version {
        2 => {
            let len = u32::from_le_bytes(d.get(24..28)?.try_into().ok()?) as usize;
            d.get(28..28 + len * 2)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
        }
        1 => d.get(24..24 + 520)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect(),
        _ => return None,
    };
    let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
    Some((PathBuf::from(<std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&units[..end])), when))
}

/// What tests have put into the user's bin (`$R…`).
#[cfg(test)]
pub static BINNED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Tests leave nothing in the user's bin: what came from `root` is removed from it. The bin itself is not
/// listed, the rest in it is the user's.
#[cfg(test)]
pub fn empty_bin_of(root: &Path) {
    BINNED.lock().unwrap().retain(|item| {
        let ours = info_record(item).is_some_and(|(p, _)| crate::shell::long_form(&p).starts_with(root));
        if ours {
            let _ = if item.is_dir() { std::fs::remove_dir_all(item) } else { std::fs::remove_file(item) };
            let _ = std::fs::remove_file(item.with_file_name(ops::name(item).replacen("$R", "$I", 1)));
        }
        !ours
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record_v2(path: &str, when: u64) -> Vec<u8> {
        let units: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut d = Vec::new();
        d.extend(2u64.to_le_bytes());
        d.extend(1234u64.to_le_bytes());
        d.extend(when.to_le_bytes());
        d.extend((units.len() as u32).to_le_bytes());
        for u in units {
            d.extend(u.to_le_bytes());
        }
        d
    }

    /// The column of a place does not keep what fm removed while a folder was open beside it.
    #[test]
    fn a_place_beside_an_open_folder_is_up_to_date_on_the_way_back() {
        use crate::app::{Loc, View};
        let d = std::env::temp_dir().join(format!("fm-undo-leftplace-{}", std::process::id()));
        std::fs::create_dir_all(d.join("a")).unwrap();
        for (n, len) in [(r"a\in.bin", 5000), ("smazat.txt", 3000), ("c.bin", 1000)] {
            std::fs::write(d.join(n), vec![1; len]).unwrap();
        }
        let hit = |n: &str| crate::fsys::Entry { is_dir: n == "a", full: Some(d.join(n)), ..crate::app::tests::test_entry(n) };
        for loc in [Loc::Usage { dir: d.clone(), files: false }, Loc::Search { text: "smazat".into(), scope: Some(d.clone()) }] {
            std::fs::write(d.join("smazat.txt"), vec![1; 3000]).unwrap();
            let mut app = App::new(loc.clone());
            app.offscreen = true;
            app.tab_mut().view = View::Columns;
            app.reload(None);
            let search = matches!(loc, Loc::Search { .. });
            if search {
                assert_eq!(app.tab().entries.iter().map(|e| &*e.name).collect::<Vec<_>>(), ["smazat.txt"]);
                app.tab_mut().entries.push(hit("a"));
                app.tab_mut().sel = crate::sel::Selection::new(2);
            }
            let a = app.tab().entries.iter().position(|e| e.name == "a").unwrap();
            app.tab_mut().sel.select_only(a);
            crate::views::sync_columns(&mut app);
            assert!(crate::views::column_right(&mut app, true));
            std::fs::remove_file(d.join("smazat.txt")).unwrap();
            crate::usage::changed(&Report { nuked: vec![d.join("smazat.txt")], ..Default::default() });
            refresh(&mut app);
            assert_eq!((app.tab().loc.clone(), app.tab().entries.len()), (Loc::Folder(d.join("a")), 1));
            assert!(crate::views::column_left(&mut app));
            assert_eq!(app.tab().loc, loc);
            assert!(app.tab().entries.iter().all(|e| e.name != "smazat.txt") && (search || app.tab().entries.len() == 2), "{loc:?}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Its window closed meanwhile: the one that has the operation now says what did not go back.
    #[test]
    fn how_an_undo_ended_is_said_in_a_window_that_is_left() {
        let mut app = Box::new(App::new(crate::app::Loc::Computer));
        app.offscreen = true;
        crate::win::stand_in(&mut app);
        let fact = Fact::Moved("E:\\a.txt".into(), "D:\\a.txt".into());
        let step = Step { what: "přesun 2 položek".into(), facts: vec![fact.clone(), Fact::Moved("E:\\b.txt".into(), "D:\\b.txt".into())], ..Default::default() };
        let done = |owner: isize, kept: Vec<Fact>| {
            let op = progress::begin(app.hwnd, step.what.clone(), Some(true), Plan::default());
            let why = kept.iter().map(|_| "„a.txt“: soubor se používá".to_string()).collect();
            let report = Report { facts: vec![Fact::Moved("D:\\b.txt".into(), "E:\\b.txt".into())], ..Default::default() };
            finish(Done { owner, op, goal: Goal::Back(true, step.clone()), report, facts: Vec::new(), disks: HashMap::new(), kept, why, after: Box::new(|_, _| {}) }, None);
            app_note(app.hwnd)
        };
        let closed = 1;
        assert_eq!(done(closed, vec![fact]), Some(("Vráceno jen zčásti: přesun 2 položek („a.txt“: soubor se používá)".into(), true)));
        assert_eq!(done(closed, vec![]), Some(("Vráceno: přesun 2 položek".into(), false)));
        assert_eq!(done(app.hwnd.0 as isize, vec![]), Some(("Vráceno: přesun 2 položek".into(), false)));
    }

    /// A folder of a test's own, and what of it is in the bin.
    struct Own(PathBuf);
    impl Drop for Own {
        fn drop(&mut self) {
            empty_bin_of(&self.0);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The disk was busy when Ctrl+Z asked whether the old version is still in the bin, and answers now.
    #[test]
    fn a_new_version_stays_when_the_old_one_is_gone_from_the_bin_of_a_busy_disk() {
        let _ = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
        let d = std::env::temp_dir().join(format!("fm-undo-busy-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let d = Own(crate::shell::long_form(&d));
        let p = d.0.join("a.txt");
        for emptied in [false, true] {
            std::fs::write(&p, "stará").unwrap();
            let mut r = ops::run_binned(HWND::default(), vec![Item::new(&p)]);
            let [Fact::Recycled(_, bin)] = &r.facts[..] else { panic!("{r:?}") };
            r.pair(&p, &bin.clone());
            let mut facts = r.facts;
            std::fs::write(&p, "nová").unwrap();
            facts.push(Fact::Created(p.clone()));
            if emptied {
                empty_bin_of(&d.0);
            }
            crate::fsys::HANGS.set(1);
            let (r, kept, why) = reverse(HWND::default(), &facts, &[], r.other);
            assert_eq!(crate::fsys::HANGS.get(), 0);
            let (text, gone) = if emptied { ("nová", vec!["1 položka zůstává, druhá verze už v koši není".to_string()]) } else { ("stará", vec![]) };
            assert_eq!((std::fs::read_to_string(&p).unwrap_or_default().as_str(), &why, kept.len()), (text, &gone, 0), "{r:?}");
        }
    }

    /// Neither version of a file is there: the old one did not come, nor could the new one be put back. The two
    /// are in different steps then and still know each other, wherever they go.
    #[test]
    fn versions_in_two_steps_belong_together() {
        let _ = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
        let d = std::env::temp_dir().join(format!("fm-undo-split-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let d = Own(crate::shell::long_form(&d));
        let p = d.0.join("a.txt");
        let bin = |text: &str| {
            std::fs::write(&p, text).unwrap();
            ops::run_binned(HWND::default(), vec![Item::new(&p)]).facts.remove(0)
        };
        let is = || std::fs::read_to_string(&p).unwrap_or_default();
        for emptied in [false, true] {
            let (old, new) = (bin("stará"), bin("nová"));
            let mut both = Report::default();
            both.pair(at(&old), at(&new));
            let step = |f: Fact| Step { id: number(), what: "kopírování".into(), facts: vec![f], other: both.other.clone(), ..Default::default() };
            let undone = step(new);
            S.set(Stacks { undo: vec![Step { id: undone.id, ..step(old) }], redo: vec![undone] });
            let mut app = App::new(crate::app::Loc::Computer);
            app.offscreen = true;
            undo(&mut app);
            assert_eq!(is(), "stará");
            if emptied {
                empty_bin_of(&d.0);
                redo(&mut app);
                assert_eq!(is(), "stará");
                assert_eq!(app.status_note.take().unwrap().text, "Zopakovat se nepodařilo: kopírování (1 položka zůstává, druhá verze už v koši není)");
                continue;
            }
            for _ in 0..2 {
                redo(&mut app);
                redo(&mut app);
                assert_eq!(is(), "nová");
                undo(&mut app);
                undo(&mut app);
                assert_eq!(is(), "stará");
            }
        }
    }

    fn app_note(h: HWND) -> Option<(String, bool)> {
        window(h.0 as isize)?.status_note.take().map(|n| (n.text, n.bad))
    }

    #[test]
    fn parses_bin_records() {
        let (p, w) = parse_info(&record_v2(r"C:\Users\x\Žluťoučký kůň.txt", 99)).unwrap();
        assert_eq!(p, PathBuf::from(r"C:\Users\x\Žluťoučký kůň.txt"));
        assert_eq!(w, 99);
        let mut v1 = vec![0u8; 24 + 520];
        v1[0] = 1;
        v1[16] = 7;
        for (i, u) in r"D:\a.txt".encode_utf16().enumerate() {
            v1[24 + i * 2..26 + i * 2].copy_from_slice(&u.to_le_bytes());
        }
        assert_eq!(parse_info(&v1).unwrap(), (PathBuf::from(r"D:\a.txt"), 7));
        assert!(parse_info(&[1, 2, 3]).is_none());
        let mut bad = record_v2("C:\\x", 1);
        bad[24] = 0xFF; // length past the end
        assert!(parse_info(&bad).is_none());
    }
}
