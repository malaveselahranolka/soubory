//! File operations through the shell's copy engine, with what really happened to each item.
//! The engine asks about conflicts and shows progress; a sink writes down every result, and
//! undo, tags and messages work only from that record, never from guesses about paths.
use super::*;
use crate::progress;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
#[cfg(not(test))]
use std::sync::LazyLock;
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, Weak, atomic::AtomicUsize, atomic::Ordering::SeqCst};
use std::time::{Duration, Instant};
#[cfg(not(test))]
use windows::Win32::System::Registry::HKEY_CURRENT_USER;
use windows::Win32::System::Registry::{HKEY, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Controls::*;
use windows_core::implement;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Recycle,
    Delete,
    Copy,
    Move,
    /// Within its folder; `name` is the new name.
    Rename,
    /// `src` is the folder to make.
    NewDir,
}

#[derive(Clone, Debug, Default)]
pub struct Item {
    pub src: PathBuf,
    /// Copy and Move: the folder it goes to.
    pub dir: Option<PathBuf>,
    /// Its name there, when it changes.
    pub name: Option<OsString>,
}

impl Item {
    pub fn new(src: impl Into<PathBuf>) -> Item {
        Item { src: src.into(), ..Default::default() }
    }
    pub fn into(src: impl Into<PathBuf>, dir: &Path) -> Item {
        Item { src: src.into(), dir: Some(dir.to_path_buf()), name: None }
    }
    /// The exact path `src` should end up at.
    pub fn onto(src: impl Into<PathBuf>, to: &Path) -> Item {
        Item { src: src.into(), dir: to.parent().map(Path::to_path_buf), name: to.file_name().map(OsStr::to_os_string) }
    }

    pub fn target(&self, kind: Kind) -> Option<PathBuf> {
        let name = self.name.clone().or_else(|| self.src.file_name().map(OsStr::to_os_string));
        match kind {
            Kind::Copy | Kind::Move => Some(self.dir.as_ref()?.join(name?)),
            Kind::Rename => Some(self.src.parent()?.join(name?)),
            Kind::NewDir => Some(self.src.clone()),
            _ => None,
        }
    }
}

/// One thing that changed on the disk, exact enough to be reversed.
#[derive(Clone, Debug, PartialEq)]
pub enum Fact {
    /// Moved or renamed.
    Moved(PathBuf, PathBuf),
    /// New here: a copy, a new file.
    Created(PathBuf),
    /// A folder made around other items; reversed only when it is empty again.
    NewDir(PathBuf),
    /// A folder that went away empty (its items were merged elsewhere).
    DirGone(PathBuf),
    /// In the bin as this very `$R…` file.
    Recycled(PathBuf, PathBuf),
    /// A picture turned in its file, to the right by so many quarters: its size and time since then,
    /// and the time before.
    Turned { path: PathBuf, quarters: u8, stamp: (u64, std::time::SystemTime), before: std::time::SystemTime },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Failed {
    pub src: PathBuf,
    /// Where it was going (its folder and name there), so that a retry does just this item. In an exchange
    /// ([`run_exchange`]) the other version, when that is the one that could not be moved.
    pub to: Option<PathBuf>,
    pub hr: i32,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub facts: Vec<Fact>,
    pub failed: Vec<Failed>,
    /// Files that took the place of others; those are gone for good.
    pub replaced: Vec<PathBuf>,
    /// Deleted for good.
    pub nuked: Vec<PathBuf>,
    /// Left alone: by the user in a conflict, or as another file than the one meant (`only_if`).
    pub skipped: usize,
    pub cancelled: bool,
    /// Something happened that the engine did not report exactly.
    pub unsure: bool,
    /// Where the asked-for items ended up.
    pub made: Vec<PathBuf>,
    /// Items that did not go into the bin and stay where they are: there is none, it has no room for them,
    /// or nobody can tell.
    pub no_bin: Vec<PathBuf>,
    /// Source folders of a move that are still there with what stayed behind, and the new folder with the
    /// rest, when this operation has made it.
    pub left: Vec<(PathBuf, Option<PathBuf>)>,
    /// Files in the target that were to be replaced and are gone: the engine deletes the old one
    /// first, and what it has written of the new one when it is cancelled or cannot go on.
    pub torn: Vec<PathBuf>,
    /// Files in the target that are neither the old one nor the new one, as they were left: somebody
    /// had them open, so the engine could only write over them and did not get to the end.
    pub half: Vec<(PathBuf, Stamp)>,
    /// It went only because of what was looked at right before it. Taken back, it cannot be done again
    /// without that: Ctrl+Y does not offer it.
    pub once: bool,
    /// The two versions of each exchanged file, by the `key` of the place where one lies the place of the other,
    /// in the bin or not. Undo takes one of two away only while it has the other.
    pub other: HashMap<String, PathBuf>,
    /// When the operation began, before it looked at anything. None: a moment ago.
    pub began: Option<Instant>,
    /// The folders among what was moved, where they are now (`follow::folders`).
    pub folders: HashSet<PathBuf>,
}

/// The size of a file and when it was written.
type Stamp = (u64, u64);

fn stamp(p: &Path) -> Option<Stamp> {
    use std::os::windows::fs::MetadataExt;
    std::fs::symlink_metadata(p).ok().map(|m| (m.file_size(), m.last_write_time()))
}

impl Report {
    /// What an operation says that did just this, a moment ago.
    #[cfg(test)]
    pub fn of(facts: &[Fact]) -> Report {
        Report { facts: facts.to_vec(), folders: crate::follow::folders(facts), ..Default::default() }
    }

    fn add(&mut self, r: Report) {
        let covered: Vec<PathBuf> = self.facts.iter().filter_map(|f| if let Fact::Created(p) = f { Some(p.clone()) } else { None }).collect();
        self.facts.extend(r.facts.into_iter().filter(|f| !matches!(f, Fact::Created(p) if covered.iter().any(|c| p != c && p.starts_with(c)))));
        self.replaced.extend(r.replaced);
        self.nuked.extend(r.nuked);
        self.skipped += r.skipped;
        self.cancelled |= r.cancelled;
        self.unsure |= r.unsure;
        self.made.extend(r.made);
        self.left.extend(r.left);
        self.failed.extend(r.failed);
        self.no_bin.extend(r.no_bin);
        self.torn.extend(r.torn);
        self.half.extend(r.half);
    }

    /// Two versions of one file, where they lie (`other`).
    pub fn pair(&mut self, a: &Path, b: &Path) {
        self.other.insert(key(a), b.to_path_buf());
        self.other.insert(key(b), a.to_path_buf());
    }

    /// The folder `d` is gone, and `to`, which this operation has made, has all that was in it and nothing else
    /// of ours: that is one move, if not at once, for undo and whoever else follows it.
    fn whole(&mut self, d: PathBuf, to: PathBuf) {
        let (from, new) = (key(&d), key(&to));
        let tail = |p: &Path, d: &str| key(p).strip_prefix(d).filter(|t| t.is_empty() || t.starts_with('\\')).map(str::to_string);
        let gone = self.facts.iter().any(|f| matches!(f, Fact::DirGone(p) if same(p, &d)));
        if !gone || self.facts.iter().any(|f| matches!(f, Fact::Moved(a, b) if tail(a, &from) != tail(b, &new))) {
            return;
        }
        self.facts.retain(|f| match f {
            Fact::Moved(p, _) | Fact::DirGone(p) => tail(p, &from).is_none(),
            Fact::NewDir(p) => tail(p, &new).is_none(),
            _ => true,
        });
        self.facts.push(Fact::Moved(d, to));
    }

