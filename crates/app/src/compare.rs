//! Comparing two panes: what differs between two folders, subfolders included. This file is the part
//! without a window: how two items compare, what the walk of both trees finds, what a pane says about
//! its rows and what may be copied from it.
use crate::content::{self, Facts, Verdict};
use crate::fsys::{self, Entry};
use fm_index::CancelToken;
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The panes, as indexes.
pub const LEFT: usize = 0;
pub const RIGHT: usize = 1;

/// Differences kept; with more of them nothing is copied and the walk stops. (Fewer are too many in tests.)
pub const MOST: usize = if cfg!(test) { 1000 } else { 200_000 };
/// A walk is shown at most this often.
const TELL_EVERY: Duration = Duration::from_secs(1);
/// A drive that says nothing for this long: the bar says so.
const SILENT: Duration = Duration::from_secs(5);
/// How long such a drive is left alone before it is asked again.
const ASK_AGAIN: Duration = Duration::from_secs(2);

const SECOND: u64 = 10_000_000;
/// FAT keeps every other second.
const SAME_TIME: u64 = 2 * SECOND;
const HOUR: u64 = 3600 * SECOND;

// ---- two items ------------------------------------------------------------------------------------

/// What an item of one side is compared by.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Item {
    pub dir: bool,
    pub size: u64,
    pub modified: u64,
    /// Leads elsewhere, perhaps back up.
    pub link: bool,
}

/// How the two items of one name differ; `Only` and `Newer` say on which side.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Same,
    Only(usize),
    Newer(usize),
    /// Another size at the same time: neither is newer.
    Size,
    Content,
    /// A file against a folder.
    Type,
    Unread,
    Link,
}

/// `fat`: one of the sides keeps local times, which move by an hour with daylight saving.
pub fn judge(left: Option<Item>, right: Option<Item>, fat: bool) -> Kind {
    if [left, right].into_iter().flatten().any(|i| i.link) {
        return Kind::Link;
    }
    let (l, r) = match (left, right) {
        (Some(l), Some(r)) => (l, r),
        (l, _) => return Kind::Only(if l.is_some() { LEFT } else { RIGHT }),
    };
    if l.dir != r.dir {
        return Kind::Type;
    }
    // A folder's own time and size say nothing about what is in it.
    if l.dir {
        return Kind::Same;
    }
    let apart = l.modified.abs_diff(r.modified);
    // A time nobody knows is no older one.
    let same_time = apart <= SAME_TIME || l.modified == 0 || r.modified == 0;
    if same_time || fat && l.size == r.size && apart.abs_diff(HOUR) <= SAME_TIME {
        return if l.size == r.size { Kind::Same } else { Kind::Size };
    }
    Kind::Newer(if l.modified > r.modified { LEFT } else { RIGHT })
}

// ---- what was found -------------------------------------------------------------------------------

/// One difference. A folder that is on one side only is one, whatever is in it.
#[derive(Clone, PartialEq, Debug)]
pub struct Diff {
    /// Under both roots.
    pub rel: PathBuf,
    pub kind: Kind,
    pub dir: bool,
    /// What copying it takes, a folder with everything in it.
    pub size: u64,
    /// Files in it that are only in the cloud.
    pub online: usize,
    /// Hidden itself or in a hidden folder.
    pub hidden: bool,
}

impl Diff {
    /// Copying from `side` takes it: missing on the other side, or newer here. A folder both sides
    /// have is no difference, so it never is.
    pub fn taken(&self, side: usize) -> bool {
        self.kind == Kind::Only(side) || self.kind == Kind::Newer(side) && !self.dir
    }

    /// Whether the two differ is not known.
    fn unsure(&self) -> bool {
        matches!(self.kind, Kind::Unread | Kind::Link)
    }
}

