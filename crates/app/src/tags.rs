//! Finder colour tags, stored in `%LOCALAPPDATA%\fm\tags.tsv` (never written into the files).
//! One line per tagged item: `<mask>\t<full path>`. Our own renames and moves carry tags along.
use crate::bg;
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, mpsc},
    time::{Duration, Instant},
};

type Map = HashMap<String, (u8, PathBuf)>;
/// A change to the tags; says whether there was anything to change.
type Change = Box<dyn Fn(&mut Map) -> bool + Send>;

struct Store {
    file: PathBuf,
    /// None until the file was read. Nothing is ever saved over a file that could not be read.
    map: Option<Map>,
    tried: Option<Instant>,
    backed_up: bool,
    /// What followed the user's files but could not be saved yet.
    owed: Vec<Change>,
}

/// The file's side of the tags: it is held while the disk is asked, so by `bg::save` alone.
static STORE: Mutex<Option<Store>> = Mutex::new(None);

/// The tags as this process knows them, for whoever looks (every row that is drawn) and for file
/// operations, which finish on threads of their own. No disk is asked while it is held.
struct Seen {
    /// None until the file was read.
    map: Option<Map>,
    /// On their way to the file and in `map` already. The user's own are taken back if they cannot be saved,
    /// and whoever made them is told.
    todo: VecDeque<(Arc<dyn Fn(&mut Map) -> bool + Send + Sync>, Option<mpsc::Sender<bool>>)>,
    /// The file still lacks something that could not be written.
    owed: bool,
    tried: Option<Instant>,
    /// The UI thread went on without the file.
    late: bool,
}

static SEEN: Mutex<Seen> = Mutex::new(Seen { map: None, todo: VecDeque::new(), owed: false, tried: None, late: false });

fn seen() -> MutexGuard<'static, Seen> {
    SEEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// Asks the tags. On the UI thread the file is waited for a moment, once; when it takes longer the tags
/// appear when they are read. An unreadable file (a lock by a virus scan or a sync) is asked again later.
fn with<R: Default>(f: impl FnOnce(&Map) -> R) -> R {
    let mut s = seen();
    if s.map.is_none() || s.owed {
        let due = s.tried.is_none_or(|t| t.elapsed() > Duration::from_secs(2));
        if due {
            s.tried = Some(Instant::now());
        }
        let (unread, ui) = (s.map.is_none(), !crate::win::hub().is_invalid());
        drop(s);
        if due {
            bg::save(|| sync(false));
        }
        if unread && (due || !ui) {
            bg::saved(if ui { bg::MOMENT } else { bg::LONG });
        }
        s = seen();
        s.late |= unread && due && s.map.is_none();
    }
    s.map.as_ref().map(f).unwrap_or_default()
}

/// Makes a change: seen at once, in the file when the disk gets to it.
fn change(c: impl Fn(&mut Map) -> bool + Send + Sync + 'static, told: Option<mpsc::Sender<bool>>) {
    let c = Arc::new(c);
    let mut s = seen();
    if let Some(m) = &mut s.map {
        c(m);
    }
    s.todo.push_back((c, told));
    drop(s);
    bg::save(|| sync(true));
}

/// [`change`] for what the user asked for: whether it was saved comes back.
fn asked(c: impl Fn(&mut Map) -> bool + Send + Sync + 'static) -> mpsc::Receiver<bool> {
    let (told, saved) = mpsc::channel();
    change(c, Some(told));
    saved
}

/// Takes the next change to the file (`next`), or reads it and writes what is owed. For `bg::save`.
fn sync(next: bool) {
    let next = if next { seen().todo.front().cloned() } else { None };
    let (done, mut told) = (next.is_some(), None);
    let mut store = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let store = store.get_or_insert_with(|| Store::new(dir().join("tags.tsv")));
    match next {
        Some((c, Some(tell))) => told = Some((tell, store.change(move |m| c(m)))),
        Some((c, None)) => store.follow(move |m| c(m)),
        None => store.read(|_| ()),
    }
    let mut map = store.map.clone();
    let mut s = seen();
    if done {
        s.todo.pop_front();
    }
    if let Some(m) = &mut map {
        s.todo.iter().for_each(|c| _ = c.0(m));
    }
    (s.map, s.owed) = (map, !store.owed.is_empty());
    let late = std::mem::take(&mut s.late);
    drop(s);
    let back = told.is_some_and(|(tell, saved)| {
        _ = tell.send(saved);
        !saved
    });
    if late || back {
        crate::fsys::post_hub(crate::win::WM_APP_KNOWN, crate::fsys::KNOWN_TAGS);
    }
}

