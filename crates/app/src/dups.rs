//! "Najít duplicity": files with the same content in a folder or on a drive, in groups. A worker
//! walks the folders, puts files of one size side by side, tells most of them apart by a few pieces
//! of each, and compares the rest byte by byte. Nothing is chosen by itself: the user ticks what is
//! to go, one copy of each always stays unticked, and [`discard`] is the only door out, into the Bin.
use crate::app::{App, Loc, Tab};
use crate::bg::Reply;
use crate::content::{self, Facts, Opened, Refused, Sample, Verdict};
use crate::follow::Ways;
use crate::fsys::{self, Entry, SortKey};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::groups::Given;
use crate::overlay::LINK;
use crate::progress;
use crate::search::thousands;
use crate::shell::ops::{self, Fact, Item, Report};
use crate::shell::{append, sep, track};
use crate::theme::{Color, Theme};
use crate::usage::under;
use fm_index::CancelToken;
use fm_index::win::walker::skip_context;
use std::cell::{OnceCell, RefCell};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_TIMEOUT, HWND, POINT};
use windows::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_MODE, FILE_SHARE_READ};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SetMenuDefaultItem};
use windows::core::HRESULT;

/// On a whole drive only files from this size on: the small ones are many and free little.
const LEAST: u64 = 1 << 20;

// ---- what was found ----------------------------------------------------------------------------------

/// A file that has the content of the others in its class.
#[derive(Clone, Debug)]
pub struct Twin {
    /// With its full path.
    e: Entry,
    /// From when it was compared.
    facts: Facts,
    /// Not there any more. It is kept in mind, for Ctrl+Z may bring it back.
    gone: bool,
}

impl Twin {
    fn path(&self) -> &Path {
        self.e.full.as_deref().unwrap_or(Path::new(""))
    }
}

/// Files that all had the same content, the one suggested to be kept first.
#[derive(Clone, Debug)]
pub struct Class {
    files: Vec<Twin>,
    /// Why the first one.
    why: &'static str,
}

impl Class {
    fn there(&self) -> impl Iterator<Item = &Twin> {
        self.files.iter().filter(|f| !f.gone)
    }

    /// There are still two of it.
    fn shows(&self) -> bool {
        self.there().nth(1).is_some()
    }

    fn size(&self) -> u64 {
        self.files.first().map_or(0, |f| f.facts.size)
    }

    /// What goes free when only one copy stays.
    fn saving(&self) -> u64 {
        self.size() * (self.there().count() as u64).saturating_sub(1)
    }

    /// The suggested copy to the front, the others by their paths.
    fn arrange(&mut self, downloads: &[PathBuf]) {
        self.files.sort_by(|a, b| fsys::name_cmp(&a.path().to_string_lossy(), &b.path().to_string_lossy()));
        let there: Vec<usize> = (0..self.files.len()).filter(|&i| !self.files[i].gone).collect();
        if there.is_empty() {
            return;
        }
        let (keep, why) = suggest(&there.iter().map(|&i| (self.files[i].path(), self.files[i].e.modified)).collect::<Vec<_>>(), downloads);
        self.files[..=there[keep]].rotate_right(1);
        self.why = why;
    }
}

/// The classes of `found`, the biggest saving first.
fn classes(found: Vec<Vec<Twin>>, downloads: &[PathBuf]) -> Vec<Class> {
    let mut v: Vec<Class> = found.into_iter().map(|files| Class { files, why: "" }).filter(Class::shows).collect();
    v.iter_mut().for_each(|c| c.arrange(downloads));
    v.sort_by(|a, b| b.saving().cmp(&a.saving()).then_with(|| a.files[0].path().cmp(b.files[0].path())));
    v
}

/// Which of the copies (path, last write) to keep, and why. Each rule leaves out some of them where it
/// can. The first one that did says why: it had all of them before it, so what it says is true.
fn suggest(files: &[(&Path, u64)], downloads: &[PathBuf]) -> (usize, &'static str) {
    let mut left: Vec<usize> = (0..files.len()).collect();
    let mut why = None;
    let mut rule = |text: &'static str, keeps: &dyn Fn(usize) -> bool| {
        let stay: Vec<usize> = left.iter().copied().filter(|&i| keeps(i)).collect();
        if !stay.is_empty() && stay.len() < left.len() {
            why.get_or_insert(text);
            left = stay;
        }
        left.clone()
    };
    rule("Ponechat: není ve Stažených", &|i| !downloads.iter().any(|d| under(files[i].0, d)));
    let left = rule("Ponechat: původní název", &|i| !named_as_copy(files[i].0));
    let oldest = left.iter().map(|&i| files[i].1).min();
    let mut left = rule("Ponechat: nejstarší", &|i| Some(files[i].1) == oldest);
    left.sort_by_key(|&i| (files[i].0.as_os_str().len(), files[i].0));
    (left[0], why.unwrap_or("Ponechat"))
}

/// Named as Windows and browsers name a copy: "a - kopie.txt", "a – kopie (2).txt", "a (1).txt",
/// "a - Copy.txt".
fn named_as_copy(p: &Path) -> bool {
    let stem = p.file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
    let number = stem.strip_suffix(')').and_then(|s| s.rsplit_once(" (")).is_some_and(|(s, n)| !s.is_empty() && (1..=3).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()));
    number || [" - kopie", " – kopie", " - copy", " – copy"].iter().any(|x| stem.ends_with(x))
}

// ---- the ticks ---------------------------------------------------------------------------------------

/// Ticks or unticks files of one class, and is the only thing that does: one copy that is there always
/// stays unticked, so the last ones asked for may be refused. False when one was.
fn set_ticks(class: &Class, ticks: &mut HashSet<PathBuf>, wanted: &dyn Fn(&Twin) -> bool, on: bool) -> bool {
    let mut free = class.there().filter(|f| !ticks.contains(f.path())).count();
    let mut all = true;
    // Backwards: what is suggested to be kept is the first one.
    for f in class.files.iter().rev().filter(|f| !f.gone && wanted(f)) {
        if !on {
            ticks.remove(f.path());
        } else if !ticks.contains(f.path()) {
            if free > 1 {
                ticks.insert(f.path().to_path_buf());
                free -= 1;
            } else {
                all = false;
            }
        }
    }
    all
}

/// After something of the class has disappeared: a copy may be the last one by now.
fn keep_one(class: &Class, ticks: &mut HashSet<PathBuf>) {
    for f in class.files.iter().filter(|f| f.gone) {
        ticks.remove(f.path());
    }
    if class.there().all(|f| ticks.contains(f.path()))
        && let Some(f) = class.there().next()
    {
        ticks.remove(f.path());
    }
}

// ---- the only door out -------------------------------------------------------------------------------

/// What is to go of one class, and its copies that are not ticked: one of them has to be there for it.
struct Part {
    go: Vec<Twin>,
    keep: Vec<Twin>,
}

fn parts<'a>(classes: impl IntoIterator<Item = &'a Class>, ticks: &HashSet<PathBuf>) -> Vec<Part> {
    let part = |c: &Class| {
        let (go, keep) = c.there().cloned().partition(|f| ticks.contains(f.path()));
        Part { go, keep }
    };
    classes.into_iter().map(part).filter(|p| !p.go.is_empty()).collect()
}

/// Opens a file of the list again, if it is still the one that was compared. `share` holds for others
/// as long as it stays open. A disk that is only busy is waited for, each as long as `left` says. An error:
/// it is not to be had, with a code of Windows when that is because its disk does not answer (or after a
/// cancel) or is out.
fn again(f: &Twin, share: FILE_SHARE_MODE, left: &mut HashMap<Option<String>, Duration>) -> Result<Opened, Option<u32>> {
    let left = left.entry(crate::links::key(f.path())).or_insert_with(ops::patience);
    let silent = Err(Some(ERROR_TIMEOUT.0));
    let o = loop {
        if !ops::answers(f.path(), left) {
            return silent;
        }
        match content::open_sharing(f.path(), share) {
            // (Not for ever, should Windows itself say so each time.)
            Err(Refused::Failed(e)) if ops::is_silent(&e) && !left.is_zero() => *left = left.saturating_sub(Duration::from_millis(100)),
            Err(Refused::Failed(e)) if ops::is_silent(&e) => return silent,
            o => break o.map_err(|_| fsys::Ways::default().blocked(f.path()))?,
        }
    };
    let mut now = o.facts.clone();
    // Where it was not known (or is not any more: `back`), the bytes are compared once more.
    now.changed = f.facts.changed.and(now.changed);
    if now == f.facts { Ok(o) } else { Err(None) }
}

/// A file on its way into the Bin and the copy it goes for, both open.
struct Held {
    file: Opened,
    copy: Rc<Opened>,
    /// Their facts prove that they are still the same. Otherwise only their bytes do, read once.
    sure: bool,
    same: OnceCell<bool>,
}

impl Held {
    /// Asked right before `p` goes. Another file may have taken the name since: it would not be the one
    /// that was looked at. That is asked last, for reading takes long.
    fn may_go(&self, p: &Path) -> bool {
        let token = CancelToken::default();
        let read = || content::same_bytes(&self.copy, &self.file, &token, |_| {
            progress::alive();
            if progress::stopped() {
                token.cancel();
            }
        }) == Verdict::Same;
        (self.sure || *self.same.get_or_init(read)) && content::lies_at(&self.file.file, p)
    }
}

/// Moves files into the Bin (on a worker). The list is not believed, whatever it says: a file goes only
/// while a copy that is not to go lies open beside it, both of them as they were when they were
/// compared. All of them stay open until the Bin is done, so nobody can write to a file that goes, nor
/// write to, move or delete the copy it goes for, and neither can fm. What fails here stays and
/// is counted by `told`.
fn to_bin(owner: HWND, parts: &[Part]) -> Report {
    // What an earlier operation has to do with them comes first, and finds nothing held.
    progress::ready(ops::Kind::Recycle, &parts.iter().flat_map(|p| &p.go).map(|f| Item::new(f.path())).collect::<Vec<_>>());
    let _away = crate::preview::let_go(parts.iter().flat_map(|p| &p.go).map(Twin::path));
    let (held, not) = hold(parts);
    // The small ones first: a disk without a Bin is found out by one of them.
    let mut items: Vec<_> = held.iter().map(|(p, h)| (h.file.facts.size, p.clone())).collect();
    items.sort();
    let mut r = ops::only_if(move |p| held.get(p).is_some_and(|h| h.may_go(p)), || ops::run_binned(owner, items.into_iter().map(|i| Item::new(i.1)).collect()));
    r.skipped += not.skipped;
    r.failed.extend(not.failed);
    r.once = true;
    r
}

/// Those that may go, each with its copy, as far as that can be told without reading them, and which
/// may not.
fn hold(parts: &[Part]) -> (HashMap<PathBuf, Held>, Report) {
    let (mut held, mut not, mut left) = (HashMap::new(), Report::default(), HashMap::new());
    let away = |f: &Twin, c: u32| ops::Failed { src: f.path().to_path_buf(), to: None, hr: HRESULT::from_win32(c).0 };
    for p in parts {
        let mut why = None;
        let copy = p.keep.iter().find_map(|f| again(f, FILE_SHARE_READ, &mut left).map(|o| (f, Rc::new(o))).map_err(|c| why = why.or(c)).ok());
        for f in &p.go {
            progress::alive();
            let file = match &copy {
                Some(_) => again(f, FILE_SHARE_READ | FILE_SHARE_DELETE, &mut left),
                None => Err(why),
            };
            // (`run_binned` says so.)
            if progress::stopped() {
                return (held, not);
            }
            match (file, &copy) {
                // Not the same file under another path either.
                (Ok(file), Some((kept, copy))) if file.facts.id.is_none() || (file.facts.volume, file.facts.id) != (copy.facts.volume, copy.facts.id) => {
                    held.insert(f.path().to_path_buf(), Held { file, copy: copy.clone(), sure: kept.facts.sure() && f.facts.sure(), same: OnceCell::new() });
                }
                (Err(Some(c)), _) => not.failed.push(away(f, c)),
                _ => not.skipped += 1,
            }
        }
    }
    (held, not)
}

/// "1 soubor", "2 soubory", "124 souborů".
fn files(n: usize) -> String {
    format!("{} {}", thousands(n), match n {
        1 => "soubor",
        2..=4 => "soubory",
        _ => "souborů",
    })
}

/// Which of the three forms goes with the number.
fn form<'a>(n: usize, forms: [&'a str; 3]) -> &'a str {
    forms[match n {
        1 => 0,
        2..=4 => 1,
        _ => 2,
    }]
}

fn question(parts: &[Part]) -> String {
    let go: Vec<&Twin> = parts.iter().flat_map(|p| &p.go).collect();
    let size = fsys::format_size(go.iter().map(|f| f.facts.size).sum());
    match go[..] {
        [f] => format!("Přesunout do koše soubor „{}“ ({size})? Zůstane od něj aspoň jedna kopie.", f.e.name),
        _ => format!("Přesunout do koše {} ({size})? Od každého zůstane aspoň jedna kopie.", files(go.len())),
    }
}

/// What became of the `asked` files, and whether all went well.
fn told(asked: usize, r: &Report) -> (String, bool) {
    let gone = r.facts.iter().filter(|f| matches!(f, Fact::Recycled(..))).count();
    let (none, lost) = (r.no_bin.len(), r.nuked.len());
    let rest = asked.saturating_sub(gone + none + lost);
    // Of what a cancel did not get to nobody knows more.
    let left = if r.cancelled { rest.min(r.skipped + r.failed.len()) } else { rest };
    let silent = r.failed.iter().filter(|f| f.hr == ERROR_TIMEOUT.to_hresult().0).count().min(left);
    let denied = r.failed.iter().filter(|f| ops::is_denied(f.hr)).count().min(left - silent);
    // The others by their reasons. What is in use or gone is told with those that were changed.
    let mut other: Vec<(String, usize)> = Vec::new();
    for f in r.failed.iter().filter(|f| f.hr != ERROR_TIMEOUT.to_hresult().0 && !ops::is_denied(f.hr) && !ops::is_locked(f.hr) && !ops::is_gone(f.hr)) {
        let why = ops::reason(HRESULT(f.hr));
        match other.iter_mut().find(|o| o.0 == why) {
            Some(o) => o.1 += 1,
            None => other.push((why, 1)),
        }
    }
    let changed = left.saturating_sub(silent + denied + other.iter().map(|o| o.1).sum::<usize>());
    let mut v = vec![match gone {
        0 => "Do koše se nic nepřesunulo.".to_string(),
        n => format!("{} do koše {}{}.", form(n, ["Přesunut", "Přesunuty", "Přesunuto"]), files(n), if r.cancelled { form(n, [", vrátíte ho Ctrl+Z", ", vrátíte je Ctrl+Z", ", vrátíte je Ctrl+Z"]) } else { "" }),
    }];
    if r.cancelled {
        v.insert(0, "Zrušeno.".into());
        if rest > left {
            v.push(format!("{} {} na řadu.", files(rest - left), form(rest - left, ["nepřišel", "nepřišly", "nepřišlo"])));
        }
    }
    if changed > 0 {
        v.push(format!("{} {}.", thousands(changed), form(changed, [
            "zůstal: od hledání se změnil nebo ho používá jiný program",
            "zůstaly: od hledání se změnily nebo je používá jiný program",
            "zůstalo: od hledání se změnily nebo je používá jiný program",
        ])));
    }
    if denied > 0 {
        v.push(format!("{} {}.", thousands(denied), form(denied, [
            "zůstal: chybí k němu oprávnění",
            "zůstaly: chybí k nim oprávnění",
            "zůstalo: chybí k nim oprávnění",
        ])));
    }
    for (why, n) in other {
        v.push(format!("{} {}: {why}.", thousands(n), form(n, ["zůstal", "zůstaly", "zůstalo"])));
    }
    if silent > 0 {
        v.push(format!("{} {}.", thousands(silent), form(silent, [
            "zůstal: jednotka s ním nebo s jeho kopií neodpovídá",
            "zůstaly: jednotka s nimi nebo s jejich kopiemi neodpovídá",
            "zůstalo: jednotka s nimi nebo s jejich kopiemi neodpovídá",
        ])));
    }
    if none > 0 {
        v.push(format!("{} {}.", thousands(none), form(none, [
            "zůstal: v koši pro něj nemusí být místo, nebo na jeho jednotce koš není",
            "zůstaly: v koši pro ně nemusí být místo, nebo na jejich jednotce koš není",
            "zůstalo: v koši pro ně nemusí být místo, nebo na jejich jednotce koš není",
        ])));
    }
    // (It cannot come to that as far as fm can tell, but Windows may do it.)
    if lost > 0 {
        v.push(format!("{} koš hned vyhodil, protože je plný: {} natrvalo.", files(lost), form(lost, ["je smazaný", "jsou smazané", "jsou smazané"])));
    }
    (v.join(" "), rest + none + lost == 0)
}

// ---- the search (on a worker) ------------------------------------------------------------------------

/// How far the search is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum At {
    /// Listing folders.
    #[default]
    Names,
    /// Files whose beginnings were read, of those that have the size of another one.
    Starts { done: usize, of: usize },
    /// Bytes compared, of the files that also begin alike.
    Bytes { done: u64, of: u64 },
}

/// What the worker has so far. The window looks at it and never waits for the worker, which may be
/// stuck in a disk that does not answer.
#[derive(Default)]
struct Sofar {
    at: At,
    /// Files that are only online, and what could not be read.
    online: usize,
    unread: usize,
    /// Files proven to be the same, group by group.
    found: Vec<Vec<Twin>>,
    /// The folder itself did not open (a Windows error).
    error: Option<i32>,
    /// The worker has nothing more to say.
    over: bool,
    /// Counts what it says; for a while it has said nothing.
    steps: u64,
    silent: bool,
    /// The way to the window, which is there once it has looked at the last news.
    way: Option<Reply<()>>,
    /// The search has ended, or was stopped.
    end: Option<Found>,
}

#[derive(Default)]
struct Shared {
    token: CancelToken,
    now: Mutex<Sofar>,
    /// `over`, or the token was cancelled.
    news: Condvar,
    /// Called with each step of the worker, on its thread. When it says so, the worker stands still
    /// until `go`, as on a disk that does not answer.
    #[cfg(test)]
    hook: Mutex<Option<Box<dyn FnMut(&Sofar, &CancelToken) -> bool + Send>>>,
    #[cfg(test)]
    go: std::sync::atomic::AtomicBool,
}