/// What a walk has found so far.
#[derive(Default)]
pub struct Found {
    /// By [`key`], so that everything in a folder stands together.
    pub diffs: BTreeMap<String, Diff>,
    /// The folders both sides have, by [`key`].
    folders: HashMap<String, Folder>,
    /// Folders read.
    pub dirs: usize,
    /// All folders both sides have were read; only the sizes of the others may be missing.
    judged: bool,
    pub done: bool,
    /// More than [`MOST`] differences.
    pub much: bool,
    /// A drive does not answer.
    pub silent: bool,
    /// The contents are being read: so many bytes of so many.
    pub reading: Option<(u64, u64)>,
    /// Why the two cannot be compared after all.
    pub refused: Option<&'static str>,
}

/// A folder both sides have.
#[derive(Default)]
struct Folder {
    /// Names of the files that are the same, and of the folders both sides have.
    files: Arc<HashSet<u64>>,
    dirs: Arc<HashSet<u64>>,
    /// [`print()`] of either side's list.
    prints: [u64; 2],
}

/// Names are the same without regard to case, as on the disk; accents count.
fn low(name: &str) -> String {
    name.to_lowercase()
}

fn key(rel: &Path) -> String {
    low(&rel.to_string_lossy())
}

fn hash(h: impl Hash) -> u64 {
    let mut s = std::hash::DefaultHasher::new();
    h.hash(&mut s);
    s.finish()
}

/// What a list of a folder looked like, in any order: names, and sizes and times of files. Without
/// hidden items, which a pane may not have.
pub fn print(list: &[Entry]) -> u64 {
    let one = |e: &Entry| hash((low(&e.name), e.is_dir, (!e.is_dir).then_some((e.size, e.modified))));
    list.par_iter().filter(|e| !e.is_hidden()).map(one).reduce(|| 0, u64::wrapping_add)
}

/// What the differences are, for the bar of one side.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Counts {
    pub only: usize,
    pub newer: usize,
    /// Neither side is newer.
    pub other: usize,
    /// Could not be read, or is a link.
    pub unsure: usize,
    /// On both sides, without the unsure ones.
    pub all: usize,
    pub hidden: usize,
}

impl Found {
    pub fn counts(&self, side: usize) -> Counts {
        let mut c = Counts::default();
        for d in self.diffs.values() {
            match d.kind {
                Kind::Only(s) => c.only += (s == side) as usize,
                Kind::Newer(s) => c.newer += (s == side) as usize,
                Kind::Unread | Kind::Link => c.unsure += 1,
                _ => c.other += 1,
            }
            c.all += !d.unsure() as usize;
            c.hidden += (d.hidden && !d.unsure()) as usize;
        }
        c
    }

    /// What the button of `side` copies.
    pub fn plan(&self, side: usize) -> Vec<Diff> {
        self.diffs.values().filter(|d| d.taken(side)).cloned().collect()
    }

    /// What `side` says about the rows of its folder `rel`.
    pub fn marks(&self, rel: &Path, side: usize) -> Marks {
        let mut m = Marks::default();
        // Inside something that is not compared any further.
        if let Some(d) = rel.ancestors().filter_map(|a| self.diffs.get(&key(a))).next() {
            m.rest = match Mark::of(d.kind, side) {
                Some(Mark::Type) => Mark::Here,
                mark => mark.unwrap_or_default(),
            };
            return m;
        }
        let prefix = if rel.as_os_str().is_empty() { String::new() } else { key(rel) + "\\" };
        let mut inside: HashMap<&str, (usize, Mark)> = HashMap::new();
        for (k, d) in self.diffs.range(prefix.clone()..).take_while(|x| x.0.starts_with(&prefix)) {
            match k[prefix.len()..].split_once('\\') {
                None => m.own.extend(Mark::of(d.kind, side).map(|x| (k[prefix.len()..].to_string(), x))),
                Some((name, _)) => {
                    let at = inside.entry(name).or_insert((0, Mark::Link));
                    at.0 += !d.unsure() as usize;
                    if d.kind == Kind::Unread {
                        at.1 = Mark::Unread;
                    }
                }
            }
        }
        m.own.extend(inside.into_iter().map(|(name, (n, else_))| (name.to_string(), if n > 0 { Mark::Inside(n) } else { else_ })));
        if let Some(f) = self.folders.get(&key(rel)) {
            (m.files, m.dirs, m.print) = (f.files.clone(), f.dirs.clone(), Some(f.prints[side]));
        }
        m.whole = self.judged;
        m
    }
}

