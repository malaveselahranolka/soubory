#![cfg(windows)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use fm_fs::attrs::{ARCHIVE, COMPRESSED, DIRECTORY, RECALL_ON_DATA_ACCESS, SPARSE_FILE};
use fm_index::r#gen::{XorShift64, generate};
use fm_index::usage::{Counting, Sum, Usage};
use fm_index::win::service::{Answer, Event, Service};
use fm_index::win::walker::{WalkOptions, walk_root};
use fm_index::{CancelToken, EntryId, Index, Meta};

/// How long a test waits for something that must come (see walker_watcher.rs).
const LONG: Duration = Duration::from_secs(300);

const LINKS: Counting = Counting { top: 200, all: false, links: true, elsewhere: None, denied: &[] };

fn dir() -> Meta {
    Meta { attrs: DIRECTORY, size: 0, mtime: 1, file_id: 0 }
}

fn file(size: u64) -> Meta {
    Meta { attrs: ARCHIVE, size, mtime: 1, file_id: 0 }
}

fn ask(idx: &Index, path: &str, how: Counting) -> Usage {
    idx.usage(idx.lookup(path).unwrap(), how, &CancelToken::new()).unwrap()
}

fn row(u: &Usage, name: &str) -> Sum {
    u.rows.iter().find(|r| r.name == name).unwrap_or_else(|| panic!("no {name}")).sum
}

/// The same by the rules as they are written down, entry by entry.
fn recount(idx: &Index, at: EntryId) -> (HashMap<String, Sum>, Vec<u64>) {
    let mut names: HashMap<u64, Vec<EntryId>> = HashMap::new();
    for id in idx.iter_ids().filter(|&i| !idx.is_dir(i) && idx.file_id(i) != 0) {
        names.entry(idx.file_id(id)).or_default().push(id);
    }
    let (mut rows, mut big) = (HashMap::new(), Vec::new());
    for id in idx.iter_ids() {
        let mut top = id;
        while let Some(p) = idx.parent(top).filter(|&p| p != at) {
            top = p;
        }
        if idx.parent(top) != Some(at) {
            continue;
        }
        let sum: &mut Sum = rows.entry(idx.name(top).to_owned()).or_default();
        if idx.is_dir(id) {
            continue;
        }
        let m = idx.meta(id);
        let ids = names.get(&m.file_id).cloned().unwrap_or(vec![id]);
        let size = ids.iter().map(|&i| idx.meta(i).size).max().unwrap();
        if ids.iter().min() != Some(&id) {
            sum.linked += size;
            continue;
        }
        sum.files += 1;
        if m.attrs & RECALL_ON_DATA_ACCESS != 0 {
            sum.online += size;
            continue;
        }
        sum.bytes += size;
        big.push(size);
        if m.attrs & (COMPRESSED | SPARSE_FILE) != 0 {
            sum.packed += size;
        }
    }
    big.sort_unstable_by(|a, b| b.cmp(a));
    big.truncate(200);
    (rows, big)
}

/// A generated index with online, compressed and sparse files, files with several names (some of
/// them with an old size) and folders that share an id with a file.
fn mixed(n: usize) -> Index {
    let mut idx = generate(n, 7);
    let mut rng = XorShift64::new(99);
    let ids: Vec<_> = idx.iter_ids().collect();
    for id in ids {
        let mut m = idx.meta(id);
        if m.attrs & DIRECTORY != 0 {
            if rng.gen_range(10) == 0 {
                idx.set_file_id(id, 1 + rng.gen_range(n / 8) as u64);
            }
            continue;
        }
        match rng.gen_range(20) {
            0 => m.attrs |= RECALL_ON_DATA_ACCESS,
            1 => m.attrs |= COMPRESSED,
            2 => m.attrs |= SPARSE_FILE,
            _ => {}
        }
        if rng.gen_range(3) == 0 {
            m.file_id = 1 + rng.gen_range(n / 8) as u64;
        }
        idx.update_meta(id, m);
    }
    idx
}