    /// After a new try: a torn file that is there now was replaced after all. The engine saw nothing
    /// in its way this time and calls it new.
    fn refilled(&mut self) {
        let (now, torn) = std::mem::take(&mut self.torn).into_iter().partition(|p| there(p));
        self.torn = torn;
        let now: Vec<PathBuf> = now;
        self.facts.retain(|f| !matches!(f, Fact::Created(p) if now.iter().any(|n| same(n, p))));
        self.replaced.extend(now);
        self.half.retain(|(p, was)| stamp(p).as_ref() == Some(was));
    }
}

/// Why nothing of Windows' may touch `p`: it would take another item, the twin without the dot at the end
/// ([`fsys::odd`]). Codes of our own, as [`NO_BIN`]. Everything that hands a path to the shell or to a
/// program asks here first.
pub fn mistaken(p: &Path) -> Option<HRESULT> {
    fsys::odd(p).then(|| HRESULT(if p.parent().is_some_and(fsys::odd) { ODD_DIR } else { ODD_NAME }))
}

/// `mistaken` as a sentence, about the first of these.
pub fn no_use(paths: &[PathBuf]) -> Option<String> {
    paths.iter().find_map(|p| Some(format!("S položkou „{}“ to nejde: {}.", name(p), reason(mistaken(p)?))))
}

const ODD_NAME: i32 = 0xA027_0002_u32 as i32;
const ODD_DIR: i32 = 0xA027_0003_u32 as i32;
const ODD_TARGET: i32 = 0xA027_0004_u32 as i32;

fn is_mistaken(hr: i32) -> bool {
    matches!(hr, ODD_NAME | ODD_DIR | ODD_TARGET)
}

/// The item that Windows' engine means by `p`, a path it wrote itself, when it is an [`fsys::odd`] one.
/// It leaves out the dot at the end. A folder it cannot find something in is not found itself, so then the
/// one in its way.
fn odd_one(p: &Path) -> Option<PathBuf> {
    if fsys::odd(p) {
        return Some(p.to_path_buf());
    }
    let (dir, bare) = (p.parent()?, |p: &Path| name(p).trim_end_matches(['.', ' ']).to_lowercase());
    fsys::list_all(dir).ok()?.iter().map(|e| e.path_in(dir)).find(|o| fsys::odd(o) && bare(o) == bare(p)).or_else(|| odd_in(p))
}

fn odd_in(dir: &Path) -> Option<PathBuf> {
    if !attrs(dir).is_some_and(|a| a & FILE_ATTRIBUTE_DIRECTORY.0 != 0 && a & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0) {
        return None;
    }
    let all: Vec<PathBuf> = fsys::list_all(dir).ok()?.iter().map(|e| e.path_in(dir)).collect();
    all.iter().find(|p| fsys::odd(p)).cloned().or_else(|| all.iter().find_map(|p| odd_in(p)))
}

pub fn attrs(p: &Path) -> Option<u32> {
    let w = fsys::wide_path(p);
    let a = unsafe { GetFileAttributesW(PCWSTR(w.as_ptr())) };
    (a != u32::MAX).then_some(a)
}

/// Whether anything is at `p`, asked by a path of any length and without following links.
pub fn there(p: &Path) -> bool {
    attrs(p).is_some()
}

fn is_dir(p: &Path) -> bool {
    attrs(p).is_some_and(|a| a & FILE_ATTRIBUTE_DIRECTORY.0 != 0)
}

// ---- what the engine reports ---------------------------------------------------------------------

const PENDING: i32 = 0x0027_000B; // asked about later, reported again then
pub const IGNORED: i32 = 0x0027_0005; // the user skipped it
/// Written down for an item the engine would have deleted for good. A code of our own (the
/// customer bit), which nothing else in an operation says.
const NO_BIN: i32 = 0xA027_0001_u32 as i32;
thread_local! {
    /// See [`only_if`].
    static ONLY_IF: RefCell<Option<Box<dyn Fn(&Path) -> bool>>> = const { RefCell::new(None) };
    /// See [`run_exchange`].
    static BACK: RefCell<Option<Box<Back>>> = const { RefCell::new(None) };
}

/// `f` deletes only what `ok` agrees to at the very moment, after every question and with every new
/// try, and copies only to where it agrees. The rest is skipped. (Most programs save by putting a new file
/// in the place of the old one, also between two tries. An administrator's process does not ask.)
pub fn only_if<R>(ok: impl Fn(&Path) -> bool + 'static, f: impl FnOnce() -> R) -> R {
    ONLY_IF.set(Some(Box::new(ok)));
    let r = f();
    ONLY_IF.take();
    r
}

fn may_go(p: &Path) -> bool {
    ONLY_IF.with_borrow(|ok| ok.as_ref().is_none_or(|ok| ok(p)))
}

/// What the engine is told then: it leaves the item alone and goes on (at an unknown code it
/// would give up the whole operation).
const LEAVE_IT: HRESULT = HRESULT(0x8027_0002_u32 as i32);
const TO_BIN: u32 = 0x80; // TSF_DELETE_RECYCLE_IF_POSSIBLE
const BIN_NOT_FOUND: HRESULT = HRESULT(0x8027_003A_u32 as i32); // COPYENGINE_E_RECYCLE_BIN_NOT_FOUND

fn is_cancel(hr: i32) -> bool {
    matches!(hr as u32, 0x8027_0000 | 0x8027_0001 | 0x8007_04C7 | 0x8000_4004)
}

pub fn is_denied(hr: i32) -> bool {
    matches!(hr as u32, 0x8007_0005 | 0x8027_0002 | 0x8027_0021 | 0x8027_0022)
}

/// COPYENGINE_E_RECYCLE_…: the bin does not take it.
fn not_for_bin(hr: i32) -> bool {
    matches!(hr as u32, 0x8027_0035..=0x8027_0038 | 0x8027_003A)
}

pub fn is_locked(hr: i32) -> bool {
    matches!(hr as u32, 0x8027_0027 | 0x8027_0028 | 0x8007_0020 | 0x8007_0021)
}

/// The item itself is not there (once `find_out` has asked about its drive).
pub fn is_gone(hr: i32) -> bool {
    matches!(hr as u32, 0x8007_0002 | 0x8007_0003 | 0x8027_0023)
}

struct Event {
    src: PathBuf,
    /// The place it was sent to, and what was there before (attributes).
    want: Option<PathBuf>,
    before: Option<u32>,
    to: Option<PathBuf>,
    dir: bool,
    hr: i32,
}

#[implement(IFileOperationProgressSink)]
struct Sink {
    kind: Kind,
    /// Source as the engine writes it -> its real path, target, what the target was, folder.
    open: RefCell<HashMap<PathBuf, (PathBuf, Option<PathBuf>, Option<u32>, bool)>>,
    events: RefCell<Vec<Event>>,
    /// What it already took, and where to: `events` would be walked anew for every file of a big copy.
    taken: RefCell<HashSet<(PathBuf, Option<PathBuf>)>>,
    /// Files in the way of a copy or a move that is not finished: what they were like (None: it did not
    /// touch them), the source, and whether it surely wrote to them. By the place, one source may go to two.
    replacing: RefCell<HashMap<PathBuf, (Option<Stamp>, PathBuf, bool)>>,
    /// The engine's count of its work, before the item it is at and now.
    work: Cell<(u32, u32)>,
    /// Items the engine said it would recycle.
    to_bin: RefCell<HashSet<String>>,
    /// Items it was not let to delete for good.
    refused: RefCell<HashSet<String>>,
    /// The item it was just not let to take another one for.
    stray: RefCell<Option<PathBuf>>,
    /// Windows asks before anything goes for good.
    warns: bool,
}

/// Whether the engine wrote to a file it did not replace after all, when its count of work says nothing:
/// that moves with whole megabytes. But the file has the size of the new one at once (or none, when there
/// is no room for it). After a skip that may be a file as long as the new one that its own program wrote to.
fn wrote(hr: i32, was: Option<Stamp>, now: Option<Stamp>, new: Option<Stamp>) -> bool {
    let (Some(was), Some(now)) = (was, now) else { return false };
    match hr {
        IGNORED => now.0 != was.0 && new.is_some_and(|n| n.0 == now.0),
        // It could not open it.
        _ if matches!(hr as u32, 0x8027_0022 | 0x8027_0028) => false,
        _ => now != was && (now.0 == 0 || new.is_none_or(|n| n.0 == now.0)),
    }
}

fn fs_path(i: &Ref<IShellItem>) -> Option<PathBuf> {
    path_of(i.as_ref()?)
}

fn path_of(i: &IShellItem) -> Option<PathBuf> {
    unsafe {
        let p = i.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = OsString::from_wide(p.as_wide());
        CoTaskMemFree(Some(p.0 as *const c_void));
        Some(s.into())
    }
}

impl Sink {
    fn pre(&self, i: &Ref<IShellItem>, dir: Option<PathBuf>, name: &PCWSTR) {
        let Some(raw) = fs_path(i) else { return };
        let src = long_form(&raw);
        let name = if name.is_null() { OsString::new() } else { OsString::from_wide(unsafe { name.as_wide() }) };
        let want = dir.map(|d| {
            let d = long_form(&d);
            if name.is_empty() { d.join(src.file_name().unwrap_or_default()) } else { d.join(name) }
        });
        // Renaming a.txt to A.TXT finds itself.
        let before = want.as_ref().filter(|w| !same(w, &src)).and_then(|w| attrs(w));
        let dir = is_dir(&src);
        if let Some(w) = want.as_ref().filter(|_| before.is_some() && !dir) {
            self.replacing.borrow_mut().entry(w.clone()).or_insert_with(|| (stamp(w), src.clone(), false));
        }
        self.work.set((self.work.get().1, self.work.get().1));
        self.open.borrow_mut().insert(raw, (src, want, before, dir));
    }

    /// In a folder that is copied, the engine takes "x.txt" once more for "x.txt." and would ask whether
    /// to replace the first copy by the second, and the other file would be missing without a word.
    fn astray(&self, i: &Ref<IShellItem>) -> Result<()> {
        let Some(raw) = fs_path(i) else { return Ok(()) };
        let open = self.open.borrow();
        let Some((src, want, ..)) = open.get(&raw) else { return Ok(()) };
        let odd = if fsys::odd(src) || self.taken.borrow().contains(&(src.clone(), want.clone())) { odd_one(src) } else { None };
        let r = if odd.is_some() { Err(Error::from_hresult(LEAVE_IT)) } else { Ok(()) };
        *self.stray.borrow_mut() = odd;
        r
    }