// ---- what a row says ------------------------------------------------------------------------------

/// What the column says about a row of one side.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mark {
    Here,
    Newer,
    Older,
    Size,
    Content,
    Type,
    /// So many differences in the folder.
    Inside(usize),
    Unread,
    Link,
    /// Not reached yet, or not there when the walk was.
    #[default]
    Unknown,
    Same,
}

fn differences(n: usize) -> String {
    match n {
        1 => "1 rozdíl".into(),
        2..=4 => format!("{n} rozdíly"),
        _ => format!("{} rozdílů", crate::search::thousands(n)),
    }
}

impl Mark {
    /// None: `side` does not have it.
    fn of(kind: Kind, side: usize) -> Option<Mark> {
        Some(match kind {
            Kind::Same => Mark::Same,
            Kind::Only(s) if s == side => Mark::Here,
            Kind::Only(_) => return None,
            Kind::Newer(s) if s == side => Mark::Newer,
            Kind::Newer(_) => Mark::Older,
            Kind::Size => Mark::Size,
            Kind::Content => Mark::Content,
            Kind::Type => Mark::Type,
            Kind::Unread => Mark::Unread,
            Kind::Link => Mark::Link,
        })
    }

    pub fn text(self) -> String {
        match self {
            Mark::Here => "+ jen tady".into(),
            Mark::Newer => "↑ novější".into(),
            Mark::Older => "↓ starší".into(),
            Mark::Size => "≠ jiná velikost".into(),
            Mark::Content => "≠ jiný obsah".into(),
            Mark::Type => "≠ jiný druh".into(),
            Mark::Inside(n) => format!("≠ uvnitř {}", differences(n)),
            Mark::Unread => "? nejde přečíst".into(),
            Mark::Link => "? odkaz".into(),
            Mark::Unknown => "…".into(),
            Mark::Same => "stejné".into(),
        }
    }

    /// The same for a screen reader, which does not see where the pane is.
    pub fn spoken(self, side: usize) -> String {
        let (here, there) = if side == LEFT { ("vlevo", "vpravo") } else { ("vpravo", "vlevo") };
        match self {
            Mark::Here => format!("jen {here}"),
            Mark::Newer => format!("novější než {there}"),
            Mark::Older => format!("starší než {there}"),
            Mark::Size => format!("jiná velikost než {there}"),
            Mark::Content => format!("jiný obsah než {there}"),
            Mark::Type => format!("jiný druh než {there}"),
            Mark::Same => format!("stejné jako {there}"),
            Mark::Inside(n) => format!("uvnitř {}", differences(n)),
            Mark::Unread => "nejde přečíst".into(),
            Mark::Link => "odkaz, neporovnává se".into(),
            Mark::Unknown => "zatím neporovnáno".into(),
        }
    }

    /// Differences first, what is the same last.
    pub fn rank(self) -> u64 {
        match self {
            Mark::Here => 0,
            Mark::Newer => 1,
            Mark::Older => 2,
            Mark::Size => 3,
            Mark::Content => 4,
            Mark::Type => 5,
            Mark::Inside(_) => 6,
            Mark::Unread => 7,
            Mark::Link => 8,
            Mark::Unknown => 9,
            Mark::Same => 10,
        }
    }

    pub fn differs(self) -> bool {
        self.rank() <= 6
    }
}

/// The marks of one folder in one pane.
#[derive(Clone, Default, Debug)]
pub struct Marks {
    own: HashMap<String, Mark>,
    files: Arc<HashSet<u64>>,
    dirs: Arc<HashSet<u64>>,
    /// The walk is over: a folder without differences is the same.
    whole: bool,
    /// What everything else is.
    rest: Mark,
    print: Option<u64>,
}

impl Marks {
    pub fn of(&self, name: &str) -> Mark {
        let name = low(name);
        if let Some(m) = self.own.get(&name) {
            return *m;
        }
        let h = hash(&name);
        if self.files.contains(&h) || self.whole && self.dirs.contains(&h) { Mark::Same } else { self.rest }
    }