#[test]
fn sums_and_biggest_files_equal_a_plain_recount() {
    let mut idx = mixed(6000);
    // Deleted names must not keep a file.
    let gone: Vec<_> = idx.iter_ids().filter(|&i| !idx.is_dir(i) && i % 13 == 0).collect();
    gone.into_iter().for_each(|i| idx.remove(i));
    let dirs: Vec<_> = idx.iter_ids().filter(|&i| idx.is_dir(i)).take(60).collect();
    for d in dirs {
        let u = idx.usage(d, LINKS, &CancelToken::new()).unwrap();
        let (rows, big) = recount(&idx, d);
        assert_eq!(u.rows.len(), rows.len());
        for r in &u.rows {
            assert_eq!(r.sum, rows[&r.name], "{} in {}", r.name, idx.path(d));
        }
        assert_eq!(u.big.iter().map(|b| b.bytes).collect::<Vec<_>>(), big, "{}", idx.path(d));
        assert!(u.big.iter().map(|b| &b.path).collect::<HashSet<_>>().len() == u.big.len());
    }
}

#[test]
fn a_folder_has_the_same_size_as_a_row_and_from_inside() {
    let idx = mixed(6000);
    let mut looked = 0;
    for d in idx.iter_ids().filter(|&i| idx.is_dir(i)).take(200) {
        let Some(parent) = idx.parent(d) else { continue };
        let u = idx.usage(parent, LINKS, &CancelToken::new()).unwrap();
        assert_eq!(idx.usage(d, LINKS, &CancelToken::new()).unwrap().total(), row(&u, idx.name(d)));
        looked += 1;
    }
    assert!(looked > 100);
}

#[test]
fn a_file_with_several_names_counts_once_with_its_largest_size() {
    let mut idx = Index::new();
    let c = idx.add_root("C:\\");
    let a = idx.insert(c, "a", dir());
    let b = idx.insert(c, "b", dir());
    let in_b = idx.insert(b, "in", dir());
    // The owner has the old size.
    idx.insert(a, "x", Meta { file_id: 5, ..file(10) });
    let link = idx.insert(in_b, "y", Meta { file_id: 5, ..file(100) });
    // A folder with the id of a file (one that was deleted and given again) is no name of it.
    idx.insert(c, "folder", Meta { file_id: 6, ..dir() });
    idx.insert(b, "z", Meta { file_id: 6, ..file(7) });
    let check = |idx: &Index| {
        let u = ask(idx, "C:\\", LINKS);
        assert_eq!((row(&u, "a").bytes, row(&u, "a").files), (100, 1));
        assert_eq!((row(&u, "b").bytes, row(&u, "b").linked, row(&u, "b").files), (7, 100, 1));
        assert_eq!(u.big.iter().map(|b| (b.path.as_str(), b.bytes)).collect::<Vec<_>>(), [("C:\\a\\x", 100), ("C:\\b\\z", 7)]);
        let u = ask(idx, "C:\\b", LINKS);
        assert_eq!((row(&u, "in").bytes, row(&u, "in").linked, u.big.len()), (0, 100, 1));
    };
    check(&idx);
    // Renumbering keeps the owner.
    let spare = idx.insert(c, "spare", file(1));
    idx.remove(spare);
    idx.compact();
    check(&idx);
    // Without ids that can be trusted each name is a file.
    let u = ask(&idx, "C:\\", Counting { links: false, ..LINKS });
    assert_eq!((row(&u, "a").bytes, row(&u, "b").bytes), (10, 107));
    // Known under a name outside: it counts there.
    let out = HashSet::from([5]);
    let u = ask(&idx, "C:\\", Counting { elsewhere: Some(&out), ..LINKS });
    assert_eq!((row(&u, "a"), row(&u, "b").bytes), (Sum { linked: 100, ..Default::default() }, 7));
    assert_eq!(u.big.len(), 1);
    let _ = link;
    idx.remove(idx.lookup("C:\\a\\x").unwrap());
    let u = ask(&idx, "C:\\", LINKS);
    assert_eq!((row(&u, "b").bytes, u.big[0].bytes), (107, 100));
}