    fn post(&self, i: &Ref<IShellItem>, hr: HRESULT, made: &Ref<IShellItem>) {
        let Some(raw) = fs_path(i) else { return };
        let (src, want, before, dir) = self.open.borrow().get(&raw).cloned().unwrap_or((raw, None, None, false));
        // One asked about later: the next Pre… says what it is like then. One that failed, or was skipped
        // (after an error too), is a matter of ours only when the engine wrote to it: otherwise whoever
        // has it open writes on, while a question stands and later. So it is looked at right now.
        if let Some(w) = &want {
            let mut replacing = self.replacing.borrow_mut();
            let worked = self.work.get().0 != self.work.get().1;
            match replacing.get_mut(w) {
                Some(r) if is_cancel(hr.0) => r.2 = worked,
                Some(r) if hr.is_err() || hr.0 == IGNORED => {
                    r.2 = worked || wrote(hr.0, r.0, stamp(w), stamp(&r.1));
                    r.0 = r.0.filter(|_| r.2);
                }
                _ => drop(replacing.remove(w)),
            }
        }
        let to = fs_path(made).map(|p| long_form(&p));
        #[cfg(test)]
        crate::undo::BINNED.lock().unwrap().extend(to.clone().filter(|p| crate::undo::deleted(p)));
        if self.kind == Kind::Recycle && to.is_some() {
            DELETED.fetch_add(1, SeqCst);
        }
        // (One without a twin is not found by the engine at all.)
        let odd = self.stray.take().or_else(|| if is_gone(hr.0) { odd_one(&src) } else { None });
        if let Some(odd) = odd {
            let want = want.map(|w| w.with_file_name(odd.file_name().unwrap_or_default()));
            return self.events.borrow_mut().push(Event { src: odd, want, before, to: None, dir, hr: ODD_NAME });
        }
        let hr = match () {
            _ if self.refused.borrow_mut().remove(&key(&src)) => NO_BIN,
            _ if hr == LEAVE_IT && !may_go(want.as_deref().unwrap_or(&src)) => IGNORED,
            _ => hr.0,
        };
        if hr >= 0 && hr != PENDING {
            self.taken.borrow_mut().insert((src.clone(), want.clone()));
        }
        self.events.borrow_mut().push(Event { src, want, before, to, dir, hr });
    }
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _hr: HRESULT) -> Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _f: u32, i: Ref<IShellItem>, name: &PCWSTR) -> Result<()> {
        let dir = fs_path(&i).and_then(|p| p.parent().map(Path::to_path_buf));
        self.pre(&i, dir, name);
        Ok(())
    }
    fn PostRenameItem(&self, _f: u32, i: Ref<IShellItem>, _n: &PCWSTR, hr: HRESULT, made: Ref<IShellItem>) -> Result<()> {
        self.post(&i, hr, &made);
        Ok(())
    }
    fn PreMoveItem(&self, _f: u32, i: Ref<IShellItem>, d: Ref<IShellItem>, name: &PCWSTR) -> Result<()> {
        self.pre(&i, fs_path(&d), name);
        self.astray(&i)
    }
    fn PostMoveItem(&self, _f: u32, i: Ref<IShellItem>, _d: Ref<IShellItem>, _n: &PCWSTR, hr: HRESULT, made: Ref<IShellItem>) -> Result<()> {
        self.post(&i, hr, &made);
        Ok(())
    }
    fn PreCopyItem(&self, _f: u32, i: Ref<IShellItem>, d: Ref<IShellItem>, name: &PCWSTR) -> Result<()> {
        self.pre(&i, fs_path(&d), name);
        self.astray(&i)?;
        let to = fs_path(&i).and_then(|raw| self.open.borrow().get(&raw)?.1.clone());
        if to.is_none_or(|to| may_go(&to)) { Ok(()) } else { Err(Error::from_hresult(LEAVE_IT)) }
    }
    fn PostCopyItem(&self, _f: u32, i: Ref<IShellItem>, _d: Ref<IShellItem>, _n: &PCWSTR, hr: HRESULT, made: Ref<IShellItem>) -> Result<()> {
        self.post(&i, hr, &made);
        Ok(())
    }
    fn PreDeleteItem(&self, f: u32, i: Ref<IShellItem>) -> Result<()> {
        self.pre(&i, None, &PCWSTR::null());
        let src = fs_path(&i).map(|p| long_form(&p)).unwrap_or_default();
        if !may_go(&src) {
            return Err(Error::from_hresult(LEAVE_IT));
        }
        if self.kind != Kind::Recycle {
            return Ok(());
        }
        if f & TO_BIN != 0 {
            self.to_bin.borrow_mut().insert(key(&src));
            return Ok(());
        }
        // Something inside a folder that was on its way to the bin: the folder did not fit (long
        // names, too big), and the shell has just asked and heard yes.
        if src.ancestors().skip(1).any(|a| self.to_bin.borrow().contains(&key(a))) {
            return Ok(());
        }
        // A server has no bin, and no bin takes a path this long: Windows has asked about exactly
        // this. (When some of it was on its way to a bin, the question was about something else.)
        let root = fsys::root_key(&src);
        if self.warns && (fsys::is_remote(&src) || long(&src)) && !self.to_bin.borrow().iter().any(|b| fsys::root_key(Path::new(b)) == root) {
            return Ok(());
        }
        self.refused.borrow_mut().insert(key(&src));
        Err(Error::from_hresult(LEAVE_IT))
    }
    fn PostDeleteItem(&self, _f: u32, i: Ref<IShellItem>, hr: HRESULT, made: Ref<IShellItem>) -> Result<()> {
        self.post(&i, hr, &made);
        Ok(())
    }
    fn PreNewItem(&self, _f: u32, _d: Ref<IShellItem>, _n: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostNewItem(&self, _f: u32, d: Ref<IShellItem>, n: &PCWSTR, _t: &PCWSTR, _a: u32, hr: HRESULT, made: Ref<IShellItem>) -> Result<()> {
        let name = if n.is_null() { String::new() } else { unsafe { n.to_string() }.unwrap_or_default() };
        let src = fs_path(&d).map(|d| long_form(&d).join(name)).unwrap_or_default();
        let to = fs_path(&made).map(|p| long_form(&p));
        self.events.borrow_mut().push(Event { src, want: None, before: None, to, dir: true, hr: hr.0 });
        Ok(())
    }
    fn UpdateProgress(&self, _total: u32, done: u32) -> Result<()> {
        self.work.set((self.work.get().0, done));
        Ok(())
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

pub fn same(a: &Path, b: &Path) -> bool {
    key(a) == key(b)
}

/// Whether `a` became `b` by a new name alone.
pub fn in_place(a: &Path, b: &Path) -> bool {
    fsys::parent(a) == fsys::parent(b)
}

pub fn key(p: &Path) -> String {
    // It is one item, however its path is written.
    let bare = p.as_os_str().as_encoded_bytes().starts_with(br"\\?\").then(|| plain(p));
    let p = bare.as_deref().unwrap_or(p);
    match p.to_str() {
        Some(s) => s.trim_end_matches('\\').to_lowercase(),
        // Names that only look alike are not the same (`fsys::odd_path`).
        None => format!("{p:?}").trim_matches(['"', '\\']).replace(r"\\", r"\").to_lowercase(),
    }
}

/// The engine's events as facts. Whole new folders stand for everything in them; a merged folder
/// gives a fact per item.
fn reduce(kind: Kind, items: &[Item], before: &[Option<u32>], events: Vec<Event>, cancelled: bool) -> Report {
    let mut r = Report { cancelled, ..Default::default() };
    // By source and target: a file and the folder it is in may both have been asked for.
    let id = |e: &Event| (key(&e.src), e.want.as_deref().map(key));
    let last: HashMap<_, usize> = events.iter().enumerate().filter(|(_, e)| e.hr != PENDING).map(|(i, e)| (id(e), i)).collect();
    let tops: HashMap<String, usize> = items.iter().enumerate().map(|(i, it)| (key(&it.src), i)).collect();
    let mut fresh: HashSet<String> = HashSet::new();
    let mut known: HashMap<PathBuf, bool> = HashMap::new();
    let mut stands = |p: &Path| *known.entry(p.to_path_buf()).or_insert_with(|| there(p));
    let mut gone: Vec<PathBuf> = Vec::new();
    for (i, e) in events.iter().enumerate() {
        progress::alive();
        let k = id(e);
        if last.get(&k) != Some(&i) {
            continue;
        }
        // Not the one inside its folder.
        let top = tops.get(&k.0).is_some_and(|&i| match (&items[i].dir, &e.want) {
            (Some(d), Some(w)) => w.parent().is_some_and(|p| same(p, &long_form(d))),
            _ => true,
        });
        if e.hr == IGNORED {
            r.skipped += 1;
            continue;
        }
        if e.hr == NO_BIN && kind == Kind::Recycle {
            r.no_bin.push(e.src.clone());
            continue;
        }
        if is_cancel(e.hr) {
            r.cancelled = true;
            continue;
        }
        if e.hr < 0 {
            r.failed.push(Failed { src: e.src.clone(), to: e.want.clone(), hr: e.hr });
            if e.dir && kind == Kind::Move {
                r.left.push((e.src.clone(), e.want.clone().filter(|w| e.before.is_none() && there(w))));
            }
            continue;
        }
        match kind {
            Kind::Recycle => match &e.to {
                Some(bin) if top => r.facts.push(Fact::Recycled(e.src.clone(), bin.clone())),
                // Deleted for good; of a folder that is gone only the folder itself counts.
                _ if !there(&e.src) && (top || e.src.parent().is_some_and(there)) => r.nuked.push(e.src.clone()),
                _ => {}
            },
            // Of a folder that is gone only the folder itself counts; one that is left (cancelled,
            // something in use) has lost these.
            Kind::Delete => {
                let mut left = || e.src.ancestors().skip(1).find(|a| tops.contains_key(&key(a))).is_some_and(&mut stands) && e.src.parent().is_some_and(&mut stands);
                if (top || left()) && !there(&e.src) {
                    r.nuked.push(e.src.clone());
                }
            }
            Kind::NewDir => {
                if let Some(to) = &e.to {
                    r.facts.push(Fact::NewDir(to.clone()));
                    r.made.push(to.clone());
                }
            }
            Kind::Copy | Kind::Move | Kind::Rename => {
                let Some(to) = e.to.clone().or_else(|| e.want.clone().filter(|w| there(w))) else {
                    r.unsure = true;
                    continue;
                };
                if top {
                    r.made.push(to.clone());
                }
                let covered = to.parent().is_some_and(|p| fresh.contains(&key(p)));
                let met = e.before.filter(|_| e.want.as_ref().is_some_and(|w| same(w, &to)));
                match met {
                    Some(_) if e.dir => {
                        // Merged: its items come one by one.
                        if kind == Kind::Move {
                            if there(&e.src) { r.left.push((e.src.clone(), None)) } else { gone.push(e.src.clone()) }
                        }
                    }
                    Some(_) => {
                        r.replaced.push(to.clone());
                        if kind != Kind::Copy {
                            r.facts.push(Fact::Moved(e.src.clone(), to));
                        }
                    }
                    None if kind == Kind::Copy => {
                        if e.dir {
                            fresh.insert(key(&to));
                        }
                        if !covered {
                            r.facts.push(Fact::Created(to));
                        }
                    }
                    None if e.dir && there(&e.src) && !same(&e.src, &to) => {
                        // Another disk, and some of it could not be taken along.
                        r.left.push((e.src.clone(), Some(to.clone())));
                        r.facts.push(Fact::NewDir(to));
                    }
                    None => {
                        if e.dir {
                            fresh.insert(key(&to));
                        }
                        if !covered {
                            r.facts.push(Fact::Moved(e.src.clone(), to));
                        }
                    }
                }
            }
        }
    }
    // Deepest first, so that the way back makes the outer folder before the inner one.
    gone.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    r.facts.extend(gone.into_iter().map(Fact::DirGone));
    // Items the engine never spoke about (it refused them outright, or an administrator's process
    // did the work): only the disk can tell, and only where nothing was in the way before.
    let spoken: HashSet<&String> = last.keys().map(|k| &k.0).collect();
    for (it, before) in items.iter().zip(before) {
        progress::alive();
        let own = key(&it.src);
        // (Or it stays for what was named in it.)
        if spoken.contains(&own) || r.failed.iter().any(|f| f.hr == ODD_NAME && key(&f.src).strip_prefix(&own).is_some_and(|r| r.starts_with('\\'))) {
            continue;
        }
        let to = it.target(kind);
        let arrived = before.is_none() && to.as_ref().is_some_and(|t| there(t));
        // The engine never got that far (a queue and a pause last for minutes): someone else put it
        // there, or it would be gone from where it was (which says nothing about a copy: that takes
        // nothing away). What a deletion did not reach may be on a drive that was taken out. Only an
        // administrator's process, cancelled in Windows' window, may have done it; undo then says that
        // it does not know.
        let not_ours = match kind {
            Kind::Copy => arrived,
            Kind::Recycle | Kind::Delete => !there(&it.src),
            _ => arrived && there(&it.src),
        };
        if r.cancelled && not_ours {
            r.unsure |= !progress::cancelled();
            continue;
        }
        match kind {
            Kind::Copy if arrived => r.facts.push(Fact::Created(to.clone().unwrap())),
            Kind::Move | Kind::Rename if arrived && !there(&it.src) => r.facts.push(Fact::Moved(it.src.clone(), to.clone().unwrap())),
            Kind::NewDir if arrived => r.facts.push(Fact::NewDir(it.src.clone())),
            Kind::Recycle | Kind::Delete if !there(&it.src) => {
                r.nuked.extend((kind == Kind::Delete).then(|| it.src.clone()));
                r.unsure |= kind == Kind::Recycle;
                continue;
            }
            _ => {
                if !r.cancelled {
                    let inside = to.as_ref().is_some_and(|t| t.starts_with(&it.src));
                    r.failed.push(Failed { src: it.src.clone(), to, hr: if inside { SUBTREE } else { E_FAIL.0 } });
                }
                continue;
            }
        }
        r.made.extend(to);
    }
    r
}

const NO_TARGET: i32 = 0x8027_0024_u32 as i32;
const SUBTREE: i32 = 0x8027_0009_u32 as i32;

/// How much the engine may say and ask.
#[derive(Clone, Copy, PartialEq)]
enum Ask {
    /// Conflicts and progress; errors are told by us, all at once.
    Conflicts,
    /// Also the engine's own error dialogs, which carry the administrator's prompt.
    All,
    /// Never overwrites or merges: the item gets another name instead (undo).
    KeepBoth,
    /// Into the bin or not at all (`into_bin`), and nobody is asked for more.
    IntoBin,
    /// Into the bin the same way, and what it does not take goes for good after a question of ours.
    BinFirst,
    #[cfg(test)]
    Silent(u32),
}

fn pass(owner: HWND, kind: Kind, items: &[Item], ask: Ask, sure: bool) -> Report {
    if progress::cancelled() {
        return Report { cancelled: true, ..Default::default() };
    }
    let mut flags = match kind {
        Kind::Recycle => FOF_ALLOWUNDO.0 as u32 | FOFX_RECYCLEONDELETE.0 | FOF_WANTNUKEWARNING.0 as u32,
        Kind::Delete if sure => FOF_NOCONFIRMATION.0 as u32,
        Kind::Delete => FOF_WANTNUKEWARNING.0 as u32,
        _ => FOF_ALLOWUNDO.0 as u32 | FOF_NOCONFIRMMKDIR.0 as u32,
    };
    flags |= match ask {
        // Not by the engine: it can delete.
        Ask::IntoBin | Ask::BinFirst => return into_bin(items),
        Ask::Conflicts => FOF_NOERRORUI.0 as u32,
        Ask::All => 0,
        Ask::KeepBoth => (FOF_NOERRORUI.0 | FOF_RENAMEONCOLLISION.0) as u32,
        #[cfg(test)]
        Ask::Silent(f) => (FOF_NOERRORUI.0 | FOF_SILENT.0) as u32 | f,
    };
    #[cfg(test)]
    if let Ask::Silent(_) = ask {
        flags &= !(FOF_WANTNUKEWARNING.0 as u32); // it asks even when silent
    }
    if cfg!(test) {
        flags |= FOF_SILENT.0 as u32;
        // Nobody is there to ask: every conflict is answered "replace".
        if ask == Ask::Conflicts && matches!(kind, Kind::Copy | Kind::Move) {
            flags |= FOF_NOCONFIRMATION.0 as u32;
        }
    }
    // With a saved page Windows takes along the folder of its pictures: not where each item is meant by itself.
    if ask == Ask::KeepBoth || ONLY_IF.with_borrow(Option::is_some) {
        flags |= FOF_NO_CONNECTED_ELEMENTS.0 as u32;
    }
    let before: Vec<Option<u32>> = items.iter().inspect(|_| progress::alive()).map(|i| i.target(kind).and_then(|t| attrs(&t))).collect();
    let mut failed = Vec::new();
    let mut queued = Vec::new();
    let mut replacing = HashMap::new();
    let mut run = |failed: &mut Vec<Failed>, queued: &mut Vec<usize>| -> Result<(Vec<Event>, bool)> {
        unsafe {
            let fo: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            if !owner.is_invalid() && IsWindow(Some(owner)).as_bool() {
                fo.SetOwnerWindow(owner)?;
            }
            fo.SetOperationFlags(FILEOPERATION_FLAGS(flags))?;
            progress::watch(&fo);
            let mut dirs: HashMap<PathBuf, IShellItem> = HashMap::new();
            let mut srcs = Items::default();
            for (n, it) in items.iter().enumerate() {
                progress::alive();
                let dir = match kind {
                    Kind::Copy | Kind::Move => it.dir.clone(),
                    Kind::NewDir => it.src.parent().map(Path::to_path_buf),
                    _ => None,
                };
                let mut one = || -> Result<()> {
                    if let (None, Some(_)) = (mistaken(&it.src), it.target(kind).and_then(|t| mistaken(&t))) {
                        return Err(Error::from_hresult(HRESULT(ODD_TARGET)));
                    }
                    let dest = match &dir {
                        Some(d) => Some(match dirs.get(d) {
                            Some(i) => i.clone(),
                            None => {
                                let i = Items::default().get(d)?;
                                dirs.insert(d.clone(), i.clone());
                                i
                            }
                        }),
                        None => None,
                    };
                    let name = it.name.as_ref().map(fsys::wide_os);
                    let name = name.as_ref().map(|n| PCWSTR(n.as_ptr())).unwrap_or(PCWSTR::null());
                    match kind {
                        Kind::Recycle | Kind::Delete => fo.DeleteItem(&srcs.get(&it.src)?, None),
                        Kind::Copy => fo.CopyItem(&srcs.get(&it.src)?, dest.as_ref(), name, None),
                        Kind::Move => fo.MoveItem(&srcs.get(&it.src)?, dest.as_ref(), name, None),
                        Kind::Rename => fo.RenameItem(&srcs.get(&it.src)?, name, None),
                        Kind::NewDir => {
                            let n = fsys::wide_os(it.src.file_name().unwrap_or_default());
                            fo.NewItem(dest.as_ref(), FILE_ATTRIBUTE_DIRECTORY.0, PCWSTR(n.as_ptr()), None, None)
                        }
                    }
                };
                match one() {
                    Ok(()) => queued.push(n),
                    Err(e) => failed.push(Failed { src: it.src.clone(), to: it.target(kind), hr: e.code().0 }),
                }
            }
            if queued.is_empty() {
                return Ok((Vec::new(), false));
            }
            let sink = windows_core::ComObject::new(Sink { kind, open: Default::default(), events: Default::default(), taken: Default::default(), replacing: Default::default(), work: Default::default(), to_bin: Default::default(), refused: Default::default(), stray: Default::default(), warns: flags & FOF_WANTNUKEWARNING.0 as u32 != 0 });
            let cookie = fo.Advise(&sink.to_interface::<IFileOperationProgressSink>())?;
            let res = fo.PerformOperations();
            let _ = fo.Unadvise(cookie);
            let cancelled = res.as_ref().err().is_some_and(|e| is_cancel(e.code().0));
            if let (Err(e), false) = (&res, cancelled) {
                crate::prefs::log(&format!("file operation: {e}"));
            }
            replacing = sink.replacing.take();
            Ok((sink.events.take(), cancelled))
        }
    };
    let (events, cancelled) = run(&mut failed, &mut queued).unwrap_or_else(|e| {
        failed.extend(queued.drain(..).map(|n| Failed { src: items[n].src.clone(), to: items[n].target(kind), hr: e.code().0 }));
        (Vec::new(), false)
    });
    let asked: Vec<Item> = queued.iter().map(|&n| items[n].clone()).collect();
    let asked_before: Vec<Option<u32>> = queued.iter().map(|&n| before[n]).collect();
    let mut r = reduce(kind, &asked, &asked_before, events, cancelled || progress::cancelled());
    r.failed.extend(failed);
    left_over(&mut r, replacing);
    r
}

/// Which files that were to be replaced (as in `Sink::replacing`) are gone or half written.
fn left_over(r: &mut Report, replacing: HashMap<PathBuf, (Option<Stamp>, PathBuf, bool)>) {
    for (p, (was, src, wrote)) in replacing {
        match stamp(&p) {
            // (Not when the whole place is gone, a stick that was taken out.)
            None if !there(&p) && p.parent().is_some_and(there) => r.torn.push(p),
            // The whole new file has the time of its source; a stick knows it to two seconds. (The engine
            // gives the file its new size before it writes. With another one after a cancel the question
            // was still open, and whoever has the file open wrote to it, unless the engine did for sure.)
            Some(now) if was.is_some_and(|w| w != now) && stamp(&src).is_none_or(|s| if s.0 == now.0 { s.1.abs_diff(now.1) > 20_000_000 } else { wrote || !r.cancelled }) => r.half.push((p, now)),
            _ => {}
        }
    }
}

/// One pass with no windows at all, for the tests.
#[cfg(test)]
pub fn silent(kind: Kind, items: &[Item], flags: u32) -> Report {
    pass(HWND::default(), kind, items, Ask::Silent(flags), true)
}

/// A deletion as fm does it, without windows; `time` for counting folders.
#[cfg(test)]
fn silent_recycle(items: &[Item], flags: u32, time: Duration) -> Report {
    let mut all = Report::default();
    all.failed = in_batches(HWND::default(), Kind::Recycle, &batches(items, time), Ask::Silent(flags), true, &mut all);
    all
}

/// Runs the operation on the calling thread (a worker with COM set up) and stays until the user
/// has settled what went wrong: no bin here, rights, a file in use, anything else.
pub fn run(owner: HWND, kind: Kind, items: Vec<Item>) -> Report {
    settle(owner, kind, items, Ask::Conflicts)
}

/// The same for undo and redo: a taken name never costs a file, the item gets a new one.
pub fn run_back(owner: HWND, kind: Kind, items: Vec<Item>) -> Report {
    settle(owner, kind, items, Ask::KeepBoth)
}

/// Into the bin or not at all, for what must not be lost: undo of what came out of the bin (each is
/// the only one there is). What the bin does not take stays where it is and comes back in `no_bin`, what
/// is on a disk that does not answer in `failed`, like all that another try may help.
pub fn run_binned(owner: HWND, items: Vec<Item>) -> Report {
    let mut r = settle(owner, Kind::Recycle, items, Ask::IntoBin);
    fell_out(&mut r);
    r
}

/// Told where in the bin the file is now, or that it is not there. Returns how many bytes have left the bin.
pub type End = Box<dyn FnOnce(Option<&Path>) -> u64>;

/// See [`run_exchange`]. An error comes with the path of the other version.
type Back = dyn Fn(&Path) -> std::result::Result<End, (PathBuf, HRESULT)>;

/// [`run_binned`] for files that have another version in the bin: right before each goes, `back` brings that one
/// beside it, and its `End` gives it the place. So the folder always has one of them. After an error the file stays.
pub fn run_exchange(owner: HWND, items: Vec<Item>, back: impl Fn(&Path) -> std::result::Result<End, (PathBuf, HRESULT)> + 'static) -> Report {
    BACK.set(Some(Box::new(back)));
    let r = run_binned(owner, items);
    BACK.take();
    r
}

/// Into the bin like [`run_binned`], for the old versions a comparison replaces: the shell's engine lets
/// them push one another out of a full bin. What has no room there, or no bin, goes for good after a
/// question that says so; after a no it stays.
pub fn run_bin_first(owner: HWND, items: Vec<Item>) -> Report {
    let mut r = settle(owner, Kind::Recycle, items, Ask::BinFirst);
    fell_out(&mut r);
    r
}

/// Whether what was put into the bin there is not in it any more. (Not on a disk that is out.)
pub fn thrown_out(bin: &Path) -> bool {
    !there(bin) && bin.parent().is_some_and(there)
}

/// What the bin has thrown out again to make room (`into_bin` does not let it come to that, as far as it
/// can tell) is not in it.
fn fell_out(r: &mut Report) {
    let (out, facts) = std::mem::take(&mut r.facts).into_iter().partition(|f| matches!(f, Fact::Recycled(_, bin) if thrown_out(bin)));
    r.facts = facts;
    let out: Vec<Fact> = out;
    r.nuked.extend(out.into_iter().filter_map(|f| if let Fact::Recycled(p, _) = f { Some(p) } else { None }));
}

/// The shell's engine puts a thing into the bin with one call, and when that refuses (too big, too long
/// a path, no bin here) it deletes it with another. Only the first one is made here, so no refusal and
/// no later try turns into a deletion, and no question of Windows is answered for the user. No
/// administrator either, his process would be the engine again: what lacks the rights stays too.
///
/// A bin that gets too full throws out its oldest things for good: others, and in the end what has just
/// been put there. So nothing goes in that is not known to have room beside what is in it.
fn into_bin(items: &[Item]) -> Report {
    let mut r = Report::default();
    // (Kept to the end: see `bin_of`.)
    let mut bins: HashMap<String, Arc<Mutex<Bin>>> = HashMap::new();
    let mut srcs = Items::default();
    // The folder they are in now, and what takes them out of it.
    let mut from: Option<(&Path, ITransferSource)> = None;
    // Disks that have no bin: `may_go` may read whole files, and here for nothing.
    let mut binless: HashSet<String> = HashSet::new();
    // One disk after another, or two slow bins would be asked again for every single thing.
    let mut items: Vec<&Item> = items.iter().collect();
    items.sort_by_key(|i| fsys::root_key(&i.src));
    let mut disk = (None, patience());
    for (n, it) in items.iter().enumerate() {
        if progress::stopped() {
            r.cancelled = true;
            break;
        }
        progress::step(n, items.len(), &name(&it.src));
        let on = fsys::root_key(&it.src);
        if disk.0 != on {
            disk = (on, patience());
        }
        let mut dir = false;
        // Its other version, when that is what could not be moved.
        let mut old = None;
        // `may_go` may take long, so it is asked while no bin is in hand. (Again at the end it costs nothing.)
        let mut looked = ONLY_IF.with_borrow(Option::is_none);
        // None: it is left where it is. Again, when it had to wait: others go on meanwhile, and what was
        // counted may have grown.
        let mut one = || -> Result<Option<PathBuf>> {
            if let Some(hr) = mistaken(&it.src) {
                return Err(Error::from_hresult(hr));
            }
            loop {
                progress::alive();
                if !answers(&it.src, &mut disk.1) {
                    return if progress::cancelled() { Ok(None) } else { Err(ERROR_TIMEOUT.into()) };
                }
                let pauses = progress::pauses();
                dir = is_dir(&it.src);
                // The bin looks at the size first: no file may grow after that. (A folder with an open file
                // in it does not move at all.)
                let _held = if dir { None } else { Some(hold(&it.src)?) };
                let Some(disks) = disks_of(&it.src).filter(|d| d.iter().all(|d| !binless.contains(d))) else { return Ok(None) };
                let n = match size(&it.src, &mut { Duration::MAX }, true) {
                    Ok(n) => n,
                    // (Not for ever, should Windows itself say so each time.)
                    Err(e) if is_silent(&e) && !disk.1.is_zero() => {
                        disk.1 = disk.1.saturating_sub(Duration::from_millis(100));
                        continue;
                    }
                    Err(e) if is_silent(&e) => return Err(ERROR_TIMEOUT.into()),
                    Err(_) => return Ok(None),
                };
                // (Counting takes long, and a pause as long as the user likes: only then the bin is asked.)
                let theirs: Vec<_> = disks.iter().map(|d| bins.entry(d.clone()).or_insert_with(|| bin_of(d)).clone()).collect();
                let Some(mut theirs) = together(&theirs) else { return Ok(None) };
                if progress::pauses() != pauses {
                    continue;
                }
                if !disks.iter().zip(&mut theirs).all(|(d, b)| b.takes(d, n)) || progress::cancelled() {
                    return Ok(None);
                }
                if !looked {
                    drop(theirs);
                    if !may_go(&it.src) {
                        return Err(Error::from_hresult(HRESULT(IGNORED)));
                    }
                    looked = true;
                    continue;
                }
                let item = srcs.get(&it.src)?;
                let parent = it.src.parent().unwrap_or(&it.src);
                let take = match &from {
                    Some((d, t)) if *d == parent => t.clone(),
                    _ => unsafe { item.GetParent()?.BindToHandler::<_, ITransferSource>(None, &BHID_Transfer)? },
                };
                from = Some((parent, take.clone()));
                if !may_go(&it.src) {
                    return Err(Error::from_hresult(HRESULT(IGNORED)));
                }
                #[cfg(test)]
                if tests::BINLESS.get() {
                    binless.extend(disks);
                    return Err(Error::from_hresult(BIN_NOT_FOUND));
                }
                let end = BACK.with_borrow(|back| back.as_ref().map(|back| back(&it.src)).transpose()).map_err(|(p, hr)| {
                    old = Some(p);
                    Error::from_hresult(hr)
                })?;
                let put = || unsafe { take.RecycleItem(&item, None, TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32) };
                #[cfg(test)]
                let put = || tests::PUT.with_borrow(|f| f.as_ref().and_then(|f| f(&it.src, n)).map_or_else(put, |to| Items::default().get(&to?)));
                let made = put();
                let bin = made.as_ref().ok().and_then(path_of).map(|p| long_form(&p));
                // Before the other version takes the name, or the shell takes that one for gone.
                if made.is_ok() {
                    fileops::notify(&it.src, if dir { SHCNE_RMDIR } else { SHCNE_DELETE });
                }
                let left = end.map_or(0, |end| end(bin.as_deref()));
                // (Through a link to another disk nobody knows which of the two it is.)
                if let (Err(e), [only]) = (&made, &disks[..]) && e.code() == BIN_NOT_FOUND {
                    binless.insert(only.clone());
                }
                made?;
                theirs.iter_mut().for_each(|b| b.has(n));
                // (Here too: not known which of two.)
                if let [b] = &mut theirs[..] {
                    b.gave(left);
                }
                #[cfg(test)]
                crate::undo::BINNED.lock().unwrap().extend(bin.clone());
                return bin.map(Some).ok_or(E_FAIL.into());
            }
        };
        match one() {
            Ok(Some(bin)) => {
                disk.1 = patience();
                r.facts.push(Fact::Recycled(it.src.clone(), bin));
            }
            // (It was still being read.)
            Err(e) if e.code().0 == IGNORED && progress::cancelled() => {
                r.cancelled = true;
                break;
            }
            Err(e) if e.code().0 == IGNORED => r.skipped += 1,
            Ok(None) if progress::cancelled() => {
                r.cancelled = true;
                break;
            }
            Ok(None) => r.no_bin.push(it.src.clone()),
            // (A refusal that cost the item was never seen. Undo would have to say so.)
            Err(e) if not_for_bin(e.code().0) => if !there(&it.src) && it.src.parent().is_some_and(there) { &mut r.nuked } else { &mut r.no_bin }.push(it.src.clone()),
            Err(e) if is_gone(e.code().0) && let Some(src) = odd_in(&it.src) => r.failed.push(Failed { src, to: old, hr: ODD_NAME }),
            Err(e) => r.failed.push(Failed { src: it.src.clone(), to: old, hr: if e.code().is_ok() { E_FAIL.0 } else { e.code().0 } }),
        }
    }
    r
}

/// How long a disk that does not answer is waited for.
#[cfg(not(test))]
pub fn patience() -> Duration {
    Duration::from_secs(30)
}
#[cfg(test)]
pub use tests::patience;

/// Whether the disk of `p` answers. A healthy one is only busy for a while (a long listing in another tab),
/// so it is waited for while there is patience `left`. False also after a cancel.
pub fn answers(p: &Path, left: &mut Duration) -> bool {
    while fsys::hung(p) {
        if left.is_zero() || fsys::dead(p) || progress::stopped() {
            return false;
        }
        let start = Instant::now();
        progress::wait(&[], 100);
        *left = left.saturating_sub(start.elapsed());
    }
    true
}

/// A listing that was not made, the disk did not answer.
pub fn is_silent(e: &std::io::Error) -> bool {
    e.raw_os_error() == Some(ERROR_TIMEOUT.0 as i32)
}

/// The disks (Windows' own names of them, the same however a path gets there) whose bin may take `p`:
/// the one it is on, and through a link to another disk also the one with the link, nobody says which.
/// None: not known. A server has no such name, not even one with a folder of the user's that has a bin of
/// its own, nor has a drive that is only a folder (subst; Windows has no bin for that).
fn disks_of(p: &Path) -> Option<Vec<String>> {
    let dir = fsys::parent(p)?;
    let name = |root: &Path| {
        let mut id = [0u16; 64];
        unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(fsys::wide_os(plain(root)).as_ptr()), &mut id).ok()? };
        Some(fsys::from_wide(&id))
    };
    // (By its real path: that Windows follows junctions here is written and tried, of symbolic links it is
    // said nowhere.)
    let mut disks = vec![name(dir.ancestors().last()?)?, name(&disk_root(&dir.canonicalize().ok()?)?)?];
    disks.sort();
    disks.dedup();
    Some(disks)
}

/// The drive of a disk. One that is connected only as a folder has none: asked for its bin by that folder,
/// Windows may mean the bin of the disk around it.
fn drive_of(disk: &str) -> Option<PathBuf> {
    let (mut all, mut n) = ([0u16; 2048], 0);
    unsafe { GetVolumePathNamesForVolumeNameW(PCWSTR(wide(disk).as_ptr()), Some(&mut all), &mut n).ok()? };
    all.split(|&c| c == 0).find(|r| r.len() == 3).map(|r| fsys::from_wide(r).into())
}

/// How long it holds what Windows says is in a bin: other programs delete things too.
#[cfg(not(test))]
fn fresh() -> Duration {
    Duration::from_secs(5)
}
#[cfg(test)]
use tests::fresh;

/// How many things ordinary deletions have put into the bins.
static DELETED: AtomicUsize = AtomicUsize::new(0);

/// What a bin has in it and may have, in bytes (None: not known), and when Windows was asked: the time, and
/// how many had been `DELETED`.
#[derive(Default)]
struct Bin {
    room: Option<(u64, u64)>,
    asked: Option<(Instant, usize)>,
}

impl Bin {
    /// Whether `n` more bytes have room beside all that is in it, the bin of `disk`.
    fn takes(&mut self, disk: &str, n: u64) -> bool {
        let deleted = DELETED.load(SeqCst);
        if !self.asked.is_some_and(|(at, d)| d == deleted && at.elapsed() < fresh()) {
            // (Not less than what was seen to go there.)
            let had = self.room.map_or(0, |b| b.0);
            self.room = bin_room(disk).map(|(used, max)| (used.max(had), max));
            self.asked = Some((Instant::now(), deleted));
        }
        self.room.is_some_and(|(used, max)| used.saturating_add(n) <= max)
    }

    fn has(&mut self, n: u64) {
        if let Some(b) = &mut self.room {
            b.0 = b.0.saturating_add(n);
        }
    }

    fn gave(&mut self, n: u64) {
        if let Some(b) = &mut self.room {
            b.0 = b.0.saturating_sub(n);
        }
    }
}

type Bins = Mutex<HashMap<String, Weak<Mutex<Bin>>>>;

#[cfg(not(test))]
fn bins() -> &'static Bins {
    static BINS: LazyLock<Bins> = LazyLock::new(Default::default);
    &BINS
}
#[cfg(test)]
use tests::bins;

/// The bin of `disk`, one for all operations that run at the same time, or each would take its room for its
/// own. It goes with the last of them: later only Windows knows, the user may have emptied it.
fn bin_of(disk: &str) -> Arc<Mutex<Bin>> {
    let mut all = bins().lock().unwrap_or_else(|e| e.into_inner());
    all.get(disk).and_then(Weak::upgrade).unwrap_or_else(|| {
        let new = Arc::default();
        all.insert(disk.into(), Arc::downgrade(&new));
        new
    })
}

/// All of them for this operation alone, from the question whether there is room until the thing is in. None:
/// cancelled. (Nobody waits here, or is paused, with one of them in hand.)
fn together(bins: &[Arc<Mutex<Bin>>]) -> Option<Vec<MutexGuard<'_, Bin>>> {
    loop {
        if progress::stopped() {
            return None;
        }
        let all: Option<Vec<_>> = bins.iter().map(|b| match b.try_lock() {
            Ok(b) => Some(b),
            Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }).collect();
        if all.is_some() {
            return all;
        }
        progress::wait(&[], 20);
    }
}