    /// The folder is not as the walk saw it.
    pub fn changed(&self, list: &[Entry]) -> bool {
        self.print.is_some_and(|p| p != print(list))
    }
}

// ---- the walk -------------------------------------------------------------------------------------

/// Both trees read side by side, the nearest folders first. Changes nothing on the disk.
#[derive(Clone)]
pub struct Walk {
    pub roots: [PathBuf; 2],
    pub token: CancelToken,
    pub found: Arc<Mutex<Found>>,
    /// Files of one size are read too, all of them.
    pub content: bool,
    /// What the last reading found out that times and sizes do not say.
    known: Arc<Mutex<Known>>,
}

/// By [`key`]: whether the contents are the same, and the files that were read.
type Known = HashMap<String, (bool, [Facts; 2])>;

/// Two files of one size: their contents may say something else than their times.
struct Twins {
    /// As it stands without that: `Same` or `Newer`.
    was: Diff,
    /// The size of one.
    size: u64,
}

/// From the thread that reads the files.
enum Read {
    More(u64),
    /// Of the next pair; None: it could not be read.
    Known(Option<(bool, [Facts; 2])>),
}

pub fn at(root: &Path, rel: &Path) -> PathBuf {
    if rel.as_os_str().is_empty() { root.to_path_buf() } else { root.join(rel) }
}

/// The name of `p` as the disk has it: a path finds its item with other capitals too.
fn real_name(p: &Path) -> Option<String> {
    use windows::Win32::Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW};
    let mut d = WIN32_FIND_DATAW::default();
    unsafe {
        let _ = FindClose(FindFirstFileW(windows::core::PCWSTR(fsys::wide_path(p).as_ptr()), &mut d).ok()?);
    }
    Some(fsys::from_wide(&d.cFileName))
}

pub const NESTED: &str = "Jedna složka je uvnitř druhé, porovnat nejdou.";
pub const ONE: &str = "V obou panelech je stejná složka.";

/// Why the two folders cannot be compared, going by their paths.
pub fn refusal(a: &Path, b: &Path) -> Option<&'static str> {
    let (a, b) = (PathBuf::from(key(a)), PathBuf::from(key(b)));
    if a == b { Some(ONE) } else { (a.starts_with(&b) || b.starts_with(&a)).then_some(NESTED) }
}

/// A drive that does not answer, or a folder that cannot be read.
enum Miss {
    Silent,
    Unread,
}

/// Reads folders of one side on a thread of its own, which a drive may keep for as long as it likes.
struct Lister {
    ask: Sender<PathBuf>,
    got: Receiver<Result<Vec<Entry>, Miss>>,
}

impl Lister {
    fn new(root: PathBuf) -> Lister {
        let (ask, asked) = channel::<PathBuf>();
        let (tx, got) = channel();
        std::thread::spawn(move || {
            for rel in asked {
                // The folder cannot be read, or nothing on that drive can.
                let miss = |e: std::io::Error| if e.raw_os_error() == Some(1460) || std::fs::metadata(&root).is_err() { Miss::Silent } else { Miss::Unread };
                if tx.send(fsys::list_dir(&at(&root, &rel), true).map_err(miss)).is_err() {
                    return;
                }
            }
        });
        Lister { ask, got }
    }
}

/// What reading one folder of both sides gave.
#[derive(Default)]
struct Level {
    diffs: Vec<Diff>,
    folder: Folder,
    /// The folders both sides have, and whether they are hidden.
    deeper: Vec<(PathBuf, bool)>,
    pairs: Vec<Twins>,
}

/// Windows' own, in the root of a drive: nobody's files.
const NOT_OURS: [&str; 2] = ["$recycle.bin", "system volume information"];