#[test]
fn skipped_folders_are_reported_and_ones_own_temp_is_not() {
    let mut idx = Index::new();
    let c = idx.add_root("C:\\");
    let users = idx.insert(c, "Users", dir());
    let data = idx.insert(users, "AppData", dir());
    let local = idx.insert(data, "Local", dir());
    idx.insert(local, "Temp", dir());
    idx.insert(local, "empty", dir());
    idx.insert(users, "Temp", dir());
    let web = idx.insert(users, "web", dir());
    idx.insert(web, "Node_Modules", dir());
    let paths = |at: &str, how| ask(&idx, at, how).skipped.into_iter().map(|s| s.1).collect::<HashSet<_>>();
    let all = HashSet::from(["C:\\Users\\AppData\\Local\\Temp".to_owned(), "C:\\Users\\web\\Node_Modules".to_owned()]);
    assert_eq!(paths("C:\\", LINKS), all);
    // Seen from inside AppData the folder is skipped as well.
    assert_eq!(paths("C:\\Users\\AppData\\Local", LINKS).len(), 1);
    assert!(paths("C:\\", Counting { all: true, ..LINKS }).is_empty());
    let u = ask(&idx, "C:\\Users", LINKS);
    assert!(u.skipped.iter().all(|(k, p)| p.starts_with(&format!("C:\\Users\\{}\\", u.rows[*k].name))));
}

#[test]
fn a_cancelled_question_has_no_answer() {
    let idx = generate(20_000, 3);
    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(idx.usage(0, LINKS, &cancel), None);
    let a_file = idx.iter_ids().find(|&i| !idx.is_dir(i)).unwrap();
    assert_eq!(idx.usage(a_file, LINKS, &CancelToken::new()), None);
}

// ---- on the disk ----------------------------------------------------------------------------------

struct Tree {
    at: PathBuf,
    locked: Option<PathBuf>,
}

