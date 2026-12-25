//! Files that previews have open, and fm's own operations that need them. Whoever opens a file for
//! a preview registers first ([`hold`]); an operation has all of them let go ([`let_go`]) and keeps
//! them away until it is done. Both under one lock, for a file is opened on another thread than the
//! one that decided to show it, and an operation may begin in between.
use super::{Arrived, What};
use crate::{fsys, shell::ops};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

/// How long an operation waits for the previews. Somebody else's handler may take longer; then the
/// operation says that the file is in use.
const LIMIT: Duration = Duration::from_secs(2);

pub type Free = Box<dyn FnOnce() + Send>;

struct Held {
    id: u64,
    key: String,
    free: Option<Free>,
}

struct Set {
    id: u64,
    paths: HashMap<String, PathBuf>,
    /// Those that a preview had open or asked for: their previews are told when it is over.
    asked: HashSet<String>,
}

struct Book {
    next: u64,
    held: Vec<Held>,
    away: Vec<Set>,
    missing: Vec<(u64, PathBuf)>,
    /// Folders that are watched for changes: their key, and what ends the watch.
    watched: Vec<(u64, String, Box<dyn Fn() + Send>)>,
    /// What fm goes through for itself ([`reading`]), and whether an operation asks for it.
    reads: Vec<(u64, Vec<String>, Arc<AtomicBool>)>,
    /// What operations rename, move or delete, by the number of their `Away`, and since when.
    moving: Vec<(u64, HashSet<String>, Instant)>,
}

static BOOK: Mutex<Book> = Mutex::new(Book { next: 0, held: Vec::new(), away: Vec::new(), missing: Vec::new(), watched: Vec::new(), reads: Vec::new(), moving: Vec::new() });
static FREED: Condvar = Condvar::new();

fn book() -> MutexGuard<'static, Book> {
    BOOK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tells whether two paths name the same file, however they are written.