/// `wants`: the files whose contents are looked at, by [`key`].
fn level(roots: &[PathBuf; 2], rel: &Path, hidden: bool, both: [&[Entry]; 2], fat: bool, wants: &dyn Fn(&str) -> bool) -> Level {
    let mut out = Level::default();
    let mut names: BTreeMap<String, [Option<&Entry>; 2]> = BTreeMap::new();
    // Two names of one folder that only differ in case: which one belongs to which is not known.
    let mut twice = HashSet::new();
    for (side, list) in both.iter().enumerate() {
        for e in *list {
            let k = low(&e.name);
            if rel.as_os_str().is_empty() && roots[side].parent().is_none() && NOT_OURS.contains(&k.as_str()) {
                continue;
            }
            if names.entry(k.clone()).or_default()[side].replace(e).is_some() {
                twice.insert(k);
            }
        }
    }
    let (mut files, mut dirs) = (HashSet::new(), HashSet::new());
    for (k, pair) in names {
        let item = |side: usize| pair[side].map(|e| Item { dir: e.is_dir, size: e.size, modified: e.modified, link: crate::walk::is_link(&at(&roots[side], rel), e) });
        let mut kind = if twice.contains(&k) { Kind::Unread } else { judge(item(LEFT), item(RIGHT), fat) };
        let there = || pair.into_iter().flatten();
        let dir = there().any(|e| e.is_dir);
        // Listing a folder that is only in the cloud would fetch it.
        if kind == Kind::Same && dir && there().any(Entry::is_placeholder) {
            kind = Kind::Unread;
        }
        let Some(e) = pair[if matches!(kind, Kind::Only(RIGHT) | Kind::Newer(RIGHT)) { RIGHT } else { LEFT }].or(pair[RIGHT]) else { continue };
        let (rel, hidden) = (rel.join(&e.name), hidden || there().any(Entry::is_hidden));
        let diff = Diff { rel: rel.clone(), kind, dir, size: if dir { 0 } else { e.size }, online: (!dir && e.is_placeholder()) as usize, hidden };
        // A file that is only in the cloud is never opened.
        if let ([Some(l), Some(r)], false, Kind::Same | Kind::Newer(_)) = (pair, dir, kind)
            && l.size == r.size
            && !l.is_placeholder()
            && !r.is_placeholder()
            && wants(&key(&rel))
        {
            out.pairs.push(Twins { was: diff.clone(), size: e.size });
        }
        if kind != Kind::Same {
            out.diffs.push(diff);
        } else if dir {
            dirs.insert(hash(&k));
            out.deeper.push((rel, hidden));
        } else {
            files.insert(hash(&k));
        }
    }
    out.folder = Folder { files: Arc::new(files), dirs: Arc::new(dirs), prints: both.map(print) };
    out
}

/// One of the folders is on FAT or FAT32 (exFAT knows what its times mean).
fn on_fat(p: &Path) -> bool {
    use windows::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};
    let w = fsys::wide_path(p);
    let (mut root, mut name) = ([0u16; 512], [0u16; 32]);
    unsafe {
        GetVolumePathNameW(windows::core::PCWSTR(w.as_ptr()), &mut root).is_ok()
            && GetVolumeInformationW(windows::core::PCWSTR(root.as_ptr()), None, None, None, None, Some(&mut name)).is_ok()
    }
    .then(|| fsys::from_wide(&name))
    .is_some_and(|n| n == "FAT" || n == "FAT32")
}

impl Walk {
    pub fn new(roots: [PathBuf; 2]) -> Walk {
        Walk { roots, token: CancelToken::new(), found: Default::default(), content: false, known: Default::default() }
    }

    /// The same two folders anew.
    pub fn anew(&self, content: bool) -> Walk {
        Walk { content, known: self.known.clone(), ..Walk::new(self.roots.clone()) }
    }