impl Shared {
    fn now(&self) -> MutexGuard<'_, Sofar> {
        self.now.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn stopped(&self) -> bool {
        self.token.is_cancelled()
    }

    fn stop(&self) {
        let _now = self.now();
        self.token.cancel();
        self.news.notify_all();
    }

    /// A drive that does not answer somebody else refuses everything for a while: it is waited for.
    fn wait_for(&self, p: &Path) {
        while fsys::hung(p) && !self.stopped() {
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn say(&self, change: impl FnOnce(&mut Sofar)) {
        let mut n = self.now();
        n.steps += 1;
        change(&mut n);
        drop(n);
        #[cfg(test)]
        if self.hook.lock().unwrap().as_mut().is_some_and(|h| h(&self.now(), &self.token)) {
            while !self.go.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    /// A file that was left out, and why.
    fn refused(&self, why: &Refused) {
        self.say(|n| match why {
            Refused::Online => n.online += 1,
            // It stands for another one, or another name does for it: nothing to free.
            Refused::Link => {}
            Refused::Failed(_) => n.unread += 1,
        });
    }
}

fn search(root: &Path, hidden: bool, s: &Shared) {
    let same_size = walk(root, hidden, s);
    let alike = samples(same_size, s);
    compare(alike, s);
    s.say(|n| n.over = true);
}

/// Windows, programs and their data on any drive, and what is in them: the same files belong there
/// more than once.
fn system(p: &Path) -> bool {
    const TOP: [&str; 5] = ["Windows", "Program Files", "Program Files (x86)", "ProgramData", "$Recycle.Bin"];
    let top = p.ancestors().last().and_then(|root| p.strip_prefix(root).ok()).and_then(|r| r.components().next());
    top.is_some_and(|t| TOP.iter().any(|s| t.as_os_str().eq_ignore_ascii_case(s)))
}

/// The files below `root` that have the size of another one, near ones first.
fn walk(root: &Path, hidden: bool, s: &Shared) -> Vec<Entry> {
    let least = if root.parent().is_none() { LEAST } else { 1 };
    // The folder the user asked for is searched wherever it is; what is skipped in it follows the index.
    let inside = if skip_context(&root.to_string_lossy()).1 { r"AppData\" } else { "" };
    let skipped = |dir: &Path, name: &str| name.eq_ignore_ascii_case("AppData") || skip_context(&format!("{inside}{name}")).0 || system(&dir.join(name));
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut sizes: HashMap<u64, Vec<(usize, Entry)>> = HashMap::new();
    let mut queue = VecDeque::from([root.to_path_buf()]);
    while let Some(dir) = queue.pop_front() {
        if s.stopped() {
            return Vec::new();
        }
        s.say(|_| ());
        if !dirs.is_empty() {
            s.wait_for(&dir);
        }
        let hold = crate::preview::reading([&*dir]);
        let list = fsys::list_dir(&dir, hidden);
        drop(hold);
        let list = match list {
            Ok(v) => v,
            Err(e) if dirs.is_empty() => {
                s.say(|n| n.error = Some(e.raw_os_error().unwrap_or(1)));
                return Vec::new();
            }
            Err(_) => {
                s.say(|n| n.unread += 1);
                continue;
            }
        };
        for e in list {
            if e.attrs & LINK != 0 || (e.is_dir && skipped(&dir, &e.name)) || (!e.is_dir && e.size < least) {
                continue;
            }
            if e.is_placeholder() {
                // (To list a folder would fetch it.)
                s.refused(&Refused::Online);
            } else if e.name.ends_with(['.', ' ']) {
                // Most of Windows would take the name for another one's, also in the middle of a path.
                s.say(|n| n.unread += 1);
            } else if e.is_dir {
                queue.push_back(e.path_in(&dir));
            } else {
                sizes.entry(e.size).or_default().push((dirs.len(), e));
            }
        }
        dirs.push(dir);
    }
    let mut v: Vec<(usize, Entry)> = sizes.into_values().filter(|v| v.len() > 1).flatten().collect();
    v.sort_by_key(|x| x.0);
    v.into_iter().map(|(d, e)| Entry { full: Some(e.path_in(&dirs[d])), ..e }).collect()
}

/// Opens a file of the search, as long as it is what the walk has listed and has one name only: to
/// remove one of several would free nothing.
fn look(e: &Entry) -> Result<Opened, Refused> {
    let o = content::open(e.full.as_deref().unwrap_or(Path::new("")))?;
    match (o.facts.links, o.facts.size == e.size) {
        (2.., _) => Err(Refused::Link),
        (_, true) => Ok(o),
        _ => Err(std::io::ErrorKind::InvalidData.into()).map_err(Refused::Failed),
    }
}

/// Puts together the files that also have the same beginning, middle and end; the biggest possible
/// saving first.
fn samples(files: Vec<Entry>, s: &Shared) -> Vec<Vec<Entry>> {
    let (of, next) = (files.len(), AtomicUsize::new(0));
    s.say(|n| n.at = At::Starts { done: 0, of });
    let alike: Mutex<HashMap<(u64, Sample), Vec<usize>>> = Mutex::default();
    let work = || {
        while let Some((i, e)) = Some(next.fetch_add(1, Ordering::Relaxed)).and_then(|i| Some((i, files.get(i)?))) {
            if s.stopped() {
                return;
            }
            s.wait_for(e.full.as_deref().unwrap_or(Path::new("")));
            let _hold = crate::preview::reading(e.full.as_deref());
            match look(e).and_then(|o| Ok(content::sample(&o)?)) {
                Ok(key) => alike.lock().unwrap().entry((e.size, key)).or_default().push(i),
                Err(why) => s.refused(&why),
            }
            s.say(|n| {
                if let At::Starts { done, .. } = &mut n.at {
                    *done += 1;
                }
            });
        }
    };
    std::thread::scope(|t| (0..of.min(4)).for_each(|_| drop(t.spawn(work))));
    let mut groups: Vec<Vec<usize>> = alike.into_inner().unwrap().into_values().filter(|v| v.len() > 1).collect();
    groups.iter_mut().for_each(|g| g.sort());
    groups.sort_by_key(|g| (Reverse(files[g[0]].size * (g.len() as u64 - 1)), g[0]));
    groups.into_iter().map(|g| g.into_iter().map(|i| files[i].clone()).collect()).collect()
}

/// Compares the files of each group whole.
fn compare(groups: Vec<Vec<Entry>>, s: &Shared) {
    let bytes = |g: &Vec<Entry>| g[0].size * (g.len() as u64 - 1);
    let of = groups.iter().map(bytes).sum();
    let mut before = 0;
    for g in groups {
        if s.stopped() {
            return;
        }
        s.say(|n| n.at = At::Bytes { done: before, of });
        let all = bytes(&g);
        sort_out(g, s, before);
        before += all;
    }
    if !s.stopped() {
        s.say(|n| n.at = At::Bytes { done: of, of });
    }
}

/// The files of a group with one content.
struct Kind {
    /// The first of them, which the next ones are compared with.
    open: Opened,
    files: Vec<Twin>,
    /// Where they are in [`Sofar::found`], once there are two.
    at: Option<usize>,
}

impl Kind {
    /// The first file has changed: those that were compared with it before stay the same as each
    /// other, so the next one takes its place, if there is any.
    fn renew(&mut self, s: &Shared) {
        while !self.files.is_empty() {
            self.files.remove(0);
            s.say(|n| {
                n.unread += 1;
                // (After "Zastavit" the window has them already.)
                if let Some(g) = self.at.and_then(|i| n.found.get_mut(i)) {
                    *g = self.files.clone();
                }
            });
            if let Some(f) = self.files.first()
                && let Ok(o) = look(&f.e)
                && o.facts == f.facts
            {
                self.open = o;
                return;
            }
        }
    }
}

/// Sorts one group by content. When fm itself renames or moves a folder with one of its files, which it
/// cannot while that is open, it begins again after that.
fn sort_out(group: Vec<Entry>, s: &Shared, before: u64) {
    let had = |n: &Sofar| (n.found.len(), n.online, n.unread);
    let (found, online, unread) = had(&s.now());
    while !sorted(group.clone(), s, before) {
        s.say(|n| {
            n.found.truncate(found);
            (n.online, n.unread) = (online, unread);
        });
    }
}

/// Each file is compared with one of every content met so far. False: an operation waits for them.
fn sorted(group: Vec<Entry>, s: &Shared, before: u64) -> bool {
    let hold = crate::preview::reading(group.iter().filter_map(|e| e.full.as_deref()));
    let mut kinds: Vec<Kind> = Vec::new();
    'files: for (n, e) in group.into_iter().enumerate() {
        if hold.wanted() {
            return false;
        }
        let from = before + e.size * (n as u64).saturating_sub(1);
        s.wait_for(e.full.as_deref().unwrap_or(Path::new("")));
        let o = match look(&e) {
            Ok(o) => o,
            Err(why) => {
                s.refused(&why);
                continue;
            }
        };
        let twin = Twin { e, facts: o.facts.clone(), gone: false };
        for k in &mut kinds {
            while !k.files.is_empty() {
                // One file met twice (a folder moved while the walk went on) is not two.
                if o.facts.id.is_some() && (o.facts.volume, o.facts.id) == (k.open.facts.volume, k.open.facts.id) {
                    continue 'files;
                }
                if s.stopped() {
                    return true;
                }
                let (mut read, stop) = (from, CancelToken::new());
                let v = content::same_bytes(&k.open, &o, &stop, |b| {
                    read += b;
                    s.say(|n| {
                        if let At::Bytes { done, .. } = &mut n.at {
                            *done = read.max(*done);
                        }
                    });
                    if s.stopped() || hold.wanted() {
                        stop.cancel();
                    }
                });
                match v {
                    Verdict::Same => {
                        k.files.push(twin.clone());
                        s.say(|n| match k.at {
                            Some(i) => n.found.get_mut(i).into_iter().for_each(|g| g.push(twin.clone())),
                            None => {
                                k.at = Some(n.found.len());
                                n.found.push(k.files.clone());
                            }
                        });
                        continue 'files;
                    }
                    Verdict::Different => break,
                    Verdict::Stopped => return s.stopped(),
                    Verdict::Unread(first, this) => {
                        if first {
                            k.renew(s);
                        }
                        if this {
                            s.say(|n| n.unread += 1);
                            continue 'files;
                        }
                    }
                }
            }
        }
        kinds.push(Kind { open: o, files: vec![twin], at: None });
    }
    true
}

// ---- what a tab knows ----------------------------------------------------------------------------------

/// Groups on show at most; the next ones come up as these go.
const MOST: usize = 1000;
/// The window hears of the search this often.
const EVERY: Duration = Duration::from_secs(1);
/// A search that got no further for this long: the bar says that the disk does not answer.
const SILENT: Duration = Duration::from_secs(5);

/// A tab's duplicates. Empty in every other place.
#[derive(Default)]
pub struct State {
    job: Option<Job>,
    found: Option<Found>,
    /// Its drive is being removed: another one may come under the same letter.
    leaves: bool,
    /// An operation broke off its search, or spoiled the result: only a new one will do.
    anew: bool,
    /// Files ticked or unticked a moment ago, for screen readers.
    turned: Vec<PathBuf>,
}

impl Drop for State {
    /// The tab went elsewhere or was closed: what it had is kept for the way back.
    fn drop(&mut self) {
        if let Some(f) = self.found.take().filter(|f| f.error.is_none() && !self.leaves) {
            let _ = LAST.try_with(|l| l.replace(Some(f)));
        }
    }
}

thread_local! {
    /// The last result no tab shows, with its ticks.
    static LAST: RefCell<Option<Found>> = const { RefCell::new(None) };
}

/// The search under way. Dropped (left, closed, searched again), it ends.
struct Job {
    s: Arc<Shared>,
    /// The window its news goes to; the tab may have moved to another one.
    hwnd: isize,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.s.stop();
    }
}

/// How a search ended, and what the user did with it since.
#[derive(Clone, Default)]
struct Found {
    root: PathBuf,
    /// Also those with one file left, or none: Ctrl+Z may bring the others back.
    classes: Vec<Class>,
    ticks: HashSet<PathBuf>,
    downloads: Vec<PathBuf>,
    online: usize,
    unread: usize,
    /// The user stopped it here: "14,2 z 86 GB", or nothing when it had not begun to compare.
    stopped: Option<String>,
    /// The folder did not open (a Windows error).
    error: Option<i32>,
    ended: Option<Instant>,
    /// Something may have happened to the files: they are looked for again before they are shown.
    due: bool,
    /// Added up by `count`: groups, what they can free, ticked files on show and their size.
    groups: usize,
    saving: u64,
    ticked: (usize, u64),
}

impl Found {
    fn shown(&self) -> impl Iterator<Item = &Class> {
        self.classes.iter().filter(|c| c.shows()).take(MOST)
    }

    fn count(&mut self) {
        (self.groups, self.saving) = self.classes.iter().filter(|c| c.shows()).fold((0, 0), |(n, b), c| (n + 1, b + c.saving()));
        let ticked = self.shown().flat_map(|c| c.there()).filter(|f| self.ticks.contains(f.path()));
        self.ticked = ticked.fold((0, 0), |(n, b), f| (n + 1, b + f.facts.size));
    }

    /// fm renamed or moved something. False: this says nothing about the folder that is there now.
    fn follow(&mut self, ways: &Ways) -> bool {
        if self.stopped.is_none() && ways.spoils(&self.root, self.ended) {
            return false;
        }
        match ways.to(&self.root) {
            // On another drive all of them are new files, and one that was merged has others too.
            Some((to, merged)) if merged || crate::links::key(&to) != crate::links::key(&self.root) => return false,
            Some((to, _)) => self.root = to,
            None if ways.came(&self.root) => return false,
            None => {}
        }
        let (root, mut led) = (&self.root, HashMap::new());
        for f in self.classes.iter_mut().flat_map(|c| &mut c.files) {
            let was = f.path().to_path_buf();
            let Some(to) = ways.path(&was).filter(|p| under(p, root)) else { continue };
            // To rename the file itself is a change, too.
            if was.parent().and_then(|d| ways.path(d)).zip(was.file_name()).is_none_or(|(d, n)| d.join(n) != to) {
                f.facts.changed = None;
            }
            if to.file_name() != was.file_name() {
                (f.e.name, f.e.label) = (ops::name(&to), None);
            }
            f.e.full = Some(to.clone());
            led.insert(was, to);
        }
        self.ticks = self.ticks.drain().map(|p| led.remove(&p).unwrap_or(p)).collect();
        true
    }

    /// Ticks or unticks what is `wanted` of the groups on show. False: a last copy was refused.
    fn set(&mut self, wanted: &dyn Fn(&Class, &Twin) -> bool, on: bool) -> bool {
        let mut all = true;
        for c in self.classes.iter().filter(|c| c.shows()).take(MOST) {
            all &= set_ticks(c, &mut self.ticks, &|f| wanted(c, f), on);
        }
        self.count();
        all
    }

    /// Something more of these can be ticked.
    fn free(&self, wanted: &HashSet<PathBuf>) -> bool {
        let open = |f: &&Twin| !self.ticks.contains(f.path());
        self.shown().any(|c| c.there().filter(open).nth(1).is_some() && c.there().filter(open).any(|f| wanted.contains(f.path())))
    }

    /// "128 skupin, lze uvolnit 3,2 GB".
    fn summary(&self) -> String {
        let n = match self.groups {
            0 => return "Žádné duplicity".into(),
            n if n > MOST => format!("Zobrazeno {} z {} skupin", thousands(MOST), thousands(n)),
            n => format!("{} {}", thousands(n), form(n, ["skupina", "skupiny", "skupin"])),
        };
        format!("{n}, lze uvolnit {}", fsys::format_size(self.saving))
    }

    /// "Zastaveno. Porovnáno 14,2 z 86 GB."
    fn halt(&self) -> Option<String> {
        self.stopped.as_ref().map(|s| if s.is_empty() { "Zastaveno.".into() } else { format!("Zastaveno. Porovnáno {s}.") })
    }
}

fn root_of(t: &Tab) -> Option<&Path> {
    if let Loc::Duplicates(root) = &t.loc { Some(root) } else { None }
}

/// The group of row `i`.
fn class_of(t: &Tab, i: usize) -> Option<&Class> {
    root_of(t)?;
    let p = t.entries.get(i)?.full.as_ref()?;
    let c = t.dups.found.as_ref()?.shown().nth(*t.given.of.get(p)?)?;
    c.files.iter().any(|f| f.path() == p).then_some(c)
}

/// Why the file of row `i` is the one to keep; empty for the others.
pub fn advice(t: &Tab, i: usize) -> &'static str {
    let first = class_of(t, i).filter(|c| c.there().next().map(Twin::path) == t.entries[i].full.as_deref());
    first.map_or("", |c| c.why)
}

/// `x` is on that text of row `i`.
pub fn on_advice(app: &App, i: usize, x: f32) -> bool {
    !advice(app.tab(), i).is_empty() && in_column(app, SortKey::Advice, x)
}

fn in_column(app: &App, col: SortKey, x: f32) -> bool {
    crate::columns::rects(app).iter().any(|(c, left, w)| *c == col && x >= *left && x < left + w)
}

/// Whether row `i` is ticked; None in every other place.
pub fn ticked(t: &Tab, i: usize) -> Option<bool> {
    class_of(t, i)?;
    Some(t.dups.found.as_ref()?.ticks.contains(t.entries[i].full.as_ref()?))
}

// ---- the search and the window ---------------------------------------------------------------------------

/// `App::reload` of the duplicates. True: the rows are in `Tab::pending_list`. False: they are on
/// their way.
pub fn list(app: &mut App, select: Option<&str>) -> bool {
    let (Some(root), Some(key)) = (root_of(app.tab()).map(Path::to_path_buf), crate::app::list_key(&app.tab().loc)) else { return true };
    rehook(app);
    if app.tab().dups.job.is_none() {
        app.tab_mut().dups.found.take_if(|f| f.root != root);
        // (What another tab has is older than a search that was broken off.)
        if app.tab().dups.found.is_none() && !app.tab().dups.anew {
            let f = remembered(app, &root);
            app.tab_mut().dups.found = f;
        }
        if app.tab().dups.found.is_some() {
            check(app);
            let t = app.tab_mut();
            let rows = match t.dups.found.as_ref().and_then(|f| f.error) {
                Some(c) => Err(std::io::Error::from_raw_os_error(c)),
                None => Ok(rows(t)),
            };
            t.pending_list = Some((key, rows));
            return true;
        }
    }
    app.mark_dir_loading(&key, select);
    // Without a window yet: listed again once there is one.
    let early = app.hwnd.is_invalid() && !app.offscreen && !crate::win::hub().is_invalid();
    if app.tab().dups.job.is_none() && !early {
        start(app);
    }
    false
}

/// What was found there before: the user came back, or opened the same in another tab.
fn remembered(app: &App, root: &Path) -> Option<Found> {
    let last = LAST.with(|l| l.borrow_mut().take_if(|f| f.root == root));
    let other = || app.tabs.iter().filter_map(|t| t.dups.found.as_ref()).find(|f| f.root == root).cloned();
    last.or_else(other).map(|f| Found { due: true, ..f })
}

/// The rows, group by group, with the suggested copy first; their groups go to `Tab::given`.
fn rows(t: &mut Tab) -> Vec<Entry> {
    let Some(f) = &t.dups.found else { return Vec::new() };
    let mut given = Given::default();
    let mut names: HashMap<String, usize> = HashMap::new();
    let mut rows: Vec<(bool, Entry)> = Vec::new();
    for (k, c) in f.shown().enumerate() {
        for (i, file) in c.there().enumerate() {
            if i == 0 {
                let label = format!("{}, {}", file.e.name, fsys::format_size(c.size()));
                let n = names.entry(label.clone()).and_modify(|n| *n += 1).or_insert(1);
                given.labels.push(if *n > 1 { format!("{label} ({n})") } else { label });
            }
            given.of.insert(file.path().to_path_buf(), k);
            rows.push((i == 0, file.e.clone()));
        }
    }
    // Only this place knows these two; the other columns are sorted as in any list.
    match (t.ranked(), t.sort) {
        (false, SortKey::Ticked) => rows.sort_by_key(|r| r.1.full.as_ref().is_some_and(|p| f.ticks.contains(p)) != t.asc),
        (false, SortKey::Advice) => rows.sort_by_key(|r| r.0 != t.asc),
        _ => {}
    }
    t.given = given;
    rows.into_iter().map(|r| r.1).collect()
}

fn start(app: &mut App) {
    let Some(root) = root_of(app.tab()).map(Path::to_path_buf) else { return };
    let (id, hwnd, hidden) = (app.tab().id, app.hwnd.0 as isize, app.prefs.show_hidden);
    let (s, downloads) = (Arc::<Shared>::default(), crate::viewstore::downloads());
    // Tests and offscreen renders have no message loop: bg::run searches at once.
    if !app.offscreen && !crate::win::hub().is_invalid() {
        s.now().way = Some(way(app, id, &s));
    }
    let d = &mut app.tab_mut().dups;
    (d.job, d.leaves, d.anew) = (Some(Job { s: s.clone(), hwnd }), false, false);
    // The bar with "Zastavit" is there from now on.
    app.relayout();
    let worker = s.clone();
    crate::bg::run(app, move || run(root, hidden, downloads, &worker), move |app, ()| arrived(app, id, &s));
}

fn way(app: &App, id: u64, s: &Arc<Shared>) -> Reply<()> {
    let s = s.clone();
    crate::bg::reply(app, move |app, ()| arrived(app, id, &s))
}

/// The tab came from another window: its news comes here from now on.
fn rehook(app: &mut App) {
    let (here, id) = (app.hwnd.0 as isize, app.tab().id);
    let Some(j) = app.tab_mut().dups.job.as_mut().filter(|j| j.hwnd != here) else { return };
    j.hwnd = here;
    let s = j.s.clone();
    let w = way(app, id, &s);
    let mut n = s.now();
    if n.end.is_some() { w.send(()) } else { n.way = Some(w) }
}

/// Searches, on a thread of its own: what reads from a disk that does not answer cannot be stopped,
/// and the one that waits here then goes on without it. Sends news once in a while and the result.
fn run(root: PathBuf, hidden: bool, downloads: Vec<PathBuf>, s: &Arc<Shared>) {
    let (dir, worker) = (root.clone(), s.clone());
    std::thread::spawn(move || {
        if let Err(e) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| search(&dir, hidden, &worker))) {
            crate::prefs::log(&format!("panic in the search for duplicates: {}", crate::win::panic_text(&e)));
        }
        worker.say(|n| n.over = true);
        worker.news.notify_all();
    });
    let mut n = s.now();
    let mut heard = (n.steps, Instant::now());
    while !n.over && !s.stopped() {
        n = s.news.wait_timeout(n, EVERY).unwrap_or_else(|e| e.into_inner()).0;
        if n.steps != heard.0 {
            heard = (n.steps, Instant::now());
        }
        n.silent = heard.1.elapsed() >= SILENT;
        if let Some(w) = n.way.take() {
            w.send(());
        }
    }
    let stopped = match n.at {
        _ if !s.stopped() => None,
        At::Bytes { done, of } if done == of => None,
        At::Bytes { done, of } => Some(amount(done, of)),
        _ => Some(String::new()),
    };
    // (What was found first may be gone by now.)
    let mut f = Found { root, online: n.online, unread: n.unread, stopped, error: n.error, ended: Some(Instant::now()), due: true, ..Default::default() };
    let found = std::mem::take(&mut n.found);
    drop(n);
    f.classes = classes(found, &downloads);
    f.downloads = downloads;
    f.count();
    let mut n = s.now();
    n.end = Some(f);
    if let Some(w) = n.way.take() {
        w.send(());
    }
}