/// How many bytes the bin of a disk has in it, and how many it may have. None: not known, or nothing.
#[cfg(not(test))]
fn bin_room(disk: &str) -> Option<(u64, u64)> {
    let root = drive_of(disk)?;
    let max = bin_limit(disk, fsys::disk_space_raw(&root).ok()?.0)?;
    let mut q = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    match unsafe { SHQueryRecycleBinW(PCWSTR(fsys::wide_os(&root).as_ptr()), &mut q) } {
        Ok(()) => Some((q.i64Size.try_into().ok()?, max)),
        // Nobody has deleted anything on this disk yet.
        Err(_) if not_there(&root.join("$Recycle.Bin")) && there(&root) => Some((0, max)),
        Err(_) => None,
    }
}

/// How many bytes the bin of a disk of `size` bytes may have. None: that cannot be read, or it takes
/// nothing.
#[cfg(not(test))]
fn bin_limit(disk: &str, size: u64) -> Option<u64> {
    let own = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{}", disk.strip_prefix(r"\\?\Volume")?.trim_end_matches('\\'));
    let set = |name| number(HKEY_CURRENT_USER, &own, name);
    let mut off = set(w!("NukeOnDelete"))?;
    let mut percent = None;
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let policy = |name| number(hive, r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer", name);
        off = off.max(policy(w!("NoRecycleFiles"))?);
        percent = policy(w!("RecycleBinSize"))?.into_iter().chain(percent).min();
    }
    let mb = set(w!("MaxCapacity"))?;
    (off.unwrap_or(0) == 0).then(|| limit(size, mb, percent))
}