fn key(p: &Path) -> String {
    let k = ops::key(p);
    match k.strip_prefix(r"\\?\") {
        Some(k) => k.strip_prefix(r"unc\").map_or_else(|| k.to_string(), |k| format!(r"\\{k}")),
        None => k,
    }
}

/// The path or the folder above it that `has` knows.
fn above(key: &str, has: impl Fn(&str) -> bool) -> Option<&str> {
    std::iter::successors(Some(key), |k| k.rfind('\\').map(|i| &k[..i])).find(|k| has(k))
}

/// A folder above it is among `of`.
fn inside(of: &HashSet<String>, key: &str) -> bool {
    key.rfind('\\').is_some_and(|i| above(&key[..i], |k| of.contains(k)).is_some())
}

/// One of them, or a folder above it, is among `of`.
fn has(of: &HashSet<String>, keys: &[String]) -> bool {
    keys.iter().any(|k| above(k, |k| of.contains(k)).is_some())
}

impl Book {

    fn refuses(&mut self, key: &str) -> bool {
        let mut any = false;
        for a in &mut self.away {
            if let Some(k) = above(key, |k| a.paths.contains_key(k)) {
                a.asked.insert(k.to_string());
                any = true;
            }
        }
        any
    }
}

/// A preview has the file open, or is about to, until this is dropped.
#[must_use]
pub struct Hold(u64);

/// Before every opening of a file for a preview. None: an operation of fm's works with it, say
/// [`super::BUSY`]. `free` closes the file from any thread, or has it closed soon; it must not wait
/// for the UI thread, which may be waiting for the operation.
pub fn hold(path: &Path, free: Option<Free>) -> Option<Hold> {
    let key = key(path);
    let mut b = book();
    if b.refuses(&key) {
        return None;
    }
    b.next += 1;
    let id = b.next;
    b.held.push(Held { id, key, free });
    Some(Hold(id))
}

impl Hold {
    /// The same for what can be closed only once it is open. At once, when an operation came in
    /// between.
    pub fn freed_by(&self, free: impl FnOnce() + Send + 'static) {
        let mut b = book();
        let Some(i) = b.held.iter().position(|h| h.id == self.0) else { return };
        let key = b.held[i].key.clone();
        if b.refuses(&key) {
            drop(b);
            free();
        } else {
            let old = b.held[i].free.replace(Box::new(free));
            drop(b);
            // What it owned may close the file, and that can wait for a server.
            drop(old);
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut b = book();
        let gone = b.held.iter().position(|h| h.id == self.0).map(|i| b.held.swap_remove(i));
        drop(b);
        // What it owned may take the lock itself, or wait for a server.
        drop(gone);
        FREED.notify_all();
    }
}

/// Whether an operation of fm's works with the file now. Its preview is told when it is over.
pub fn away(path: &Path) -> bool {
    let mut b = book();
    !b.away.is_empty() && b.refuses(&key(path))
}

/// The paths are an operation's while this lives.
#[must_use]
pub struct Away(u64);

/// For what is renamed, moved or deleted: [`let_go_files`], and no folder inside it is watched and nothing
/// in it read, for Windows would refuse. Both come back afterwards.
pub fn let_go<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Away {
    let paths: Vec<&Path> = paths.into_iter().collect();
    let away = let_go_files(paths.iter().copied());
    // (Only its own: what another operation has may be read again by now, see `PATIENCE`.)
    let mine: HashSet<String> = paths.into_iter().map(key).collect();
    let mut b = book();
    b.moving.push((away.0, mine.clone(), Instant::now()));
    let watched = b.watched.iter().filter(|w| inside(&mine, &w.1)).map(|w| w.2()).count();
    let read = b.reads.iter().filter(|r| has(&mine, &r.1)).map(|r| r.2.store(true, SeqCst)).count();
    if watched + read > 0 {
        drop(FREED.wait_timeout_while(b, LIMIT, |b| b.watched.iter().any(|w| inside(&mine, &w.1)) || b.reads.iter().any(|r| has(&mine, &r.1))));
    }
    away
}

/// How long what fm reads for itself keeps away from a folder that an operation has. A rename is over by
/// then, and one that copies to another drive has nobody in its way.
const PATIENCE: Duration = Duration::from_secs(20);

/// fm has something of these open until this is dropped.
#[must_use]
pub struct Reading(u64, Arc<AtomicBool>);

/// Before a search, the overview or a comparison opens `paths`. Waits while an operation of fm's renames,
/// moves or deletes one of them or a folder above it. Not on the UI thread.
pub fn reading<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Reading {
    let keys: Vec<String> = paths.into_iter().map(key).collect();
    let mut b = book();
    while let Some(left) = b.moving.iter().filter(|m| has(&m.1, &keys)).map(|m| m.2).max().map(|since| PATIENCE.saturating_sub(since.elapsed())).filter(|d| !d.is_zero()) {
        b = FREED.wait_timeout(b, left).unwrap_or_else(|e| e.into_inner()).0;
    }
    b.next += 1;
    let r = Reading(b.next, Arc::default());
    b.reads.push((r.0, keys, r.1.clone()));
    r
}

impl Reading {
    /// An operation waits for what is open: whoever reads for long closes it and begins again.
    pub fn wanted(&self) -> bool {
        self.1.load(SeqCst)
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        book().reads.retain(|r| r.0 != self.0);
        FREED.notify_all();
    }
}

/// Has every preview let go of the paths and of what is in them, and waits for it. Not on the UI
/// thread, which would stand still.
pub fn let_go_files<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Away {
    let paths: HashMap<String, PathBuf> = paths.into_iter().map(|p| (key(p), p.to_path_buf())).collect();
    let mut b = book();
    b.next += 1;
    let id = b.next;
    let (mut asked, mut free) = (HashSet::new(), Vec::new());
    for h in &mut b.held {
        if let Some(k) = above(&h.key, |k| paths.contains_key(k)) {
            asked.insert(k.to_string());
            free.extend(h.free.take());
        }
    }
    b.away.push(Set { id, paths, asked: asked.clone() });
    drop(b);
    if !asked.is_empty() {
        // First: what the readers say once they are stopped is no answer any more.
        super::send(Arrived { id: 0, generation: 0, what: What::Gone(asked.clone()) });
        free.into_iter().for_each(|f| f());
        let b = book();
        drop(FREED.wait_timeout_while(b, LIMIT, |b| b.held.iter().any(|h| above(&h.key, |k| asked.contains(k)).is_some())));
    }
    Away(id)
}

/// A folder is watched for changes until this is dropped.
#[must_use]
pub struct Watched(u64);

/// Before a folder is watched. None: an operation of fm's moves one above it. `end` has the watch end
/// soon.
pub fn watch_folder(dir: &Path, end: impl Fn() + Send + 'static) -> Option<Watched> {
    let key = key(dir);
    let mut b = book();
    if b.moving.iter().any(|m| inside(&m.1, &key)) {
        return None;
    }
    b.next += 1;
    let id = b.next;
    b.watched.push((id, key, Box::new(end)));
    Some(Watched(id))
}

#[cfg(test)]
pub fn watched(dir: &Path) -> bool {
    let key = key(dir);
    book().watched.iter().any(|w| w.1 == key)
}

impl Drop for Watched {
    fn drop(&mut self) {
        book().watched.retain(|w| w.0 != self.0);
        FREED.notify_all();
    }
}

impl Drop for Away {
    fn drop(&mut self) {
        let mut b = book();
        b.moving.retain(|m| m.0 != self.0);
        FREED.notify_all();
        let Some(i) = b.away.iter().position(|a| a.id == self.0) else { return };
        let set = b.away.swap_remove(i);
        let missing: Vec<PathBuf> = b.missing.iter().map(|m| m.1.clone()).collect();
        drop(b);
        let there = |p: &PathBuf| !fsys::hung(p) && ops::there(p);
        // One that was renamed, moved or deleted has nothing to come back to.
        let mut back: HashMap<String, bool> = set.asked.into_iter().map(|k| (set.paths.get(&k).is_some_and(there), k)).map(|(there, k)| (k, there)).collect();
        back.extend(missing.iter().filter(|p| there(p)).map(|p| (key(p), true)));
        if !back.is_empty() {
            super::send(Arrived { id: 0, generation: 0, what: What::Back(back) });
        }
    }
}

/// A preview whose file an operation took away. While this lives, it is told when one after that
/// has brought the file back.
pub struct Missing(u64);

pub fn missing(path: &Path) -> Missing {
    let mut b = book();
    b.next += 1;
    let id = b.next;
    b.missing.push((id, path.to_path_buf()));
    Missing(id)
}

impl Drop for Missing {
    fn drop(&mut self) {
        book().missing.retain(|m| m.0 != self.0);
    }
}

/// What `get` has for the path, or for the folder of an operation that it is in.
pub fn part_of<T>(path: &Path, get: impl Fn(&str) -> Option<T>) -> Option<T> {
    let key = key(path);
    above(&key, |k| get(k).is_some()).and_then(&get)
}

/// Waits until no preview has a file of the drive `root` open, but not longer than `limit`.
/// Not on the UI thread. The previews must have been told to end.
pub fn released(root: &str, limit: Duration) -> bool {
    !FREED.wait_timeout_while(book(), limit, |b| b.held.iter().any(|h| crate::links::on(Path::new(&h.key), root))).unwrap().1.timed_out()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::shell::ops::{Item, Kind};
    use std::{
        os::windows::fs::OpenOptionsExt,
        sync::{atomic::AtomicUsize, mpsc::channel},
    };

    /// Seconds for what must come: this machine may be busy with other work for minutes.
    const LONG: u64 = 300;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("fm-hold-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
        fn file(&self, name: &str) -> PathBuf {
            let p = self.0.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "obsah").unwrap();
            p
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `work` reads what is in `dir`: it waits while an operation has it, and goes on after that.
    pub(crate) fn waits(dir: &Path, work: impl FnOnce() + Send + 'static) {
        let away = let_go([dir]);
        let (tx, rx) = channel();
        let t = std::thread::spawn(move || {
            work();
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(500)).is_err(), "something in {dir:?} was read");
        drop(away);
        rx.recv_timeout(Duration::from_secs(LONG)).unwrap();
        t.join().unwrap();
    }

    /// In the middle of `work`, which calls what it gets there: an operation renames `dir`, and back. How often
    /// that was called.
    pub(crate) fn renamed_meanwhile(dir: &Path, work: impl FnOnce(&mut dyn FnMut())) -> usize {
        let aside = dir.with_extension("jinde");
        let (whole, mut n, mut t) = (dir, 0, None);
        work(&mut || {
            n += 1;
            if n > 1 {
                return;
            }
            let (dir, aside) = (dir.to_path_buf(), aside.clone());
            t = Some(std::thread::spawn(move || {
                let _away = let_go([&*dir]);
                for (a, b) in [(&dir, &aside), (&aside, &dir)] {
                    let start = Instant::now();
                    while let Err(e) = std::fs::rename(a, b) {
                        assert!(start.elapsed() < Duration::from_secs(LONG), "{e}");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            }));
            asked_for(whole);
        });
        t.unwrap().join().unwrap();
        n
    }

    /// Until an operation asks for something in `dir` that is being read.
    pub(crate) fn asked_for(dir: &Path) {
        let (k, start) = (key(dir), Instant::now());
        while !book().reads.iter().any(|r| r.2.load(SeqCst) && r.1.iter().any(|p| above(p, |a| a == k).is_some())) {
            assert!(start.elapsed() < Duration::from_secs(LONG), "nobody says that it reads");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A long move lets reads in again after a while. Another operation has nothing to do with them.
    #[test]
    fn an_operation_asks_only_for_its_own_paths() {
        let long = let_go([Path::new(r"Q:\long")]);
        // (As if it went on for that long.)
        book().moving.iter_mut().filter(|m| m.0 == long.0).for_each(|m| m.2 = m.2.checked_sub(PATIENCE).unwrap());
        let r = reading([Path::new(r"Q:\long\a.bin")]);
        drop(let_go([Path::new(r"Q:\other")]));
        assert!(!r.wanted());
        drop((r, long));
    }

    #[test]
    fn what_is_read_is_asked_for_and_only_there() {
        let r = [r"Q:\read\a\1.bin", r"Q:\read\b"].map(|p| reading([Path::new(p)]));
        let t = std::thread::spawn(|| let_go([Path::new(r"Q:\read\A")]));
        while !r[0].wanted() {
            std::thread::yield_now();
        }
        assert!(!r[1].wanted());
        drop(r);
        let away = t.join().unwrap();
        // Of the folder itself something may be open as well, not of the one above it.
        drop(reading([Path::new(r"Q:\read")]));
        waits(Path::new(r"Q:\wait"), || drop(reading([Path::new(r"Q:\wait")])));
        drop(away);
    }

    /// A handler: a thread with the file open so that nobody can rename or delete it, until it is
    /// told to end. Like prevhost it lets go only after a while.
    pub(crate) fn handler(p: &Path) -> std::thread::JoinHandle<()> {
        let (tx, rx) = channel::<()>();
        let h = hold(p, Some(Box::new(move || drop(tx)))).unwrap();
        let f = std::fs::OpenOptions::new().read(true).share_mode(1).open(p).unwrap();
        std::thread::spawn(move || {
            let _ = rx.recv();
            std::thread::sleep(Duration::from_millis(100));
            drop(f);
            drop(h);
        })
    }

    #[test]
    fn a_file_is_found_however_its_path_is_written() {
        let within = |p: &str, of: &str| part_of(Path::new(p), |k| (k == key(Path::new(of))).then_some(())).is_some();
        let folder = r"C:\Práce\Smlouvy\";
        for p in [r"c:\práce\SMLOUVY", r"C:\Práce\Smlouvy\a.pdf", r"\\?\C:\Práce\Smlouvy\2026\a.pdf"] {
            assert!(within(p, folder), "{p}");
        }
        for p in [r"C:\Práce\Smlouvy 2\a.pdf", r"C:\Práce", r"D:\Práce\Smlouvy\a.pdf"] {
            assert!(!within(p, folder), "{p}");
        }
        assert!(within(r"\\Server\Data\a.pdf", r"\\?\UNC\server\data\A.pdf"));
        assert!(within(r"E:\a.pdf", r"E:\"));
    }

    #[test]
    fn nothing_opens_a_file_while_an_operation_has_it() {
        let p = Path::new(r"Q:\hold\a.pdf");
        let (a, b) = (let_go([p]), let_go([Path::new(r"Q:\hold")]));
        assert!(away(p) && hold(p, None).is_none());
        drop(a);
        assert!(away(p) && away(Path::new(r"q:\HOLD\b.txt")) && !away(Path::new(r"Q:\holder")));
        drop(b);
        assert!(!away(p));
        let h = hold(p, None).unwrap();
        // Closed at once: the operation came between the registration and the opening.
        let (tx, rx) = channel();
        let t = std::thread::spawn(|| drop(let_go([Path::new(r"Q:\hold\a.pdf")])));
        while !away(p) {
            std::thread::yield_now();
        }
        h.freed_by(move || tx.send(()).unwrap());
        rx.recv().unwrap();
        drop(h);
        t.join().unwrap();
        // The way to close it is used once and dropped with it.
        let n = Arc::new(AtomicUsize::new(0));
        let h = hold(p, None).unwrap();
        let m = n.clone();
        h.freed_by(move || {
            m.fetch_add(1, SeqCst);
        });
        drop(h);
        drop(let_go([p]));
        assert_eq!((n.load(SeqCst), Arc::strong_count(&n)), (0, 1));
    }

    /// Closing a file can wait for its server. The UI thread asks here about every file it shows and
    /// must not wait with it.
    #[test]
    fn what_closes_slowly_holds_nobody_up() {
        struct Slow(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);
        impl Drop for Slow {
            fn drop(&mut self) {
                let _ = self.0.send(());
                let _ = self.1.recv();
            }
        }
        let slow = || {
            let ((closing, begun), (end, wait)) = (channel(), channel());
            (Slow(closing, wait), begun, end)
        };
        let p = Path::new(r"Q:\slow\a.pdf");
        let meanwhile = |begun: std::sync::mpsc::Receiver<()>, end: std::sync::mpsc::Sender<()>| {
            begun.recv().unwrap();
            let (tx, rx) = channel();
            let t = std::thread::spawn(move || tx.send(away(Path::new(r"Q:\other.txt"))));
            let answer = rx.recv_timeout(Duration::from_secs(LONG));
            drop(end);
            let _ = t.join();
            answer
        };
        // Another way to free it takes the place of the first one.
        let (held, begun, end) = slow();
        let t = std::thread::spawn(move || {
            let h = hold(p, None).unwrap();
            h.freed_by(move || drop(held));
            h.freed_by(|| ());
        });
        assert_eq!(meanwhile(begun, end), Ok(false));
        t.join().unwrap();
        // The preview ends.
        let (held, begun, end) = slow();
        let t = std::thread::spawn(move || drop(hold(p, Some(Box::new(move || drop(held)))).unwrap()));
        assert_eq!(meanwhile(begun, end), Ok(false));
        t.join().unwrap();
        // Refused, before it was open and after.
        for early in [true, false] {
            let (held, begun, end) = slow();
            let t = std::thread::spawn(move || {
                let h = (!early).then(|| hold(p, None).unwrap());
                let taken = Away(taken(p));
                match h {
                    Some(h) => h.freed_by(move || drop(held)),
                    None => assert!(hold(p, Some(Box::new(move || drop(held)))).is_none()),
                }
                drop(taken);
            });
            assert_eq!(meanwhile(begun, end), Ok(false), "early: {early}");
            t.join().unwrap();
        }
    }

    /// An operation has the file, without waiting for its previews.
    fn taken(p: &Path) -> u64 {
        let mut b = book();
        b.next += 1;
        let id = b.next;
        b.away.push(Set { id, paths: [(key(p), p.to_path_buf())].into(), asked: HashSet::new() });
        id
    }

    /// Another thread asks for the file all the time: it never has it while an operation does.
    #[test]
    fn a_hold_never_slips_into_an_operation() {
        let p = Path::new(r"Q:\race\a.pdf");
        let (open, end, had) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
        let (o, e, n) = (open.clone(), end.clone(), had.clone());
        let t = std::thread::spawn(move || {
            while !e.load(SeqCst) {
                let stop = Arc::new(AtomicBool::new(false));
                let s = stop.clone();
                let Some(h) = hold(p, Some(Box::new(move || s.store(true, SeqCst)))) else { continue };
                o.store(true, SeqCst);
                while !stop.load(SeqCst) && !e.load(SeqCst) {
                    std::thread::yield_now();
                }
                o.store(false, SeqCst);
                n.fetch_add(1, SeqCst);
                drop(h);
            }
        });
        for i in 0..2000 {
            let a = let_go([p]);
            for _ in 0..20 {
                assert!(!open.load(SeqCst), "round {i}");
                std::thread::yield_now();
            }
            drop(a);
        }
        end.store(true, SeqCst);
        t.join().unwrap();
        assert!(had.load(SeqCst) > 0);
    }

    #[test]
    fn operations_get_a_file_that_a_preview_has_open() {
        let _ = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
        let d = Dir::new("ops");
        let run = |kind, item: Item| {
            let r = ops::run(Default::default(), kind, vec![item]);
            assert!(r.failed.is_empty() && !r.cancelled && !r.facts.is_empty(), "{kind:?} {:?}", r.failed);
        };
        let (a, b) = (d.file("a.pdf"), d.0.join("b.pdf"));
        let t = handler(&a);
        crate::shell::rename_raw(&a, &b).unwrap();
        t.join().unwrap();
        // By its folder.
        let inside = d.file(r"Složka\Uvnitř\c.pdf");
        let t = handler(&inside);
        crate::shell::rename_raw(&d.0.join("Složka"), &d.0.join("Jiná")).unwrap();
        t.join().unwrap();
        let inside = d.0.join(r"Jiná\Uvnitř\c.pdf");
        let t = handler(&inside);
        std::fs::create_dir(d.0.join("Cíl")).unwrap();
        run(Kind::Move, Item { src: d.0.join("Jiná"), name: None, dir: Some(d.0.join("Cíl")) });
        t.join().unwrap();
        // Back again, as undo does it.
        let t = handler(&d.0.join(r"Cíl\Jiná\Uvnitř\c.pdf"));
        let r = ops::run_back(Default::default(), Kind::Move, vec![Item { src: d.0.join(r"Cíl\Jiná"), name: None, dir: Some(d.0.clone()) }]);
        assert!(r.failed.is_empty() && inside.exists(), "{:?}", r.failed);
        t.join().unwrap();
        let t = handler(&b);
        // What a deletion finds once it has begun: `run` itself would show Windows' question.
        let busy = let_go([&*b]);
        std::fs::remove_file(&b).unwrap();
        assert!(!b.exists());
        drop(busy);
        t.join().unwrap();
        // A copy leaves the preview of its source alone.
        let t = handler(&inside);
        run(Kind::Copy, Item { src: inside.clone(), name: None, dir: Some(d.0.join("Cíl")) });
        assert!(!t.is_finished() && !away(&inside));
        drop(let_go([&*inside]));
        t.join().unwrap();
    }

    /// Only what is inside a folder that moves is not watched meanwhile: that folder itself is, and so
    /// is all of one that files are copied into.
    #[test]
    fn only_a_folder_that_moves_has_no_watch_inside() {
        let watched = |p: &str| watch_folder(Path::new(p), || ()).is_some();
        let all = || [r"Q:\moves", r"Q:\moves\in", r"Q:\MOVES\in\deep", r"Q:\moves2\in", "Q:"].map(watched);
        let into = let_go_files([Path::new(r"Q:\moves")]);
        assert_eq!(all(), [true; 5]);
        let away = let_go([Path::new(r"Q:\moves")]);
        assert_eq!(all(), [true, false, false, true, true]);
        drop(into);
        assert!(!watched(r"Q:\moves\in"));
        drop(away);
        assert_eq!(all(), [true; 5]);
    }

    #[test]
    fn one_that_does_not_let_go_costs_two_seconds() {
        let p = Path::new(r"Q:\hung\a.doc");
        let h = hold(p, Some(Box::new(|| {}))).unwrap();
        let t = Instant::now();
        drop(let_go([p]));
        assert!((LIMIT..LIMIT * 20).contains(&t.elapsed()), "{:?}", t.elapsed());
        drop(h);
        let t = Instant::now();
        drop(let_go([p]));
        assert!(t.elapsed() < LIMIT);
    }

    #[test]
    fn a_drive_is_free_once_its_previews_ended() {
        let p = Path::new(r"R:\a.pdf");
        let root = fsys::root_key(p).unwrap();
        let (a, b) = (hold(p, None), hold(p, None));
        let _other = hold(Path::new(r"S:\a.pdf"), None);
        drop(a);
        assert!(!released(&root, Duration::from_millis(20)));
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(b);
        });
        assert!(released(&root, Duration::from_secs(5)));
    }
}
