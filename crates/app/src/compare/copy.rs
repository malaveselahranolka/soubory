//! Copying what one of two compared folders has more or newer into the other one. The order is what
//! keeps every file safe: new versions are copied whole beside the old ones, only then the old ones go
//! into the Recycle Bin, and a new one takes its place without replacing anything. Never older over
//! newer, and nothing is deleted.
use super::{Diff, Kind, at, judge, on_fat};
use crate::app::App;
use crate::fsys::{self, Entry};
use crate::progress;
use crate::shell::ops::{self, Fact, Item, Report};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::Foundation::HWND;
use windows::core::HRESULT;

/// What came of it, for the words at the end.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct Outcome {
    /// Items that are there now.
    pub copied: usize,
    /// Of these the ones Ctrl+Z leaves: their old version is not in the bin.
    pub fixed: usize,
    /// Old versions that were deleted for good, after a yes.
    pub lost: usize,
    /// Old versions that stayed as they were.
    pub kept: usize,
    /// No longer missing or older when their turn came.
    pub changed: usize,
    /// New versions whose old one is gone and that could not take its name: they wait under „~fm-“.
    /// With it, whether the old one is in the bin.
    pub stuck: Vec<(PathBuf, bool)>,
    /// Copies nobody needs and that could not be removed.
    pub litter: Vec<PathBuf>,
    /// The drive is out: nobody knows what is left on it.
    pub away: bool,
    /// The tags of the old versions, for the new ones.
    pub tags: Vec<(PathBuf, u8)>,
    /// Why one of the folders cannot be reached.
    pub blocked: Option<String>,
    /// The folder it all went to, by its real name.
    pub to: PathBuf,
}

/// A newer file and the older one whose place it takes.
struct Swap {
    src: PathBuf,
    old: PathBuf,
    tmp: PathBuf,
    /// Size and time of the old one when it was found older for the last time. None: it was gone.
    seen: Option<(u64, u64)>,
}

/// How a pair of items is now: from `side` and there.
fn now([src, to]: [&Path; 2], side: usize, fat: bool) -> (Kind, [Option<Entry>; 2]) {
    let both = [src, to].map(fsys::entry_of);
    let item = |k: usize| both[k].as_ref().map(|e| super::Item { dir: e.is_dir, size: e.size, modified: e.modified, link: crate::walk::is_link([src, to][k].parent().unwrap_or(src), e) });
    let kind = if side == super::LEFT { judge(item(0), item(1), fat) } else { judge(item(1), item(0), fat) };
    (kind, both)
}