pub fn dir() -> PathBuf {
    // Unit tests keep away from the user's tags, and from those of a test run of another build.
    if cfg!(test) { std::env::current_exe().unwrap().with_file_name("fm-test-tags") } else { crate::prefs::data_dir() }
}

fn key(p: &Path) -> String {
    crate::shell::plain(p).to_string_lossy().to_lowercase()
}

impl Store {
    fn new(file: PathBuf) -> Store {
        Store { file, map: None, tried: None, backed_up: false, owed: Vec::new() }
    }

    /// Asks the tags as they are in the file, with what is owed to it. An unreadable one looks empty.
    fn read<R: Default>(&mut self, f: impl FnOnce(&Map) -> R) -> R {
        let wants = self.map.is_none() || !self.owed.is_empty();
        if wants && self.tried.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            self.tried = Some(Instant::now());
            let r = if self.owed.is_empty() { load(&self.file).map(|m| self.map = Some(m)) } else { self.write(None, Duration::ZERO) };
            if let Err(e) = r {
                crate::prefs::log(&format!("tags not read: {e}"));
            }
        }
        self.map.as_ref().map(f).unwrap_or_default()
    }

    /// Makes a change in the file as it is now: another process (a window run as administrator)
    /// has its own copy of the tags and may have written since.
    fn write(&mut self, new: Option<&Change>, wait: Duration) -> std::io::Result<()> {
        if let Some(d) = self.file.parent() {
            std::fs::create_dir_all(d)?;
        }
        let _turn = turn(&self.file, wait)?;
        let mut m = load(&self.file)?;
        let mut changed = false;
        for c in self.owed.iter().chain(new) {
            changed |= c(&mut m);
        }
        #[cfg(test)]
        if m.values().any(|v| v.1.ends_with(UNSAVEABLE)) {
            return Err(std::io::Error::other("a test's"));
        }
        if changed {
            save(&self.file, &m, !self.backed_up)?;
            self.backed_up = true;
        }
        self.owed.clear();
        self.map = Some(m);
        Ok(())
    }

    /// What the user asked for: done in the file, or not at all. Says which.
    fn change(&mut self, c: impl Fn(&mut Map) -> bool + Send + 'static) -> bool {
        let r = self.write(Some(&(Box::new(c) as Change)), Duration::from_secs(1));
        if let Err(e) = &r {
            crate::prefs::log(&format!("tags not saved: {e}"));
        }
        r.is_ok()
    }

    /// What follows the user's files. When it cannot be saved now it is not lost: it holds in
    /// this process and is written with the next try.
    fn follow(&mut self, c: impl Fn(&mut Map) -> bool + Send + 'static) {
        let c: Change = Box::new(c);
        if let Err(e) = self.write(Some(&c), Duration::from_secs(1)) {
            crate::prefs::log(&format!("tags not saved: {e}"));
            if let Some(m) = &mut self.map {
                c(m);
            }
            self.owed.push(c);
            self.tried = Some(Instant::now());
        }
    }
}

/// A tag of a file of this name cannot be saved, for tests.
#[cfg(test)]
pub const UNSAVEABLE: &str = "fm-neulozi-se.txt";

/// Keeps other processes from writing the tags while it is held. A file and not a mutex: one made
/// by a process run as administrator would be closed to the others.
fn turn(file: &Path, wait: Duration) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    let until = Instant::now() + wait;
    loop {
        match std::fs::OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).open(file.with_extension("lock")) {
            Err(e) if e.raw_os_error() == Some(32) && Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            r => return r,
        }
    }
}

fn load(file: &Path) -> std::io::Result<Map> {
    let mut tries = 0;
    let text = loop {
        match std::fs::read(file) {
            Ok(b) => break String::from_utf8_lossy(&b).into_owned(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
            Err(e) if tries == 3 => return Err(e),
            Err(_) => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(30));
            }
        }
    };
    let mut m = Map::new();
    for line in text.lines() {
        if let Some((mask, path)) = line.split_once('\t') {
            if let Ok(mask) = mask.parse::<u8>() {
                let p = PathBuf::from(path);
                m.insert(key(&p), (mask & 0x7F, p));
            }
        }
    }
    Ok(m)
}