    pub fn found(&self) -> MutexGuard<'_, Found> {
        self.found.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The whole walk, on the caller's thread. `tell` is called when there is something new to show.
    pub fn run(&self, mut tell: impl FnMut()) {
        // The same folder may have two paths (a junction, a mapped drive).
        if let [Ok(a), Ok(b)] = [LEFT, RIGHT].map(|s| std::fs::canonicalize(&self.roots[s]))
            && let Some(why) = refusal(&a, &b)
        {
            let mut f = self.found();
            (f.refused, f.done) = (Some(why), true);
            return;
        }
        let fat = self.roots.iter().any(|r| on_fat(r));
        let listers = self.roots.clone().map(Lister::new);
        let mut told = Instant::now();
        let mut queue = VecDeque::from([(PathBuf::new(), false)]);
        let known: HashSet<String> = self.known.lock().unwrap().keys().cloned().collect();
        let mut pairs = Vec::new();
        while let Some((rel, hidden)) = queue.pop_front() {
            // Both at once.
            listers.iter().for_each(|l| drop(l.ask.send(rel.clone())));
            let Some(left) = self.take(&listers[LEFT], &rel, &mut told, &mut tell) else { return };
            let Some(right) = self.take(&listers[RIGHT], &rel, &mut told, &mut tell) else { return };
            let l = match (&left, &right) {
                (Some(l), Some(r)) => level(&self.roots, &rel, hidden, [l, r], fat, &|k| self.content || known.contains(k)),
                _ => Level { diffs: vec![Diff { rel: rel.clone(), kind: Kind::Unread, dir: true, size: 0, online: 0, hidden }], ..Default::default() },
            };
            let mut f = self.found();
            f.dirs += 1;
            if left.is_some() && right.is_some() {
                f.folders.insert(key(&rel), l.folder);
            }
            f.diffs.extend(l.diffs.into_iter().map(|d| (key(&d.rel), d)));
            if f.diffs.len() > MOST {
                (f.much, f.done) = (true, true);
                return;
            }
            queue.extend(l.deeper);
            pairs.extend(l.pairs);
        }
        if !self.read(pairs, &mut told, &mut tell) {
            return;
        }
        self.found().judged = true;
        // How much there is in the folders of one side.
        let only: Vec<(String, PathBuf, usize)> = self.found().diffs.iter().filter(|d| d.1.dir).filter_map(|(k, d)| if let Kind::Only(s) = d.kind { Some((k.clone(), d.rel.clone(), s)) } else { None }).collect();
        for (k, rel, side) in only {
            let (mut size, mut online, mut queue) = (0, 0, vec![rel]);
            while let Some(rel) = queue.pop() {
                let _ = listers[side].ask.send(rel.clone());
                let Some(list) = self.take(&listers[side], &rel, &mut told, &mut tell) else { return };
                let dir = at(&self.roots[side], &rel);
                for e in list.unwrap_or_default() {
                    if !e.is_dir {
                        size += e.size;
                        online += e.is_placeholder() as usize;
                    } else if !e.is_placeholder() && !crate::walk::is_link(&dir, &e) {
                        queue.push(rel.join(&e.name));
                    }
                }
                self.found().dirs += 1;
            }
            if let Some(d) = self.found().diffs.get_mut(&k) {
                (d.size, d.online) = (size, online);
            }
        }
        self.found().done = true;
    }