/// The search has said something.
fn arrived(app: &mut App, id: u64, s: &Arc<Shared>) {
    let mine = |t: &Tab| t.id == id && t.dups.job.as_ref().is_some_and(|j| Arc::ptr_eq(&j.s, s));
    if !app.tabs.iter().any(mine) {
        return;
    }
    let mut n = s.now();
    let Some(f) = n.end.take() else {
        n.way = Some(way(app, id, s));
        drop(n);
        return app.invalidate();
    };
    drop(n);
    let words = f.stopped.as_ref().map_or_else(|| ended(&f), |_| f.halt().unwrap_or_default());
    let quiet = f.stopped.is_some() || f.error.is_some();
    if let Some(t) = app.tabs.iter_mut().find(|t| mine(t)) {
        (t.dups.job, t.dups.found, t.stale) = (None, Some(f), true);
    }
    let mut here = false;
    crate::panes::each_shown(app, |app| {
        if app.tab().id == id {
            here = true;
            show(app);
        }
    });
    // (A note is said too.)
    if !here && !quiet { app.note(&words) } else { crate::uia::say(app.hwnd, &words) }
}

/// Said at the end: "Duplicity ve složce „Fotky“: 128 skupin, lze uvolnit 3,2 GB."
fn ended(f: &Found) -> String {
    let at = if f.root.parent().is_none() { "na jednotce" } else { "ve složce" };
    let name = fsys::display_name(&f.root);
    match f.groups {
        0 => format!("Duplicity {at} „{name}“: žádné."),
        _ => format!("Duplicity {at} „{name}“: {}.", f.summary()),
    }
}

fn show(app: &mut App) {
    app.reload(None);
    app.picked_sum.take();
    app.invalidate();
}

/// F5: searches again, and what was ticked is forgotten.
pub fn ask_again(app: &mut App) {
    let Some(root) = root_of(app.tab()).map(Path::to_path_buf) else { return };
    fsys::retry(&root);
    LAST.with(|l| l.borrow_mut().take_if(|f| f.root == root));
    let t = app.tab_mut();
    (t.dups.job, t.dups.found, t.loaded_dir) = (None, None, None);
    // (Not left to `list`, which would take over what another tab has.)
    start(app);
}

/// fm renamed or moved something, `moved`: the folder that is searched, too.
/// True: it has to be searched anew.
pub fn follow(t: &mut Tab, ways: &Ways, moved: bool) -> bool {
    // (What the worker has says the old paths.)
    let anew = t.dups.job.is_some() && (moved || root_of(t).is_some_and(|r| ways.spoils(r, None)));
    t.dups.job.take_if(|_| anew);
    let anew = anew | t.dups.found.take_if(|f| !f.follow(ways)).is_some();
    t.dups.anew |= anew;
    anew
}

/// The same for what is kept for the way back.
pub fn follow_last(ways: &Ways) {
    LAST.with(|l| l.borrow_mut().take_if(|f| !f.follow(ways)));
}

/// The drive is about to be removed: the search on it ends with what it has found.
pub fn leave_drive(t: &mut Tab, root: &str) {
    if root_of(t).is_some_and(|r| crate::links::on(r, root)) {
        leave(t);
    }
}

/// The drive goes or is gone: what the tab has is not kept for the way back.
pub fn leave(t: &mut Tab) {
    t.dups.leaves = true;
    t.dups.job.iter().for_each(|j| j.s.stop());
}

/// Forgets what was found on a drive that goes away.
pub fn forget_drive(root: &str) {
    forget(|p| crate::links::on(p, root));
}

/// The same for what is on any drive that `left`.
pub fn forget(left: impl Fn(&Path) -> bool) {
    LAST.with(|l| l.borrow_mut().take_if(|f| left(&f.root)));
}

// ---- what became of the files ------------------------------------------------------------------------------

/// A file operation of fm's ended: every list looks for its files, those not on screen when they are
/// shown again.
pub fn after_operation(app: &mut App) {
    app.tabs.iter_mut().filter_map(|t| t.dups.found.as_mut()).for_each(|f| f.due = true);
    crate::panes::each_shown(app, |app| {
        if root_of(app.tab()).is_some() {
            check(app);
        }
    });
}

/// Looks for the files of the list, where that is due.
fn check(app: &mut App) {
    let id = app.tab().id;
    let Some(f) = app.tab_mut().dups.found.as_mut().filter(|f| f.due) else { return };
    f.due = false;
    let files: Vec<(PathBuf, u64, u64)> = f.classes.iter().flat_map(|c| &c.files).map(|f| (f.path().to_path_buf(), f.facts.size, f.facts.written)).collect();
    let root = f.root.clone();
    let work = move || {
        // A drive that is out or does not answer says nothing about its files.
        if fsys::Ways::default().blocked(&root).is_some() {
            return HashMap::new();
        }
        let same = |p: &Path, size: u64, written: u64| match std::fs::symlink_metadata(p) {
            Ok(m) => Some(m.is_file() && (m.file_size(), m.last_write_time()) == (size, written)),
            Err(e) => (e.kind() == std::io::ErrorKind::NotFound).then_some(false),
        };
        files.into_iter().filter_map(|(p, size, written)| same(&p, size, written).map(|s| (p, s))).collect::<HashMap<_, _>>()
    };
    crate::bg::run(app, work, move |app, now| settle(app, id, &now));
}

/// `now`: which files are there as they were. Groups with one left go, and come back with the others.
fn settle(app: &mut App, id: u64, now: &HashMap<PathBuf, bool>) {
    let Some(t) = app.tabs.iter_mut().find(|t| t.id == id) else { return };
    let Some(f) = &mut t.dups.found else { return };
    let mut any = false;
    for c in &mut f.classes {
        let mut news = false;
        for file in &mut c.files {
            let Some(there) = now.get(file.path()).copied().filter(|there| *there == file.gone) else { continue };
            file.gone = !there;
            if there {
                // The way through the Bin is a change too, and what else has happened nobody knows.
                file.facts.changed = None;
            }
            news = true;
        }
        if news {
            keep_one(c, &mut f.ticks);
            c.arrange(&f.downloads);
        }
        any |= news;
    }
    if !any {
        return;
    }
    f.count();
    t.stale = true;
    crate::panes::each_shown(app, |app| {
        if app.tab().id == id {
            show(app);
        }
    });
}

// ---- ticking -----------------------------------------------------------------------------------------------

const LAST_ONE: &str = "Aspoň jedna kopie musí zůstat.";

/// Whether `x` on row `i` is in the column with the boxes.
pub fn at(app: &App, i: usize, x: f32) -> bool {
    ticked(app.tab(), i).is_some() && in_column(app, SortKey::Ticked, x)
}

/// A press on row `i`. True: it was in the column with the boxes and is dealt with; the selection
/// stays as it is.
pub fn press(app: &mut App, i: usize, x: f32) -> bool {
    let on = at(app, i, x);
    if on {
        app.focus = crate::app::Focus::Content;
        turn(app, &[i]);
    }
    on
}

fn paths_of(t: &Tab, rows: &[usize]) -> HashSet<PathBuf> {
    rows.iter().filter_map(|&i| t.entries.get(i)?.full.clone()).collect()
}

/// Whether these files are to be ticked: when none can, they are to be unticked.
fn upwards(f: &Found, of: &HashSet<PathBuf>) -> bool {
    f.free(of) || !of.iter().any(|p| f.ticks.contains(p))
}

/// Ticks these rows, as many as can be, or unticks them.
pub fn turn(app: &mut App, rows: &[usize]) {
    let of = paths_of(app.tab(), rows);
    if let Some(on) = app.tab().dups.found.as_ref().map(|f| upwards(f, &of)) {
        put(app, &of, on);
    }
}

fn put(app: &mut App, of: &HashSet<PathBuf>, on: bool) {
    let d = &mut app.tab_mut().dups;
    let Some(f) = &mut d.found else { return };
    let before = f.ticks.clone();
    let all = f.set(&|_, file| of.contains(file.path()), on);
    // Of many at once a reader would talk for minutes.
    d.turned = f.ticks.symmetric_difference(&before).take(10).cloned().collect();
    if !all {
        app.note(LAST_ONE);
    }
    app.invalidate();
}

/// The rows ticked (true) or unticked since this was asked.
pub fn turned(app: &mut App) -> Vec<(usize, bool)> {
    let files = std::mem::take(&mut app.tab_mut().dups.turned);
    let t = app.tab();
    files.iter().filter_map(|p| t.entries.iter().position(|e| e.full.as_ref() == Some(p))).filter_map(|i| Some((i, ticked(t, i)?))).collect()
}

/// For screen readers, before what is said of any file: "označeno do koše, C:\Zálohy, ".
pub fn describe(t: &Tab, i: usize) -> String {
    let Some(on) = ticked(t, i) else { return String::new() };
    let at = crate::columns::location(&t.entries[i]);
    [if on { "označeno do koše" } else { "" }, advice(t, i), &at].iter().filter(|s| !s.is_empty()).map(|s| format!("{s}, ")).collect()
}

/// Insert: the selected rows, then on to the next one.
pub fn insert(app: &mut App) {
    let sel = &app.tab().sel;
    let rows = if sel.count() > 0 { sel.indices() } else { sel.focus.into_iter().collect() };
    let Some(&last) = rows.last() else { return };
    turn(app, &rows);
    if last + 1 < app.tab().entries.len()
        && let Some(i) = app.geo().open_item(last + 1, true)
    {
        app.tab_mut().sel.select_only(i);
        app.reveal_focus();
    }
}

/// "Označit navržené" (`on`) and "Zrušit označení".
pub fn mark(app: &mut App, on: bool) {
    let Some(f) = &mut app.tab_mut().dups.found else { return };
    if on {
        f.set(&|c, file| c.there().next().is_some_and(|first| first.path() != file.path()), true);
    } else {
        f.ticks.clear();
        f.count();
    }
    app.invalidate();
}

/// All copies from `dir` and below.
fn mark_folder(app: &mut App, dir: &Path) {
    let Some(f) = &mut app.tab_mut().dups.found else { return };
    let before = f.ticked.0;
    f.set(&|_, file| under(file.path(), dir), true);
    let text = match f.ticked.0 - before {
        0 => LAST_ONE.into(),
        n => format!("{} {}.", form(n, ["Označen", "Označeny", "Označeno"]), files(n)),
    };
    app.note(&text);
    app.invalidate();
}

/// The button "Přesunout do koše" and the Delete key: what is ticked goes, after a question. The only
/// way out of here for a file.
pub fn discard(app: &mut App) {
    let parts = app.tab().dups.found.as_ref().map_or_else(Vec::new, |f| parts(f.shown(), &f.ticks));
    if parts.is_empty() {
        return app.fail("Nejdřív označte, co se má přesunout do koše (Insert).");
    }
    if crate::win::confirm(app, &question(&parts)) {
        throw(app, parts);
    }
}

/// (After the question.)
fn throw(app: &mut App, parts: Vec<Part>) {
    let paths: Vec<PathBuf> = parts.iter().flat_map(|p| &p.go).map(|f| f.path().to_path_buf()).collect();
    let asked = paths.len();
    let what = crate::shell::what("přesun do koše", &paths);
    let plan = progress::Plan { kind: Some(ops::Kind::Recycle), sources: paths, ..Default::default() };
    crate::undo::run_plan(app.hwnd, what, plan, move |h| to_bin(h, &parts), Box::new(move |app, r| over(app, asked, r)));
}

fn over(app: Option<&mut App>, asked: usize, r: &Report) {
    let Some(app) = app else { return };
    let (text, whole) = told(asked, r);
    if whole { app.note(&text) } else { app.fail(&text) }
}

/// Right-click on rows. No menu of Windows here: it can delete and move.
pub fn item_menu(app: &mut App, pt: POINT) {
    const OPEN: u32 = 1;
    const REVEAL: u32 = 2;
    const LOOK: u32 = 3;
    const TICK: u32 = 4;
    const FOLDER: u32 = 5;
    const COPY: u32 = 6;
    const PATH: u32 = 7;
    const PROPS: u32 = 8;
    let rows = app.tab().sel.indices();
    let of = paths_of(app.tab(), &rows);
    let Some(f) = app.tab().dups.found.as_ref().filter(|_| !of.is_empty()) else { return };
    let on = upwards(f, &of);
    let dir = of.iter().next().filter(|_| of.len() == 1).and_then(|p| p.parent()).map(Path::to_path_buf);
    let cmd = unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        append(m, OPEN, "Otevřít\tEnter", false, true);
        let _ = SetMenuDefaultItem(m, OPEN, 0);
        if dir.is_some() {
            append(m, REVEAL, "Otevřít umístění souboru", false, true);
        }
        append(m, LOOK, "Rychlý náhled\tMezerník", false, true);
        sep(m);
        append(m, TICK, if on { "Označit do koše\tInsert" } else { "Zrušit označení\tInsert" }, false, true);
        if let Some(d) = &dir {
            append(m, FOLDER, &format!("Označit kopie ze složky „{}“", fsys::display_name(d).replace('&', "&&")), false, true);
        }
        sep(m);
        append(m, COPY, "Kopírovat\tCtrl+C", false, true);
        append(m, PATH, "Kopírovat cestu\tCtrl+Shift+C", false, true);
        sep(m);
        append(m, PROPS, "Vlastnosti\tAlt+Enter", false, true);
        let cmd = track(app, m, pt);
        let _ = DestroyMenu(m);
        cmd
    };
    match cmd {
        OPEN => app.open_selection(),
        REVEAL => crate::shell::run_command(app, crate::shell::cmd::REVEAL),
        LOOK => crate::quicklook::toggle(app),
        // (While the menu was open, rows may have gone from the list.)
        TICK => put(app, &of, on),
        FOLDER => {
            if let Some(d) = dir {
                mark_folder(app, &d);
            }
        }
        COPY => crate::shell::verb_on_selection(app, "copy"),
        PATH => crate::shell::copy_path(app),
        PROPS => crate::shell::properties(app),
        _ => {}
    }
}