/// Writes the whole file aside, flushes it and swaps it in; `backup` keeps the old one first.
fn save(file: &Path, m: &Map, backup: bool) -> std::io::Result<()> {
    use std::io::Write;
    let mut lines: Vec<String> = m
        .values()
        .filter(|(mask, _)| *mask != 0)
        .map(|(mask, p)| format!("{mask}\t{}", p.display()))
        .collect();
    lines.sort();
    if backup && file.exists() {
        std::fs::copy(file, file.with_extension("bak"))?;
    }
    let tmp = file.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(lines.join("\n").as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, file)
}

pub fn mask(p: &Path) -> u8 {
    with(|m| m.get(&key(p)).map_or(0, |e| e.0))
}

/// Tags present on every one of `paths` (for the checkmarks in the menu).
pub fn mask_of_all(paths: &[PathBuf]) -> u8 {
    with(|m| all(m, paths))
}

fn all(m: &Map, paths: &[PathBuf]) -> u8 {
    paths.iter().map(|p| m.get(&key(p)).map_or(0, |e| e.0)).fold(if paths.is_empty() { 0 } else { 0x7F }, |a, b| a & b)
}

/// Adds tag `i` to all paths, or removes it when all of them have it. Whether it was saved comes back, as
/// from all that the user does here (for `shell::tagged`).
pub fn toggle(paths: &[PathBuf], i: usize) -> mpsc::Receiver<bool> {
    let (bit, on, paths) = (1u8 << i, mask_of_all(paths) & 1 << i == 0, paths.to_vec());
    asked(move |m| {
        for p in &paths {
            let e = m.entry(key(p)).or_insert((0, p.clone()));
            if on { e.0 |= bit } else { e.0 &= !bit }
        }
        m.retain(|_, v| v.0 != 0);
        true
    })
}

/// Adds tag `i` to all paths (dropping items onto a tag in the sidebar).
pub fn add(paths: &[PathBuf], i: usize) -> mpsc::Receiver<bool> {
    let paths = paths.to_vec();
    asked(move |m| {
        for p in &paths {
            m.entry(key(p)).or_insert((0, p.clone())).0 |= 1 << i;
        }
        true
    })
}

pub fn clear(paths: &[PathBuf]) -> mpsc::Receiver<bool> {
    let paths = paths.to_vec();
    asked(move |m| paths.iter().fold(false, |c, p| m.remove(&key(p)).is_some() | c))
}

/// Files took the place of others (where, the tags of the old one) and keep their tags.
pub fn kept(items: Vec<(PathBuf, u8)>) {
    if !items.is_empty() {
        change(
            move |m| {
                for (p, mask) in &items {
                    m.entry(key(p)).or_insert((0, p.clone())).0 |= mask;
                }
                true
            },
            None,
        );
    }
}

/// Tags follow items fm moved or renamed (from, to), with everything under a moved folder. In
/// the order given: a swap goes a → x, b → a, x → b.
pub fn moved(pairs: &[(PathBuf, PathBuf)]) {
    if !pairs.is_empty() {
        let pairs = pairs.to_vec();
        change(move |m| follow(m, &pairs), None);
    }
}

/// Items deleted for good take their tags with them, or a later file of the same name would
/// have them.
pub fn gone(paths: &[PathBuf]) {
    if !paths.is_empty() {
        let gone: std::collections::HashSet<String> = paths.iter().map(|p| key(p)).collect();
        change(
            move |m| {
                let n = m.len();
                m.retain(|_, (_, p)| !p.ancestors().any(|d| gone.contains(&key(d))));
                m.len() != n
            },
            None,
        );
    }
}

/// `tail` below `p`, or `p` itself.
pub fn at(p: &Path, tail: &Path) -> PathBuf {
    if tail.as_os_str().is_empty() { p.to_path_buf() } else { crate::fsys::named(&p.join(tail)) }
}

/// The tagged ones of these items and of what is in them: which of `paths`, the way below it, tags.
pub fn under(paths: &[PathBuf]) -> Vec<(usize, PathBuf, u8)> {
    let tops: HashMap<String, usize> = paths.iter().enumerate().map(|(i, p)| (key(p), i)).collect();
    let of = |(mask, p): &(u8, PathBuf)| p.ancestors().find_map(|d| Some((*tops.get(&key(d))?, p.strip_prefix(d).ok()?.to_path_buf(), *mask)));
    with(|m| m.values().filter_map(of).collect())
}