/// The bin on this computer is the user's: tests say themselves how full it is.
#[cfg(test)]
fn bin_room(_: &str) -> Option<(u64, u64)> {
    tests::BIN.get()
}

/// The limit of a bin: the user's setting (`mb`), or where Windows has written none down a twentieth of the
/// disk (`size`; Windows takes a tenth of the first 40 GB and a twentieth of the rest, so never less). Not
/// more than the administrator allows, in `percent` of the disk.
fn limit(size: u64, mb: Option<u32>, percent: Option<u32>) -> u64 {
    let max = mb.map_or(size / 20, |mb| (mb as u64) << 20);
    percent.map_or(max, |p| max.min((size as u128 * p as u128 / 100) as u64))
}

/// A number in the registry, Some(None) when nobody has set it. None: it cannot be read.
fn number(hive: HKEY, key: &str, name: PCWSTR) -> Option<Option<u32>> {
    let (mut value, mut n) = (0u32, 4);
    match unsafe { RegGetValueW(hive, PCWSTR(wide(key).as_ptr()), name, RRF_RT_REG_DWORD, None, Some((&raw mut value).cast()), Some(&mut n)) } {
        ERROR_SUCCESS => Some(Some(value)),
        ERROR_FILE_NOT_FOUND => Some(None),
        _ => None,
    }
}