/// Copies `plan` from `roots[side]` to the other folder. The work of an operation, on its thread.
pub fn run(owner: HWND, roots: &[PathBuf; 2], side: usize, plan: &[Diff]) -> (Report, Outcome) {
    // The engine reports real names, never short ones.
    let roots = &roots.each_ref().map(|r| crate::shell::long_form(r));
    let (from, to) = (&roots[side], &roots[1 - side]);
    let mut out = Outcome { to: to.clone(), ..Default::default() };
    progress::looks_at(roots);
    for root in roots {
        if let Some(code) = fsys::Ways::default().blocked(root) {
            let hr = HRESULT::from_win32(code);
            out.blocked = Some(ops::reason(hr));
            return (ops::failed(root.clone(), None, hr), out);
        }
    }
    if let Some(root) = roots.iter().find(|r| super::missing(r)) {
        out.blocked = Some(format!("složka „{}“ neexistuje nebo byla přesunuta", ops::name(root)));
        return (ops::failed(root.clone(), None, HRESULT::from_win32(2)), out);
    }
    let fat = roots.iter().any(|r| on_fat(r));
    // Names of its own, even where a file to be copied is called like one of ours.
    let theirs: HashSet<String> = plan.iter().map(|d| ops::key(&at(to, &d.rel))).collect();
    let (mut items, mut swaps, mut used) = (Vec::new(), Vec::new(), HashSet::new());
    for d in plan.iter().filter(|d| d.taken(side)) {
        progress::alive();
        if progress::cancelled() {
            return (Report { cancelled: true, ..Default::default() }, out);
        }
        // The disk may have changed since the walk.
        let (src, dst) = (at(from, &d.rel), at(to, &d.rel));
        let (kind, [Some(new), old]) = now([&src, &dst], side, fat) else {
            out.changed += 1;
            continue;
        };
        if kind != d.kind || new.is_dir != d.dir {
            out.changed += 1;
            continue;
        }
        let dir = dst.parent().unwrap_or(to);
        let Some(old) = old else {
            items.push(Item::into(src, dir));
            continue;
        };
        // Beside the old one, under a name no other has.
        let real = super::real_name(&dst).unwrap_or(old.name);
        let mut name = real.clone();
        let tmp = loop {
            let p = crate::shell::aside(dir, &name);
            if !theirs.contains(&ops::key(&p)) && used.insert(ops::key(&p)) {
                break p;
            }
            name = ops::name(&p);
        };
        items.push(Item::onto(src.clone(), &tmp));
        swaps.push(Swap { src, old: dst.with_file_name(&real), tmp, seen: None });
    }
    if items.is_empty() {
        return (Report::default(), out);
    }
    #[cfg(test)]
    QUEUED.take().into_iter().for_each(|f| f());
    // In the queue or a pause something may come to where nothing was: that is nobody's to replace.
    let came: Rc<RefCell<HashSet<String>>> = Rc::default();
    let its = came.clone();
    let free = move |to: &Path| {
        let free = !ops::there(to);
        its.borrow_mut().extend((!free).then(|| ops::key(to)));
        free
    };
    let mut r = ops::only_if(free, || ops::run(owner, ops::Kind::Copy, items));
    out.changed += came.borrow().difference(&used).count();
    let ours = |p: &Path| used.contains(&ops::key(p));
    // Only what the engine says it made is ours to touch.
    let made: HashSet<String> = r.facts.iter().filter_map(|f| if let Fact::Created(p) = f { Some(ops::key(p)).filter(|k| used.contains(k)) } else { None }).collect();
    r.facts.retain(|f| !matches!(f, Fact::Created(p) if ours(p)));
    r.made.retain(|p| !ours(p));
    out.copied = r.made.len();
    let mut ready = Vec::new();
    for mut s in swaps {
        progress::alive();
        if !made.contains(&ops::key(&s.tmp)) {
            out.kept += 1;
            out.litter.extend((!came.borrow().contains(&ops::key(&s.tmp)) && ops::there(&s.tmp)).then_some(s.tmp));
        } else if r.cancelled || !whole(&mut s, side, fat) {
            out.kept += 1;
            out.litter.extend((!remove(&s.tmp)).then_some(s.tmp));
        } else {
            ready.push(s);
        }
    }
    if !ready.is_empty() {
        exchange(owner, ready, &mut r, &mut out);
    }
    out.away = !used.is_empty() && fsys::Ways::default().blocked(to).is_some();
    (r, out)
}

/// The copy is all of its source as that is now, and the one it takes the place of is still older.
fn whole(s: &mut Swap, side: usize, fat: bool) -> bool {
    let (kind, [src, old]) = now([&s.src, &s.old], side, fat);
    s.seen = old.map(|e| (e.size, e.modified));
    let copy = fsys::entry_of(&s.tmp);
    let same = src.zip(copy).is_some_and(|(a, b)| a.size == b.size && a.modified.abs_diff(b.modified) <= super::SAME_TIME);
    // (Somebody deleted the old one meanwhile: the new one comes all the same.)
    same && matches!(kind, Kind::Newer(k) | Kind::Only(k) if k == side)
}