/// Items came from the bin (from, to, their tags): they have exactly these, none of a file whose
/// place they took.
pub fn came_back(items: Vec<(PathBuf, PathBuf, u8)>) {
    if !items.is_empty() {
        change(
            move |m| {
                let mut changed = false;
                for (from, to, mask) in &items {
                    changed |= m.remove(&key(from)).is_some();
                    let old = if *mask == 0 { m.remove(&key(to)) } else { m.insert(key(to), (*mask, to.clone())) };
                    changed |= old.map_or(0, |o| o.0) != *mask;
                }
                changed
            },
            None,
        );
    }
}

fn follow(m: &mut Map, pairs: &[(PathBuf, PathBuf)]) -> bool {
    let mut changed = false;
    let mut rest = pairs;
    while !rest.is_empty() && !m.is_empty() {
        // Pairs that do not build on each other are applied at once.
        let mut from: HashMap<String, &Path> = HashMap::new();
        let mut to: std::collections::HashSet<String> = Default::default();
        let mut n = 0;
        for (a, b) in rest {
            let k = key(a);
            if to.contains(&k) || from.contains_key(&k) {
                break;
            }
            to.insert(key(b));
            from.insert(k, b);
            n += 1;
        }
        rest = &rest[n..];
        let hits: Vec<(String, PathBuf)> = m
            .iter()
            .filter_map(|(k, (_, p))| {
                let (old, new) = p.ancestors().find_map(|d| from.get(&key(d)).map(|n| (d, *n)))?;
                let tail = p.strip_prefix(old).ok()?;
                Some((k.clone(), at(new, tail)))
            })
            .collect();
        let taken: Vec<(u8, PathBuf)> = hits.into_iter().filter_map(|(k, new)| m.remove(&k).map(|e| (e.0, new))).collect();
        changed |= !taken.is_empty();
        m.extend(taken.into_iter().map(|(mask, p)| (key(&p), (mask, p))));
    }
    changed
}

/// Which part of the path is the bin's folder. It is not only at the root of a drive: a disk
/// connected as a folder and a folder of the user's on a server have it in themselves.
fn bin_part(p: &Path) -> Option<usize> {
    p.components().position(|c| c.as_os_str().eq_ignore_ascii_case("$Recycle.Bin"))
}

/// By the path alone: it may only be a copy of a bin, in the backup of an old disk.
pub fn binned(p: &Path) -> bool {
    bin_part(p).is_some()
}

/// The bin's folder in the path when that alone does not tell whether it is Windows' own.
pub fn doubtful_bin(p: &Path) -> Option<PathBuf> {
    let n = bin_part(p).filter(|&n| n != 2 || crate::fsys::is_remote(p))?;
    Some(p.components().take(n + 1).collect())
}

/// Whether Windows itself has this bin: it is at the root of a disk, or on a server in a folder of the
/// user's that is kept there. Asks the disk (on a worker) when the path does not tell.
pub fn real_bin(p: &Path) -> bool {
    use windows::Win32::UI::Shell::*;
    let ids = [FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures, FOLDERID_Music, FOLDERID_Videos, FOLDERID_Contacts, FOLDERID_Favorites, FOLDERID_Links, FOLDERID_SavedGames, FOLDERID_SavedSearches, FOLDERID_RoamingAppData, FOLDERID_StartMenu];
    is_real(p, || ids.iter().filter_map(crate::fsys::known_place).collect())
}

/// Any other bin on a server may be the backup of an old disk or belong to another computer. One taken
/// for a backup by mistake loses nothing: its items go back to their places in it, with their notes.
fn is_real(p: &Path, users: impl FnOnce() -> Vec<PathBuf>) -> bool {
    let Some(n) = bin_part(p) else { return false };
    let dir: PathBuf = p.components().take(n).collect();
    let same = |d: &PathBuf| crate::shell::ops::same(d, &dir);
    if crate::fsys::is_remote(p) { users().iter().any(same) } else { n == 2 || crate::shell::ops::disk_root(&dir).as_ref().is_some_and(same) }
}

/// The deleted item (`$R…`) that `p` is or is inside of, by the path alone. The bin of a disk without
/// owners of files may have no folder for each user.
pub fn bin_item(p: &Path) -> Option<PathBuf> {
    let bin = bin_part(p)?;
    let item = p.components().enumerate().skip(bin + 1).take(2).find(|(_, c)| c.as_os_str().to_string_lossy().starts_with("$R"))?.0;
    Some(p.components().take(item + 1).collect())
}

