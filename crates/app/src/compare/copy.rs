//! Copying what one of two compared folders has more or newer into the other one. The order is what
//! keeps every file safe: new versions are copied whole beside the old ones, only then the old ones go
//! into the Recycle Bin, and a new one takes its place without replacing anything. Never older over
//! newer, and nothing is deleted.
use super::{Diff, Kind, at, judge, on_fat};
use crate::app::App;
use crate::fsys::{self, Entry};
use crate::progress;
use crate::shell::ops::{self, Fact, Item, Report};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::Foundation::HWND;

/// What came of it, for the words at the end.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct Outcome {
    /// Items that are there now.
    pub copied: usize,
    /// Old versions that stayed as they were.
    pub kept: usize,
    /// No longer missing or older when their turn came.
    pub changed: usize,
    /// New versions whose old one is in the bin and whose name somebody took: they wait under „~fm-“.
    pub stuck: Vec<PathBuf>,
    /// Copies nobody needs and that could not be removed.
    pub litter: Vec<PathBuf>,
    /// The tags of the old versions, for the new ones.
    pub tags: Vec<(PathBuf, u8)>,
    /// Why one of the folders cannot be reached.
    pub blocked: Option<String>,
}

/// A newer file and the older one whose place it takes.
struct Swap {
    src: PathBuf,
    old: PathBuf,
    tmp: PathBuf,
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
    let mut out = Outcome::default();
    for root in roots {
        if let Some(code) = fsys::Ways::default().blocked(root) {
            let hr = windows::core::HRESULT::from_win32(code);
            out.blocked = Some(ops::reason(hr));
            return (ops::failed(root.clone(), None, hr), out);
        }
    }
    let fat = roots.iter().any(|r| on_fat(r));
    // Names of its own, even where a file to be copied is called like one of ours.
    let theirs: HashSet<String> = plan.iter().map(|d| ops::key(&at(to, &d.rel))).collect();
    let (mut items, mut swaps, mut used) = (Vec::new(), Vec::new(), HashSet::new());
    for d in plan.iter().filter(|d| d.taken(side)) {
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
        let mut name = old.name.clone();
        let tmp = loop {
            let p = crate::shell::aside(dir, &name);
            if !theirs.contains(&ops::key(&p)) && used.insert(ops::key(&p)) {
                break p;
            }
            name = ops::name(&p);
        };
        items.push(Item::onto(src.clone(), &tmp));
        swaps.push(Swap { src, old: dst.with_file_name(&old.name), tmp });
    }
    if items.is_empty() {
        return (Report::default(), out);
    }
    let mut r = ops::run(owner, ops::Kind::Copy, items);
    let ours = |p: &Path| used.contains(&ops::key(p));
    // Only what the engine says it made is ours to touch.
    let made: HashSet<String> = r.facts.iter().filter_map(|f| if let Fact::Created(p) = f { Some(ops::key(p)).filter(|k| used.contains(k)) } else { None }).collect();
    r.facts.retain(|f| !matches!(f, Fact::Created(p) if ours(p)));
    r.made.retain(|p| !ours(p));
    out.copied = r.made.len();
    let mut ready = Vec::new();
    for s in swaps {
        if !made.contains(&ops::key(&s.tmp)) {
            out.kept += 1;
            out.litter.extend(ops::there(&s.tmp).then_some(s.tmp));
        } else if r.cancelled || !whole(&s, side, fat) {
            out.kept += 1;
            out.litter.extend((!remove(&s.tmp)).then_some(s.tmp));
        } else {
            ready.push(s);
        }
    }
    if !ready.is_empty() {
        exchange(owner, ready, &mut r, &mut out);
    }
    (r, out)
}

/// The copy is all of its source as that is now, and the one it takes the place of is still older.
fn whole(s: &Swap, side: usize, fat: bool) -> bool {
    let (kind, [src, _]) = now([&s.src, &s.old], side, fat);
    let copy = fsys::entry_of(&s.tmp);
    let same = src.zip(copy).is_some_and(|(a, b)| a.size == b.size && a.modified.abs_diff(b.modified) <= super::SAME_TIME);
    // (Somebody deleted the old one meanwhile: the new one comes all the same.)
    same && matches!(kind, Kind::Newer(k) | Kind::Only(k) if k == side)
}