// ---- words -------------------------------------------------------------------------------------------------

/// "14,2 z 86 GB": both in the unit of the whole.
fn amount(done: u64, of: u64) -> String {
    let (unit, by) = match of {
        ..0x400 => ("B", 0),
        ..0x10_0000 => ("kB", 10),
        ..0x4000_0000 => ("MB", 20),
        ..0x100_0000_0000 => ("GB", 30),
        _ => ("TB", 40),
    };
    let text = |n: u64| format!("{:.1}", n as f64 / (1u64 << by) as f64);
    let whole = |s: String| s.strip_suffix(".0").map(str::to_string).unwrap_or(s);
    // With its zero, or the text would jump about; at the ends it is the same word as the whole.
    let part = if done == 0 || done == of || by == 0 { whole(text(done)) } else { text(done) };
    format!("{} z {}\u{a0}{unit}", fsys::decimal(part), fsys::decimal(whole(text(of))))
}

fn going_on(n: &Sofar) -> String {
    match n.at {
        _ if n.silent => "Disk teď neodpovídá, čeká se na něj…".into(),
        At::Names => "Hledají se soubory stejné velikosti…".into(),
        At::Starts { done, of } => format!("Porovnávají se začátky: {} z {}", thousands(done), thousands(of)),
        At::Bytes { done, of } => format!("Porovnává se obsah: {}", amount(done, of)),
    }
}

/// What the right end of the bar says, the first that fits.
fn words(t: &Tab) -> Vec<String> {
    match (&t.dups.job, &t.dups.found) {
        (Some(j), _) => vec![going_on(&j.s.now())],
        (None, Some(f)) => match f.halt() {
            Some(s) if f.groups > 0 => vec![format!("{s} {}", f.summary()), s],
            // (Of what was not compared nobody knows.)
            Some(s) => vec![s],
            None => vec![f.summary()],
        },
        _ => Vec::new(),
    }
}

/// The status bar without a selection.
pub fn status(t: &Tab) -> String {
    let Some(mut s) = words(t).into_iter().next().filter(|_| t.error.is_none()) else { return String::new() };
    if let Some(f) = t.dups.found.as_ref().filter(|_| t.dups.job.is_none()) {
        for (what, n) in [("jen online", f.online), ("nepřečteno", f.unread)] {
            if n > 0 {
                s.truncate(s.trim_end_matches('.').len());
                s += &format!(", {what}: {}", thousands(n));
            }
        }
    }
    s
}

/// What the empty list says: (title, hint).
pub fn empty(t: &Tab) -> (&'static str, String) {
    let halt = t.dups.found.as_ref().and_then(Found::halt);
    match (root_of(t), t.dups.found.as_ref().and_then(|f| f.stopped.as_deref())) {
        (_, Some("")) => ("Hledání je zastavené", "Znovu ho spustíte klávesou F5.".into()),
        (_, Some(_)) => ("Žádné duplicity", halt.unwrap_or_default()),
        (Some(r), None) if r.parent().is_none() => ("Žádné duplicity", "Soubory od 1 MB, bez složek Windows a programů.".into()),
        _ => ("Žádné duplicity", "Soubory ve složce a jejích podsložkách, bez prázdných.".into()),
    }
}

// ---- the bar above the list ------------------------------------------------------------------------------------

const MARK: [&str; 2] = ["Označit navržené", "Zrušit označení"];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Stop,
    /// On, or off.
    Mark(bool),
    Bin,
}

/// The buttons, and which can be pressed.
fn acts(t: &Tab) -> Vec<(Act, String, bool)> {
    match (&t.dups.job, &t.dups.found) {
        (Some(_), _) => vec![(Act::Stop, "Zastavit".into(), true)],
        (None, Some(f)) if f.groups > 0 => {
            let (n, size) = f.ticked;
            let bin = if n == 0 { "Přesunout do koše".into() } else { format!("Přesunout do koše ({}, {})", thousands(n), fsys::format_size(size)) };
            vec![(Act::Mark(n == 0), MARK[(n > 0) as usize].into(), true), (Act::Bin, bin, n > 0)]
        }
        _ => Vec::new(),
    }
}

/// There is something in the bar.
pub fn bar(t: &Tab) -> bool {
    !acts(t).is_empty()
}

/// Those that fit, as they were drawn last: when there is no room for all, the last one stays.
fn fitting(app: &App) -> Vec<(Act, String, bool)> {
    let mut v = acts(app.tab());
    v.drain(..v.len().saturating_sub(app.scope_rects.borrow().len()));
    v
}

/// The bar has no room for `mark` (on, or off): the ⋯ menu offers it.
pub fn folded(app: &App) -> Option<(bool, String)> {
    let v = acts(app.tab());
    (crate::placebar::above(app) == Some(crate::placebar::Above::Duplicates) && app.scope_rects.borrow().len() < v.len()).then(|| (v[0].0 == Act::Mark(true), v[0].1.clone()))
}

pub fn draw(app: &App, c: &mut Canvas, t: &Theme, bar: Rect) {
    let mut v = acts(app.tab());
    // "Označit navržené" is as wide as what it turns into, so the next button stays where it is.
    let width = |c: &Canvas, a: &(Act, String, bool)| if matches!(a.0, Act::Mark(_)) { MARK.iter().map(|s| c.measure(s, Font::Small)).fold(0.0, f32::max) } else { c.measure(&a.1, Font::Small) } + 24.0;
    let all: f32 = v.iter().map(|a| width(c, a) + 8.0).sum::<f32>() - 8.0;
    if all + 32.0 > bar.w && v.len() > 1 {
        v.remove(0);
    }
    let edge = if v.first().is_some_and(|a| width(c, a) + 32.0 > bar.w) { 8.0 } else { 16.0 };
    let mut rects = Vec::new();
    let mut x = bar.x + edge;
    for (k, a) in v.iter().enumerate() {
        let r = Rect::new(x, bar.cy() - 12.0, width(c, a).min(bar.r() - edge - x), 24.0);
        crate::placebar::draw_button(app, c, t, crate::app::Hit::Scope(k), r, &a.1, a.2);
        x = r.r() + 8.0;
        rects.push(r);
    }
    let room = Rect::new(x + 8.0, bar.y, bar.r() - 16.0 - x - 8.0, bar.h);
    // Whole or not at all; the status bar says it too.
    if let Some(s) = words(app.tab()).iter().find(|s| c.measure(s, Font::Caption) + 1.0 <= room.w) {
        c.text(s, room, Font::Caption, t.ink3, Align::End);
    }
    *app.scope_rects.borrow_mut() = rects;
    c.hline(bar.x, bar.r(), bar.b() - 0.5, t.edge);
}

/// The buttons for screen readers: name and whether it can be used.
pub fn labels(app: &App) -> Vec<(String, bool)> {
    fitting(app).into_iter().map(|a| (a.1, a.2)).collect()
}

pub fn click(app: &mut App, k: usize) {
    match fitting(app).get(k) {
        Some((Act::Stop, ..)) => stop(app),
        Some(&(Act::Mark(on), ..)) => mark(app, on),
        Some((Act::Bin, _, true)) => discard(app),
        _ => {}
    }
}

/// "Zastavit": what is proven stays. The result comes at once, also from a disk that does not answer.
fn stop(app: &mut App) {
    if let Some(j) = &app.tab().dups.job {
        j.s.stop();
    }
}

/// The box in the column "Do koše".
pub fn tick_box(c: &mut Canvas, t: &Theme, cell: Rect, on: bool, ink: Color, ground: Color, picked: bool) {
    let r = Rect::new(cell.x + 8.0, cell.cy() - 8.0, 16.0, 16.0).snap(c.scale);
    if on {
        // On a selected row the text's colour is the one that shows.
        let (fill, mark) = if picked { (ink, ground) } else { (t.accent, t.on_accent) };
        c.round(r, 4.0, fill);
        c.icon(crate::phosphor::Ico::Check, crate::phosphor::Weight::Bold, r, 11.0, mark);
    } else {
        c.round_stroke(r.inset(0.5, 0.5), 3.5, if picked { ink } else { t.ink3 }, 1.0);
    }
}

// ---- getting there --------------------------------------------------------------------------------------------------

/// Whether duplicates can be looked for in `p`: a folder or drive that is there, by path, and not one
/// of Windows or of programs.
pub fn offered(app: &App, p: &Path) -> bool {
    crate::usage::offered(app, p) && !system(p)
}

pub fn open(app: &mut App, root: PathBuf) {
    app.go(Loc::Duplicates(root));
}

/// The ⋯ menu's entry: from the duplicates back to the folder.
pub fn toggle(app: &mut App) {
    match root_of(app.tab()).map(Path::to_path_buf) {
        Some(root) => app.go(Loc::Folder(root)),
        None => {
            if let Some(d) = app.tab().loc.dir_shown().map(Path::to_path_buf) {
                open(app, d);
            }
        }
    }
}

/// The command palette: the picked folder or drive, else the open one.
pub fn from_palette(app: &mut App) {
    let t = app.tab();
    let one = match t.sel.indices()[..] {
        [i] if !t.bin_row(i) => t.entries.get(i).filter(|e| e.is_dir && e.attrs & LINK == 0 && e.path_in(&t.dir()).is_absolute()).map(|_| t.path_of(i)),
        _ => None,
    };
    match one.or_else(|| t.loc.dir_shown().map(Path::to_path_buf)) {
        Some(p) if offered(app, &p) => open(app, p),
        Some(p) if system(&p) => app.fail("Ve složkách Windows a programů se duplicity nehledají."),
        _ => app.fail("Nejdřív otevřete nebo vyberte složku nebo jednotku, ve které se má hledat."),
    }
}

/// For scripted test windows: what the place shows.
pub fn dump(app: &App) -> String {
    let t = app.tab();
    let mut s = format!("duplicates {:?} | {} | searching {} | bar {:?} folded {:?}\n", t.loc.title(), status(t), t.dups.job.is_some(), labels(app), folded(app));
    for (i, e) in t.entries.iter().enumerate().take(40) {
        if let Some(g) = t.groups.iter().find(|g| g.start == i) {
            s += &format!(" == {} ({}){}\n", g.label, g.len, if g.closed { " folded" } else { "" });
        }
        let mark = if t.sel.focus == Some(i) { ">" } else if t.sel.is(i) { "*" } else { " " };
        s += &format!(" {mark}[{}] {} | {} | {}\n", if ticked(t, i) == Some(true) { "x" } else { " " }, e.shown(true), crate::columns::location(e), advice(t, i));
    }
    s
}