#[cfg(test)]
pub fn bin_holds(used: u64, max: u64) {
    tests::BIN.set(Some((used, max)));
}

/// What the last question or message on this thread said.
#[cfg(test)]
pub fn said() -> String {
    tests::SAID.take()
}

/// The next question on this thread hears yes, once `f` is done.
#[cfg(test)]
pub fn next_answer(f: impl FnOnce() + 'static) {
    tests::AGAIN.set(Some(Box::new(f)));
}

/// Nobody writes to the file while this is open. It can still be moved.
fn hold(p: &Path) -> Result<std::fs::File> {
    use std::os::windows::io::FromRawHandle;
    let w = fsys::wide_path(p);
    unsafe {
        let h = CreateFileW(PCWSTR(w.as_ptr()), GENERIC_READ.0, FILE_SHARE_READ | FILE_SHARE_DELETE, None, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, None)?;
        Ok(std::fs::File::from_raw_handle(h.0))
    }
}

/// The root of the disk that `p` is on: a drive, or the folder it is connected as.
pub fn disk_root(p: &Path) -> Option<PathBuf> {
    let mut root = [0u16; 1024];
    unsafe { GetVolumePathNameW(PCWSTR(fsys::wide_path(p).as_ptr()), &mut root).ok()? };
    Some(fsys::from_wide(&root).into())
}

/// Sticks and servers have none, nor has a drive that is only a folder.
fn has_bin(p: &Path) -> bool {
    const DRIVE_FIXED: u32 = 3;
    disks_of(p).and_then(|_| disk_root(p)).is_some_and(|r| unsafe { GetDriveTypeW(PCWSTR(fsys::wide_path(&r).as_ptr())) } == DRIVE_FIXED)
}

