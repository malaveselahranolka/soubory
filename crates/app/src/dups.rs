//! "Najít duplicity": files with the same content in a folder or on a drive, in groups. A worker
//! walks the folders, puts files of one size side by side, tells most of them apart by a few pieces
//! of each, and compares the rest byte by byte. Nothing is chosen by itself: the user ticks what is
//! to go, one copy of each always stays unticked, and [`discard`] is the only door out, into the Bin.
use crate::content::{self, Facts, Opened, Refused, Sample, Verdict};
use crate::fsys::{self, Entry};
use crate::overlay::LINK;
use crate::usage::under;
use fm_index::CancelToken;
use fm_index::win::walker::skip_context;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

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
    class.files.iter().filter(|f| f.gone).for_each(|f| drop(ticks.remove(f.path())));
    if class.there().all(|f| ticks.contains(f.path()))
        && let Some(f) = class.there().next()
    {
        ticks.remove(f.path());
    }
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
}

#[derive(Default)]
struct Shared {
    token: CancelToken,
    now: Mutex<Sofar>,
    /// Called with each step of the worker, on its thread.
    #[cfg(test)]
    hook: Mutex<Option<Box<dyn FnMut(&Sofar, &CancelToken) + Send>>>,
}

impl Shared {
    fn now(&self) -> MutexGuard<'_, Sofar> {
        self.now.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn stopped(&self) -> bool {
        self.token.is_cancelled()
    }

    fn say(&self, change: impl FnOnce(&mut Sofar)) {
        change(&mut self.now());
        #[cfg(test)]
        if let Some(h) = &mut *self.hook.lock().unwrap() {
            h(&self.now(), &self.token);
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
        let list = match fsys::list_dir(&dir, hidden) {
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
            } else if e.is_dir {
                queue.push_back(dir.join(&e.name));
            } else if e.name.ends_with(['.', ' ']) {
                // Most of Windows would take the name for another file's.
                s.say(|n| n.unread += 1);
            } else {
                sizes.entry(e.size).or_default().push((dirs.len(), e));
            }
        }
        dirs.push(dir);
    }
    let mut v: Vec<(usize, Entry)> = sizes.into_values().filter(|v| v.len() > 1).flatten().collect();
    v.sort_by_key(|x| x.0);
    v.into_iter().map(|(d, e)| Entry { full: Some(dirs[d].join(&e.name)), ..e }).collect()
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
                if let Some(i) = self.at {
                    n.found[i] = self.files.clone();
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

/// Sorts one group by content: each file is compared with one of every content met so far.
fn sort_out(group: Vec<Entry>, s: &Shared, before: u64) {
    let mut kinds: Vec<Kind> = Vec::new();
    'files: for (n, e) in group.into_iter().enumerate() {
        let from = before + e.size * (n as u64).saturating_sub(1);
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
                let mut read = from;
                let v = content::same_bytes(&k.open, &o, &s.token, |b| {
                    read += b;
                    s.say(|n| {
                        if let At::Bytes { done, .. } = &mut n.at {
                            *done = read.max(*done);
                        }
                    });
                });
                match v {
                    Verdict::Same => {
                        k.files.push(twin.clone());
                        s.say(|n| match k.at {
                            Some(i) => n.found[i].push(twin),
                            None => {
                                k.at = Some(n.found.len());
                                n.found.push(k.files.clone());
                            }
                        });
                        continue 'files;
                    }
                    Verdict::Different => break,
                    Verdict::Stopped => return,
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
        assert_eq!((s.now().error, s.now().over), (Some(3), true));
    }

    #[test]
    fn stopped_it_keeps_what_was_proven() {
        let d = Dir::new("stop");
        for (n, len) in [("a", 5_000), ("b", 4_000), ("c", 3_000)] {
            (1..=3).for_each(|i| drop(d.file(&format!("{n}{i}"), &vec![1; len])));
        }
        // In the middle of the second group: its first two files are proven, the third is not.
        let s = Shared::default();
        *s.hook.lock().unwrap() = Some(Box::new(|n, t| if n.found.len() == 2 { t.cancel() }));
        search(&d.0, false, &s);
        assert_eq!(found(&d, &s).0, [vec!["a1", "a2", "a3"], vec!["b1", "b2"]]);
        assert_eq!(s.now().at, At::Bytes { done: 14_000, of: 24_000 });
        // Before anything is compared.
        let s = Shared::default();
        *s.hook.lock().unwrap() = Some(Box::new(|n, t| if n.at != At::Names { t.cancel() }));
        search(&d.0, false, &s);
        assert_eq!((found(&d, &s).0.len(), s.now().over), (0, true));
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
}