/// The old versions go into the bin and the new ones take their places.
fn exchange(owner: HWND, ready: Vec<Swap>, r: &mut Report, out: &mut Outcome) {
    #[cfg(test)]
    BEFORE.take().into_iter().for_each(|f| f());
    let tags: Vec<u8> = ready.iter().map(|s| crate::tags::mask(&s.old)).collect();
    let (there, gone): (Vec<_>, Vec<_>) = ready.iter().inspect(|_| progress::alive()).partition(|s| ops::there(&s.old));
    let missing: HashSet<String> = gone.iter().map(|s| ops::key(&s.old)).collect();
    // Somebody may go on with an old version since it was compared: while the others were, while a
    // question stands, or before another try.
    let seen: HashMap<String, _> = there.iter().map(|s| (ops::key(&s.old), s.seen)).collect();
    let same = move |p: &Path| seen.get(&ops::key(p)).is_none_or(|was| *was == fsys::entry_of(p).map(|e| (e.size, e.modified)));
    // Where there is no bin it asks before anything goes for good; after a no the old one stays.
    let items: Vec<Item> = there.iter().map(|s| Item::new(&s.old)).collect();
    let b = if items.is_empty() { Report::default() } else { ops::only_if(same, || ops::run_bin_first(owner, items)) };
    let mut binned: HashMap<String, PathBuf> = b.facts.iter().filter_map(|f| if let Fact::Recycled(p, bin) = f { Some((ops::key(p), bin.clone())) } else { None }).collect();
    let nuked: HashSet<String> = b.nuked.iter().map(|p| ops::key(p)).collect();
    out.lost = nuked.len();
    // Undo goes backwards: the new versions leave, the old ones come back, and then the other copies
    // leave, which may be too big for the bin.
    r.facts.extend(b.facts);
    r.nuked.extend(b.nuked);
    r.failed.extend(b.failed);
    r.cancelled |= b.cancelled;
    #[cfg(test)]
    BETWEEN.take().into_iter().for_each(|f| f());
    // The names are free now. What needs an administrator for that, or is just being scanned, is left
    // to the engine, all of it at once; it replaces nothing either.
    let (mut put, mut rest) = (HashMap::new(), Vec::new());
    let mut free = Vec::new();
    for (s, mask) in ready.into_iter().zip(tags) {
        progress::alive();
        let k = ops::key(&s.old);
        // (An administrator's process says nothing: then only the disk knows.)
        if !binned.contains_key(&k) && !nuked.contains(&k) && !missing.contains(&k) && ops::there(&s.old) {
            out.kept += 1;
            out.litter.extend((!remove(&s.tmp)).then_some(s.tmp));
            continue;
        }
        let in_use = |hr: &HRESULT| matches!(hr.0 as u32 & 0xFFFF, 32 | 33) && !ops::there(&s.old);
        let mut done = Ok(());
        patiently(|| {
            done = crate::shell::rename_raw(&s.tmp, &s.old);
            !done.as_ref().is_err_and(in_use)
        });
        match done {
            Ok(()) => drop(put.insert(k, s.old.clone())),
            Err(hr) if (hr.0 as u32 & 0xFFFF == 5 || in_use(&hr)) && !ops::there(&s.old) => rest.push(Item::onto(&s.tmp, &s.old)),
            Err(hr) => r.failed.extend(ops::failed(s.tmp.clone(), Some(s.old.clone()), hr).failed),
        }
        free.push((s, mask));
    }
    if !rest.is_empty() {
        // Also after a cancel, or neither version would have the name.
        progress::aside();
        let its = progress::regardless(|| ops::run(owner, ops::Kind::Rename, rest));
        for f in &its.facts {
            if let Fact::Moved(from, to) = f
                && let Some((s, _)) = free.iter().find(|x| ops::same(&x.0.tmp, from))
            {
                put.insert(ops::key(&s.old), to.clone());
            }
        }
        r.failed.extend(its.failed);
    }
    for (s, mask) in free {
        progress::alive();
        let k = ops::key(&s.old);
        // The new one never became free: the old one gets its place back.
        if !put.contains_key(&k)
            && let Some(bin) = binned.get(&k)
            && crate::undo::put_back(bin, &s.old)
        {
            binned.remove(&k);
            r.facts.retain(|f| !matches!(f, Fact::Recycled(p, _) if ops::key(p) == k));
            out.kept += 1;
            out.litter.extend((!remove(&s.tmp)).then_some(s.tmp));
            continue;
        }
        let place = match put.remove(&k) {
            Some(p) if ops::same(&p, &s.old) => {
                out.copied += 1;
                out.fixed += (!binned.contains_key(&k) && !missing.contains(&k)) as usize;
                out.tags.extend((mask != 0).then(|| (p.clone(), mask)));
                r.made.push(p.clone());
                p
            }
            // (Asked by the engine, the user may have given it another name.)
            p => {
                let p = p.unwrap_or(s.tmp);
                out.stuck.push((p.clone(), binned.contains_key(&k)));
                p
            }
        };
        // Without the old one there is no way back: the new one stays on Ctrl+Z.
        if binned.contains_key(&k) || missing.contains(&k) {
            binned.get(&k).into_iter().for_each(|bin| r.pair(&place, bin));
            r.facts.push(Fact::Created(place));
        } else {
            r.unsure |= !nuked.contains(&k);
        }
    }
}