fn settle(owner: HWND, kind: Kind, items: Vec<Item>, ask: Ask) -> Report {
    let total = items.len();
    let mut all = Report::default();
    let mut todo = items;
    let mut how = ask;
    // What no other try helps, once it was told.
    let mut hopeless = Vec::new();
    progress::ready(kind, &todo);
    // fm's own previews do not stand in the way, and open nothing of it until all is settled.
    let targets: Vec<PathBuf> = todo.iter().inspect(|_| progress::alive()).filter_map(|i| i.target(kind)).filter(|p| there(p)).collect();
    let _away = crate::preview::let_go(todo.iter().filter(|_| kind != Kind::Copy).map(|i| &*i.src));
    let _over = crate::preview::hold::let_go_files(targets.iter().map(|p| &**p));
    loop {
        let mut failed = pass_or_nuke(owner, kind, &todo, how, false, &mut all);
        // Rights: the engine's own dialog offers the administrator's prompt. Once.
        if how != Ask::All && !all.cancelled {
            let (denied, other): (Vec<Failed>, Vec<Failed>) = failed.into_iter().partition(|f| is_denied(f.hr));
            failed = other;
            if !denied.is_empty() && how != Ask::IntoBin && !crate::win::dev_run() && !cfg!(test) {
                failed.append(&mut progress::by_windows(owner, |h| pass_or_nuke(h, kind, &again(kind, &denied), Ask::All, true, &mut all)));
            } else {
                failed.extend(denied);
            }
        }
        all.cancelled |= progress::cancelled();
        all.refilled();
        find_out(&mut failed);
        if failed.is_empty() || all.cancelled {
            all.failed = failed;
            break;
        }
        if tell(owner, kind, &failed, total, &all) {
            hopeless.extend(failed.extract_if(.., |f| is_mistaken(f.hr)));
            todo = again(kind, &failed);
            how = ask;
            continue;
        }
        all.failed = failed;
        break;
    }
    all.failed.append(&mut hopeless);
    // Its question was closed by the cancel.
    all.cancelled |= progress::cancelled();
    // What a move had to leave behind may have followed on a later try.
    if !all.cancelled && kind == Kind::Move {
        let mut left = std::mem::take(&mut all.left);
        left.sort_by_key(|l| l.0.components().count());
        for (d, _) in left.iter().rev() {
            if remove_empty(d).is_ok() {
                all.facts.push(Fact::DirGone(d.clone()));
            }
        }
        for (d, to) in left {
            if let Some(to) = to {
                all.whole(d, to);
            }
        }
    }
    all
}

/// How long the folders of one deletion may be counted.
const COUNTING: Duration = Duration::from_secs(10);

/// A deletion cut into operations for the shell's engine. When the user agrees to delete for good
/// what is too big for the bin, the engine does it to the first item of the operation, whichever
/// was meant, and we keep the rest (`in_batches`). So each disk has an operation of its own, the
/// biggest item goes first, and a folder that could not be counted in `time` goes alone. So do the
/// paths too long for a bin: with one of them the engine keeps the others out of it too.
fn batches(items: &[Item], mut time: Duration) -> Vec<Vec<Item>> {
    let mut disks: Vec<((Option<String>, bool), Vec<&Item>)> = Vec::new();
    for it in items {
        let disk = (fsys::root_key(&it.src), long(&it.src) && !fsys::is_remote(&it.src));
        match disks.iter_mut().find(|d| d.0 == disk) {
            Some(d) => d.1.push(it),
            None => disks.push((disk, vec![it])),
        }
    }
    let mut out = Vec::new();
    for (_, its) in disks {
        // A server has no bin, there is nothing to compare with.
        if its.len() == 1 || fsys::is_remote(&its[0].src) {
            out.push(its.into_iter().cloned().collect());
            continue;
        }
        let (counted, not): (Vec<_>, Vec<_>) = its.into_iter().inspect(|_| progress::alive()).map(|it| (size(&it.src, &mut time, false).ok(), it)).partition(|i| i.0.is_some());
        let mut counted = counted;
        counted.sort_by_key(|i| std::cmp::Reverse(i.0));
        out.push(counted.into_iter().map(|i| i.1.clone()).collect());
        out.extend(not.into_iter().map(|i| vec![i.1.clone()]));
    }
    out.retain(|b: &Vec<Item>| !b.is_empty());
    out
}

/// Longer than the bin takes. (Not always, the engine has the last word.)
fn long(p: &Path) -> bool {
    p.as_os_str().encode_wide().count() >= MAX_PATH as usize
}

/// Surely not there: the disk says so. (`there` is also false for what cannot be asked about.)
fn not_there(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// The bytes of a file or of everything in a folder; an error when they could not be counted: not in the
/// time that is `left`, because something in it cannot be read, or it was cancelled. What is only online is
/// not listed, and with `all` it cannot be counted either.
fn size(p: &Path, left: &mut Duration, all: bool) -> std::io::Result<u64> {
    let not = || std::io::Error::from(std::io::ErrorKind::Other);
    let Some(d) = find_data(p) else { return if not_there(p) { Ok(0) } else { Err(not()) } };
    if d.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
        return Ok((d.nFileSizeHigh as u64) << 32 | d.nFileSizeLow as u64);
    }
    let start = Instant::now();
    let count = || {
        let (mut sum, mut todo) = (0, vec![(p.to_path_buf(), d.dwFileAttributes)]);
        while let Some((d, a)) = todo.pop() {
            // Of a link only the link itself is deleted.
            if a & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 && std::fs::symlink_metadata(&d)?.file_type().is_symlink() {
                continue;
            }
            if all && fm_fs::attrs::is_cloud_placeholder(a) || start.elapsed() >= *left || progress::stopped() {
                return Err(not());
            }
            progress::alive();
            for e in fsys::list_all(&d)? {
                if !e.is_dir {
                    sum += e.size;
                } else if all || !e.is_placeholder() {
                    todo.push((e.path_in(&d), e.attrs));
                }
            }
        }
        Ok(sum)
    };
    let sum = count();
    *left = left.saturating_sub(start.elapsed());
    sum
}

/// The operation, a deletion in its `batches`.
fn pass_or_nuke(owner: HWND, kind: Kind, items: &[Item], ask: Ask, sure: bool, all: &mut Report) -> Vec<Failed> {
    if ask == Ask::IntoBin {
        let mut r = pass(owner, kind, items, ask, sure);
        let failed = std::mem::take(&mut r.failed);
        all.add(r);
        return failed;
    }
    if ask == Ask::BinFirst {
        let mut r = pass(owner, kind, items, ask, sure);
        let mut failed = std::mem::take(&mut r.failed);
        let no_bin = std::mem::take(&mut r.no_bin);
        all.add(r);
        nuke(owner, no_bin.into_iter().partition(|p| long(p) || !has_bin(p)).into(), &mut failed, all);
        return failed;
    }
    let cut = if kind == Kind::Recycle { batches(items, COUNTING) } else { vec![items.to_vec()] };
    in_batches(owner, kind, &cut, ask, sure, all)
}

/// One pass after another, and what the bin does not take: nothing goes for good without a
/// question that says so. Returns what failed, the rest is added to `all`.
fn in_batches(owner: HWND, kind: Kind, batches: &[Vec<Item>], ask: Ask, sure: bool, all: &mut Report) -> Vec<Failed> {
    let mut failed = Vec::new();
    // Where there is no bin, and what is too big for the one there is.
    let mut no_bin: [Vec<PathBuf>; 2] = Default::default();
    for items in batches {
        let mut r = pass(owner, kind, items, ask, sure);
        failed.append(&mut r.failed);
        // Windows asks about all items at once when together they are too big for the bin, and a yes
        // would delete the small ones for good too. On their own they mostly fit. Not for ever: many
        // big ones would mean as many questions.
        for _ in 0..3 {
            if r.no_bin.is_empty() || r.nuked.is_empty() || r.cancelled {
                break;
            }
            let rest: Vec<Item> = std::mem::take(&mut r.no_bin).into_iter().map(Item::new).collect();
            all.add(r);
            r = pass(owner, kind, &rest, ask, sure);
            failed.append(&mut r.failed);
        }
        no_bin[!r.nuked.is_empty() as usize].append(&mut r.no_bin);
        all.add(r);
        if all.cancelled {
            return failed;
        }
    }
    nuke(owner, no_bin, &mut failed, all);
    failed
}

/// What goes for good after a question about it: where there is no bin, and what is too big for the one
/// there is.
fn nuke(owner: HWND, no_bin: [Vec<PathBuf>; 2], failed: &mut Vec<Failed>, all: &mut Report) {
    for (paths, too_big) in no_bin.iter().zip([false, true]) {
        if !paths.is_empty() && !progress::cancelled() && confirm_nuke(owner, paths, too_big) {
            let mut r = pass(owner, Kind::Delete, &paths.iter().map(Item::new).collect::<Vec<_>>(), Ask::All, true);
            failed.append(&mut r.failed);
            all.add(r);
        }
    }
}

pub fn remove_empty(d: &Path) -> Result<()> {
    let w = fsys::wide_path(d);
    unsafe { RemoveDirectoryW(PCWSTR(w.as_ptr())) }
}

fn again(kind: Kind, failed: &[Failed]) -> Vec<Item> {
    failed
        .iter()
        .map(|f| match (&f.to, kind) {
            (Some(to), Kind::Copy | Kind::Move | Kind::Rename) => Item::onto(&f.src, to),
            _ => Item::new(&f.src),
        })
        .collect()
}

// ---- texts and questions -------------------------------------------------------------------------

/// "3 položky", "1 položka", "7 položek".
pub fn items(n: usize) -> String {
    match n {
        1 => "1 položka".into(),
        2..=4 => format!("{n} položky"),
        _ => format!("{n} položek"),
    }
}

pub fn name(p: &Path) -> String {
    p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()
}