impl Tree {
    fn new(tag: &str) -> Tree {
        let at = std::env::temp_dir().join(format!("fm-usage-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&at);
        fs::create_dir_all(at.join("root")).unwrap();
        Tree { at, locked: None }
    }
    fn root(&self) -> PathBuf {
        self.at.join("root")
    }
    fn file(&self, rel: &str, size: usize) {
        let p = self.root().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![1u8; size]).unwrap();
    }
    /// Nobody may list this folder (its owner may take that back).
    fn lock(&mut self, rel: &str) {
        let p = self.root().join(rel);
        icacls(&p, &["/deny", "*S-1-1-0:(RD)"]);
        self.locked = Some(p);
    }
}

fn icacls(p: &Path, args: &[&str]) {
    assert!(Command::new("icacls").arg(p).args(args).output().unwrap().status.success());
}

impl Drop for Tree {
    fn drop(&mut self) {
        if let Some(p) = &self.locked {
            let _ = Command::new("icacls").arg(p).args(["/remove:d", "*S-1-1-0"]).output();
        }
        let _ = fs::remove_dir_all(&self.at);
    }
}

fn start(t: &Tree) -> (Service, mpsc::Receiver<Event>) {
    let (tx, rx) = mpsc::channel();
    let send = std::sync::Mutex::new(tx);
    let svc = Service::start(
        vec![t.root().to_string_lossy().into_owned()],
        t.at.join("data"),
        Box::new(move |e| {
            let _ = send.lock().unwrap().send(e);
        }),
    );
    (svc, rx)
}

fn ready(rx: &mpsc::Receiver<Event>) {
    let until = Instant::now() + LONG;
    while !matches!(rx.recv_timeout(until - Instant::now()).expect("the walk ends"), Event::Ready { .. }) {}
}

fn answer(svc: &Service, p: &Path) -> Answer {
    svc.usage(&p.to_string_lossy(), 200, &CancelToken::new())
}

fn usage(svc: &Service, p: &Path) -> Usage {
    match answer(svc, p) {
        Answer::Ready(u) => u,
        a => panic!("{a:?} for {}", p.display()),
    }
}

#[test]
fn the_service_knows_denied_folders_once_it_has_walked() {
    let mut t = Tree::new("denied");
    t.file(r"open\a.bin", 1000);
    t.file(r"half\b.bin", 500);
    t.file(r"half\closed\c.bin", 70);
    t.file(r"half\node_modules\d.bin", 30);
    t.lock(r"half\closed");
    let root = t.root();
    let (svc, rx) = start(&t);
    ready(&rx);
    let u = usage(&svc, &root);
    assert_eq!((row(&u, "open").bytes, row(&u, "half").bytes, u.denied_known), (1000, 500, true));
    let half = u.rows.iter().position(|r| r.name == "half").unwrap();
    assert_eq!(u.denied, [(half, root.join(r"half\closed").to_string_lossy().into_owned())]);
    assert_eq!(u.skipped, [(half, root.join(r"half\node_modules").to_string_lossy().into_owned())]);
    // What it never looked into it does not pretend to know.
    for p in [r"half\closed", r"half\node_modules", "missing", "open\\a.bin"] {
        assert_eq!(answer(&svc, &root.join(p)), Answer::Unknown, "{p}");
    }
    assert_eq!(answer(&svc, &t.at), Answer::Unknown);
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert_eq!(svc.usage(&root.to_string_lossy(), 200, &cancelled), Answer::Cancelled);
    svc.stop();

    // From the snapshot the folder looks empty; the answer says that it may not be.
    let (svc, rx) = start(&t);
    let first = usage(&svc, &root);
    assert!(first.denied_known || first.denied.is_empty());
    ready(&rx);
    let u = usage(&svc, &root);
    assert!(u.denied_known && u.denied.len() == 1);
    svc.stop();
}

#[test]
fn a_walk_of_everything_enters_skipped_folders_and_the_service_knows_its_files_by_id() {
    let t = Tree::new("all");
    t.file(r"a\big.bin", 3000);
    t.file(r"node_modules\own.bin", 200);
    t.file(r"node_modules\in\Code Cache\own2.bin", 20);
    fs::hard_link(t.root().join(r"a\big.bin"), t.root().join(r"node_modules\link.bin")).unwrap();
    let (svc, rx) = start(&t);
    ready(&rx);
    let skipped = t.root().join("node_modules").to_string_lossy().into_owned();
    let walk = |all| walk_root(&skipped, WalkOptions { all, ..Default::default() }, &AtomicBool::new(false), |_| {}).unwrap().0;
    assert_eq!(ask(&walk(false), &skipped, LINKS).total().bytes, 3200);
    let tree = walk(true);
    assert_eq!(ask(&tree, &skipped, LINKS).total().bytes, 3220);
    let ids: Vec<u64> = tree.iter_ids().filter(|&i| !tree.is_dir(i)).map(|i| tree.file_id(i)).collect();
    let known = svc.known(&skipped, &ids).expect("an NTFS temp folder");
    let elsewhere: HashSet<u64> = ids.iter().zip(known).filter(|k| k.1).map(|k| *k.0).collect();
    assert_eq!(elsewhere.len(), 1);
    let u = ask(&tree, &skipped, Counting { all: true, elsewhere: Some(&elsewhere), ..LINKS });
    assert_eq!((u.total().bytes, u.total().linked, u.total().files), (220, 3000, 2));
    svc.stop();
}

/// Speed on an index the size of a big disk; `cargo test --release -- --ignored usage_of_2m`.
#[test]
#[ignore]
fn usage_of_2m_entries_is_quick() {
    let mut idx = generate(2_000_000, 0x2026_1119);
    let mut rng = XorShift64::new(5);
    let files: Vec<_> = idx.iter_ids().filter(|&i| !idx.is_dir(i)).collect();
    for (k, &id) in files.iter().enumerate() {
        // As on C:, every file has an id; about 100 000 have a second name.
        let fid = if k % 18 == 0 { 1 + rng.gen_range(k + 1) as u64 } else { 1 + k as u64 };
        idx.set_file_id(id, fid);
    }
    for links in [false, true] {
        let mut took: Vec<_> = (0..15)
            .map(|_| {
                let t = Instant::now();
                std::hint::black_box(idx.usage(0, Counting { links, ..LINKS }, &CancelToken::new()));
                t.elapsed()
            })
            .collect();
        took.sort();
        println!("usage of 2M entries, links {links}: median {:?}, best {:?}, worst {:?}", took[7], took[0], took[14]);
    }
}