    /// Reads the contents of `pairs`, or only makes sure that nobody wrote to them since they were read.
    /// False: nobody wants to know any more, or there are too many differences.
    fn read(&self, pairs: Vec<Twins>, told: &mut Instant, tell: &mut impl FnMut()) -> bool {
        let known = self.known.lock().unwrap().clone();
        if self.content {
            self.found().reading = Some((0, pairs.iter().map(|p| p.size).sum()));
            tell();
        }
        let (tx, got) = channel();
        let (token, content) = (self.token.clone(), self.content);
        let files: Vec<([PathBuf; 2], Option<(bool, [Facts; 2])>)> = pairs.iter().map(|p| ([LEFT, RIGHT].map(|s| at(&self.roots[s], &p.was.rel)), known.get(&key(&p.was.rel)).cloned())).collect();
        // On a thread of its own, which a drive may keep for as long as it likes.
        std::thread::spawn(move || {
            for (paths, before) in files {
                let verdict = if content { same_content(&paths, &token, |n| drop(tx.send(Read::More(n)))) } else { before.filter(|b| facts(&paths).is_some_and(|f| f == b.1)) };
                if token.is_cancelled() || tx.send(Read::Known(verdict)).is_err() {
                    return;
                }
            }
        });
        let mut last = Instant::now();
        for p in pairs {
            let verdict = loop {
                if self.token.is_cancelled() {
                    return false;
                }
                if told.elapsed() > TELL_EVERY {
                    *told = Instant::now();
                    tell();
                }
                match got.recv_timeout(Duration::from_millis(100)) {
                    Ok(n) => {
                        last = Instant::now();
                        self.found().silent = false;
                        match n {
                            Read::More(n) => self.found().reading.iter_mut().for_each(|r| r.0 += n),
                            Read::Known(v) => break v,
                        }
                    }
                    Err(RecvTimeoutError::Timeout) if last.elapsed() > SILENT => self.found().silent = true,
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break None,
                }
            };
            let k = key(&p.was.rel);
            let mut f = self.found();
            match (&verdict, p.was.kind) {
                (Some((false, _)), Kind::Same) => drop(f.diffs.insert(k.clone(), Diff { kind: Kind::Content, ..p.was })),
                (Some((true, _)), Kind::Newer(_)) => {
                    f.diffs.remove(&k);
                    let (dir, name) = k.rsplit_once('\\').unwrap_or(("", &k));
                    if let Some(dir) = f.folders.get_mut(dir) {
                        Arc::make_mut(&mut dir.files).insert(hash(name));
                    }
                }
                // Asked for its content, it cannot be called the same.
                (None, Kind::Same) if self.content => drop(f.diffs.insert(k.clone(), Diff { kind: Kind::Unread, ..p.was })),
                _ => {
                    self.known.lock().unwrap().remove(&k);
                    continue;
                }
            }
            if f.diffs.len() > MOST {
                (f.much, f.done) = (true, true);
                return false;
            }
            if let Some(v) = verdict {
                self.known.lock().unwrap().insert(k, v);
            }
        }
        self.found().reading = None;
        true
    }

    /// The answer about `rel`. Some(None): it cannot be read. None: nobody wants to know any more.
    fn take(&self, l: &Lister, rel: &Path, told: &mut Instant, tell: &mut impl FnMut()) -> Option<Option<Vec<Entry>>> {
        let since = Instant::now();
        let mut again: Option<Instant> = None;
        loop {
            if self.token.is_cancelled() {
                return None;
            }
            if told.elapsed() > TELL_EVERY {
                *told = Instant::now();
                tell();
            }
            if again.is_some_and(|t| t.elapsed() > ASK_AGAIN) {
                again = None;
                let _ = l.ask.send(rel.to_path_buf());
            }
            let silent = match l.got.recv_timeout(Duration::from_millis(100)) {
                Ok(Ok(v)) => {
                    self.found().silent = false;
                    return Some(Some(v));
                }
                Ok(Err(Miss::Unread)) | Err(RecvTimeoutError::Disconnected) => return Some(None),
                Ok(Err(Miss::Silent)) => {
                    again = Some(Instant::now());
                    true
                }
                Err(RecvTimeoutError::Timeout) => again.is_some() || since.elapsed() > SILENT,
            };
            if silent && !std::mem::replace(&mut self.found().silent, true) {
                *told = Instant::now();
                tell();
            }
        }
    }
}

/// The files as they are now; None when one cannot be read.
fn facts(paths: &[PathBuf; 2]) -> Option<[Facts; 2]> {
    let [Ok(a), Ok(b)] = [LEFT, RIGHT].map(|s| content::open(&paths[s])) else { return None };
    Some([a.facts, b.facts])
}

/// Whether two files of one size have the same content; None when that could not be found out.
fn same_content(paths: &[PathBuf; 2], token: &CancelToken, more: impl FnMut(u64)) -> Option<(bool, [Facts; 2])> {
    let [Ok(a), Ok(b)] = [LEFT, RIGHT].map(|s| content::open(&paths[s])) else { return None };
    let same = match content::same_bytes(&a, &b, token, more) {
        Verdict::Same => true,
        Verdict::Different => false,
        _ => return None,
    };
    Some((same, [a.facts, b.facts]))
}

mod copy;
mod pair;
pub use pair::*;

#[cfg(test)]
mod tests;