/// Why something failed, without saying what: goes after a colon.
pub fn reason(hr: HRESULT) -> String {
    let code = hr.0 as u32;
    let win32 = match code {
        0xA027_0002 => return "Windows s tímto názvem neumí pracovat, nejdřív ho změňte".into(),
        0xA027_0003 => return "je ve složce s názvem, se kterým Windows neumí pracovat, nejdřív ho změňte".into(),
        0xA027_0004 => return "cílová složka má název, se kterým Windows neumí pracovat, nejdřív ho změňte".into(),
        0x8027_0021 | 0x8027_0022 | 0x8027_0002 => 5,
        0x8027_0023 | 0x8027_0035 => 2,
        0x8027_0024 => return "cílová složka tu už není".into(),
        0x8027_0027 | 0x8027_0028 => 32,
        0x8027_001D | 0x8027_001E | 0x8027_0038 | 0x8027_003B | 0x8027_003C => 206,
        0x8027_0032 | 0x8027_0033 | 0x8027_000E => 112,
        0x8027_000D => 223,
        0x8027_0025 | 0x8027_0026 => 64,
        0x8027_0009 | 0x8027_000A => return "cílová složka je uvnitř této složky".into(),
        0x8027_0042 => return "soubor je jen v cloudu a není teď dostupný".into(),
        0x8027_001B | 0x8027_001C => 123,
        0x8027_0029..=0x8027_002C => 183,
        c if c & 0xFFFF_0000 == 0x8007_0000 => c & 0xFFFF,
        _ => 0,
    };
    match win32 {
        2 | 3 => "položka tu už není".into(),
        5 => "chybí oprávnění".into(),
        15 => "jednotka není připojená".into(),
        19 => "disk je chráněný proti zápisu".into(),
        21 => "zařízení není připravené".into(),
        32 | 33 => "používá ji jiný program".into(),
        39 | 112 => "na disku není dost místa".into(),
        53 | 67 | 1231 | 1232 => "síťové umístění není dostupné".into(),
        // A drive that was pulled out.
        55 | 433 | 1006 | 1167 => "zařízení už není připojené".into(),
        59 | 64 => "spojení bylo přerušeno".into(),
        80 | 183 => "položka s tímto názvem už existuje".into(),
        123 | 161 => "název obsahuje nepovolené znaky".into(),
        145 => "složka není prázdná".into(),
        206 => "cesta je příliš dlouhá".into(),
        223 => "soubor je pro tento disk příliš velký".into(),
        362..=404 => "soubor je jen v cloudu a není teď dostupný".into(),
        1219 | 1326 => "přihlášení k serveru se nezdařilo".into(),
        1460 => "jednotka neodpovídá".into(),
        _ => {
            let m = hr.message().trim().trim_end_matches('.').to_string();
            if m.is_empty() || hr == E_FAIL { "neznámá chyba".into() } else { m }
        }
    }
}

fn did_not(kind: Kind) -> &'static str {
    match kind {
        Kind::Recycle => "přesunout do koše",
        Kind::Delete => "odstranit",
        Kind::Copy => "zkopírovat",
        Kind::Move => "přesunout",
        Kind::Rename => "přejmenovat",
        Kind::NewDir => "vytvořit",
    }
}

/// "Not found" is said of an item, but also of one on a drive that is out or on a server that is off, and
/// when it is the target that is not there: puts down which it is. "Not to another drive" (17) is said
/// when a drive is pulled out in a move onto it. Asks the disk (a worker).
pub fn find_out(failed: &mut [Failed]) {
    let mut ways = fsys::Ways::default();
    for f in failed {
        if !matches!(f.hr as u32, 0x8007_0002 | 0x8007_0003 | 0x8007_0011 | 0x8027_0023 | 0x8027_0024 | 0x8000_4005) {
            continue;
        }
        let dir = f.to.as_deref().and_then(Path::parent);
        if let Some(code) = ways.blocked(&f.src).or_else(|| ways.blocked(dir?)) {
            f.hr = HRESULT::from_win32(code).0;
        } else if dir.is_some_and(|d| !there(d)) && there(&f.src) {
            f.hr = NO_TARGET;
        }
    }
}

/// What went wrong with one item outside the engine.
pub fn failed(src: PathBuf, to: Option<PathBuf>, hr: HRESULT) -> Report {
    let mut r = Report { failed: vec![Failed { src, to, hr: hr.0 }], ..Default::default() };
    find_out(&mut r.failed);
    r
}

/// The heading and the list of a failure message. `so_far`: it knows what is missing or not whole
/// in the target now.
fn failure_text(kind: Kind, failed: &[Failed], total: usize, users: &str, so_far: &Report) -> (String, String) {
    let lost = |f: &Failed| {
        let to = f.to.as_ref()?;
        if so_far.torn.iter().any(|t| same(t, to)) {
            return Some(("Původní soubor v cíli chybí", "původní soubor v cíli chybí"));
        }
        so_far.half.iter().any(|t| same(&t.0, to)).then_some(("Soubor v cíli je přepsaný jen zčásti", "soubor v cíli je přepsaný jen zčásti"))
    };
    // A deleted item is known by the name it had.
    let name = |f: &Failed| name(f.to.as_ref().filter(|_| crate::undo::deleted(&f.src)).unwrap_or(&f.src));
    let why = |f: &Failed| if is_locked(f.hr) && !users.is_empty() { users.to_string() } else { reason(HRESULT(f.hr)) };
    if let [f] = failed {
        let w = why(f);
        let mut c = w.chars();
        let first = c.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
        return (format!("Položku „{}“ se nepodařilo {}.", name(f), did_not(kind)), format!("{first}{}.{}", c.as_str(), lost(f).map_or(String::new(), |t| format!(" {}.", t.0))));
    }
    const SHOWN: usize = 8;
    let mut list: Vec<String> = failed.iter().take(SHOWN).map(|f| format!("„{}“: {}{}", name(f), why(f), lost(f).map_or(String::new(), |t| format!(", {}", t.1)))).collect();
    if failed.len() > SHOWN {
        list.push(format!("a další ({})", failed.len() - SHOWN));
    }
    let n = failed.len();
    let of = if total > n { format!("Nepodařilo se {} {} z {total}.", did_not(kind), items(n).replace("položka", "položku")) } else { format!("Nepodařilo se {} {}.", did_not(kind), items(n)) };
    (of, list.join("\n"))
}

/// The files among `failed` that another program has open.
fn in_use(kind: Kind, failed: &[Failed]) -> Vec<PathBuf> {
    failed.iter().filter(|f| is_locked(f.hr)).map(|f| f.to.as_ref().filter(|_| kind == Kind::Recycle).unwrap_or(&f.src).clone()).collect()
}

/// Tells what failed; true = try those items again.
fn tell(owner: HWND, kind: Kind, failed: &[Failed], total: usize, so_far: &Report) -> bool {
    let locked = in_use(kind, failed);
    let users = if locked.is_empty() { Vec::new() } else { lockers::who(&locked) };
    let (head, text) = failure_text(kind, failed, total, &lockers::using_it(&users), so_far);
    let gone = failed.iter().all(|f| !there(&f.src) && fsys::Ways::default().blocked(&f.src).is_none()) && kind != Kind::NewDir;
    let closable = users.iter().any(|u| u.closable);
    let mut buttons: Vec<(i32, &str)> = Vec::new();
    if !gone && !failed.iter().all(|f| is_mistaken(f.hr)) {
        buttons.push((100, "Zkusit znovu"));
    }
    if closable {
        buttons.push((101, lockers::end_it(&users)));
    }
    match task_dialog(owner, &head, &text, &buttons, TD_WARNING_ICON) {
        100 => true,
        101 => {
            progress::aside();
            lockers::close(&users);
            true
        }
        _ => false,
    }
}

/// What the menu calls it too.
const NUKE: &str = "Trvale odstranit";
pub const COPY: &str = "Kopírovat";

fn confirm_nuke(owner: HWND, paths: &[PathBuf], too_big: bool) -> bool {
    let head = match paths {
        [p] => format!("Trvale odstranit „{}“?", name(p)),
        v => format!("Trvale odstranit {}?", items(v.len()).replace("položka", "položku")),
    };
    let text = match too_big {
        true => "Do koše se to nevejde, vrátit to nepůjde.",
        false if paths.iter().all(|p| long(p)) => "Cesta je pro koš příliš dlouhá, vrátit to nepůjde.",
        false => "Toto umístění nemá koš, vrátit to nepůjde.",
    };
    task_dialog(owner, &head, text, &[(100, NUKE)], TD_WARNING_ICON) == 100
}

/// A message with our own buttons next to "Zavřít" (or "Zrušit"), which is the default. Dev runs
/// only write it to the log (FM_DEV_DIALOGS=1: they show it).
pub fn task_dialog(owner: HWND, head: &str, text: &str, buttons: &[(i32, &str)], icon: PCWSTR) -> i32 {
    if (crate::win::dev_run() && std::env::var_os("FM_DEV_DIALOGS").is_none()) || cfg!(test) {
        crate::prefs::log(&format!("dialog: {head} | {}", text.replace('\n', " | ")));
        #[cfg(test)]
        return tests::answer(head, text);
        #[cfg(not(test))]
        return 0;
    }
    let _asking = progress::asking();
    let (h, t) = (wide(head), wide(text));
    let labels: Vec<Vec<u16>> = buttons.iter().map(|b| wide(b.1)).collect();
    let mut b: Vec<TASKDIALOG_BUTTON> = buttons.iter().zip(&labels).map(|(b, l)| TASKDIALOG_BUTTON { nButtonID: b.0, pszButtonText: PCWSTR(l.as_ptr()) }).collect();
    let close = wide(if buttons.iter().any(|b| [NUKE, COPY].contains(&b.1)) { "Zrušit" } else { "Zavřít" });
    b.push(TASKDIALOG_BUTTON { nButtonID: IDCANCEL.0, pszButtonText: PCWSTR(close.as_ptr()) });
    let mut c = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: progress::asks(owner),
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW | TDF_SIZE_TO_CONTENT,
        pszWindowTitle: w!("Soubory"),
        pszMainInstruction: PCWSTR(h.as_ptr()),
        pszContent: PCWSTR(t.as_ptr()),
        cButtons: b.len() as u32,
        pButtons: b.as_ptr(),
        nDefaultButton: IDCANCEL.0,
        ..Default::default()
    };
    c.Anonymous1.pszMainIcon = icon;
    let mut pressed = 0;
    unsafe {
        let _ = TaskDialogIndirect(&c, Some(&mut pressed), None, None);
    }
    pressed
}

#[cfg(test)]
#[path = "ops_tests.rs"]
pub(crate) mod tests;