/// The tagged items that are in the Recycle Bin, as this process knows them, by their paths alone.
pub fn in_bin() -> Vec<PathBuf> {
    with(|m| m.values().filter(|(_, p)| binned(p)).map(|(_, p)| p.clone()).collect())
}

/// Every item carrying tag `i` (fsys::entries_of leaves out what no longer exists), on a worker.
/// What is in the Recycle Bin waits there with its tags and is not listed.
pub fn items_with(i: usize) -> Vec<PathBuf> {
    let all: Vec<PathBuf> = with(|m| m.values().filter(|(mask, _)| mask & (1 << i) != 0).map(|(_, p)| p.clone()).collect());
    // (The windows do not wait for that disk: the tags are free again by now.)
    all.into_iter().filter(|p| !binned(p) || !crate::fsys::hung(p) && !real_bin(p)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(v: &[(&str, u8)]) -> Map {
        v.iter().map(|(p, m)| (key(Path::new(p)), (*m, PathBuf::from(p)))).collect()
    }
    fn pairs(v: &[(&str, &str)]) -> Vec<(PathBuf, PathBuf)> {
        v.iter().map(|(a, b)| (a.into(), b.into())).collect()
    }

    #[test]
    fn tags_follow_moves_folders_swaps_and_odd_letters() {
        let mut m = map(&[(r"C:\x\a.txt", 1), (r"C:\x\b.txt", 2), (r"C:\İ složka\sub\Ž.txt", 4), (r"C:\xy\c.txt", 8)]);
        // a and b swap names; the folder moves with what is in it; "xy" is not under "x".
        let p = pairs(&[(r"C:\x\a.txt", r"C:\x\t"), (r"c:\X\b.txt", r"C:\x\a.txt"), (r"C:\x\t", r"C:\x\b.txt"), (r"C:\İ složka", r"D:\Nová"), (r"C:\x\n", r"C:\x\m")]);
        assert!(follow(&mut m, &p));
        assert_eq!(m, map(&[(r"C:\x\b.txt", 1), (r"C:\x\a.txt", 2), (r"D:\Nová\sub\Ž.txt", 4), (r"C:\xy\c.txt", 8)]));
        assert!(!follow(&mut m, &pairs(&[(r"C:\q", r"C:\r")])));
    }

    #[test]
    fn a_copy_of_a_bin_is_not_the_bin_of_windows() {
        let real = |p: &str| is_real(Path::new(p), || vec![r"\\server\lide\jana\Dokumenty".into(), r"\\server\jana$\".into()]);
        for p in [r"C:\$Recycle.Bin\S-1-5-21-1\$RABC", r"Q:\$RECYCLE.BIN\$RABC\in.txt", r"\\Server\lide\Jana\Dokumenty\$RECYCLE.BIN\$RABC", r"\\server\jana$\$RECYCLE.BIN\$RABC"] {
            assert!(real(p), "{p}");
        }
        // Of an old disk, of a disk another computer shares, and in a folder of the user's there.
        for p in [r"\\nas\zaloha\stary\$RECYCLE.BIN\S-1-5-21-9\$RABC.doc", r"\\pc\d\$RECYCLE.BIN\S-1-5-21-9\$RABC.doc", r"\\server\lide\jana\Dokumenty\stary disk\$RECYCLE.BIN\$RABC"] {
            assert!(!real(p) && !real_bin(Path::new(p)), "{p}");
        }
        let copy = std::env::temp_dir().join(r"$RECYCLE.BIN\S-1-5-21-1\$RABC");
        assert_eq!((binned(&copy), real_bin(&copy), real_bin(Path::new(r"C:\x"))), (true, false, false));
    }

    #[test]
    fn a_locked_file_is_an_error_not_an_empty_store() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = std::env::temp_dir().join(format!("fm-tags-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("tags.tsv");
        assert!(load(&f).unwrap().is_empty());
        let m = map(&[(r"C:\x\a.txt", 5)]);
        save(&f, &m, true).unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&f).unwrap();
        assert!(load(&f).is_err());
        drop(held);
        assert_eq!(load(&f).unwrap(), m);
        save(&f, &map(&[]), true).unwrap();
        assert_eq!(load(&d.join("tags.bak")).unwrap(), m);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Every row that is drawn asks for its tags. They are written, flushed to the disk, by the end of an
    /// operation on whatever thread it ran: that must keep nobody from looking.
    #[test]
    fn whoever_looks_does_not_wait_for_the_file() {
        let p = PathBuf::from(format!(r"C:\fm-look-{}\a.txt", std::process::id()));
        add(&[p.clone()], 1);
        let writes = STORE.lock().unwrap_or_else(|e| e.into_inner());
        let (tx, rx) = std::sync::mpsc::channel();
        let its = p.clone();
        let looks = std::thread::spawn(move || tx.send(mask(&its)));
        let seen = rx.recv_timeout(Duration::from_secs(10));
        drop(writes);
        looks.join().unwrap().ok();
        clear(&[p]);
        assert_eq!(seen, Ok(2));
    }

    /// The end of an operation is told to the UI thread, and there the tags follow what was moved.
    #[test]
    fn tags_follow_at_once_and_are_saved_later() {
        let [a, b] = ["a", "b"].map(|n| PathBuf::from(format!(r"C:\fm-later-{}\{n}.txt", std::process::id())));
        add(&[a.clone()], 2);
        crate::win::stand_in_hub();
        let slow = crate::bg::slow_disk();
        moved(&[(a.clone(), b.clone())]);
        let kept = || load(&dir().join("tags.tsv")).unwrap();
        assert_eq!([&a, &b].map(|p| mask(p)), [0, 4]);
        assert!(kept().contains_key(&key(&a)));
        drop(slow);
        assert!(crate::bg::saved(crate::bg::LONG));
        assert_eq!((kept().get(&key(&a)), kept().get(&key(&b)).map(|e| e.0)), (None, Some(4)));
        clear(&[b.clone()]);
        assert!(crate::bg::saved(crate::bg::LONG) && !kept().contains_key(&key(&b)));
    }

    fn folder(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fm-tags-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }
    fn set(s: &mut Store, p: &str, mask: u8) -> bool {
        let p = PathBuf::from(p);
        s.change(move |m| m.insert(key(&p), (mask, p.clone())).is_none_or(|o| o.0 != mask))
    }

    /// A window run as administrator is a process of its own with its own copy of the tags.
    #[test]
    fn two_processes_keep_each_others_tags() {
        let d = folder("two");
        let mut a = Store::new(d.join("tags.tsv"));
        let mut b = Store::new(d.join("tags.tsv"));
        set(&mut a, r"C:\x\1.txt", 1);
        set(&mut b, r"C:\x\2.txt", 2);
        set(&mut a, r"C:\x\3.txt", 4);
        b.follow(|m| follow(m, &pairs(&[(r"C:\x\3.txt", r"C:\y\3.txt")])));
        let want = map(&[(r"C:\x\1.txt", 1), (r"C:\x\2.txt", 2), (r"C:\y\3.txt", 4)]);
        assert_eq!(load(&a.file).unwrap(), want);
        assert_eq!(b.map.unwrap(), want);
        // At once.
        let threads: Vec<_> = (0..3).map(|k| {
            let f = d.join("tags.tsv");
            std::thread::spawn(move || {
                let mut s = Store::new(f);
                for n in 0..10 {
                    let p = PathBuf::from(format!(r"C:\t\{k}-{n}"));
                    s.follow(move |m| m.insert(key(&p), (1, p.clone())).is_none());
                }
                s.write(None, Duration::from_secs(60)).unwrap();
            })
        }).collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        assert_eq!(load(&a.file).unwrap().len(), 33);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn what_cannot_be_saved_now_is_not_lost() {
        let d = folder("owed");
        let mut s = Store::new(d.join("tags.tsv"));
        set(&mut s, r"C:\x\a.txt", 1);
        let held = turn(&s.file, Duration::ZERO).unwrap();
        // The user is told, and nothing pretends to be tagged.
        assert!(!set(&mut s, r"C:\x\b.txt", 1) && s.map.as_ref().unwrap().len() == 1);
        // A move that took its tag along is kept until it can be written.
        s.follow(|m| follow(m, &pairs(&[(r"C:\x\a.txt", r"C:\y\a.txt")])));
        let want = map(&[(r"C:\y\a.txt", 1)]);
        assert_eq!(s.map.as_ref().unwrap(), &want);
        assert_eq!(load(&s.file).unwrap(), map(&[(r"C:\x\a.txt", 1)]));
        drop(held);
        s.tried = None;
        assert_eq!(s.read(|m| m.len()), 1);
        assert_eq!(load(&s.file).unwrap(), want);
        assert!(s.owed.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