/// The old versions go into the bin and the new ones take their places.
fn exchange(owner: HWND, ready: Vec<Swap>, r: &mut Report, out: &mut Outcome) {
    let tags: Vec<u8> = ready.iter().map(|s| crate::tags::mask(&s.old)).collect();
    let (there, gone): (Vec<_>, Vec<_>) = ready.iter().partition(|s| ops::there(&s.old));
    let missing: HashSet<String> = gone.iter().map(|s| ops::key(&s.old)).collect();
    // Where there is no bin it asks before anything goes for good; after a no the old one stays.
    let items = there.iter().map(|s| Item::new(&s.old));
    #[cfg(test)]
    let items = items.filter(|i| !NO.with_borrow(|no| no.contains(&i.src)));
    let items: Vec<Item> = items.collect();
    let b = if items.is_empty() { Report::default() } else { ops::run(owner, ops::Kind::Recycle, items) };
    let binned: HashSet<String> = b.facts.iter().filter_map(|f| if let Fact::Recycled(p, _) = f { Some(ops::key(p)) } else { None }).collect();
    let nuked: HashSet<String> = b.nuked.iter().map(|p| ops::key(p)).collect();
    // Undo goes backwards: the new versions leave before the old ones come back.
    r.facts.splice(0..0, b.facts);
    r.nuked.extend(b.nuked);
    r.failed.extend(b.failed);
    r.cancelled |= b.cancelled;
    #[cfg(test)]
    BETWEEN.with(|f| f.take().into_iter().for_each(|f| f()));
    for (s, mask) in ready.into_iter().zip(tags) {
        let k = ops::key(&s.old);
        // (An administrator's process says nothing: then only the disk knows.)
        if !binned.contains(&k) && !nuked.contains(&k) && !missing.contains(&k) && ops::there(&s.old) {
            out.kept += 1;
            out.litter.extend((!remove(&s.tmp)).then_some(s.tmp));
            continue;
        }
        // Where only an administrator may rename, or a virus scan has the new file open, the engine does
        // it, as with every rename. It does not replace either: it asks for another name.
        let put = crate::shell::rename_now(owner, &s.tmp, s.old.file_name().unwrap_or_default());
        let end = put.facts.iter().find_map(|f| if let Fact::Moved(_, to) = f { Some(to.clone()) } else { None });
        r.failed.extend(put.failed);
        let place = match end {
            Some(p) if ops::same(&p, &s.old) => {
                out.copied += 1;
                out.tags.extend((mask != 0).then(|| (s.old.clone(), mask)));
                r.made.push(s.old.clone());
                s.old
            }
            p => {
                let p = p.unwrap_or(s.tmp);
                out.stuck.push(p.clone());
                p
            }
        };
        // Without the old one there is no way back: the new one stays on Ctrl+Z.
        if binned.contains(&k) || missing.contains(&k) {
            r.facts.push(Fact::Created(place));
        } else {
            r.unsure |= !nuked.contains(&k);
        }
    }
}

#[cfg(test)]
thread_local! {
    /// What another program does between the bin and the new version's taking its place.
    static BETWEEN: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    /// Old versions with no bin about which the user said no: the engine leaves them alone then.
    static NO: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Deletes a copy of ours that is not needed. False: it may still be there.
fn remove(p: &Path) -> bool {
    use windows::Win32::Storage::FileSystem::{DeleteFileW, FILE_ATTRIBUTE_NORMAL, SetFileAttributesW};
    let _away = crate::preview::let_go([p]);
    let w = fsys::wide_path(p);
    let name = windows::core::PCWSTR(w.as_ptr());
    // A virus scan has a new file open for a moment.
    [0, 0, 200, 1000].into_iter().any(|ms| {
        std::thread::sleep(Duration::from_millis(ms));
        let gone = unsafe { DeleteFileW(name) }.is_ok() || !ops::there(p) && fsys::Ways::default().blocked(p).is_none();
        // It may be read-only like its source.
        let _ = gone || unsafe { SetFileAttributesW(name, FILE_ATTRIBUTE_NORMAL) }.is_ok();
        gone
    })
}

/// The operation in a window: one step for Ctrl+Z.
pub fn start(app: &App, roots: [PathBuf; 2], side: usize, plan: Vec<Diff>) {
    let sources: Vec<PathBuf> = plan.iter().map(|d| at(&roots[side], &d.rel)).collect();
    let what = crate::shell::what("kopírování", &sources);
    let known = progress::Plan { kind: Some(ops::Kind::Copy), sources, target: Some(roots[1 - side].clone()) };
    let out = Arc::new(Mutex::new(Outcome::default()));
    let its = out.clone();
    let work = move |h| {
        let (r, o) = run(h, &roots, side, &plan);
        *its.lock().unwrap() = o;
        r
    };
    let after = move |app: Option<&mut App>, r: &Report| {
        let o = std::mem::take(&mut *out.lock().unwrap());
        // The old versions have taken theirs into the bin by now.
        for i in 0..8 {
            let v: Vec<PathBuf> = o.tags.iter().filter(|t| t.1 & 1 << i != 0).map(|t| t.0.clone()).collect();
            if !v.is_empty() {
                crate::tags::add(&v, i);
            }
        }
        // What the engine has left half done is said already.
        let Some(app) = app.filter(|_| r.torn.is_empty() && r.half.is_empty()) else { return };
        let (text, bad) = o.note(r.cancelled);
        if bad { app.fail(&text) } else { app.note(&text) }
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

/// „~fm-a.txt“ a další (2)
fn named(v: &[PathBuf]) -> String {
    let more = if v.len() > 1 { format!(" a další ({})", v.len() - 1) } else { String::new() };
    format!("„{}“{more}", ops::name(&v[0]))
}

impl Outcome {
    /// The note at the end, and whether it is bad news.
    pub fn note(&self, cancelled: bool) -> (String, bool) {
        if let Some(why) = &self.blocked {
            return (format!("Zkopírovat se nepodařilo: {why}."), true);
        }
        let mut v: Vec<String> = cancelled.then(|| "Zrušeno.".into()).into_iter().collect();
        if self.copied > 0 || !cancelled {
            v.push(new_items(self.copied));
        }
        if cancelled && self.copied > 0 {
            v.push("Vrátíte je Ctrl+Z.".into());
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
        if !self.stuck.is_empty() {
            v.push(format!("Nová verze zůstala jako {}, přejmenovat ji nešlo, původní je v koši.", named(&self.stuck)));
        }
        if !self.litter.is_empty() {
            v.push(format!("Nepotřebnou kopii {} se nepodařilo smazat.", named(&self.litter)));
        }
        (v.join(" "), !self.stuck.is_empty() || !self.litter.is_empty())
    }
}

#[cfg(test)]
#[path = "copy_tests.rs"]
mod tests;
