use super::*;
use std::time::SystemTime;

/// Two folders of its own under %TEMP%, gone afterwards.
pub struct Trees(pub PathBuf);

impl Trees {
    pub fn new(tag: &str) -> Trees {
        let d = std::env::temp_dir().join(format!("fm-compare-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("vlevo")).unwrap();
        std::fs::create_dir_all(d.join("vpravo")).unwrap();
        Trees(d)
    }

    pub fn root(&self, side: usize) -> PathBuf {
        self.0.join(["vlevo", "vpravo"][side])
    }

    /// A file of `side`, `age` seconds old.
    pub fn file(&self, side: usize, rel: &str, text: &str, age: f64) {
        let p = self.root(side).join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        self.touch(side, rel, age);
    }

    pub fn touch(&self, side: usize, rel: &str, age: f64) {
        static NOW: std::sync::LazyLock<SystemTime> = std::sync::LazyLock::new(SystemTime::now);
        let f = std::fs::File::options().write(true).open(self.root(side).join(rel)).unwrap();
        f.set_modified(*NOW - Duration::from_secs_f64(1_000_000.0 + age)).unwrap();
    }

    pub fn both(&self, rel: &str, text: &str) {
        [LEFT, RIGHT].iter().for_each(|&s| self.file(s, rel, text, 0.0));
    }

    pub fn dir(&self, side: usize, rel: &str) {
        std::fs::create_dir_all(self.root(side).join(rel)).unwrap();
    }

    pub fn walk(&self) -> Walk {
        let w = Walk::new([self.root(LEFT), self.root(RIGHT)]);
        w.run(|| {});
        w
    }
}

impl Drop for Trees {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn kinds(w: &Walk) -> Vec<(String, Kind)> {
    w.found().diffs.values().map(|d| (d.rel.to_string_lossy().into_owned(), d.kind)).collect()
}

fn taken(w: &Walk, side: usize) -> Vec<String> {
    w.found().plan(side).iter().map(|d| d.rel.to_string_lossy().into_owned()).collect()
}

#[test]
fn two_items_are_judged_by_time_and_size() {
    const T: u64 = 133_000_000_000_000_000;
    let file = |size: u64, secs: f64| Some(Item { dir: false, size, modified: (T as i64 + (secs * SECOND as f64) as i64) as u64, link: false });
    let dir = |secs: f64| Some(Item { dir: true, ..file(0, secs).unwrap() });
    let link = Some(Item { link: true, ..file(1, 0.0).unwrap() });
    let hour = 3600.0;
    for (l, r, fat, want) in [
        (file(1, 0.0), None, false, Kind::Only(LEFT)),
        (None, file(1, 0.0), false, Kind::Only(RIGHT)),
        (file(1, 10.0), file(1, 0.0), false, Kind::Newer(LEFT)),
        (file(1, -10.0), file(1, 0.0), false, Kind::Newer(RIGHT)),
        (file(9, 10.0), file(1, 0.0), false, Kind::Newer(LEFT)),
        (file(1, 2.0), file(1, 0.0), false, Kind::Same),
        (file(1, -2.0), file(1, 0.0), false, Kind::Same),
        (file(1, 2.1), file(1, 0.0), false, Kind::Newer(LEFT)),
        (file(1, -2.1), file(1, 0.0), false, Kind::Newer(RIGHT)),
        (file(2, 0.0), file(1, 0.0), false, Kind::Size),
        (file(2, 2.0), file(1, 0.0), false, Kind::Size),
        // A folder's time changes with what is put in it.
        (dir(500.0), dir(0.0), false, Kind::Same),
        (dir(0.0), file(0, 0.0), false, Kind::Type),
        (file(0, 0.0), dir(0.0), true, Kind::Type),
        // Summer time on FAT.
        (file(1, hour), file(1, 0.0), false, Kind::Newer(LEFT)),
        (file(1, hour), file(1, 0.0), true, Kind::Same),
        (file(1, -hour - 2.0), file(1, 0.0), true, Kind::Same),
        (file(1, hour + 2.1), file(1, 0.0), true, Kind::Newer(LEFT)),
        (file(2, hour), file(1, 0.0), true, Kind::Newer(LEFT)),
        (file(1, 2.0 * hour), file(1, 0.0), true, Kind::Newer(LEFT)),
        // Links are looked at from outside only, also where the other side has nothing.
        (link, file(1, 0.0), false, Kind::Link),
        (None, link, false, Kind::Link),
        // Nobody knows when it changed: that makes the other one no newer.
        (Some(Item { modified: 0, ..file(1, 0.0).unwrap() }), file(1, 0.0), false, Kind::Same),
        (Some(Item { modified: 0, ..file(2, 0.0).unwrap() }), file(1, 0.0), false, Kind::Size),
    ] {
        assert_eq!(judge(l, r, fat), want, "{l:?} {r:?} fat {fat}");
    }
}

#[test]
fn only_what_is_missing_there_or_newer_here_is_taken() {
    let d = |kind, dir| Diff { rel: "x".into(), kind, dir, size: 1, online: 0, cloud: false, hidden: Hidden::No };
    for kind in [Kind::Same, Kind::Only(LEFT), Kind::Only(RIGHT), Kind::Newer(LEFT), Kind::Newer(RIGHT), Kind::Size, Kind::Content, Kind::Type, Kind::Unread, Kind::Link] {
        for dir in [false, true] {
            for side in [LEFT, RIGHT] {
                assert_eq!(d(kind, dir).taken(side), kind == Kind::Only(side) || kind == Kind::Newer(side) && !dir, "{kind:?} dir {dir} side {side}");
            }
        }
    }
}

#[test]
fn folders_cannot_be_compared_with_themselves() {
    let no = |a: &str, b: &str| refusal(Path::new(a), Path::new(b));
    assert_eq!(no(r"C:\Fotky", r"c:\fotky"), Some(ONE));
    assert_eq!(no(r"C:\Fotky", r"C:\Fotky\2025"), Some(NESTED));
    assert_eq!(no(r"C:\Fotky\2025", r"C:\fotky"), Some(NESTED));
    assert_eq!(no(r"C:\", r"C:\Fotky"), Some(NESTED));
    assert_eq!(no(r"C:\Fotky", r"C:\Fotky 2"), None);
    assert_eq!(no(r"C:\Fotky", r"D:\Fotky"), None);
}

/// One tree with everything in it, seen from both sides.
#[test]
fn the_walk_finds_every_difference_in_every_folder() {
    let t = Trees::new("walk");
    t.both("stejný.txt", "a");
    t.both(r"Sdílená\stejný.txt", "a");
    t.file(LEFT, "nový.txt", "abc", 0.0);
    t.file(LEFT, r"Sdílená\zpráva.txt", "nové", -100.0);
    t.file(RIGHT, r"Sdílená\zpráva.txt", "staré!", 0.0);
    t.file(RIGHT, r"sdílená\hluboko\VLNA.txt", "x", -100.0);
    t.file(LEFT, r"Sdílená\hluboko\vlna.TXT", "y", 0.0);
    t.file(LEFT, "velikost.txt", "1", 0.0);
    t.file(RIGHT, "velikost.txt", "22", 0.0);
    t.file(RIGHT, "druh", "soubor", 0.0);
    t.dir(LEFT, "druh");
    t.file(RIGHT, r"Jen vpravo\a\b.txt", "12345", 0.0);
    t.file(RIGHT, r"Jen vpravo\c.txt", "123", 0.0);
    // Accents count.
    t.file(LEFT, "resume.txt", "a", 0.0);
    t.file(RIGHT, "résumé.txt", "a", 0.0);
    let w = t.walk();
    let want = [
        ("druh", Kind::Type),
        ("Jen vpravo", Kind::Only(RIGHT)),
        ("nový.txt", Kind::Only(LEFT)),
        ("resume.txt", Kind::Only(LEFT)),
        ("résumé.txt", Kind::Only(RIGHT)),
        (r"Sdílená\hluboko\VLNA.txt", Kind::Newer(RIGHT)),
        (r"Sdílená\zpráva.txt", Kind::Newer(LEFT)),
        ("velikost.txt", Kind::Size),
    ];
    assert_eq!(kinds(&w), want.map(|(n, k)| (n.to_string(), k)));
    assert_eq!(taken(&w, LEFT), ["nový.txt", "resume.txt", r"Sdílená\zpráva.txt"]);
    // A folder that is missing there is one item with all that is in it.
    assert_eq!(taken(&w, RIGHT), ["Jen vpravo", "résumé.txt", r"Sdílená\hluboko\VLNA.txt"]);
    let f = w.found();
    assert!(f.done && !f.much && !f.silent);
    assert_eq!(f.dirs, 3 + 2, "the shared ones and what is in the other");
    assert_eq!(f.diffs["jen vpravo"].size, 8);
    assert_eq!(f.counts(LEFT), Counts { only: 2, newer: 1, other: 2, unsure: 0, all: 8, hidden: 0, protected: 0 });
    assert_eq!(f.counts(RIGHT), Counts { only: 2, newer: 1, other: 2, unsure: 0, all: 8, hidden: 0, protected: 0 });

    let says = |rel: &str, side: usize, names: &[&str]| names.iter().map(|n| f.marks(Path::new(rel), side).of(n).text()).collect::<Vec<_>>();
    assert_eq!(says("", LEFT, &["stejný.txt", "Sdílená", "nový.txt", "velikost.txt", "druh", "právě přibyl.txt"]), ["stejné", "≠ uvnitř 2 rozdíly", "+ jen tady", "≠ jiná velikost", "≠ jiný druh", "…"]);
    assert_eq!(says("", RIGHT, &["Jen vpravo", "SDÍLENÁ", "stejný.txt"]), ["+ jen tady", "≠ uvnitř 2 rozdíly", "stejné"]);
    assert_eq!(says("sdílená", LEFT, &["zpráva.txt", "hluboko", "stejný.txt"]), ["↑ novější", "≠ uvnitř 1 rozdíl", "stejné"]);
    assert_eq!(says("Sdílená", RIGHT, &["zpráva.txt"]), ["↓ starší"]);
    // Everything in a folder of one side is on that side only.
    assert_eq!(says(r"Jen vpravo\a", RIGHT, &["b.txt"]), ["+ jen tady"]);
}

#[test]
fn the_same_folders_are_the_same_only_when_all_could_be_read() {
    let t = Trees::new("same");
    t.both(r"a\b\c.txt", "x");
    let w = t.walk();
    assert!(w.found().diffs.is_empty());
    assert_eq!(w.found().marks(Path::new(""), RIGHT).of("A"), Mark::Same);
    // Nobody may list this one (the owner still may change that again).
    let icacls = |args: &[&str]| assert!(crate::helper::quiet("icacls").arg(t.root(RIGHT).join(r"a\b")).args(args).output().unwrap().status.success());
    icacls(&["/deny", "*S-1-1-0:(RD)"]);
    let w = t.walk();
    icacls(&["/remove:d", "*S-1-1-0"]);
    assert_eq!(kinds(&w), [(r"a\b".to_string(), Kind::Unread)]);
    assert_eq!(w.found().counts(LEFT), Counts { unsure: 1, ..Default::default() });
    let top = w.found().marks(Path::new(""), LEFT);
    assert_eq!(top.of("a"), Mark::Unread);
    assert_eq!([taken(&w, LEFT), taken(&w, RIGHT)], [vec![], vec![]] as [Vec<String>; 2]);
}

#[test]
fn a_junction_is_not_entered_and_never_taken() {
    let t = Trees::new("link");
    t.both("a.txt", "x");
    // Back up, which would never end.
    let ok = crate::helper::quiet("cmd").args(["/c", "mklink", "/J"]).arg(t.root(LEFT).join("zpět")).arg(t.root(LEFT)).output().unwrap();
    assert!(ok.status.success());
    let w = t.walk();
    let _ = std::fs::remove_dir(t.root(LEFT).join("zpět"));
    assert_eq!((kinds(&w), w.found().dirs), (vec![("zpět".to_string(), Kind::Link)], 1));
    assert!(w.found().plan(LEFT).is_empty());
    assert_eq!(w.found().marks(Path::new(""), LEFT).of("zpět").text(), "? odkaz");
}

/// The same folder by another path.
#[test]
fn a_junction_to_the_other_folder_is_refused() {
    let t = Trees::new("alias");
    t.file(LEFT, r"a\b.txt", "x", 0.0);
    let link = t.0.join("jinudy");
    let ok = crate::helper::quiet("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(t.root(LEFT).join("a")).output().unwrap();
    assert!(ok.status.success());
    let refused = |a: PathBuf| {
        let w = Walk::new([a, link.clone()]);
        w.run(|| {});
        let f = w.found();
        (f.refused, f.done, f.dirs)
    };
    let got = [refused(t.root(LEFT)), refused(t.root(LEFT).join("a"))];
    let _ = std::fs::remove_dir(&link);
    assert_eq!(got, [(Some(NESTED), true, 0), (Some(ONE), true, 0)]);
}

/// Gives an item of `side` these attributes.
fn attrs(t: &Trees, side: usize, rel: &str, bits: u32) {
    use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};
    unsafe { SetFileAttributesW(windows::core::PCWSTR(fsys::wide_path(&t.root(side).join(rel)).as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(bits)) }.unwrap()
}

#[test]
fn hidden_items_are_compared_and_counted() {
    let t = Trees::new("hidden");
    t.file(LEFT, r".tajné\a.txt", "x", 0.0);
    t.dir(RIGHT, ".tajné");
    attrs(&t, LEFT, ".tajné", 2);
    t.file(LEFT, "skrytý.txt", "x", 0.0);
    attrs(&t, LEFT, "skrytý.txt", 2);
    // Windows' own notes about a folder are nobody's difference.
    for own in ["desktop.ini", "Thumbs.db"] {
        t.file(LEFT, own, "x", 0.0);
        attrs(&t, LEFT, own, 6);
    }
    let w = t.walk();
    assert_eq!(kinds(&w).iter().map(|k| k.0.as_str()).collect::<Vec<_>>(), [r".tajné\a.txt", "skrytý.txt"]);
    assert_eq!(w.found().counts(LEFT), Counts { only: 2, all: 2, hidden: 2, ..Default::default() });
    // A virus on a stick marks the user's folders as Windows' own: no list shows them, but they are there.
    t.file(LEFT, r"Fotky\1.jpg", "x", 0.0);
    attrs(&t, LEFT, "Fotky", 6);
    let w = t.walk();
    assert_eq!(kinds(&w)[1], ("Fotky".to_string(), Kind::Only(LEFT)));
    let c = w.found().counts(LEFT);
    assert_eq!((c.hidden, c.protected, c.unseen(false), c.unseen(true)), (3, 1, 3, 1));
    // Windows' signposts for old programs in „Dokumenty“ lead elsewhere, and nobody ever sees them.
    let ok = crate::helper::quiet("cmd").args(["/c", "mklink", "/J"]).arg(t.root(LEFT).join("Obrázky")).arg(t.root(RIGHT)).output().unwrap();
    assert!(ok.status.success());
    attrs(&t, LEFT, "Obrázky", 6);
    let w = t.walk();
    let _ = std::fs::remove_dir(t.root(LEFT).join("Obrázky"));
    assert_eq!((kinds(&w).len(), w.found().counts(LEFT).unsure), (3, 0));
}

/// A drive that does not answer where a folder really is.
pub fn stuck(root: &Path) {
    while root.join("neodpovídá").exists() {
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_drive_that_is_silent_from_the_start_is_said_and_can_be_left() {
    let t = Trees::new("stuck");
    t.both("a.txt", "x");
    t.file(RIGHT, "neodpovídá", "", 0.0);
    let w = Walk::new([t.root(LEFT), t.root(RIGHT)]);
    let its = w.clone();
    let (tx, over) = channel();
    std::thread::spawn(move || {
        its.run(|| {});
        let _ = tx.send(());
    });
    let start = Instant::now();
    while !w.found().silent && start.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let silent = w.found().silent;
    w.token.cancel();
    let left = over.recv_timeout(Duration::from_secs(30));
    std::fs::remove_file(t.root(RIGHT).join("neodpovídá")).unwrap();
    assert!(silent && left.is_ok(), "silent {silent}, left {left:?}");
}

/// No drive is silent: the folder is not there, and the walk is over with that.
#[test]
fn a_folder_that_is_not_there_is_no_silent_drive() {
    for side in [LEFT, RIGHT] {
        let t = Trees::new(&format!("nowhere{side}"));
        t.both("a.txt", "x");
        std::fs::remove_dir_all(t.root(side)).unwrap();
        let w = Walk::new([t.root(LEFT), t.root(RIGHT)]);
        let its = w.clone();
        let run = std::thread::spawn(move || its.run(|| {}));
        while !w.found().silent && !run.is_finished() {
            std::thread::sleep(Duration::from_millis(20));
        }
        let silent = w.found().silent;
        w.token.cancel();
        run.join().unwrap();
        assert!(!silent && w.found().done && w.found().gone == Some(side) && w.found().diffs.is_empty());
    }
}

/// A folder that is only in the cloud is not fetched to learn how big it is, and that is said.
#[test]
fn a_folder_that_is_only_in_the_cloud_is_not_opened() {
    let t = Trees::new("cloud");
    t.file(LEFT, r"tady\a.txt", "123", 0.0);
    t.file(LEFT, r"tady\online.txt", "12345", 0.0);
    t.file(LEFT, r"tady\cloud\b.txt", "1", 0.0);
    t.file(LEFT, r"cloud\c.txt", "1", 0.0);
    [r"tady\online.txt", r"tady\cloud", "cloud"].iter().for_each(|p| attrs(&t, LEFT, p, 0x1000));
    let w = t.walk();
    let f = w.found();
    let said = |k: &str| (f.diffs[k].size, f.diffs[k].online, f.diffs[k].cloud);
    assert_eq!([said("cloud"), said("tady")], [(0, 0, true), (8, 1, true)]);
    assert_eq!(f.dirs, 2);
}

/// A pane shows a folder as it is now; the marks say whether that is what was compared.
#[test]
fn a_folder_that_has_changed_since_is_noticed() {
    let t = Trees::new("changed");
    t.both("a.txt", "x");
    t.both(r"b\c.txt", "x");
    let w = t.walk();
    let m = w.found().marks(Path::new(""), LEFT);
    let list = || fsys::list_dir(&t.root(LEFT), false).unwrap();
    assert!(!m.changed(&list()));
    // What is deeper is the business of the folder it is in.
    t.file(LEFT, r"b\d.txt", "x", 0.0);
    assert!(!m.changed(&list()));
    t.file(LEFT, "e.txt", "x", 0.0);
    assert!(m.changed(&list()) && m.of("e.txt") == Mark::Unknown);
    std::fs::remove_file(t.root(LEFT).join("e.txt")).unwrap();
    assert!(!m.changed(&list()));
    t.file(LEFT, "a.txt", "y", -50.0);
    assert!(m.changed(&list()));
}

#[test]
fn a_cancelled_walk_ends_and_says_nothing() {
    let t = Trees::new("cancel");
    t.both("a.txt", "x");
    let w = Walk::new([t.root(LEFT), t.root(RIGHT)]);
    w.token.cancel();
    w.run(|| panic!("told"));
    assert!(!w.found().done);
    assert_eq!(w.found().marks(Path::new(""), LEFT).of("a.txt"), Mark::Unknown);
}

#[test]
fn a_row_says_it_in_words() {
    let all = [Mark::Here, Mark::Newer, Mark::Older, Mark::Size, Mark::Content, Mark::Type, Mark::Inside(12), Mark::Unread, Mark::Link, Mark::Unknown, Mark::Same];
    assert_eq!(all.map(|m| m.text()), ["+ jen tady", "↑ novější", "↓ starší", "≠ jiná velikost", "≠ jiný obsah", "≠ jiný druh", "≠ uvnitř 12 rozdílů", "? nejde přečíst", "? odkaz", "…", "stejné"]);
    assert_eq!([Mark::Here.spoken(LEFT), Mark::Newer.spoken(LEFT), Mark::Older.spoken(RIGHT)], ["jen vlevo", "novější než vpravo", "starší než vlevo"]);
    assert!(all.windows(2).all(|m| m[0].rank() < m[1].rank()));
    assert_eq!(all.iter().filter(|m| m.differs()).count(), 7);
}

#[test]
fn contents_say_more_than_times() {
    let t = Trees::new("content");
    // The same by time and size, but not inside; and another time over the same content.
    for (side, text) in [(LEFT, "abcd"), (RIGHT, "abXd")] {
        t.file(side, r"spolu\tajne.txt", text, 0.0);
    }
    t.file(LEFT, "jen cas.txt", "x", 0.0);
    t.file(RIGHT, "jen cas.txt", "x", 500.0);
    t.file(LEFT, "novejsi.txt", "ab", 0.0);
    t.file(RIGHT, "novejsi.txt", "cd", 500.0);
    t.both("stejny.txt", "x");
    t.both("prazdny.txt", "");
    let by_time = [("jen cas.txt".to_string(), Kind::Newer(LEFT)), ("novejsi.txt".to_string(), Kind::Newer(LEFT))];
    let by_content = [("novejsi.txt".to_string(), Kind::Newer(LEFT)), (r"spolu\tajne.txt".to_string(), Kind::Content)];
    let w = t.walk();
    assert_eq!(kinds(&w), by_time);
    let read = w.anew(true);
    let mut seen = Vec::new();
    read.run(|| seen.extend(read.found().reading));
    assert_eq!(kinds(&read), by_content);
    assert!(matches!(&*read.found(), Found { reading: None, done: true, .. }));
    assert_eq!(seen[0], (0, 4 + 1 + 2 + 1));
    assert_eq!(taken(&read, LEFT), ["novejsi.txt"]);
    let mark = |w: &Walk, rel: &str, name: &str| w.found().marks(Path::new(rel), LEFT).of(name);
    assert_eq!([mark(&read, "", "jen cas.txt"), mark(&read, "", "stejny.txt"), mark(&read, "spolu", "tajne.txt")], [Mark::Same, Mark::Same, Mark::Content]);
    // The next walk by times alone does not forget it, as long as nobody writes to the files.
    let after = read.anew(false);
    after.run(|| {});
    assert_eq!(kinds(&after), by_content);
    t.file(RIGHT, r"spolu\tajne.txt", "abcd", 0.0);
    t.touch(RIGHT, "jen cas.txt", 400.0);
    let after = after.anew(false);
    after.run(|| {});
    assert_eq!(kinds(&after), by_time);
}

#[test]
fn a_file_whose_content_cannot_be_read_is_not_called_the_same() {
    use std::os::windows::fs::OpenOptionsExt;
    let t = Trees::new("noread");
    t.both("zamceny.txt", "x");
    let _held = std::fs::File::options().read(true).share_mode(0).open(t.root(RIGHT).join("zamceny.txt")).unwrap();
    let w = t.walk();
    assert!(w.found().diffs.is_empty());
    let read = w.anew(true);
    read.run(|| {});
    assert_eq!(kinds(&read), [("zamceny.txt".to_string(), Kind::Unread)]);
    assert_eq!(read.found().counts(LEFT).unsure, 1);
}

/// A volume that numbers no files and keeps no time of a change (exFAT, FAT32), for the tests: what is
/// under „flash“.
pub fn by_volume(paths: &[PathBuf; 2], facts: [Facts; 2]) -> [Facts; 2] {
    let stick = paths[0].components().any(|c| c.as_os_str() == "flash");
    facts.map(|f| if stick { Facts { id: None, changed: None, ..f } } else { f })
}

/// The good file over the damaged one has the same size and time: a stick does not say that anybody wrote.
#[test]
fn a_repaired_file_on_a_stick_is_not_called_different_any_more() {
    let t = Trees::new("stick");
    t.file(LEFT, r"flash\a.bin", "abcd", 0.0);
    t.file(RIGHT, r"flash\a.bin", "abXd", 0.0);
    t.file(LEFT, r"flash\jen cas.txt", "x", 0.0);
    t.file(RIGHT, r"flash\jen cas.txt", "x", 500.0);
    let read = t.walk().anew(true);
    read.run(|| {});
    let bad = [(r"flash\a.bin".to_string(), Kind::Content)];
    assert_eq!(kinds(&read), bad);
    // Nobody wrote to it: still different. That another file only has another time was not kept.
    let after = read.anew(false);
    after.run(|| {});
    assert_eq!(kinds(&after), [bad[0].clone(), (r"flash\jen cas.txt".to_string(), Kind::Newer(LEFT))]);
    t.file(RIGHT, r"flash\a.bin", "abcd", 0.0);
    let after = after.anew(false);
    after.run(|| {});
    assert_eq!(kinds(&after), [(r"flash\jen cas.txt".to_string(), Kind::Newer(LEFT))]);
}

/// Two big files that differ at once are done with, however little of them was read.
#[test]
fn the_progress_of_reading_reaches_the_end() {
    let t = Trees::new("reading");
    let big = "x".repeat(9 << 20);
    t.file(LEFT, "a.bin", &format!("1{big}"), 0.0);
    t.file(RIGHT, "a.bin", &format!("2{big}"), 0.0);
    t.both("b.txt", "y");
    let read = t.walk().anew(true);
    let mut seen = Vec::new();
    read.run(|| seen.extend(read.found().reading));
    let one = 1 + (9 << 20);
    assert!(seen.contains(&(one, one + 1)), "{seen:?}");
}

/// An operation of fm's gets a folder that is compared, and its files are read from the beginning after it.
#[test]
fn a_folder_can_be_renamed_while_it_is_compared() {
    use crate::preview::hold::tests as hold;
    let t = Trees::new("holds");
    let big = "x".repeat(9 << 20);
    t.both(r"a\b\1.bin", &big);
    let paths = [LEFT, RIGHT].map(|s| t.root(s).join(r"a\b\1.bin"));
    let w = Walk { content: true, ..Walk::new([t.root(LEFT), t.root(RIGHT)]) };
    hold::waits(&t.root(LEFT).join("a"), move || {
        w.run(|| ());
        assert!(w.found().done && w.found().diffs.is_empty());
    });
    let read = |step: &mut dyn FnMut()| {
        let mut all = 0;
        let r = same_content(&paths, &CancelToken::new(), |n| {
            all += n;
            step();
        });
        assert_eq!((r.map(|r| r.0), all), (Some(true), 9 << 20));
    };
    let mut plain = 0;
    read(&mut || plain += 1);
    assert!(hold::renamed_meanwhile(&t.root(RIGHT).join("a"), read) > plain, "it began again");
}