#[cfg(test)]
thread_local! {
    /// What another program does while the copy waits for its turn.
    static QUEUED: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    /// What another program does to an old version once that was looked at for the last time.
    static BEFORE: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    /// What another program does between the bin and the new version's taking its place.
    static BETWEEN: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    /// What another program does while something is tried again.
    static LATER: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

/// A virus scan has a new file open for a moment: tries `f` again until it is done.
pub fn patiently(mut f: impl FnMut() -> bool) -> bool {
    [0, 0, 200, 1000].into_iter().any(|ms| {
        std::thread::sleep(Duration::from_millis(ms));
        #[cfg(test)]
        if ms > 0 {
            LATER.take().into_iter().for_each(|f| f());
        }
        f()
    })
}

/// Deletes a copy of ours that is not needed. False: it may still be there.
fn remove(p: &Path) -> bool {
    use windows::Win32::Storage::FileSystem::{DeleteFileW, FILE_ATTRIBUTE_NORMAL, SetFileAttributesW};
    let _away = crate::preview::let_go([p]);
    let w = fsys::wide_path(p);
    let name = windows::core::PCWSTR(w.as_ptr());
    patiently(|| {
        let gone = unsafe { DeleteFileW(name) }.is_ok() || !ops::there(p) && fsys::Ways::default().blocked(p).is_none();
        // It may be read-only like its source.
        let _ = gone || unsafe { SetFileAttributesW(name, FILE_ATTRIBUTE_NORMAL) }.is_ok();
        gone
    })
}

/// The folders between which copies run, in all windows.
static RUNNING: Mutex<Vec<Arc<[PathBuf; 2]>>> = Mutex::new(Vec::new());

/// Such a copy, from its start until its end is known.
pub struct Running(Arc<[PathBuf; 2]>);

impl Running {
    pub fn new(roots: &[PathBuf; 2]) -> Running {
        let r = Arc::new(roots.clone().map(|p| PathBuf::from(super::key(&p))));
        RUNNING.lock().unwrap().push(r.clone());
        Running(r)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.lock().unwrap().retain(|r| !Arc::ptr_eq(r, &self.0));
    }
}

/// A copy runs in one of these folders, around it or below it.
pub fn runs_in(roots: &[PathBuf; 2]) -> bool {
    let roots = roots.each_ref().map(|p| PathBuf::from(super::key(p)));
    RUNNING.lock().unwrap().iter().flat_map(|r| r.iter()).any(|a| roots.iter().any(|b| a.starts_with(b) || b.starts_with(a)))
}

/// The operation in a window: one step for Ctrl+Z.
pub fn start(app: &App, roots: [PathBuf; 2], side: usize, plan: Vec<Diff>) {
    let sources: Vec<PathBuf> = plan.iter().map(|d| at(&roots[side], &d.rel)).collect();
    let what = crate::shell::what("kopírování", &sources);
    let known = progress::Plan { kind: Some(ops::Kind::Copy), sources, target: Some(roots[1 - side].clone()), ..Default::default() };
    let out = Arc::new(Mutex::new(Outcome::default()));
    let its = out.clone();
    let running = Running::new(&roots);
    let work = move |h| {
        let (r, o) = run(h, &roots, side, &plan);
        *its.lock().unwrap() = o;
        r
    };
    let after = move |app: Option<&mut App>, r: &Report| {
        let mut o = std::mem::take(&mut *out.lock().unwrap());
        // The old versions have taken theirs into the bin by now.
        crate::tags::kept(std::mem::take(&mut o.tags));
        for p in o.stuck.iter().map(|s| &s.0).chain(&o.litter) {
            crate::prefs::log(&format!("comparing: left {}", p.display()));
        }
        let (text, bad) = o.note(&o.to, r.cancelled);
        drop(running);
        match app {
            Some(app) if bad => app.fail(&text),
            // What the engine has left half done is said already.
            Some(app) if r.torn.is_empty() && r.half.is_empty() => app.note(&text),
            Some(_) => {}
            // Its window is closed: what is left lying about is said in another one.
            None => {
                let mut once = Some(text).filter(|_| bad);
                crate::win::for_each_other_app(HWND::default(), |a| once.take().into_iter().for_each(|t| a.fail(&t)));
            }
        }
    };
    crate::undo::run_plan(app.hwnd, what, known, work, Box::new(after));
}

// ---- words ----------------------------------------------------------------------------------------

fn new_items(n: usize) -> String {
    match n {
        1 => "Zkopírována 1 položka.".into(),
        2..=4 => format!("Zkopírovány {n} položky."),
        _ => format!("Zkopírováno {} položek.", crate::search::thousands(n)),
    }
}

/// „podsložka\~fm-a.txt“ a další (2)
fn named(root: &Path, mut v: impl Iterator<Item = impl AsRef<Path>>) -> Option<String> {
    let first = v.next()?;
    let first = first.as_ref();
    let more = match v.count() {
        0 => String::new(),
        n => format!(" a další ({n})"),
    };
    Some(format!("„{}“{more}", first.strip_prefix(root).unwrap_or(first).display()))
}

impl Outcome {
    /// The note at the end, and whether it is bad news. `root`: the folder it all went to.
    pub fn note(&self, root: &Path, cancelled: bool) -> (String, bool) {
        if let Some(why) = &self.blocked {
            return (format!("Zkopírovat se nepodařilo: {why}."), true);
        }
        let mut v: Vec<String> = cancelled.then(|| "Zrušeno.".into()).into_iter().collect();
        if self.copied > 0 || !cancelled {
            v.push(new_items(self.copied));
        }
        if cancelled {
            match self.copied - self.fixed {
                0 => {}
                _ if self.fixed == 0 => v.push("Vrátíte je Ctrl+Z.".into()),
                n => v.push(format!("Ctrl+Z vrátí {} z nich.", crate::search::thousands(n))),
            }
            match self.lost {
                0 => {}
                1 => v.push("1 starší verze je smazaná natrvalo.".into()),
                n @ 2..=4 => v.push(format!("{n} starší verze jsou smazané natrvalo.")),
                n => v.push(format!("{} starších verzí je smazaných natrvalo.", crate::search::thousands(n))),
            }
        }
        match self.kept {
            0 => {}
            1 => v.push("1 starší verze zůstala beze změny.".into()),
            n @ 2..=4 => v.push(format!("{n} starší verze zůstaly beze změny.")),
            n => v.push(format!("{} starších verzí zůstalo beze změny.", crate::search::thousands(n))),
        }
        match self.changed {
            0 => {}
            1 => v.push("1 položka se mezitím změnila a zůstala, jak je.".into()),
            n @ 2..=4 => v.push(format!("{n} položky se mezitím změnily a zůstaly, jak jsou.")),
            n => v.push(format!("{} položek se mezitím změnilo a zůstalo, jak jsou.", crate::search::thousands(n))),
        }
        if let Some(names) = named(root, self.stuck.iter().map(|s| &s.0)) {
            let bin = if self.stuck.iter().all(|s| s.1) { ", původní je v koši" } else { "" };
            v.push(format!("Nová verze zůstala jako {names}, přejmenovat ji nešlo{bin}."));
        }
        if let Some(names) = named(root, self.litter.iter()) {
            v.push(format!("Nepotřebnou kopii {names} se nepodařilo smazat."));
        }
        if self.away {
            v.push("Cílová složka přestala odpovídat, mohly v ní zůstat soubory „~fm-…“.".into());
        }
        (v.join(" "), self.away || !self.stuck.is_empty() || !self.litter.is_empty())
    }
}

#[cfg(test)]
#[path = "copy_tests.rs"]
pub mod tests;