/// `--dups-demo`: fixed files, so that pictures do not change with the disk.
/// `running|comparing|silent|found|ticked|stopped|many|none|halted`.
pub fn demo(app: &mut App, stage: &str) {
    const MB: u64 = 1 << 20;
    let root = PathBuf::from(if stage == "none" { r"D:\" } else { r"C:\Users\Eva\Fotky" });
    let twin = |p: &str, size: u64, day: u64| {
        let written = 133_800_000_000_000_000 + day * 864_000_000_000;
        Twin { e: Entry { size, sized: true, ..crate::usage::entry(Path::new(p), false, 0x20, written as i64) }, facts: Facts { volume: 1, id: None, size, written, changed: None, links: 1 }, gone: false }
    };
    let mut found: Vec<Vec<Twin>> = vec![
        vec![twin(r"C:\Users\Eva\Fotky\Dovolená 2026\Chorvatsko z lodi.mp4", 1843 * MB, 10), twin(r"C:\Users\Eva\Fotky\Zálohy\Telefon\Chorvatsko z lodi.mp4", 1843 * MB, 40)],
        vec![twin(r"C:\Users\Eva\Fotky\IMG_2041.jpg", 15 * MB + 200_000, 90), twin(r"C:\Users\Eva\Fotky\IMG_2041 (1).jpg", 15 * MB + 200_000, 91), twin(r"C:\Users\Eva\Downloads\IMG_2041.jpg", 15 * MB + 200_000, 20), twin(r"C:\Users\Eva\Fotky\Zálohy\2026\IMG_2041.jpg", 15 * MB + 200_000, 90)],
        vec![twin(r"C:\Users\Eva\Fotky\Rodina\Oslava - kopie.png", 8 * MB, 5), twin(r"C:\Users\Eva\Fotky\Rodina\Oslava.png", 8 * MB, 6)],
        vec![twin(r"C:\Users\Eva\Fotky\Rozpis letu a ubytování v přístavu pro všechny.pdf", 800_000, 5), twin(r"C:\Users\Eva\Fotky\Plán.pdf", 800_000, 5)],
    ];
    if stage == "many" {
        found = (0..8_412).map(|i| (0..20).map(|k| twin(&format!(r"C:\Users\Eva\Fotky\{k}\Foto {i}.jpg"), 9_000 * MB / (i + 1), k)).collect()).collect();
    } else if stage == "none" || stage == "halted" {
        found.clear();
    }
    let downloads = vec![PathBuf::from(r"C:\Users\Eva\Downloads")];
    let mut f = Found { root: root.clone(), classes: classes(found, &downloads), downloads, online: 214, unread: 3, ..Default::default() };
    f.stopped = match stage {
        "stopped" => Some(amount(15_247_000_000, 86 << 30)),
        "halted" => Some(String::new()),
        _ => None,
    };
    f.count();
    let hwnd = app.hwnd.0 as isize;
    let t = app.tab_mut();
    t.loc = Loc::Duplicates(root);
    crate::viewstore::enter(t, false);
    let at = match stage {
        "running" => Some(At::Starts { done: 3_120, of: 12_400 }),
        "comparing" | "silent" => Some(At::Bytes { done: 15_247_000_000, of: 86 << 30 }),
        _ => None,
    };
    t.dups = State::default();
    t.dups.found = at.is_none().then_some(f);
    if let Some(at) = at {
        let s = Arc::<Shared>::default();
        let mut n = s.now();
        (n.at, n.silent) = (at, stage == "silent");
        drop(n);
        t.dups.job = Some(Job { s, hwnd });
    }
    if stage == "ticked" {
        mark(app, true);
    }
    app.reload(None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    /// A folder of its own, gone at the end.
    struct Dir(PathBuf);
    impl Dir {
        fn new(name: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("fm-dups-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
        fn file(&self, rel: &str, bytes: &[u8]) -> PathBuf {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, bytes).unwrap();
            p
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn attrib(p: &Path, a: u32) {
        use windows::Win32::Storage::FileSystem::*;
        unsafe { SetFileAttributesW(windows::core::PCWSTR(fsys::wide_path(p).as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(a)).unwrap() };
    }

    /// The groups by the names below the searched folder, and what was left out (online, unread).
    fn found(d: &Dir, s: &Shared) -> (Vec<Vec<String>>, (usize, usize)) {
        let n = s.now();
        let name = |t: &Twin| t.path().strip_prefix(&d.0).unwrap().to_string_lossy().into_owned();
        let sorted = |c: Class| {
            let mut v: Vec<String> = c.files.iter().map(name).collect();
            v.sort();
            v
        };
        (classes(n.found.clone(), &[]).into_iter().map(sorted).collect(), (n.online, n.unread))
    }

    fn searched(d: &Dir, hidden: bool) -> (Vec<Vec<String>>, (usize, usize)) {
        let s = Shared::default();
        search(&d.0, hidden, &s);
        assert!(s.now().over && s.now().error.is_none());
        found(d, &s)
    }

    #[test]
    fn finds_the_same_files_anywhere_below_the_biggest_saving_first() {
        let d = Dir::new("find");
        let big = vec![7u8; 300_000];
        let mut other = big.clone();
        // Neither the size nor the sample tells it apart.
        other[80_000] = 8;
        d.file("a.bin", &big);
        d.file(r"x\y\b.bin", &big);
        d.file(r"x\c.bin", &other);
        d.file(r"x\y\d.bin", &other);
        d.file(r"x\e.bin", &other);
        d.file("1.txt", b"abc");
        d.file(r"x\2.txt", b"abc");
        d.file("3.txt", b"abd");
        d.file("alone.txt", b"abcd");
        d.file("empty 1", b"");
        d.file("empty 2", b"");
        // A junction back to the top would never end, and shows the same files once more.
        assert!(crate::helper::quiet("cmd").args(["/c", "mklink", "/J"]).arg(d.0.join(r"x\zpet")).arg(&d.0).output().unwrap().status.success());
        let v = |s: &[&str]| s.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(searched(&d, false), (vec![v(&[r"x\c.bin", r"x\e.bin", r"x\y\d.bin"]), v(&["a.bin", r"x\y\b.bin"]), v(&["1.txt", r"x\2.txt"])], (0, 0)));
    }

    #[test]
    fn leaves_out_what_must_not_be_read_or_frees_nothing() {
        let d = Dir::new("out");
        for n in ["1", "2", "hidden", "online", "held", r"AppData\3", r"x\node_modules\4", r"x\Temp\5"] {
            d.file(n, b"same");
        }
        // Two names of one file, and neither is a duplicate of the others.
        std::fs::hard_link(d.file("name 1", b"same"), d.0.join("name 2")).unwrap();
        std::fs::write(format!(r"\\?\{}", d.0.join("dot.").display()), b"same").unwrap();
        attrib(&d.0.join("hidden"), 2);
        attrib(&d.0.join("online"), 0x1000);
        // Nobody can open these two: an attempt would count as unread.
        let _alone = ["online", "held"].map(|n| std::fs::OpenOptions::new().read(true).share_mode(0).open(d.0.join(n)).unwrap());
        assert_eq!(searched(&d, false), (vec![vec!["1".to_string(), "2".into(), r"x\Temp\5".into()]], (1, 2)));
        assert_eq!(searched(&d, true).0, [["1", "2", "hidden", r"x\Temp\5"]]);
        std::fs::remove_file(format!(r"\\?\{}", d.0.join("dot.").display())).unwrap();
    }

    #[test]
    fn places_of_windows_and_programs_are_left_out() {
        for p in [r"C:\Windows", r"c:\WINDOWS\System32", r"D:\Program Files (x86)\Hra", r"C:\ProgramData", r"C:\Program Files\a\b"] {
            assert!(system(Path::new(p)), "{p}");
        }
        for p in [r"C:\", r"C:\Users\Eva\Windows", r"D:\Program Files 2", r"C:\Windows.old", r"\\server\data\Windows zálohy"] {
            assert!(!system(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn a_folder_that_does_not_open_says_why() {
        let d = Dir::new("none");
        let s = Shared::default();
        search(&d.0.join("není"), false, &s);
        let n = s.now();
        assert_eq!((n.error, n.over), (Some(3), true));
    }

    #[test]
    fn stopped_it_keeps_what_was_proven() {
        let d = Dir::new("stop");
        for (n, len) in [("a", 5_000), ("b", 4_000), ("c", 3_000)] {
            (1..=3).for_each(|i| drop(d.file(&format!("{n}{i}"), &vec![1; len])));
        }
        // In the middle of the second group: its first two files are proven, the third is not.
        let s = Shared::default();
        *s.hook.lock().unwrap() = Some(Box::new(|n, t| {
            if n.found.len() == 2 {
                t.cancel();
            }
            false
        }));
        search(&d.0, false, &s);
        assert_eq!(found(&d, &s).0, [vec!["a1", "a2", "a3"], vec!["b1", "b2"]]);
        assert_eq!(s.now().at, At::Bytes { done: 14_000, of: 24_000 });
        // Before anything is compared.
        let s = Shared::default();
        *s.hook.lock().unwrap() = Some(Box::new(|n, t| {
            if n.at != At::Names {
                t.cancel();
            }
            false
        }));
        search(&d.0, false, &s);
        assert_eq!((found(&d, &s).0.len(), s.now().over), (0, true));
    }

    /// "Zastavit" takes what was found while a comparison is still being read to its end.
    #[test]
    fn a_stop_during_a_comparison_does_not_break_the_worker() {
        let d = Dir::new("halt");
        (1..=3).for_each(|i| drop(d.file(&i.to_string(), &[1; 5_000])));
        let s = Arc::<Shared>::default();
        *s.hook.lock().unwrap() = Some(Box::new(|n, _| n.found.first().is_some_and(|f| f.len() == 2) && n.at == At::Bytes { done: 10_000, of: 10_000 }));
        let (root, worker) = (d.0.clone(), s.clone());
        let t = std::thread::spawn(move || search(&root, false, &worker));
        while s.now().at != (At::Bytes { done: 10_000, of: 10_000 }) {
            std::thread::sleep(Duration::from_millis(10));
        }
        s.stop();
        assert_eq!(std::mem::take(&mut s.now().found)[0].len(), 2);
        s.go.store(true, Ordering::Relaxed);
        t.join().unwrap();
    }

    /// Half an emoji in a name, as some programs cut it: the text of it is not the name on the disk.
    #[test]
    fn names_that_are_no_valid_text_are_searched_and_moved() {
        use std::os::windows::ffi::OsStringExt;
        let d = Dir::new("half");
        let _bin = Bin(&d);
        let odd = |s: &str| std::ffi::OsString::from_wide(&s.encode_utf16().chain([0xD83D]).collect::<Vec<_>>());
        std::fs::create_dir(d.0.join(odd("x"))).unwrap();
        let v = [d.0.join("a"), d.0.join(odd("b")), d.0.join(odd("x")).join("c")];
        v.iter().for_each(|p| std::fs::write(p, b"content").unwrap());
        let c = classes_in(&d);
        assert_eq!((c.len(), c[0].files.iter().map(|f| f.path().to_path_buf()).collect::<HashSet<_>>()), (1, v.iter().cloned().collect()));
        let r = to_bin(HWND::default(), &parts(&c, &v[1..].iter().cloned().collect()));
        assert_eq!((r.facts.len(), v.map(|p| p.exists())), (2, [true, false, false]), "{r:?}");
    }

    /// The first file, which the others are compared with, changes on the way: what it proved about
    /// the others before still holds.
    #[test]
    fn a_file_that_changes_during_the_search_leaves_its_group() {
        let d = Dir::new("change");
        (1..=4).for_each(|i| drop(d.file(&i.to_string(), &[1; 5_000])));
        let s = Shared::default();
        let first = d.0.join("1");
        *s.hook.lock().unwrap() = Some(Box::new(move |n, _| {
            if n.found.first().is_some_and(|f| f.len() == 3) && n.unread == 0 {
                std::fs::write(&first, [2; 5_000]).unwrap();
            }
            false
        }));
        search(&d.0, false, &s);
        assert_eq!(found(&d, &s), (vec![vec!["2".to_string(), "3".into(), "4".into()]], (0, 1)));
        assert_eq!(s.now().at, At::Bytes { done: 15_000, of: 15_000 });
    }

    #[test]
    fn one_copy_is_suggested_whatever_the_order() {
        let table: &[(&str, &[(&str, u64)])] = &[
            ("Ponechat: není ve Stažených", &[(r"C:\Eva\Fotky\a (1).jpg", 9), (r"C:\Eva\Downloads\a.jpg", 1)]),
            // Two are left, and the original name decides between them. The reason is still true.
            ("Ponechat: není ve Stažených", &[(r"C:\Eva\Fotky\a.jpg", 9), (r"C:\Eva\Fotky\a (1).jpg", 2), (r"c:\eva\downloads\x\a.jpg", 1)]),
            ("Ponechat: původní název", &[(r"C:\Eva\Fotky\Záloha\a.jpg", 9), (r"C:\a - kopie.jpg", 1), (r"C:\a – kopie (2).jpg", 1), (r"C:\a - Copy.jpg", 1), (r"C:\a (12).jpg", 1)]),
            ("Ponechat: původní název", &[(r"C:\Eva\Downloads\a.jpg", 9), (r"C:\Eva\Downloads\a (1).jpg", 1)]),
            // Names of a series are no copies' names when all have them.
            ("Ponechat: nejstarší", &[(r"C:\Eva\Fotky\IMG (2).jpg", 1), (r"C:\IMG (1).jpg", 2)]),
            ("Ponechat: nejstarší", &[(r"C:\Eva\Fotky\a.jpg", 1), (r"C:\a.jpg", 2), (r"C:\b.jpg", 3)]),
            ("Ponechat", &[(r"C:\Eva\a.jpg", 5), (r"C:\Eva\b.jpg", 5), (r"C:\Eva\Fotky\a.jpg", 5)]),
            ("Ponechat", &[(r"C:\Eva\Downloads\a.jpg", 5), (r"C:\Eva\Downloads\b\a.jpg", 5)]),
        ];
        let downloads = [PathBuf::from(r"C:\Eva\Downloads")];
        for (why, files) in table {
            let mut v: Vec<(&Path, u64)> = files.iter().map(|f| (Path::new(f.0), f.1)).collect();
            for turn in 0..v.len() * 2 {
                let (i, said) = suggest(&v, &downloads);
                assert_eq!((v[i].0, said), (Path::new(files[0].0), *why), "{v:?}");
                v.rotate_left(1);
                if turn == v.len() {
                    v.reverse();
                }
            }
        }
        for (p, copy) in [("a (1)", true), ("a (2026).txt", false), ("(1).txt", false), ("a(1).txt", false), ("a (x).txt", false), ("Kopie - a.txt", false), ("a - KOPIE", true)] {
            assert_eq!(named_as_copy(Path::new(p)), copy, "{p}");
        }
    }

    // ---- the door out ----

    /// The files of `d` as the search found them. The door is used on this thread.
    fn classes_in(d: &Dir) -> Vec<Class> {
        let _ = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
        // The times of files go in steps of the clock: what a test changes later has another one.
        std::thread::sleep(std::time::Duration::from_millis(50));
        let s = Shared::default();
        search(&d.0, false, &s);
        classes(std::mem::take(&mut s.now().found), &[])
    }

    impl Dir {
        /// What is there, below the folder.
        fn left(&self) -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(&self.0).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            v.sort();
            v
        }
    }

    /// Ticks the files of these names, whatever `set_ticks` would say to it.
    fn named(d: &Dir, names: &[&str]) -> HashSet<PathBuf> {
        names.iter().map(|n| d.0.join(n)).collect()
    }

    fn writer(p: &Path) -> std::fs::File {
        std::fs::OpenOptions::new().write(true).share_mode(7).open(p).unwrap()
    }

    /// The end of a test: what it put into the Bin goes from there.
    struct Bin<'a>(&'a Dir);
    impl Drop for Bin<'_> {
        fn drop(&mut self) {
            crate::undo::empty_bin_of(&self.0.0);
        }
    }

    #[test]
    fn what_is_ticked_goes_into_the_bin_while_a_copy_is_there() {
        let d = Dir::new("door");
        let _bin = Bin(&d);
        (1..=3).for_each(|i| drop(d.file(&format!("a{i}"), b"first")));
        (1..=3).for_each(|i| drop(d.file(&format!("b{i}"), b"the second")));
        (1..=2).for_each(|i| drop(d.file(&format!("c{i}"), b"the third one")));
        let c = classes_in(&d);
        assert_eq!(c.len(), 3);
        // Of the last one nothing is ticked.
        let p = parts(&c, &named(&d, &["a1", "a3", "b2"]));
        assert_eq!((p.len(), question(&p)), (2, "Přesunout do koše 3 soubory (20 bajtů)? Od každého zůstane aspoň jedna kopie.".into()));
        let r = to_bin(HWND::default(), &p);
        assert_eq!(told(3, &r), ("Přesunuty do koše 3 soubory.".into(), true), "{r:?}");
        assert_eq!(d.left(), ["a2", "b1", "b3", "c1", "c2"]);
    }

    /// The copy that is to stay is no longer what the ticked ones were compared with: another
    /// one that is not ticked does for it, and where there is none, nothing goes.
    #[test]
    fn nothing_goes_without_a_copy_that_is_still_the_same() {
        for how in ["changed", "gone", "written to", "changed and set back"] {
            let d = Dir::new(&format!("keep-{how}"));
            let _bin = Bin(&d);
            for n in ["a1", "a2", "a3", "b1", "b2", "b3"] {
                d.file(n, if n.starts_with('a') { b"first" } else { b"the second" });
            }
            let c = classes_in(&d);
            let mut open = Vec::new();
            for n in ["a1", "b1"] {
                let p = d.0.join(n);
                let was = std::fs::metadata(&p).unwrap().modified().unwrap();
                match how {
                    "gone" => std::fs::remove_file(&p).unwrap(),
                    "written to" => open.push(writer(&p)),
                    _ => {
                        std::fs::write(&p, if n == "a1" { &b"FIRST"[..] } else { b"THE SECOND" }).unwrap();
                        if how == "changed and set back" {
                            writer(&p).set_modified(was).unwrap();
                        }
                    }
                }
            }
            // Of the first class only the changed one is not ticked, the second has one more.
            let p = parts(&c, &named(&d, &["a2", "a3", "b3"]));
            let r = to_bin(HWND::default(), &p);
            assert_eq!(r.facts.len(), 1, "{how}: {r:?}");
            let here = d.left();
            assert!(["a2", "a3", "b2"].iter().all(|n| here.contains(&n.to_string())) && !here.contains(&"b3".into()), "{how}: {here:?}");
            assert_eq!(told(3, &r), ("Přesunut do koše 1 soubor. 2 zůstaly: od hledání se změnily nebo je používá jiný program.".into(), false));
        }
    }

    #[test]
    fn a_ticked_file_that_is_not_the_same_any_more_stays() {
        let d = Dir::new("victim");
        let _bin = Bin(&d);
        for i in 0..6 {
            d.file(&format!("a{i}"), b"content");
        }
        let c = classes_in(&d);
        let p = parts(&c, &named(&d, &["a1", "a2", "a3", "a4", "a5"]));
        std::fs::write(d.0.join("a1"), b"CONTENT").unwrap();
        let _open = writer(&d.0.join("a2"));
        std::fs::remove_file(d.0.join("a3")).unwrap();
        // A new file of the same content is still not the one that was ticked.
        std::fs::remove_file(d.0.join("a4")).unwrap();
        d.file("a4", b"content");
        let r = to_bin(HWND::default(), &p);
        assert_eq!(d.left(), ["a0", "a1", "a2", "a4"]);
        assert_eq!(told(5, &r).0, "Přesunut do koše 1 soubor. 4 zůstaly: od hledání se změnily nebo je používá jiný program.");
    }

    /// Most programs save by writing a new file and giving it the old one's name, which an open file does
    /// not prevent. Here while the user is told that it is in use.
    #[test]
    fn what_takes_the_place_of_a_ticked_file_stays() {
        // Also where files have no number and only their bytes tell.
        for (how, fat) in [("aside", false), ("aside", true), ("over", false), ("over", true)] {
            let d = Dir::new(&format!("swap-{how}-{fat}"));
            let _bin = Bin(&d);
            for n in ["a1", "a2", "a3"] {
                d.file(n, b"checked");
            }
            content::tests::BARE.set(fat);
            let c = classes_in(&d);
            assert_eq!((c[0].files.len(), c[0].files[0].facts.sure()), (3, !fat));
            // A viewer that lets others read it and nothing else, until it saves.
            let mut viewer = Some(std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).open(d.0.join("a2")).unwrap());
            let root = d.0.clone();
            ops::tests::ANSWER.set(Some(Box::new(move || {
                if viewer.take().is_none() {
                    return 0;
                }
                std::fs::write(root.join("new"), b"MY NOTES").unwrap();
                if how == "aside" {
                    std::fs::rename(root.join("a2"), root.join("old")).unwrap();
                }
                std::fs::rename(root.join("new"), root.join("a2")).unwrap();
                100
            })));
            let r = to_bin(HWND::default(), &parts(&c, &named(&d, &["a2", "a3"])));
            ops::tests::ANSWER.set(None);
            content::tests::BARE.set(false);
            let left: &[&str] = if how == "aside" { &["a1", "a2", "old"] } else { &["a1", "a2"] };
            assert_eq!(d.left(), left, "{how} {fat}: {r:?}");
            assert_eq!(std::fs::read(d.0.join("a2")).unwrap(), b"MY NOTES");
            assert_eq!(told(2, &r).0, "Přesunut do koše 1 soubor. 1 zůstal: od hledání se změnil nebo ho používá jiný program.");
        }
    }

    /// Windows reads "foo.\\a.txt" as "foo\\a.txt", which is another file.
    #[test]
    fn a_name_that_windows_reads_as_another_one_stays() {
        let d = Dir::new("dots");
        let _bin = Bin(&d);
        let _ = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
        let exact = |n: &str| PathBuf::from(format!(r"\\?\{}\{n}", d.0.display()));
        for n in ["bar", "foo", "foo."] {
            std::fs::create_dir(exact(n)).unwrap();
            std::fs::write(exact(&format!(r"{n}\a.txt")), b"same").unwrap();
        }
        assert_eq!(searched(&d, false), (vec![vec![r"bar\a.txt".to_string(), r"foo\a.txt".into()]], (0, 1)));
        // Even when one gets into the list.
        let twin = |n: &str| {
            let p = d.0.join(n);
            Twin { facts: content::open(&p).unwrap().facts, e: crate::usage::entry(&p, false, 0x20, 0), gone: false }
        };
        let r = to_bin(HWND::default(), &[Part { go: vec![twin(r"foo.\a.txt")], keep: vec![twin(r"bar\a.txt")] }]);
        assert_eq!((r.facts.len(), r.failed.len()), (0, 1), "{r:?}");
        assert!(["bar", "foo", "foo."].iter().all(|n| exact(&format!(r"{n}\a.txt")).exists()));
        std::fs::remove_dir_all(exact("foo.")).unwrap();
    }

    /// Gigabytes would be read for nothing.
    #[test]
    fn a_disk_without_a_bin_is_found_out_by_the_smallest_file() {
        let d = Dir::new("binless");
        for (n, len) in [("a", 3_000), ("b", 10), ("c", 2_000)] {
            (1..=3).for_each(|i| drop(d.file(&format!("{n}{i}"), &vec![7; len])));
        }
        let mut c = classes_in(&d);
        c.iter_mut().flat_map(|c| &mut c.files).for_each(|f| f.facts.changed = None);
        // Whoever reads these finds out that they are not the same any more, and would count them so.
        for (n, len) in [("a1", 3_000), ("a2", 3_000), ("c1", 2_000), ("c2", 2_000)] {
            let was = std::fs::metadata(d.0.join(n)).unwrap().modified().unwrap();
            writer(&d.file(n, &vec![8; len])).set_modified(was).unwrap();
        }
        let p = parts(&c, &named(&d, &["a1", "a2", "b2", "b3", "c1", "c2"]));
        ops::tests::BINLESS.set(true);
        let r = to_bin(HWND::default(), &p);
        ops::tests::BINLESS.set(false);
        assert_eq!((r.no_bin.len(), r.skipped, r.facts.len(), d.left().len()), (6, 0, 0, 9), "{r:?}");
    }

    /// An earlier operation of fm may still have to move the very same files.
    #[test]
    fn nothing_is_held_while_it_waits_for_its_turn() {
        let d = Dir::new("queue");
        let _bin = Bin(&d);
        (1..=2).for_each(|i| drop(d.file(&format!("a{i}"), b"content")));
        let p = parts(&classes_in(&d), &named(&d, &["a2"]));
        let file = d.0.join("a2");
        let first = progress::begin(HWND::default(), "kopírování".into(), None, progress::Plan { kind: Some(ops::Kind::Copy), sources: vec![file.clone()], ..Default::default() });
        let op = progress::begin(HWND::default(), "přesun do koše".into(), None, progress::Plan::default());
        let its = op.clone();
        let t = std::thread::spawn(move || {
            let _ = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
            progress::work(&its, |h| to_bin(h, &p))
        });
        std::thread::sleep(Duration::from_millis(400));
        // (Nobody shares anything here.)
        let alone = std::fs::OpenOptions::new().read(true).share_mode(0).open(&file);
        assert!(alone.is_ok() && !t.is_finished(), "{alone:?}");
        drop(alone);
        progress::work(&first, |_| ());
        progress::end(&first);
        assert_eq!(t.join().unwrap().facts.len(), 1);
        progress::end(&op);
        assert_eq!(d.left(), ["a1"]);
    }

    /// Whatever the list says, the last copy does not go.
    #[test]
    fn a_wrong_list_cannot_take_every_copy() {
        let d = Dir::new("wrong");
        let _bin = Bin(&d);
        (1..=3).for_each(|i| drop(d.file(&format!("a{i}"), b"content")));
        let c = classes_in(&d);
        // All of them ticked.
        let r = to_bin(HWND::default(), &parts(&c, &named(&d, &["a1", "a2", "a3"])));
        assert_eq!((r.facts.len(), d.left().len()), (0, 3));
        assert_eq!(told(3, &r).0, "Do koše se nic nepřesunulo. 3 zůstaly: od hledání se změnily nebo je používá jiný program.");
        // The copy to be kept is among those that go.
        let r = to_bin(HWND::default(), &[Part { go: c[0].files.clone(), keep: vec![c[0].files[1].clone()] }]);
        assert_eq!((r.facts.len(), d.left()), (2, vec![c[0].files[1].e.name.clone()]));
    }

    #[test]
    fn what_the_bin_does_not_take_stays() {
        let d = Dir::new("nobin");
        let _bin = Bin(&d);
        (1..=3).for_each(|i| drop(d.file(&format!("a{i}"), &[7; 30])));
        let c = classes_in(&d);
        ops::tests::BIN.set(Some((0, 50)));
        let r = to_bin(HWND::default(), &parts(&c, &named(&d, &["a2", "a3"])));
        ops::tests::BIN.set(Some((0, u64::MAX)));
        assert_eq!((r.facts.len(), r.no_bin.len(), r.nuked.len(), d.left().len()), (1, 1, 0, 2), "{r:?}");
        assert_eq!(told(2, &r), ("Přesunut do koše 1 soubor. 1 zůstal: v koši pro něj nemusí být místo, nebo na jeho jednotce koš není.".into(), false));
    }

    /// A long listing in another tab keeps the disk busy for a moment: it is waited for.
    #[test]
    fn a_disk_that_is_busy_for_a_moment_is_waited_for() {
        let d = Dir::new("busy");
        let _bin = Bin(&d);
        (1..=3).for_each(|i| drop(d.file(&format!("a{i}"), b"content")));
        let c = classes_in(&d);
        fsys::HANGS.set(10);
        let r = to_bin(HWND::default(), &parts(&c, &named(&d, &["a2", "a3"])));
        assert_eq!((told(2, &r), d.left(), fsys::HANGS.get()), (("Přesunuty do koše 2 soubory.".into(), true), vec!["a1".to_string()], 0), "{r:?}");
    }

    /// Not for ever, once for all that is on it, and it is not said that the files have changed.
    #[test]
    fn a_disk_that_does_not_answer_is_said_to() {
        let d = Dir::new("silent");
        let _bin = Bin(&d);
        (1..=3).for_each(|i| drop(d.file(&format!("a{i}"), b"first")));
        (1..=3).for_each(|i| drop(d.file(&format!("b{i}"), b"the second")));
        let mut c = classes_in(&d);
        let ticks = named(&d, &["a2", "a3", "b3"]);
        ops::tests::PATIENCE.set(Duration::from_millis(20));
        fsys::HANGS.set(usize::MAX);
        let r = to_bin(HWND::default(), &parts(&c, &ticks));
        let asked = usize::MAX - fsys::HANGS.replace(0);
        assert_eq!(told(3, &r), ("Do koše se nic nepřesunulo. 3 zůstaly: jednotka s nimi nebo s jejich kopiemi neodpovídá.".into(), false), "{r:?}");
        assert!((r.failed.len(), r.skipped, d.left().len()) == (3, 0, 6) && asked < 15, "{asked} {r:?}");
        // Here only the copies that are to stay are on such a disk. The other group has one more.
        let far = PathBuf::from(r"Y:\a1");
        fsys::hangs(&far, true);
        for (c, n) in c.iter_mut().zip(["b1", "a1"]) {
            let f = c.files.iter_mut().find(|f| f.path() == d.0.join(n)).unwrap();
            f.e.full = Some(far.clone());
        }
        let r = to_bin(HWND::default(), &parts(&c, &ticks));
        fsys::hangs(&far, false);
        assert_eq!(told(3, &r).0, "Přesunut do koše 1 soubor. 2 zůstaly: jednotka s nimi nebo s jejich kopiemi neodpovídá.", "{r:?}");
        assert_eq!(d.left(), ["a1", "a2", "a3", "b1", "b2"]);
    }

    /// The cable came out before the files were opened: they have not changed.
    #[test]
    fn a_drive_that_is_out_is_said_to_be_out() {
        let d = Dir::new("outsaid");
        let _bin = Bin(&d);
        (1..=2).for_each(|i| drop(d.file(&format!("a{i}"), b"first")));
        (1..=3).for_each(|i| drop(d.file(&format!("b{i}"), b"the second")));
        let mut c = classes_in(&d);
        let ticks = named(&d, &["a2", "b2", "b3"]);
        let far = fsys::free_drive(0).join("a1");
        // The copy of the one, and of the other group a file that is to go.
        for (c, n) in c.iter_mut().zip(["b2", "a1"]) {
            c.files.iter_mut().find(|f| f.path() == d.0.join(n)).unwrap().e.full = Some(if n == "a1" { far.clone() } else { far.with_file_name("b2") });
        }
        let ticks = ticks.into_iter().map(|p| if p.ends_with("b2") { far.with_file_name("b2") } else { p }).collect();
        let r = to_bin(HWND::default(), &parts(&c, &ticks));
        assert_eq!(told(3, &r).0, "Přesunut do koše 1 soubor. 2 zůstaly: jednotka není připojená.", "{r:?}");
        assert_eq!(d.left(), ["a1", "a2", "b1", "b2"]);
    }

    /// A cancel while it is waited for says nothing about the files.
    #[test]
    fn a_cancel_while_the_disk_is_waited_for_says_so() {
        let d = Dir::new("waitcancel");
        (1..=3).for_each(|i| drop(d.file(&format!("a{i}"), b"content")));
        let p = parts(&classes_in(&d), &named(&d, &["a2", "a3"]));
        let op = progress::begin(HWND::default(), "zkouška".into(), None, progress::Plan::default());
        let r = progress::work(&op, |h| {
            fsys::HANGS.set(usize::MAX);
            progress::tests::cancel_at(3);
            to_bin(h, &p)
        });
        fsys::HANGS.set(0);
        progress::end(&op);
        assert_eq!((told(2, &r).0.as_str(), d.left().len()), ("Zrušeno. Do koše se nic nepřesunulo. 2 soubory nepřišly na řadu.", 3), "{r:?}");
    }

    /// As in a folder where the user may read and nothing else.
    #[test]
    fn a_file_the_user_may_not_delete_is_said_to_be_one() {
        let d = Dir::new("denied");
        let _bin = Bin(&d);
        (1..=3).for_each(|i| drop(d.file(&format!("a{i}"), b"content")));
        let mut c = classes_in(&d);
        let icacls = |p: &Path, args: &[&str]| assert!(crate::helper::quiet("icacls").arg(p).args(args).output().unwrap().status.success());
        icacls(&d.0.join("a2"), &["/deny", "*S-1-1-0:(DE)"]);
        icacls(&d.0, &["/deny", "*S-1-1-0:(DC)"]);
        // (The file itself was changed by that: looked at again.)
        c[0].files.iter_mut().for_each(|f| f.facts = content::open(f.path()).unwrap().facts);
        let r = to_bin(HWND::default(), &parts(&c, &named(&d, &["a2", "a3"])));
        icacls(&d.0, &["/remove:d", "*S-1-1-0"]);
        icacls(&d.0.join("a2"), &["/remove:d", "*S-1-1-0"]);
        assert_eq!((told(2, &r).0.as_str(), d.left()), ("Přesunut do koše 1 soubor. 1 zůstal: chybí k němu oprávnění.", vec!["a1".to_string(), "a2".into()]), "{r:?}");
    }

    /// What stays for another reason is told that one, not that it was changed.
    #[test]
    fn why_a_file_stayed_is_not_made_up() {
        // The cable came out: Windows says that the file is not there, `ops` that the drive is not.
        let far = crate::fsys::free_drive(0).join("a.txt");
        let out = ops::run_binned(HWND::default(), vec![Item::new(&far)]).failed;
        assert_eq!(out.len(), 1);
        let r = |codes: &[u32]| Report {
            facts: (0..2).map(|i| Fact::Recycled(format!("{i}").into(), "x".into())).collect(),
            failed: codes.iter().map(|&c| ops::Failed { hr: HRESULT::from_win32(c).0, ..Default::default() }).chain(out.clone()).collect(),
            skipped: 1,
            ..Default::default()
        };
        let one = "1 zůstal: od hledání se změnil nebo ho používá jiný program.";
        assert_eq!(told(4, &r(&[])).0, format!("Přesunuty do koše 2 soubory. {one} 1 zůstal: jednotka není připojená."));
        // In use, and gone since: that is what the first one says.
        assert_eq!(told(9, &r(&[32, 2, 19, 15, 1167])).0, "Přesunuty do koše 2 soubory. 3 zůstaly: od hledání se změnily nebo je používá jiný program. 1 zůstal: disk je chráněný proti zápisu. 2 zůstaly: jednotka není připojená. 1 zůstal: zařízení už není připojené.");
        // After a cancel too.
        assert_eq!(told(9, &Report { cancelled: true, ..r(&[21]) }).0, format!("Zrušeno. Přesunuty do koše 2 soubory, vrátíte je Ctrl+Z. 4 soubory nepřišly na řadu. {one} 1 zůstal: zařízení není připravené. 1 zůstal: jednotka není připojená."));
    }

    /// A disk that does not say which file it is, or when it was last changed: the bytes are compared
    /// once more, whatever else has stayed the same.
    #[test]
    fn where_nothing_proves_that_a_file_is_unchanged_it_is_read_again() {
        let d = Dir::new("unsure");
        let _bin = Bin(&d);
        (1..=4).for_each(|i| drop(d.file(&format!("a{i}"), b"content")));
        let mut c = classes_in(&d);
        c[0].files.iter_mut().for_each(|f| f.facts.changed = None);
        let p = d.0.join("a2");
        let was = std::fs::metadata(&p).unwrap().modified().unwrap();
        std::fs::write(&p, b"CONTENT").unwrap();
        writer(&p).set_modified(was).unwrap();
        let r = to_bin(HWND::default(), &parts(&c, &named(&d, &["a2", "a3", "a4"])));
        assert_eq!((r.facts.len(), d.left()), (2, vec!["a1".to_string(), "a2".into()]), "{r:?}");
    }

    #[test]
    fn the_end_is_told_in_czech() {
        let r = |gone: usize, none: usize, lost: usize| Report {
            facts: (0..gone).map(|i| Fact::Recycled(format!("{i}").into(), "x".into())).collect(),
            no_bin: vec![PathBuf::new(); none],
            nuked: vec![PathBuf::new(); lost],
            ..Default::default()
        };
        assert_eq!(told(121, &r(121, 0, 0)), ("Přesunuto do koše 121 souborů.".into(), true));
        let long = "Přesunuto do koše 121 souborů. 3 zůstaly: od hledání se změnily nebo je používá jiný program. 2 zůstaly: v koši pro ně nemusí být místo, nebo na jejich jednotce koš není.";
        assert_eq!(told(126, &r(121, 2, 0)), (long.into(), false));
        let silent = ops::Failed { src: "a".into(), to: None, hr: ERROR_TIMEOUT.to_hresult().0 };
        assert_eq!(told(5, &Report { failed: vec![silent; 2], ..r(2, 0, 0) }).0, "Přesunuty do koše 2 soubory. 1 zůstal: od hledání se změnil nebo ho používá jiný program. 2 zůstaly: jednotka s nimi nebo s jejich kopiemi neodpovídá.");
        assert_eq!(told(6, &r(0, 5, 1)).0, "Do koše se nic nepřesunulo. 5 zůstalo: v koši pro ně nemusí být místo, nebo na jejich jednotce koš není. 1 soubor koš hned vyhodil, protože je plný: je smazaný natrvalo.");
    }

    /// How many went and what stayed is also said when the user stops it.
    #[test]
    fn a_cancel_says_how_far_it_came() {
        let r = |gone: usize, none: usize, skipped: usize| Report {
            facts: (0..gone).map(|i| Fact::Recycled(format!("{i}").into(), "x".into())).collect(),
            no_bin: vec![PathBuf::new(); none],
            skipped,
            cancelled: true,
            ..Default::default()
        };
        let mut app = App::new(Loc::Duplicates(r"X:\".into()));
        app.offscreen = true;
        over(Some(&mut app), 124, &r(80, 5, 2));
        assert_eq!(note(&mut app), "Zrušeno. Přesunuto do koše 80 souborů, vrátíte je Ctrl+Z. 37 souborů nepřišlo na řadu. 2 zůstaly: od hledání se změnily nebo je používá jiný program. 5 zůstalo: v koši pro ně nemusí být místo, nebo na jejich jednotce koš není.");
        assert_eq!(told(3, &r(1, 0, 0)).0, "Zrušeno. Přesunut do koše 1 soubor, vrátíte ho Ctrl+Z. 2 soubory nepřišly na řadu.");
        assert_eq!(told(1, &r(0, 0, 0)), ("Zrušeno. Do koše se nic nepřesunulo. 1 soubor nepřišel na řadu.".into(), false));
        // For real: before the first of them, and in the question about one that is in use.
        for (tag, before) in [("cancel-0", true), ("cancel-1", false)] {
            let d = Dir::new(tag);
            let _bin = Bin(&d);
            (1..=4).for_each(|i| drop(d.file(&format!("a{i}"), b"content")));
            let p = parts(&classes_in(&d), &named(&d, &["a2", "a3", "a4"]));
            let _viewer = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).open(d.0.join("a3")).unwrap();
            let op = progress::begin(HWND::default(), "zkouška".into(), None, progress::Plan::default());
            if before {
                progress::cancel_all();
            }
            ops::tests::ANSWER.set(Some(Box::new(|| {
                progress::cancel_all();
                0
            })));
            let r = progress::work(&op, |h| to_bin(h, &p));
            ops::tests::ANSWER.set(None);
            progress::end(&op);
            let text = if before { "Zrušeno. Do koše se nic nepřesunulo. 3 soubory nepřišly na řadu." } else { "Zrušeno. Přesunuty do koše 2 soubory, vrátíte je Ctrl+Z. 1 zůstal: od hledání se změnil nebo ho používá jiný program." };
            assert_eq!((told(3, &r), d.left().len()), ((text.to_string(), false), if before { 4 } else { 2 }), "{r:?}");
        }
    }

    fn class(names: &[&str]) -> Class {
        let facts = Facts { volume: 1, id: None, size: 10, written: 0, changed: None, links: 1 };
        let twin = |n: &&str| Twin { e: crate::usage::entry(Path::new(n), false, 0x20, 0), facts: facts.clone(), gone: false };
        let mut c = Class { files: names.iter().map(twin).collect(), why: "" };
        c.arrange(&[]);
        c
    }

    /// Whatever is ticked, and whatever disappears, one copy that is there stays unticked.
    #[test]
    fn no_ticking_ever_takes_the_last_copy() {
        let mut seed = 1u64;
        let mut any = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n
        };
        for _ in 0..500 {
            let names: Vec<String> = (0..2 + any(6)).map(|i| format!(r"C:\{}\{i}", any(3))).collect();
            let mut c = class(&names.iter().map(|s| &**s).collect::<Vec<_>>());
            let mut ticks = HashSet::new();
            for _ in 0..30 {
                let one = PathBuf::from(&names[any(names.len())]);
                let first = c.files[0].path().to_path_buf();
                let on = any(3) > 0;
                let before = ticks.clone();
                let all = match any(4) {
                    0 => set_ticks(&c, &mut ticks, &|_| true, on),
                    1 => set_ticks(&c, &mut ticks, &|f| f.path() != first, on),
                    2 => set_ticks(&c, &mut ticks, &|f| f.path().parent() == one.parent(), on),
                    _ => set_ticks(&c, &mut ticks, &|f| f.path() == one, on),
                };
                assert!(c.there().any(|f| !ticks.contains(f.path())), "{ticks:?}");
                assert!(all || on);
                assert!(if on { ticks.is_superset(&before) } else { ticks.is_subset(&before) });
                if any(5) == 0 && c.there().count() > 2 {
                    let i = any(c.files.len());
                    c.files[i].gone = true;
                    keep_one(&c, &mut ticks);
                    assert!(c.there().any(|f| !ticks.contains(f.path())));
                }
            }
        }
    }

    // ---- the place ----

    /// A window without a screen that searches `d`; everything runs through at once.
    fn opened(d: &Dir) -> App {
        let _ = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
        std::thread::sleep(Duration::from_millis(50));
        let mut app = App::new(Loc::Folder(d.0.clone()));
        app.offscreen = true;
        (app.w, app.h) = (1200.0, 800.0);
        app.reload(None);
        open(&mut app, d.0.clone());
        app.relayout();
        app
    }

    /// The groups with their rows; "x" marks the ticked ones.
    fn rows_of(app: &App) -> Vec<String> {
        let t = app.tab();
        let mut v = Vec::new();
        for (i, e) in t.entries.iter().enumerate() {
            v.extend(t.groups.iter().filter(|g| g.start == i).map(|g| format!("{} ({})", g.label, g.len)));
            v.push(format!("{} {}\\{}", if ticked(t, i).unwrap() { "x" } else { "-" }, fsys::display_name(e.full.as_ref().unwrap().parent().unwrap()), e.name));
        }
        v
    }

    fn note(app: &mut App) -> String {
        app.status_note.take().map(|n| n.text).unwrap_or_default()
    }

    /// Two copies of one photo, three of a text.
    fn copies(name: &str) -> Dir {
        let d = Dir::new(name);
        d.file(r"foto\IMG.jpg", &[7; 5_000]);
        d.file(r"zal\IMG - kopie.jpg", &[7; 5_000]);
        (1..=3).for_each(|i| drop(d.file(&format!(r"text\{i}.txt"), &[8; 100])));
        d.file("jiný.txt", &[9; 100]);
        d
    }

    #[test]
    fn the_place_shows_the_groups_and_remembers_them() {
        let d = copies("place");
        let mut app = opened(&d);
        // (Sizes as this Windows writes them.)
        let (big, small) = (fsys::format_size(5_000), fsys::format_size(100));
        let all = [&format!("IMG.jpg, {big} (2)"), r"- foto\IMG.jpg", r"- zal\IMG - kopie.jpg", &format!("1.txt, {small} (3)"), r"- text\1.txt", r"- text\2.txt", r"- text\3.txt"];
        assert_eq!(rows_of(&app), all);
        assert_eq!((app.tab().loc.title().starts_with("Duplicity: "), app.tab().view), (true, crate::app::View::List));
        assert_eq!((advice(app.tab(), 0), advice(app.tab(), 1), advice(app.tab(), 2).is_empty()), ("Ponechat: původní název", "", false));
        assert_eq!(crate::paint::status_text(&app, app.cur), format!("2 skupiny, lze uvolnit {}", fsys::format_size(5_200)));
        assert_eq!(labels(&app).iter().map(|l| l.1).collect::<Vec<_>>(), [] as [bool; 0], "nothing is drawn yet");
        // The way back shows it again, with its ticks and without a new search.
        turn(&mut app, &[1]);
        d.file(r"text\4.txt", &[8; 100]);
        app.go(Loc::Folder(d.0.join("zal")));
        assert_eq!(app.tab().entries.len(), 1);
        app.back();
        let mut one = all.map(String::from);
        one[2] = r"x zal\IMG - kopie.jpg".into();
        assert_eq!(rows_of(&app), one);
        // So does another tab with the same place.
        app.new_tab(Loc::Duplicates(d.0.clone()));
        assert_eq!((rows_of(&app), app.tabs.len()), (one.to_vec(), 2));
        // F5 searches again, and nothing is ticked.
        app.ask_again();
        app.reload(None);
        assert_eq!(rows_of(&app)[3..], [&format!("1.txt, {small} (4)"), r"- text\1.txt", r"- text\2.txt", r"- text\3.txt", r"- text\4.txt"]);
        assert_eq!(app.tab().dups.found.as_ref().unwrap().ticked, (0, 0));
        app.up();
        assert_eq!(app.tab().loc, Loc::Folder(d.0.clone()));
        // A drive that goes takes what was found on it along.
        forget_drive(&fsys::root_key(&d.0).unwrap());
        assert!(LAST.with(|l| l.borrow().is_none()));
    }

    /// fm renames the searched folder or one in it: what was found there and ticked goes along, in the tab
    /// and in what is kept for the way back. A folder that takes the old name has nothing to do with it.
    #[test]
    fn what_was_found_goes_with_the_folder() {
        let d = Dir::new("follow");
        let _bin = Bin(&d);
        for n in [r"fotky\a\1.bin", r"fotky\b\1 - kopie.bin", r"fotky\b\1 - kopie (2).bin", r"jine\x.bin", r"jine\y.bin"] {
            d.file(n, &[n.starts_with("fotky") as u8; 3_000]);
        }
        (0..2).for_each(|i| drop(d.file(&format!(r"fotky\c{i}.txt"), b"text")));
        let mut app = opened(&d);
        open(&mut app, d.0.join("fotky"));
        let row = |app: &App, n: &str| app.tab().entries.iter().position(|e| e.name == n).unwrap();
        let k = row(&app, "1 - kopie.bin");
        turn(&mut app, &[k]);
        let was = rows_of(&app);
        assert_eq!((was.len(), app.tab().dups.found.as_ref().unwrap().ticked.0), (7, 1));
        let rename = |app: &mut App, from: &str, to: &str| crate::shell::rename(app, &d.0.join(from), to, |_, _, _, r| assert_eq!(r, Ok(())));
        rename(&mut app, "fotky", "fotky 2024");
        assert_eq!(app.tab().loc, Loc::Duplicates(d.0.join("fotky 2024")));
        let now: Vec<String> = was.iter().map(|r| r.replace(r"fotky\", r"fotky 2024\")).collect();
        assert_eq!(rows_of(&app), now);
        rename(&mut app, r"fotky 2024\b", "bb");
        let now: Vec<String> = now.iter().map(|r| r.replace(r" b\", r" bb\")).collect();
        assert_eq!(rows_of(&app), now);
        // One of the files: it is known to be the same only once it is read again.
        rename(&mut app, r"fotky 2024\bb\1 - kopie.bin", "2.bin");
        assert_eq!(app.tab().dups.found.as_ref().unwrap().ticks, HashSet::from([d.0.join(r"fotky 2024\bb\2.bin")]));
        // Left, renamed, and another folder gets the name.
        app.go(Loc::Folder(d.0.clone()));
        rename(&mut app, "fotky 2024", "stare");
        rename(&mut app, "jine", "fotky 2024");
        app.new_tab(Loc::Duplicates(d.0.join("fotky 2024")));
        assert_eq!(app.tab().entries.iter().map(|e| &*e.name).collect::<Vec<_>>(), ["x.bin", "y.bin"]);
        app.switch_tab(0);
        d.file(r"stare\c2.txt", b"text");
        open(&mut app, d.0.join("stare"));
        assert_eq!((app.tab().entries.len(), app.tab().dups.found.as_ref().unwrap().ticked.0), (5, 1), "not searched again");
        // And it can go.
        let f = app.tab().dups.found.as_ref().unwrap();
        let r = to_bin(HWND::default(), &parts(f.shown(), &f.ticks));
        assert_eq!((told(1, &r).0.as_str(), d.0.join(r"stare\bb\2.bin").exists()), ("Přesunut do koše 1 soubor.", false), "{r:?}");
    }

    /// An operation of fm's gets a folder whose files are being read, which begins again after it.
    #[test]
    fn a_folder_can_be_renamed_while_its_files_are_read() {
        use crate::preview::hold::tests as hold;
        let d = Dir::new("reads");
        for n in ["1", "2", "3"] {
            d.file(&format!(r"p\{n}"), &vec![7; 9 << 20]);
        }
        let found = |s: &Shared| s.now().found.iter().map(Vec::len).collect::<Vec<_>>();
        let root = d.0.clone();
        hold::waits(&d.0.join("p"), move || {
            let s = Shared::default();
            search(&root, false, &s);
            assert_eq!(found(&s), [3]);
        });
        // In the middle of the third one, when two are found already.
        let steps = |s: &Shared| s.now().steps;
        let plain = Shared::default();
        search(&d.0, false, &plain);
        let s = Arc::<Shared>::default();
        let (tx, rx) = std::sync::mpsc::channel::<std::sync::mpsc::Sender<()>>();
        *s.hook.lock().unwrap() = Some(Box::new(move |n, _| {
            if matches!(n.at, At::Bytes { done, .. } if done > 9 << 20) {
                let (back, wait) = std::sync::mpsc::channel();
                let _ = tx.send(back).is_ok() && wait.recv().is_ok();
            }
            false
        }));
        let (its, root) = (s.clone(), d.0.clone());
        let t = std::thread::spawn(move || search(&root, false, &its));
        hold::renamed_meanwhile(&d.0.join("p"), |step| {
            let first = rx.recv().unwrap();
            step();
            drop((first, rx));
        });
        t.join().unwrap();
        assert_eq!((found(&s), s.now().unread), (vec![3], 0));
        assert!(steps(&s) > steps(&plain), "it began again");
    }

    /// fm renames a folder in the one that is searched while files in it are compared: the paths the search
    /// has lead nowhere any more, so it begins anew. Also when its last word comes before that of the
    /// operation.
    #[test]
    fn a_folder_renamed_during_the_search_loses_no_group() {
        use crate::preview::hold::tests as hold;
        for word_first in [false, true] {
            let d = Dir::new(&format!("renamed-in-{word_first}"));
            [r"p\in\1", r"p\in\2"].iter().for_each(|n| drop(d.file(n, &vec![7; 9 << 20])));
            let mut app = opened(&d);
            app.tab_mut().loc = Loc::Duplicates(d.0.join("p"));
            let (s, id) = (Arc::<Shared>::default(), app.tab().id);
            (app.tab_mut().dups.found, app.tab_mut().dups.job) = (None, Some(Job { s: s.clone(), hwnd: 0 }));
            let (tx, rx) = std::sync::mpsc::channel();
            let (mut tx, from, to) = (Some(tx), d.0.join(r"p\in"), d.0.join(r"p\jinde"));
            let dir = from.clone();
            *s.hook.lock().unwrap() = Some(Box::new(move |n, _| {
                if matches!(n.at, At::Bytes { done, .. } if done > 0)
                    && let Some(tx) = tx.take()
                {
                    tx.send(()).unwrap();
                    hold::asked_for(&dir);
                }
                false
            }));
            let (its, root) = (s.clone(), d.0.join("p"));
            let t = std::thread::spawn(move || run(root, false, Vec::new(), &its));
            rx.recv().unwrap();
            let began = Instant::now();
            if word_first {
                crate::shell::rename_raw(&from, &to).unwrap();
            } else {
                crate::shell::rename(&mut app, &from, "jinde", |_, _, _, r| assert_eq!(r, Ok(())));
            }
            t.join().unwrap();
            arrived(&mut app, id, &s);
            if word_first {
                assert_eq!(rows_of(&app).len(), 0, "it found nothing at the old paths");
                crate::follow::done(Some(&mut app), &ops::Report { began: Some(began), ..ops::Report::of(&[Fact::Moved(from, to)]) });
            }
            let rows = rows_of(&app);
            assert!(rows.len() == 3 && rows[1..].iter().all(|r| r.contains(r"jinde\")), "word first: {word_first}, {rows:?}");
        }
    }

    /// A search that is under way begins anew where the folder is now.
    #[test]
    fn a_search_goes_on_in_the_renamed_folder() {
        let d = Dir::new("followjob");
        ["1", "2"].iter().for_each(|n| drop(d.file(&format!(r"p\{n}"), b"same")));
        let mut app = opened(&d);
        app.tab_mut().loc = Loc::Duplicates(d.0.join("p"));
        let s = Arc::<Shared>::default();
        (app.tab_mut().dups.found, app.tab_mut().dups.job) = (None, Some(Job { s: s.clone(), hwnd: 0 }));
        crate::shell::rename(&mut app, &d.0.join("p"), "q", |_, _, _, r| assert_eq!(r, Ok(())));
        assert!(s.stopped());
        assert_eq!((&app.tab().loc, app.tab().entries.len()), (&Loc::Duplicates(d.0.join("q")), 2));
    }

    /// F5 in one tab while another one has an older result of the same folder: a rename that breaks the search
    /// off does not bring the older one in its place.
    #[test]
    fn a_search_broken_off_is_not_replaced_by_the_result_of_another_tab() {
        let d = Dir::new("f5");
        ["1", "2", r"in\x"].iter().for_each(|n| drop(d.file(n, n.replace(['1', '2'], "same").as_bytes())));
        let mut app = opened(&d);
        app.new_tab(Loc::Duplicates(d.0.clone()));
        assert_eq!(app.tab().entries.len(), 2);
        d.file("3", b"same");
        let s = Arc::<Shared>::default();
        (app.tab_mut().dups.found, app.tab_mut().dups.job) = (None, Some(Job { s: s.clone(), hwnd: 0 }));
        crate::shell::rename(&mut app, &d.0.join("in"), "jinde", |_, _, _, r| assert_eq!(r, Ok(())));
        assert!(s.stopped());
        assert_eq!(app.tab().entries.len(), 3, "{:?}", rows_of(&app));
        assert_eq!(app.tabs[0].dups.found.as_ref().unwrap().shown().next().unwrap().files.len(), 2, "the other one keeps its own");
    }

    #[test]
    fn a_folder_with_nothing_or_that_is_not_there_says_so() {
        let d = Dir::new("empty");
        d.file("a", b"one");
        let mut app = opened(&d);
        assert_eq!((app.tab().entries.len(), empty(app.tab()).0, bar(app.tab())), (0, "Žádné duplicity", false));
        assert_eq!(crate::paint::status_text(&app, app.cur), "Žádné duplicity");
        open(&mut app, d.0.join("není"));
        assert!(app.tab().error.is_some() && app.tab().entries.is_empty() && !bar(app.tab()));
        assert_eq!(crate::paint::status_text(&app, app.cur), "");
    }

    #[test]
    fn a_tick_is_made_by_the_box_the_keys_and_the_menu_and_never_by_the_selection() {
        let d = copies("tick");
        let mut app = opened(&d);
        let ticks = |app: &App| (0..5).map(|i| if ticked(app.tab(), i).unwrap() { 'x' } else { '-' }).collect::<String>();
        let press = |app: &mut App, i: usize, col: SortKey| {
            let (_, x, w) = crate::columns::rects(app).into_iter().find(|c| c.0 == col).unwrap();
            let y = app.item_rect(i).cy();
            app.mouse_down(x + w / 2.0, y, false, false);
            app.mouse_up(x + w / 2.0, y, false, false);
        };
        press(&mut app, 3, SortKey::Location);
        assert_eq!((ticks(&app).as_str(), app.tab().sel.indices()), ("-----", vec![3]));
        // The box leaves the selection where it is.
        press(&mut app, 1, SortKey::Ticked);
        assert_eq!((ticks(&app).as_str(), app.tab().sel.indices()), ("-x---", vec![3]));
        // The last copy stays, and says so.
        press(&mut app, 0, SortKey::Ticked);
        assert_eq!((ticks(&app).as_str(), note(&mut app).as_str()), ("-x---", LAST_ONE));
        press(&mut app, 1, SortKey::Ticked);
        assert_eq!((ticks(&app).as_str(), note(&mut app).as_str()), ("-----", ""));
        // The second click of a quick pair is one too, on the selected row as on another.
        let (_, x, _) = crate::columns::rects(&app).into_iter().find(|c| c.0 == SortKey::Ticked).unwrap();
        for i in [3, 4] {
            let y = app.item_rect(i).cy();
            press(&mut app, i, SortKey::Ticked);
            app.down_on_row = true;
            app.second_press(x + 9.0, y, false, false);
            app.mouse_up(x + 9.0, y, false, false);
            assert_eq!((ticks(&app).as_str(), app.tab().sel.indices()), ("-----", vec![3]));
        }
        // Insert on one row, then on all: as many as can be, the first one stays.
        let insert = |app: &mut App| assert!(app.key(windows::Win32::UI::Input::KeyboardAndMouse::VK_INSERT, false, false, false));
        insert(&mut app);
        assert_eq!((ticks(&app).as_str(), app.tab().sel.indices()), ("---x-", vec![4]));
        app.tab_mut().sel.select_all();
        insert(&mut app);
        assert_eq!((ticks(&app).as_str(), note(&mut app).as_str()), ("-x-xx", LAST_ONE));
        app.tab_mut().sel.select_all();
        insert(&mut app);
        assert_eq!(ticks(&app), "-----");
        // The button: all but the suggested ones, then none.
        mark(&mut app, true);
        assert_eq!((ticks(&app).as_str(), acts(app.tab())[0].1.as_str(), acts(app.tab())[1].1.as_str()), ("-x-xx", "Zrušit označení", format!("Přesunout do koše (3, {})", fsys::format_size(5_200)).as_str()));
        mark(&mut app, false);
        assert_eq!((ticks(&app).as_str(), acts(app.tab())[0].1.as_str()), ("-----", "Označit navržené"));
        assert!(!acts(app.tab())[1].2);
        // All copies from a folder; the whole of a group is not possible.
        mark_folder(&mut app, &d.0.join("text"));
        assert_eq!((ticks(&app).as_str(), note(&mut app).as_str()), ("---xx", "Označeny 2 soubory."));
        mark_folder(&mut app, &d.0.join("text"));
        assert_eq!(note(&mut app), LAST_ONE);
        // Ticked first, group by group; then the suggested ones.
        app.set_sort(SortKey::Ticked);
        assert_eq!(rows_of(&app)[4..], [r"x text\2.txt", r"x text\3.txt", r"- text\1.txt"]);
        app.set_sort(SortKey::Advice);
        app.set_sort(SortKey::Advice);
        assert_eq!(rows_of(&app)[1..3], [r"- zal\IMG - kopie.jpg", r"- foto\IMG.jpg"]);
        // The menu has these rows and no others.
        app.tab_mut().sel.select_only(0);
        crate::shell::menudev::log();
        item_menu(&mut app, POINT::default());
        let log = crate::shell::menudev::log();
        for name in ["Otevřít", "Otevřít umístění souboru", "Rychlý náhled", "Označit do koše", "Označit kopie ze složky „zal“", "Kopírovat", "Kopírovat cestu", "Vlastnosti"] {
            assert!(log.contains(name), "{name}\n{log}");
        }
        for name in ["Vyjmout", "Přejmenovat", "Přesunout", "Odstranit", "Zabalit", "Vytvořit", "Rychlé akce"] {
            assert!(!log.contains(name), "{name}\n{log}");
        }
    }

    #[test]
    fn what_went_comes_back_with_undo() {
        let d = copies("undo");
        let _bin = Bin(&d);
        let mut app = opened(&d);
        let before = rows_of(&app);
        // Nothing ticked, nothing asked; and only the Bin.
        crate::shell::delete(&mut app, false);
        assert_eq!(note(&mut app), "Nejdřív označte, co se má přesunout do koše (Insert).");
        crate::shell::delete(&mut app, true);
        assert_eq!(note(&mut app), "Odsud jdou soubory jen do koše.");
        mark(&mut app, true);
        let parts = parts(app.tab().dups.found.as_ref().unwrap().shown(), &app.tab().dups.found.as_ref().unwrap().ticks);
        assert_eq!(question(&parts), format!("Přesunout do koše 3 soubory ({})? Od každého zůstane aspoň jedna kopie.", fsys::format_size(5_200)));
        throw(&mut app, parts);
        after_operation(&mut app);
        assert_eq!((app.tab().entries.len(), empty(app.tab()).0), (0, "Žádné duplicity"));
        assert!(d.0.join(r"foto\IMG.jpg").exists() && !d.0.join(r"zal\IMG - kopie.jpg").exists());
        assert_eq!(crate::undo::next(true).unwrap(), "přesun do koše 3 položek");
        crate::undo::undo(&mut app);
        assert!(note(&mut app).starts_with("Vráceno: "));
        // (The undo may have gone to the folder.)
        after_operation(&mut app);
        if app.tab().loc != Loc::Duplicates(d.0.clone()) {
            app.back();
        }
        assert_eq!(rows_of(&app), before);
        // Once more, although the times of what is back are not those of the search: read again.
        mark(&mut app, true);
        let f = app.tab().dups.found.as_ref().unwrap();
        assert!(!f.classes[0].files[1].facts.sure());
        let again = super::parts(f.shown(), &f.ticks);
        throw(&mut app, again);
        after_operation(&mut app);
        assert_eq!(app.tab().entries.len(), 0);
    }

    /// A copy that was turned elsewhere is no copy until it is turned back, and then it is read again
    /// before the other one goes.
    #[test]
    fn a_picture_that_is_turned_leaves_its_group_until_undo() {
        use crate::shell::{C_TURN_RIGHT, run_command};
        let d = Dir::new("turned");
        let _bin = Bin(&d);
        let jpg = crate::picture::tests::jpeg(Some(1), 40, 24);
        let (a, b) = (d.file(r"foto\a.jpg", &jpg), d.file(r"zal\b.jpg", &jpg));
        let mut app = opened(&d);
        assert_eq!(app.tab().entries.len(), 2);
        let mut other = App::new(Loc::Folder(d.0.join("foto")));
        other.offscreen = true;
        other.reload(None);
        other.tab_mut().sel.select_only(0);
        run_command(&mut other, C_TURN_RIGHT);
        assert!(std::fs::read(&a).unwrap() != jpg, "{}", note(&mut other));
        after_operation(&mut app);
        assert_eq!(app.tab().entries.len(), 0);
        crate::undo::undo(&mut other);
        assert!(std::fs::read(&a).unwrap() == jpg);
        after_operation(&mut app);
        assert_eq!(app.tab().entries.len(), 2);
        let f = app.tab().dups.found.as_ref().unwrap();
        assert_eq!(f.classes[0].files.iter().map(|f| (f.path().to_path_buf(), f.facts.sure())).collect::<HashSet<_>>(), [(a, false), (b, true)].into());
    }

    /// Ctrl+Y would move them with no copy looked at, and here the other one is something else by now.
    #[test]
    fn after_an_undo_it_is_not_done_again_blindly() {
        let d = copies("redo");
        let _bin = Bin(&d);
        let mut app = opened(&d);
        turn(&mut app, &[1]);
        let f = app.tab().dups.found.as_ref().unwrap();
        let one = parts(f.shown(), &f.ticks);
        throw(&mut app, one);
        assert!(!d.0.join(r"zal\IMG - kopie.jpg").exists());
        crate::undo::undo(&mut app);
        assert!(note(&mut app).starts_with("Vráceno: "));
        std::fs::write(d.0.join(r"foto\IMG.jpg"), "x").unwrap();
        assert_eq!(crate::undo::next(false), None);
        crate::undo::redo(&mut app);
        assert_eq!((note(&mut app).as_str(), std::fs::read(d.0.join(r"zal\IMG - kopie.jpg")).unwrap().len()), ("Není co opakovat.", 5_000));
    }

    /// Elsewhere the key does nothing, as in Explorer.
    #[test]
    fn insert_leaves_the_selection_of_other_places_alone() {
        let d = copies("insert");
        let mut app = App::new(Loc::Folder(d.0.join("text")));
        app.offscreen = true;
        app.reload(None);
        app.relayout();
        app.tab_mut().sel.select_only(0);
        assert!(!app.key(windows::Win32::UI::Input::KeyboardAndMouse::VK_INSERT, false, false, false));
        assert_eq!(app.tab().sel.indices(), [0]);
    }

    /// The list goes on living under an open menu: what was meant when it opened is done, to the same files.
    #[test]
    fn a_menu_does_what_it_said_to_the_files_it_was_opened_on() {
        use crate::shell::menudev::{MEANWHILE, log};
        let d = copies("menu");
        let mut app = opened(&d);
        let own: *mut App = &mut app;
        let meanwhile = |id: u32, f: Box<dyn FnOnce(&mut App)>| MEANWHILE.set(Some(Box::new(move || { f(unsafe { &mut *own }); id })));
        let ticks = |app: &App| rows_of(app).iter().filter_map(|r| r.strip_prefix("x ").map(str::to_string)).collect::<Vec<_>>();
        const TICK: u32 = 4;
        // The rows above it have gone.
        app.tab_mut().sel.select_only(2);
        let gone = d.0.join(r"foto\IMG.jpg");
        meanwhile(TICK, Box::new(move |app| {
            std::fs::remove_file(gone).unwrap();
            after_operation(app);
        }));
        item_menu(&mut app, POINT::default());
        assert_eq!((app.tab().entries.len(), ticks(&app)), (3, vec![r"text\1.txt".to_string()]));
        // It said "Zrušit označení", and it is not ticked any more.
        app.tab_mut().sel.select_only(0);
        meanwhile(TICK, Box::new(|app| turn(app, &[0])));
        log();
        item_menu(&mut app, POINT::default());
        assert!(log().contains("Zrušit označení") && ticks(&app).is_empty());
        // The same in the ⋯ menu of a narrow list.
        turn(&mut app, &[0]);
        let more = |app: &mut App| {
            *app.scope_rects.borrow_mut() = vec![Rect::new(0.0, 0.0, 1.0, 1.0)];
            log();
            crate::shell::more_menu(app);
            log()
        };
        let (mark, unmark) = (crate::shell::C_DUPS + 1, crate::shell::C_DUPS + 2);
        meanwhile(unmark, Box::new(|app| turn(app, &[0])));
        assert!(more(&mut app).contains("Zrušit označení") && ticks(&app).is_empty());
        meanwhile(mark, Box::new(|app| turn(app, &[1])));
        assert!(more(&mut app).contains("Označit navržené"));
        assert_eq!(ticks(&app), [r"text\2.txt", r"text\3.txt"]);
    }

    /// Of a group only what is there counts; the last one that is there is never ticked.
    #[test]
    fn what_disappears_leaves_the_list() {
        let d = copies("gone");
        let mut app = opened(&d);
        mark(&mut app, true);
        std::fs::remove_file(d.0.join(r"foto\IMG.jpg")).unwrap();
        std::fs::remove_file(d.0.join(r"text\1.txt")).unwrap();
        after_operation(&mut app);
        assert_eq!(rows_of(&app)[1..], [r"- text\2.txt", r"x text\3.txt"]);
        // Written to since.
        std::fs::write(d.0.join(r"text\3.txt"), "x").unwrap();
        after_operation(&mut app);
        assert_eq!((app.tab().entries.len(), app.tab().dups.found.as_ref().unwrap().ticked), (0, (0, 0)));
    }

    /// Also what went between its comparison and the end of the search.
    #[test]
    fn what_disappears_before_the_end_is_not_listed() {
        let d = copies("late");
        let mut app = App::new(Loc::Duplicates(d.0.clone()));
        app.offscreen = true;
        let s = Arc::<Shared>::default();
        app.tab_mut().dups.job = Some(Job { s: s.clone(), hwnd: 0 });
        run(d.0.clone(), false, Vec::new(), &s);
        std::fs::remove_file(d.0.join(r"foto\IMG.jpg")).unwrap();
        let id = app.tab().id;
        arrived(&mut app, id, &s);
        assert_eq!(rows_of(&app)[1..], [r"- text\1.txt", r"- text\2.txt", r"- text\3.txt"]);
        // Both are said of a ticked one that was to be kept.
        turn(&mut app, &[0]);
        let (why, at) = (advice(app.tab(), 0), crate::columns::location(&app.tab().entries[0]));
        assert!(why.starts_with("Ponechat"));
        assert_eq!([0, 1].map(|i| describe(app.tab(), i)), [format!("označeno do koše, {why}, {at}, "), format!("{at}, ")]);
    }

    /// A search in a tab behind another one ends with a note, and one nobody waits for any more ends.
    #[test]
    fn a_hidden_tab_goes_on_and_one_left_does_not() {
        let d = copies("hidden");
        let _ = opened(&d);
        let mut app = App::new(Loc::Duplicates(d.0.clone()));
        app.offscreen = true;
        app.tabs.push(Tab::new(Loc::Folder(d.0.clone()), crate::app::View::List));
        app.cur = 1;
        let s = Arc::<Shared>::default();
        app.tabs[0].dups.job = Some(Job { s: s.clone(), hwnd: 0 });
        run(d.0.clone(), false, Vec::new(), &s);
        let id = app.tabs[0].id;
        arrived(&mut app, id, &s);
        assert_eq!(note(&mut app), format!("Duplicity ve složce „{}“: 2 skupiny, lze uvolnit {}.", fsys::display_name(&d.0), fsys::format_size(5_200)));
        assert!(app.tabs[0].stale && app.tabs[0].dups.job.is_none() && app.tabs[0].dups.found.as_ref().unwrap().halt().is_none());
        // Closed or gone elsewhere; its news is nobody's then.
        let s = Arc::<Shared>::default();
        app.tabs[0].dups.job = Some(Job { s: s.clone(), hwnd: 0 });
        app.tabs[0].dups = State::default();
        assert!(s.stopped());
        run(d.0.clone(), false, Vec::new(), &s);
        arrived(&mut app, id, &s);
        assert_eq!((note(&mut app).as_str(), app.tabs[0].dups.found.is_none()), ("", true));
        // Its drive goes: what was found by then is shown, and not remembered.
        LAST.with(|l| l.take());
        let s = Arc::<Shared>::default();
        app.tabs[0].dups.job = Some(Job { s: s.clone(), hwnd: 0 });
        leave_drive(&mut app.tabs[0], &fsys::root_key(&d.0).unwrap());
        assert!(s.stopped());
        run(d.0.clone(), false, Vec::new(), &s);
        arrived(&mut app, id, &s);
        assert_eq!(app.tabs[0].dups.found.as_ref().unwrap().halt().unwrap(), "Zastaveno.");
        app.tabs[0].dups = State::default();
        assert!(LAST.with(|l| l.borrow().is_none()));
    }

    /// The folder may be a link to the drive.
    #[test]
    fn a_drive_behind_a_link_takes_the_search_and_its_result_along() {
        let (_d, link) = crate::links::tests::elsewhere("dups");
        let mut app = App::new(Loc::Duplicates(link.join("a")));
        let s = Arc::<Shared>::default();
        app.tabs[0].dups.job = Some(Job { s: s.clone(), hwnd: 0 });
        LAST.with(|l| l.replace(Some(Found { root: link.join("a"), ..Default::default() })));
        for (root, over) in [(r"M:\", false), (r"N:\", true)] {
            leave_drive(&mut app.tabs[0], root);
            forget_drive(root);
            assert_eq!((s.stopped(), app.tabs[0].dups.leaves, LAST.with(|l| l.borrow().is_none())), (over, over, over), "{root}");
        }
    }

    /// Pulled out without a word: another one may come under its letter. What was found elsewhere stays.
    #[test]
    fn a_drive_that_is_gone_takes_its_results_along() {
        let (d, link) = crate::links::tests::elsewhere("dups-out");
        let found = |root: PathBuf| Some(Found { root, ..Default::default() });
        let last = || LAST.with(|l| l.borrow().as_ref().map(|f| f.root.clone()));
        LAST.with(|l| l.replace(found(d.0.clone())));
        let mut app = App::new(Loc::Duplicates(link.join("a")));
        app.offscreen = true;
        app.tabs[0].dups.found = found(link.join("a"));
        crate::win::follow_drives_in(&mut app, fsys::gone);
        assert_eq!((&app.tab().loc, last()), (&Loc::Computer, Some(d.0.clone())));
        // Its page was left before.
        LAST.with(|l| l.replace(found(link.join("a"))));
        crate::win::follow_drives_in(&mut app, fsys::gone);
        assert_eq!(last(), None);
    }

    /// „Aktualizovat“ of the menu and the palette is F5.
    #[test]
    fn the_command_searches_again_as_the_key_does() {
        let d = copies("refresh");
        let mut app = opened(&d);
        for k in 4..6 {
            turn(&mut app, &[1]);
            d.file(&format!(r"text\{k}.txt"), &[8; 100]);
            if k == 4 { app.key(windows::Win32::UI::Input::KeyboardAndMouse::VK_F5, false, false, false); } else { crate::shell::run_command(&mut app, crate::shell::cmd::REFRESH) }
            assert_eq!((app.tab().entries.len(), app.tab().dups.found.as_ref().unwrap().ticked), (k + 2, (0, 0)), "{k}");
        }
    }

    #[test]
    fn a_fitted_column_shows_the_whole_advice() {
        let d = copies("fit");
        let mut app = opened(&d);
        let w = app.gfx().unwrap().measure(advice(app.tab(), 0), Font::Body);
        assert!(w > 60.0);
        crate::columns::fit(&mut app, SortKey::Advice);
        let now = app.tab().cols.iter().find(|c| c.0 == SortKey::Advice).unwrap().1;
        // (The painter leaves 8 on both sides.)
        assert!(now >= w + 16.0 && now < w + 40.0, "{now} for {w}");
    }

    /// Groups past the limit wait for their turn, and nothing is done to what is not on show.
    #[test]
    fn a_thousand_groups_at_most() {
        let twin = |p: String, size: u64| Twin { e: crate::usage::entry(Path::new(&p), false, 0x20, 1), facts: Facts { volume: 1, id: None, size, written: 1, changed: None, links: 1 }, gone: false };
        let found = (0..1_200).map(|i| (0..2).map(|k| twin(format!(r"X:\{k}\{i}.txt"), 5_000 - i)).collect()).collect();
        let mut f = Found { classes: classes(found, &[]), root: r"X:\".into(), ..Default::default() };
        f.count();
        assert_eq!(f.summary(), format!("Zobrazeno 1\u{a0}000 z 1\u{a0}200 skupin, lze uvolnit {}", fsys::format_size((3_801..=5_000).sum())));
        f.set(&|_, _| true, true);
        assert_eq!((f.ticked.0, parts(f.shown(), &f.ticks).len()), (1_000, 1_000));
        let mut app = App::new(Loc::Duplicates(r"X:\".into()));
        app.offscreen = true;
        crate::viewstore::enter(app.tab_mut(), false);
        app.tab_mut().dups.found = Some(f);
        app.reload(None);
        assert_eq!((app.tab().entries.len(), app.tab().groups.len()), (2_000, 1_000));
        let id = app.tab().id;
        settle(&mut app, id, &HashMap::from([(PathBuf::from(r"X:\0\3.txt"), false)]));
        assert_eq!((app.tab().entries.len(), app.tab().dups.found.as_ref().unwrap().ticked.0), (2_000, 999));
        assert_eq!(app.tab().groups.last().unwrap().label, format!("1000.txt, {}", fsys::format_size(4_000)));
    }

    /// Two groups with files of one name and size have two headers.
    #[test]
    fn headers_are_told_apart() {
        let d = Dir::new("heads");
        for (n, b) in [("a", 1), ("b", 1), ("c", 2), ("d", 2)] {
            d.file(&format!(r"{n}\foto.jpg"), &[b; 2_048]);
        }
        let app = opened(&d);
        assert_eq!(app.tab().groups.iter().map(|g| g.label.as_str()).collect::<Vec<_>>(), [format!("foto.jpg, {}", fsys::format_size(2_048)), format!("foto.jpg, {} (2)", fsys::format_size(2_048))]);
    }

    #[test]
    fn a_narrow_list_keeps_the_boxes() {
        let d = copies("narrow");
        let mut app = opened(&d);
        let mut at = |w: f32| {
            (app.w, app.sidebar_on, app.preview_on) = (w, false, false);
            app.relayout();
            let v = crate::columns::shown(&app);
            assert_eq!(crate::paint::list_width(&app), app.lay.body.w, "{w}: {v:?}");
            v.iter().map(|c| c.0).collect::<Vec<_>>()
        };
        use SortKey::*;
        assert_eq!(at(1200.0), [Name, Ticked, Location, Advice, Modified, Size]);
        assert_eq!(at(420.0), [Name, Ticked, Location]);
        assert_eq!(at(260.0), [Name, Ticked]);
    }

    /// A disk that does not answer keeps the worker, not the user: "Zastavit" ends it at once, with
    /// what was proven by then.
    #[test]
    fn it_stops_also_while_the_disk_does_not_answer() {
        let d = copies("stuck");
        let s = Arc::<Shared>::default();
        // The second group is reached, and there it stands.
        *s.hook.lock().unwrap() = Some(Box::new(|n, _| n.found.len() == 1 && matches!(n.at, At::Bytes { done: 5_000, .. })));
        let (root, worker) = (d.0.clone(), s.clone());
        let run = std::thread::spawn(move || run(root, false, Vec::new(), &worker));
        while s.now().found.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
        }
        s.stop();
        run.join().unwrap();
        let f = s.now().end.take().unwrap();
        assert_eq!((f.groups, f.halt().unwrap()), (1, format!("Zastaveno. Porovnáno {}.", amount(5_000, 5_200))));
        s.go.store(true, Ordering::Relaxed);
    }

    #[test]
    fn it_says_how_far_it_is() {
        const GB: u64 = 1 << 30;
        let says = |at| going_on(&Sofar { at, ..Default::default() });
        assert_eq!(says(At::Names), "Hledají se soubory stejné velikosti…");
        assert_eq!(says(At::Starts { done: 3_120, of: 12_400 }), "Porovnávají se začátky: 3\u{a0}120 z 12\u{a0}400");
        assert_eq!(says(At::Bytes { done: 142 * GB / 10, of: 86 * GB }), format!("Porovnává se obsah: {} z 86\u{a0}GB", fsys::decimal("14.2".into())));
        for (done, of, text) in [(0, 500, "0 z 500\u{a0}B"), (0, 86 * GB, "0 z 86\u{a0}GB"), (GB, 3 * GB / 2, "1.0 z 1.5\u{a0}GB"), (2 * GB, 2 * GB, "2 z 2\u{a0}GB")] {
            assert_eq!(amount(done, of), fsys::decimal(text.into()));
        }
        let f = |stopped: Option<&str>| {
            let mut t = Tab::new(Loc::Duplicates(r"C:\".into()), crate::app::View::List);
            t.dups.found = Some(Found { stopped: stopped.map(str::to_string), online: 214, unread: 3, ..Default::default() });
            t
        };
        assert_eq!(status(&f(None)), "Žádné duplicity, jen online: 214, nepřečteno: 3");
        assert_eq!(status(&f(Some("14,2 z 86 GB"))), "Zastaveno. Porovnáno 14,2 z 86 GB, jen online: 214, nepřečteno: 3");
        assert_eq!(empty(&f(None)), ("Žádné duplicity", "Soubory od 1 MB, bez složek Windows a programů.".into()));
        assert_eq!(empty(&f(Some(""))).0, "Hledání je zastavené");
        LAST.with(|l| l.take());
    }
}
