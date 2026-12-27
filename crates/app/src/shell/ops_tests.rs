use super::*;

struct Dir(PathBuf);
impl Dir {
    fn new(tag: &str) -> Dir {
        let _ = unsafe { OleInitialize(None) };
        let d = std::env::temp_dir().join(format!("fm-ops-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        // The temp folder itself may be spelled with a short name.
        Dir(long_form(&d))
    }
    fn p(&self, s: &str) -> PathBuf {
        self.0.join(s.replace('/', r"\"))
    }
    fn w(&self, s: &str, text: &str) -> PathBuf {
        let p = self.p(s);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        p
    }
    fn r(&self, s: &str) -> String {
        std::fs::read_to_string(self.p(s)).unwrap_or_else(|_| "-".into())
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        crate::undo::empty_bin_of(&long_form(&self.0));
        let _ = std::fs::remove_dir_all(format!(r"\\?\{}", self.0.display()));
    }
}

const KEEP: u32 = FOF_RENAMEONCOLLISION.0 as u32;
const REPLACE: u32 = FOF_NOCONFIRMATION.0 as u32;

/// Items of a pass that ended early, without a word from the engine about them.
#[test]
fn a_target_that_is_there_after_a_cancel_is_ours_only_when_its_source_went() {
    let d = Dir::new("silent");
    let (kept, gone) = (d.w("src/kept.txt", "1"), d.p("src/gone.txt"));
    d.w("dst/kept.txt", "?");
    d.w("dst/gone.txt", "2");
    let of = |kind, src: &Path, cancelled| reduce(kind, &[Item::into(src, &d.p("dst"))], &[None], Vec::new(), cancelled);
    let r = of(Kind::Copy, &kept, true);
    // Cancelled by nobody in fm: an administrator's process may have made it.
    assert!(r.facts.is_empty() && r.made.is_empty() && r.failed.is_empty() && r.unsure, "{r:?}");
    assert!(of(Kind::Move, &kept, true).facts.is_empty());
    assert_eq!(of(Kind::Move, &gone, true).facts, [Fact::Moved(gone.clone(), d.p("dst/gone.txt"))]);
    assert_eq!(of(Kind::Copy, &kept, false).facts, [Fact::Created(d.p("dst/kept.txt"))]);
    // A copy takes nothing away: a source that went meanwhile was moved there by someone else, and
    // Ctrl+Z would put the only one there is into the bin.
    let r = of(Kind::Copy, &gone, true);
    assert!(r.facts.is_empty() && r.made.is_empty(), "{r:?}");
}

/// Nor is what is gone deleted by a deletion that never got to it: its drive may be out.
#[test]
fn a_cancelled_deletion_says_nothing_about_what_it_never_reached() {
    let d = Dir::new("unreached");
    let of = |kind, cancelled| reduce(kind, &[Item::new(d.p("gone.txt"))], &[None], Vec::new(), cancelled);
    for kind in [Kind::Delete, Kind::Recycle] {
        let r = of(kind, true);
        assert!(r.nuked.is_empty() && r.failed.is_empty() && r.unsure, "{r:?}");
    }
    assert_eq!(of(Kind::Delete, false).nuked, [d.p("gone.txt")]);
}

#[test]
fn a_deletion_cancelled_inside_a_folder_names_what_is_gone() {
    let d = Dir::new("partly");
    for i in 0..3000 {
        d.w(&format!("X/Y/{i}.txt"), "1");
    }
    let x = d.p("X");
    let items = [Item::new(x)];
    let (seen, r) = crate::progress::tests::as_operation(|done, _| done > 0, move |_| silent(Kind::Delete, &items, 0));
    let left = std::fs::read_dir(d.p("X/Y")).unwrap().count();
    assert!(seen && r.cancelled && left > 0 && left < 3000, "{left} {seen}");
    assert_eq!(r.nuked.len(), 3000 - left);
    assert!(r.nuked.iter().all(|p| !there(p)));
}

fn go(kind: Kind, items: &[Item], flags: u32) -> Report {
    silent(kind, items, flags)
}

fn into(d: &Dir, names: &[&str], dir: &str) -> Vec<Item> {
    names.iter().map(|n| Item::into(d.p(n), &d.p(dir))).collect()
}

#[test]
fn keep_both_records_the_new_name() {
    let d = Dir::new("keep");
    for f in ["src/a.txt", "src/c.txt", "src/X/n.txt"] {
        d.w(f, "new");
    }
    d.w("dst/a.txt", "old");
    d.w("dst/X/old.txt", "old");
    let r = go(Kind::Move, &into(&d, &["src/a.txt", "src/c.txt", "src/X"], "dst"), KEEP);
    assert_eq!(r.replaced.len(), 0);
    assert_eq!(r.facts.len(), 3);
    for f in &r.facts {
        let Fact::Moved(a, b) = f else { panic!("{f:?}") };
        assert!(!there(a) && there(b));
        assert!(!same(b, &d.p("dst/a.txt")) && !same(b, &d.p("dst/X")));
    }
    assert_eq!(d.r("dst/a.txt"), "old");
    assert!(d.p("dst/X/old.txt").exists());
}

#[test]
fn a_merge_records_each_item_and_a_replaced_copy_is_not_called_new() {
    let d = Dir::new("merge");
    for f in ["src/X/new.txt", "src/X/same.txt", "src/X/sub/s.txt", "src/X/sub2/deep/s.txt", "src/a.txt"] {
        d.w(f, "new");
    }
    for f in ["dst/X/same.txt", "dst/X/keep.txt", "dst/X/sub/other.txt", "dst/a.txt"] {
        d.w(f, "old");
    }
    let r = go(Kind::Copy, &into(&d, &["src/X", "src/a.txt"], "dst"), REPLACE);
    assert_eq!(r.replaced.len(), 2);
    let mut made = r.facts.clone();
    made.sort_by_key(|f| format!("{f:?}"));
    // sub2 is new as a whole, its items are not listed again.
    assert_eq!(made, ["dst/X/new.txt", "dst/X/sub2", "dst/X/sub/s.txt"].map(|p| Fact::Created(d.p(p))));

    for p in ["dst/X/new.txt", "dst/X/sub/s.txt"] {
        std::fs::remove_file(d.p(p)).unwrap();
    }
    std::fs::remove_dir_all(d.p("dst/X/sub2")).unwrap();
    let r = go(Kind::Move, &into(&d, &["src/X"], "dst"), REPLACE);
    assert_eq!(r.replaced.len(), 1);
    assert!(!d.p("src/X").exists());
    assert_eq!(r.facts.iter().filter(|f| matches!(f, Fact::Moved(..))).count(), 4);
    assert_eq!(r.facts[4..], [Fact::DirGone(d.p("src/X/sub")), Fact::DirGone(d.p("src/X"))]);
    assert!(d.p("dst/X/keep.txt").exists());
}

#[test]
fn a_missing_or_locked_item_does_not_stop_the_others() {
    use std::os::windows::fs::OpenOptionsExt;
    let d = Dir::new("miss");
    for f in ["src/a.txt", "src/lock.txt", "src/z.txt"] {
        d.w(f, "x");
    }
    std::fs::create_dir_all(d.p("dst")).unwrap();
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(d.p("src/lock.txt")).unwrap();
    let r = go(Kind::Move, &into(&d, &["src/neni.txt", "src/a.txt", "src/lock.txt", "src/z.txt"], "dst"), 0);
    assert_eq!(r.facts.len(), 2);
    let mut why: Vec<(String, String)> = r.failed.iter().map(|f| (name(&f.src), reason(HRESULT(f.hr)))).collect();
    why.sort();
    assert_eq!(why, [("lock.txt".into(), "používá ji jiný program".into()), ("neni.txt".into(), "položka tu už není".into())]);
    let (head, text) = failure_text(Kind::Move, &r.failed, 4, "", &Report::default());
    assert_eq!(head, "Nepodařilo se přesunout 2 položky z 4.");
    assert!(text.contains("„neni.txt“: položka tu už není"));
    drop(held);
    let again = go(Kind::Move, &again(Kind::Move, &r.failed), 0);
    assert_eq!(again.facts, [Fact::Moved(d.p("src/lock.txt"), d.p("dst/lock.txt"))]);
}

#[test]
fn a_folder_into_itself_is_refused_with_a_reason() {
    let d = Dir::new("self");
    d.w("X/a.txt", "x");
    std::fs::create_dir_all(d.p("X/in")).unwrap();
    let r = go(Kind::Copy, &into(&d, &["X"], "X/in"), 0);
    assert!(r.facts.is_empty());
    assert_eq!(reason(HRESULT(r.failed[0].hr)), "cílová složka je uvnitř této složky");
}

#[test]
fn rename_new_folder_and_long_paths() {
    let d = Dir::new("ren");
    let a = d.w("a.txt", "x");
    let r = go(Kind::Rename, &[Item { src: a.clone(), name: Some("A.TXT".into()), dir: None }], 0);
    assert_eq!((r.replaced.len(), r.facts.len()), (0, 1));
    let r = go(Kind::NewDir, &[Item::new(d.p("nová"))], 0);
    assert_eq!(r.facts, [Fact::NewDir(d.p("nová"))]);
    let mut deep = d.p("L");
    while deep.as_os_str().len() < 300 {
        deep.push("složka s dlouhým jménem 0123456789");
    }
    std::fs::create_dir_all(format!(r"\\?\{}", deep.display())).unwrap();
    let r = go(Kind::Copy, &[Item::into(d.p("A.TXT"), &deep)], 0);
    let made = deep.join("A.TXT");
    assert_eq!(r.facts, [Fact::Created(made.clone())]);
    let r = go(Kind::Move, &[Item::into(&made, &d.p("nová"))], 0);
    assert_eq!(r.facts, [Fact::Moved(made, d.p("nová/A.TXT"))]);
}

#[test]
fn the_bin_gives_back_exactly_that_file() {
    let d = Dir::new("bin");
    let a = d.w("a.txt", "first");
    let one = go(Kind::Recycle, &[Item::new(&a)], 0);
    d.w("a.txt", "second");
    let two = go(Kind::Recycle, &[Item::new(&a)], 0);
    let bin = |r: &Report| match &r.facts[..] {
        [Fact::Recycled(_, b)] => b.clone(),
        f => panic!("{f:?}"),
    };
    let (b1, b2) = (bin(&one), bin(&two));
    assert_ne!(b1, b2);
    let r = go(Kind::Move, &[Item::onto(&b1, &a)], KEEP);
    assert_eq!(d.r("a.txt"), "first");
    assert_eq!(r.facts, [Fact::Moved(b1, a.clone())]);
    // The other one goes next to it, never over it.
    let r = go(Kind::Move, &[Item::onto(&b2, &a)], KEEP);
    assert_eq!(d.r("a.txt"), "first");
    let [Fact::Moved(_, to)] = &r.facts[..] else { panic!() };
    assert_eq!(std::fs::read_to_string(to).unwrap(), "second");
}

#[test]
fn reasons_read_like_a_sentence_part() {
    for (code, text) in [(5u32, "chybí oprávnění"), (112, "na disku není dost místa"), (19, "disk je chráněný proti zápisu")] {
        assert_eq!(reason(HRESULT::from_win32(code)), text);
    }
    let other = reason(HRESULT::from_win32(1392));
    assert!(!other.contains("os error") && !other.ends_with('.'), "{other}");
    assert_eq!([1, 3, 5].map(items), ["1 položka", "3 položky", "5 položek"]);
}

#[test]
fn not_to_another_drive_is_said_also_of_one_that_was_pulled_out() {
    let d = Dir::new("pulled");
    let a = d.w("a.txt", "1");
    let why = |to: PathBuf| reason(HRESULT(failed(a.clone(), Some(to), HRESULT::from_win32(17)).failed[0].hr));
    assert_eq!(why(fsys::free_drive(0).join("a.txt")), "jednotka není připojená");
    assert_eq!(why(d.p("b.txt")), reason(HRESULT::from_win32(17)));
}

/// A file no bin can hold, which takes no room on the disk.
pub(in crate::shell) fn too_big(p: &Path) {
    grow(&std::fs::File::create(p).unwrap());
}

fn grow(f: &std::fs::File) {
    use std::os::windows::io::AsRawHandle;
    let h = HANDLE(f.as_raw_handle());
    unsafe {
        windows::Win32::System::IO::DeviceIoControl(h, 0x900C4, None, 0, None, 0, None, None).unwrap(); // FSCTL_SET_SPARSE
        SetFilePointerEx(h, 4000 << 30, None, FILE_BEGIN).unwrap();
        SetEndOfFile(h).unwrap();
    }
}

/// After a yes (here nobody is asked) the engine deletes for good what is too big for the bin
/// and would delete the rest of the operation the same way: that part is refused and kept.
#[test]
fn only_what_is_too_big_for_the_bin_goes_for_good_and_is_not_called_recycled() {
    let d = Dir::new("big");
    let (a, b, c) = (d.w("a.txt", "a"), d.p("b.bin"), d.w("c/in.txt", "c"));
    too_big(&b);
    let c = c.parent().unwrap().to_path_buf();
    let r = go(Kind::Recycle, &batches(&[&a, &b, &c].map(Item::new), COUNTING)[0], REPLACE);
    assert_eq!((r.nuked, r.facts, r.failed), (vec![b.clone()], vec![], vec![]));
    let mut kept = r.no_bin;
    kept.sort();
    assert_eq!(kept, [a.clone(), c.clone()]);
    assert!(!there(&b) && there(&a) && there(&c));
    let r = go(Kind::Recycle, &kept.iter().map(Item::new).collect::<Vec<_>>(), 0);
    assert_eq!((r.facts.len(), r.nuked, r.no_bin), (2, vec![], vec![]));
    assert!(r.facts.iter().all(|f| matches!(f, Fact::Recycled(p, bin) if (*p == a || *p == c) && there(bin))));
}

/// The same with folders: the yes takes the first item of an operation, so the biggest has to be
/// first, and one that there was no time to count goes alone.
#[test]
fn a_folder_too_big_for_the_bin_does_not_take_a_small_one_along() {
    for (tag, time) in [("bigdir", COUNTING), ("uncounted", Duration::ZERO)] {
        let d = Dir::new(tag);
        let (small, big) = (d.w("a/x.txt", "x").parent().unwrap().to_path_buf(), d.w("b/in/y.txt", "y").parent().unwrap().parent().unwrap().to_path_buf());
        too_big(&d.p("b/in/v.bin"));
        let r = silent_recycle(&[&small, &big].map(Item::new), REPLACE, time);
        assert_eq!((r.nuked, r.no_bin, r.failed), (vec![big.clone()], vec![], vec![]), "{tag}");
        assert!(matches!(&r.facts[..], [Fact::Recycled(p, bin)] if *p == small && there(bin)), "{tag}: {:?}", r.facts);
        assert!(!there(&big));
    }
}

/// A yes about something on one disk must never be carried out on another.
#[test]
fn each_disk_and_server_has_a_deletion_of_its_own() {
    let d = Dir::new("disks");
    let (a, b) = (d.w("a.txt", "1"), d.w("b/in.txt", "12345").parent().unwrap().to_path_buf());
    let c = d.w("c.txt", "123");
    let q = |s: &str| PathBuf::from(s);
    let items = [a.clone(), b.clone(), q(r"Q:\x.bin"), q(r"\\nas\data\1.txt"), c.clone(), q(r"\\nas\data\2.txt"), q(r"\\nas\foto\3.txt")].map(Item::new);
    let paths = |time| batches(&items, time).into_iter().map(|v| v.into_iter().map(|i| i.src).collect::<Vec<_>>()).collect::<Vec<_>>();
    let rest = vec![vec![q(r"Q:\x.bin")], vec![q(r"\\nas\data\1.txt"), q(r"\\nas\data\2.txt")], vec![q(r"\\nas\foto\3.txt")]];
    assert_eq!(paths(COUNTING), [vec![vec![b.clone(), c.clone(), a.clone()]], rest.clone()].concat());
    assert_eq!(paths(Duration::ZERO), [vec![vec![c.clone(), a.clone()], vec![b.clone()]], rest.clone()].concat());
}

#[test]
fn a_cancel_between_two_passes_starts_no_other() {
    let d = Dir::new("passes");
    d.w("src/a.txt", "a");
    d.w("src/b.txt", "b");
    std::fs::create_dir(d.p("dst")).unwrap();
    let two = [into(&d, &["src/a.txt"], "dst"), into(&d, &["src/b.txt"], "dst")];
    let (_, r) = crate::progress::tests::as_operation(|done, all| done == all, move |h| {
        let mut all = Report::default();
        all.failed = in_batches(h, Kind::Copy, &two, Ask::Silent(0), true, &mut all);
        all
    });
    assert!(r.cancelled && r.failed.is_empty() && r.facts == [Fact::Created(d.p("dst/a.txt"))], "{r:?}");
    assert!(!d.p("dst/b.txt").exists());
}

/// What the user agreed to delete for good is no try with other rights: fm shows it.
#[test]
fn what_has_no_bin_goes_under_fms_own_progress() {
    let d = Dir::new("nobin");
    let f = d.w("a.txt", "a");
    let its = f.clone();
    let (seen, r) = crate::progress::tests::as_operation(|_, _| false, move |h| pass(h, Kind::Delete, &[Item::new(its)], Ask::All, true));
    assert!(seen && r.nuked == [f.clone()] && !f.exists(), "{r:?}");
}

/// Another program has the end of `p` locked, so that reading it fails there.
pub(in crate::shell) fn end_locked(p: &Path) -> std::fs::File {
    use std::os::windows::io::AsRawHandle;
    let f = std::fs::File::open(p).unwrap();
    unsafe { LockFile(HANDLE(f.as_raw_handle()), 48 << 20, 0, 1 << 20, 0).unwrap() };
    f
}

/// The engine deletes the old file first. When the new one then cannot be read to its end, neither
/// is there: the message says so, Ctrl+Z stops there, and a later try counts as a replacement.
#[test]
fn a_replacement_that_fails_names_what_is_missing_now() {
    for (tag, src, kind) in [("one", "src/b.bin", Kind::Copy), ("in", "src/X", Kind::Copy)] {
        let d = Dir::new(&format!("torn{tag}"));
        let from = d.p(if tag == "one" { "src/b.bin" } else { "src/X/b.bin" });
        let to = d.p(if tag == "one" { "dst/b.bin" } else { "dst/X/b.bin" });
        std::fs::create_dir_all(from.parent().unwrap()).unwrap();
        std::fs::write(&from, vec![7u8; 64 << 20]).unwrap();
        d.w("dst/b.bin", "old");
        d.w("dst/X/b.bin", "old");
        let lock = end_locked(&from);
        let mut r = run(HWND::default(), kind, into(&d, &[src], "dst"));
        assert!(!there(&to) && !r.cancelled && r.failed.len() == 1, "{r:?}");
        assert_eq!((&r.torn, r.replaced.len(), r.facts.len()), (&vec![to.clone()], 0, 0));
        let failed = std::mem::take(&mut r.failed);
        let (_, text) = failure_text(kind, &failed, 1, "", &r);
        assert_eq!(text, "Používá ji jiný program. Původní soubor v cíli chybí.");
        let two = [failed[0].clone(), Failed { src: d.p("c.txt"), to: Some(d.p("dst/c.txt")), hr: failed[0].hr }];
        assert_eq!(failure_text(kind, &two, 2, "", &r).1, "„b.bin“: používá ji jiný program, původní soubor v cíli chybí\n„c.txt“: používá ji jiný program");
        drop(lock);
        let left = pass_or_nuke(HWND::default(), kind, &again(kind, &failed), Ask::Conflicts, false, &mut r);
        r.refilled();
        assert!(left.is_empty() && there(&to), "{left:?}");
        // As after a replacement that went well at once: the new file is not one to take back.
        assert_eq!((&r.torn[..], &r.replaced[..], &r.facts[..]), (&[][..], &[to][..], &[][..]));
    }
}

/// The same when the old file cannot be deleted, because somebody has it open: it stays, written
/// over in part.
#[test]
fn a_replacement_that_fails_names_what_is_not_whole() {
    use std::os::windows::fs::OpenOptionsExt;
    let d = Dir::new("half");
    let (from, to) = (d.p("src/b.bin"), d.w("dst/b.bin", "old"));
    std::fs::create_dir(d.p("src")).unwrap();
    std::fs::write(&from, vec![7u8; 64 << 20]).unwrap();
    std::fs::File::options().write(true).open(&from).unwrap().set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1 << 30)).unwrap();
    let held = std::fs::OpenOptions::new().read(true).share_mode(3).open(&to).unwrap();
    let lock = end_locked(&from);
    let mut r = run(HWND::default(), Kind::Copy, into(&d, &["src/b.bin"], "dst"));
    assert!(there(&to) && r.torn.is_empty() && r.failed.len() == 1, "{r:?}");
    let failed = std::mem::take(&mut r.failed);
    assert_eq!(failure_text(Kind::Copy, &failed, 1, "", &r).1, "Používá ji jiný program. Soubor v cíli je přepsaný jen zčásti.");
    // A new try that fails before it writes anything changes nothing about that.
    let read_only = std::fs::OpenOptions::new().read(true).share_mode(1).open(&to).unwrap();
    let _ = pass_or_nuke(HWND::default(), Kind::Copy, &again(Kind::Copy, &failed), Ask::Conflicts, false, &mut r);
    r.refilled();
    assert_eq!(r.half.len(), 1, "{r:?}");
    drop((lock, held, read_only));
    let left = pass_or_nuke(HWND::default(), Kind::Copy, &again(Kind::Copy, &failed), Ask::Conflicts, false, &mut r);
    r.refilled();
    assert_eq!((left.len(), r.half.len(), r.replaced.len()), (0, 0, 1));
    assert_eq!(std::fs::metadata(&to).unwrap().len(), 64 << 20);
}

/// A folder and a file in it are copied at once, over the old ones of both: each has its place.
#[test]
fn a_file_that_goes_to_two_places_may_be_missing_in_both() {
    let d = Dir::new("torntwo");
    std::fs::create_dir_all(d.p("src/X")).unwrap();
    std::fs::write(d.p("src/X/b.bin"), vec![7u8; 64 << 20]).unwrap();
    let old = [d.w("dst/X/b.bin", "old"), d.w("dst/b.bin", "old")];
    let _lock = end_locked(&d.p("src/X/b.bin"));
    let mut r = run(HWND::default(), Kind::Copy, into(&d, &["src/X", "src/X/b.bin"], "dst"));
    assert!(old.iter().all(|p| !there(p)) && r.failed.len() == 2, "{r:?}");
    r.torn.sort();
    assert_eq!(r.torn, old);
}

/// A path too long for the bin does not keep the others out of it, and the question about it says why.
#[test]
fn a_path_too_long_for_the_bin_takes_nothing_with_it() {
    let d = Dir::new("longone");
    let far = d.p(&["slozka s hodne dlouhym jmenem ".repeat(4).trim(), "druha slozka s dlouhym jmenem ".repeat(4).trim()].join("/"));
    std::fs::create_dir_all(format!(r"\\?\{}", far.display())).unwrap();
    let long = far.join("dlouha.txt");
    std::fs::write(format!(r"\\?\{}", long.display()), "x").unwrap();
    let small = [d.w("a.txt", "a"), d.w("b.txt", "b")];
    let items: Vec<Item> = [&small[0], &long, &small[1]].map(Item::new).to_vec();
    assert_eq!(batches(&items, COUNTING).iter().map(Vec::len).collect::<Vec<_>>(), [2, 1]);
    let r = silent_recycle(&items, REPLACE, COUNTING);
    assert!(small.iter().all(|p| !there(p)) && there(&long), "{r:?}");
    assert_eq!((r.facts.len(), r.nuked.len(), r.failed.len()), (2, 0, 0), "{r:?}");
}

/// What the engine says to the sink about one file, as it was seen with its real question: first that
/// it will ask, then the file again, then the question itself, and then how it ended.
#[test]
fn a_file_its_program_writes_to_while_the_question_stands_is_not_called_half_written() {
    let d = Dir::new("asked");
    let from = d.w("src/a.log", "new");
    let to = d.p("dst/a.log");
    let shell = |p: &Path| Items::default().get(p).unwrap();
    let (work, old) = (Cell::new(5), Cell::new("old one"));
    let ended = |answer: i32, writes: &str, cancelled: bool| {
        d.w("dst/a.log", old.get());
        let sink = windows_core::ComObject::new(Sink { kind: Kind::Copy, open: Default::default(), events: Default::default(), taken: Default::default(), replacing: Default::default(), work: Default::default(), to_bin: Default::default(), refused: Default::default(), stray: Default::default(), warns: false });
        let says = sink.to_interface::<IFileOperationProgressSink>();
        let (i, dir) = (shell(&from), shell(&d.p("dst")));
        let pre = || unsafe { says.PreCopyItem(0, &i, &dir, PCWSTR::null()) }.unwrap();
        let post = |hr| unsafe { says.PostCopyItem(0, &i, &dir, PCWSTR::null(), HRESULT(hr), None) }.unwrap();
        unsafe { says.UpdateProgress(100, 5) }.unwrap();
        pre();
        post(PENDING);
        if answer != PENDING {
            pre();
        }
        std::fs::write(&to, writes).unwrap();
        unsafe { says.UpdateProgress(100, work.get()) }.unwrap();
        if answer != PENDING {
            post(answer);
        }
        let mut r = Report { cancelled, ..Default::default() };
        left_over(&mut r, sink.replacing.take());
        (r.torn.len(), r.half.len())
    };
    const CANCEL: i32 = 0x8027_0000_u32 as i32;
    const SHUT: i32 = 0x8027_0028_u32 as i32;
    let source = std::fs::File::options().write(true).open(&from).unwrap();
    source.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1 << 30)).unwrap();
    // Skipped, also with a file that is as long as the new one all the time (a database).
    assert_eq!(ended(IGNORED, "old one and more", false), (0, 0));
    assert_eq!(ended(IGNORED, "", false), (0, 0));
    old.set("def");
    assert_eq!(ended(IGNORED, "abc", false), (0, 0));
    old.set("old one");
    // Cancelled in the question, and before it came to it.
    assert_eq!(ended(CANCEL, "old one and more", true), (0, 0));
    assert_eq!(ended(PENDING, "old one and more", true), (0, 0));
    // Replaced, and cancelled or failed in the middle: that is a file nobody has whole.
    assert_eq!(ended(CANCEL, "ne\0", true), (0, 1));
    assert_eq!(ended(E_FAIL.0, "ne\0", false), (0, 1));
    assert_eq!(ended(E_FAIL.0, "", false), (0, 1));
    // It failed, and the user cancelled at a later file.
    assert_eq!(ended(E_FAIL.0, "", true), (0, 1));
    // It failed before the engine wrote anything: what is there is its program's.
    assert_eq!(ended(E_FAIL.0, "old one and more", false), (0, 0));
    assert_eq!(ended(SHUT, "abc", false), (0, 0));
    assert_eq!(ended(SHUT, "old one and more", true), (0, 0));
    // Skipped in the window about an error. The engine counts whole megabytes only, a small file is
    // written over before that; it has the size of the new one then.
    assert_eq!(ended(IGNORED, "ne\0", false), (0, 1));
    assert_eq!(ended(IGNORED, "ne\0", true), (0, 1));
    // The count says that it had worked on it. (The disk is full: any size.)
    work.set(7);
    for (how, cancelled) in [(IGNORED, false), (IGNORED, true), (CANCEL, true), (E_FAIL.0, true)] {
        assert_eq!(ended(how, "n", cancelled), (0, 1), "{how:x} {cancelled}");
    }
}

/// The real engine and a log that nobody else may write to or delete, while its program writes on:
/// it was not touched. A small file that was written over in part, whatever became of the operation, was.
#[test]
fn a_file_the_engine_could_not_open_is_not_called_half_written() {
    use std::io::Write;
    let d = Dir::new("shut");
    let (_, log) = (d.w("src/a.log", "new"), d.w("dst/a.log", "old"));
    std::fs::write(d.p("src/b.bin"), vec![7u8; 64 << 20]).unwrap();
    let (small, over) = (d.w("src/c.txt", &"new".repeat(9000)), d.w("dst/c.txt", "old"));
    std::fs::File::options().write(true).open(&small).unwrap().set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1 << 30)).unwrap();
    let (_held, lock) = (open(&over, false, 3), std::fs::File::open(&small).unwrap());
    unsafe { LockFile(HANDLE(std::os::windows::io::AsRawHandle::as_raw_handle(&lock)), 20000, 0, 9, 0).unwrap() };
    let mut program = open(&log, true, 1);
    let over_now = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let its = over_now.clone();
    let writes = std::thread::spawn(move || {
        while !its.load(std::sync::atomic::Ordering::SeqCst) {
            program.write_all(b"a line of the log\r\n").unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    let r = run(HWND::default(), Kind::Copy, into(&d, &["src/a.log", "src/c.txt", "src/b.bin"], "dst"));
    over_now.store(true, std::sync::atomic::Ordering::SeqCst);
    writes.join().unwrap();
    assert_eq!((r.failed.len(), r.torn.len(), there(&d.p("dst/b.bin"))), (2, 0, true), "{r:?}");
    assert_eq!(r.half.iter().map(|h| &h.0).collect::<Vec<_>>(), [&over], "{r:?}");
}

/// `p` opened as another program has it: what it lets others do meanwhile.
fn open(p: &Path, writes: bool, share: u32) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::File::options().read(true).write(writes).share_mode(share).open(p).unwrap()
}

/// Into the bin or not at all: what does not fit there stays whole.
#[test]
fn what_the_bin_does_not_take_is_never_deleted_instead() {
    let d = Dir::new("intobin");
    let (a, big, x) = (d.w("a.txt", "a"), d.p("b.bin"), d.w("X/in/small.txt", "x"));
    too_big(&big);
    too_big(&d.p("X/in/v.bin"));
    let r = pass(HWND::default(), Kind::Recycle, &[&big, &d.p("X"), &a].map(Item::new), Ask::IntoBin, false);
    assert!(there(&big) && there(&x) && there(&d.p("X/in/v.bin")), "{r:?}");
    assert_eq!((&r.no_bin, r.nuked.len(), r.failed.len()), (&vec![big, d.p("X")], 0, 0));
    assert!(matches!(&r.facts[..], [Fact::Recycled(p, bin)] if *p == a && there(bin)), "{r:?}");
}

type Put = dyn Fn(&Path, u64) -> Option<Result<PathBuf>>;
thread_local! {
    /// What is in the bin and how much it may hold, for a test (None: nobody can tell). The real one is
    /// the user's.
    pub(crate) static BIN: Cell<Option<(u64, u64)>> = const { Cell::new(Some((0, u64::MAX))) };
    /// Windows says that the disk has no bin.
    pub(crate) static BINLESS: Cell<bool> = const { Cell::new(false) };
    /// What the user presses in a dialog, and does meanwhile.
    pub(crate) static ANSWER: RefCell<Option<Box<dyn FnMut() -> i32>>> = const { RefCell::new(None) };
    /// What goes into the bin (and its bytes) goes there instead, or nowhere: it says where, or why not. None: it
    /// goes into the bin all the same.
    pub(crate) static PUT: RefCell<Option<Box<Put>>> = const { RefCell::new(None) };
    static FRESH: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    pub(crate) static PATIENCE: Cell<Duration> = const { Cell::new(Duration::from_secs(600)) };
    /// The next question is "Zkusit znovu" and hears yes, once this is done; what it said.
    pub(super) static AGAIN: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    pub(crate) static SAID: RefCell<String> = const { RefCell::new(String::new()) };
}

pub(super) fn fresh() -> Duration {
    FRESH.get()
}

/// The next failure is tried again, once this file is closed.
pub(in crate::shell) fn again_after(held: std::fs::File) {
    AGAIN.set(Some(Box::new(|| drop(held))));
}

pub fn patience() -> Duration {
    PATIENCE.get()
}

thread_local!(static BINS: Cell<&'static Bins> = Cell::new(Box::leak(Box::default())));

/// Each test has a bin of its own.
pub(super) fn bins() -> &'static Bins {
    BINS.get()
}

pub(super) fn answer(head: &str, text: &str) -> i32 {
    SAID.set(format!("{head} {text}"));
    if let Some(f) = AGAIN.take() {
        f();
        return 100;
    }
    ANSWER.with_borrow_mut(|a| a.as_mut().map_or(0, |a| a()))
}

/// A bin that gets too full throws out its oldest things for good: other ones, and then also what undo
/// has put there a moment ago. So what does not fit beside all that stays, also in the next undo.
#[test]
fn what_no_longer_fits_beside_the_others_in_the_bin_stays() {
    let d = Dir::new("room");
    let (a, b, c) = (d.w("a.bin", &"a".repeat(30)), d.w("b.bin", &"b".repeat(31)), d.w("c.txt", &"c".repeat(20)));
    let inside = d.w("X/in/x.bin", &"x".repeat(35));
    BIN.set(Some((40, 100)));
    let r = run_binned(HWND::default(), [&a, &b, &d.p("X"), &c].map(Item::new).to_vec());
    assert!(!there(&a) && there(&b) && there(&inside) && !there(&c), "{r:?}");
    assert_eq!((&r.no_bin, r.facts.len(), r.nuked.len(), r.failed.len()), (&vec![b.clone(), d.p("X")], 2, 0, 0));
    BIN.set(Some((90, 100)));
    let r = run_binned(HWND::default(), vec![Item::new(&b)]);
    assert!(there(&b) && r.no_bin == [b.clone()], "{r:?}");
    // The user has emptied it.
    BIN.set(Some((0, 100)));
    let r = run_binned(HWND::default(), vec![Item::new(&b), Item::new(d.p("X"))]);
    assert_eq!((there(&b), there(&inside), r.facts.len()), (false, false, 2), "{r:?}");
}

/// What the bin has thrown out all the same is not said to be in it.
#[test]
fn what_is_not_in_the_bin_any_more_is_called_gone() {
    let d = Dir::new("fellout");
    let (a, b) = (d.w("a.txt", "a"), d.w("b.txt", "b"));
    let mut r = into_bin(&[&a, &b].map(Item::new));
    let Fact::Recycled(_, bin) = r.facts[0].clone() else { panic!("{r:?}") };
    std::fs::remove_file(&bin).unwrap();
    // On a disk that was taken out nobody knows.
    let far = Fact::Recycled(crate::fsys::free_drive(0).join("c.txt"), crate::fsys::free_drive(0).join(r"$Recycle.Bin\S-1\$Rc.txt"));
    r.facts.push(far.clone());
    fell_out(&mut r);
    assert!(r.nuked == [a] && r.facts.len() == 2 && matches!(&r.facts[0], Fact::Recycled(p, _) if *p == b) && r.facts[1] == far, "{r:?}");
}

/// Nor on a later try, when the program that had the file open has made it too big meanwhile.
#[test]
fn a_file_that_grows_before_the_next_try_stays() {
    let d = Dir::new("grows");
    let f = d.w("nahravka.bin", "small");
    let writer = open(&f, true, 1);
    let mut all = Report::default();
    let failed = pass_or_nuke(HWND::default(), Kind::Recycle, &[Item::new(&f)], Ask::IntoBin, false, &mut all);
    assert!(failed.len() == 1 && is_locked(failed[0].hr), "{failed:?}");
    grow(&writer);
    drop(writer);
    let failed = pass_or_nuke(HWND::default(), Kind::Recycle, &again(Kind::Recycle, &failed), Ask::IntoBin, false, &mut all);
    assert!(there(&f) && failed.is_empty(), "{all:?}");
    assert_eq!((all.no_bin, all.nuked.len(), all.facts.len()), (vec![f], 0, 0));
}

/// Nobody can write to a file on its way there, so what the bin said about its size holds; and a folder
/// somebody has a file open in goes whole later.
#[test]
fn what_another_program_works_with_does_not_go_into_the_bin() {
    let d = Dir::new("written");
    let (f, x, a) = (d.w("a.log", "a"), d.w("X/in/b.log", "b"), d.w("c.txt", "c"));
    // Both let others do anything.
    let writers = [open(&f, true, 7), open(&x, true, 7)];
    let its = [&f, &d.p("X"), &a].map(Item::new);
    let mut r = run_binned(HWND::default(), its.to_vec());
    assert!(there(&f) && there(&x) && !there(&a), "{r:?}");
    assert_eq!((r.failed.iter().map(|f| &f.src).collect::<Vec<_>>(), r.facts.len()), (vec![&f, &d.p("X")], 1));
    assert_eq!(reason(HRESULT(r.failed[0].hr)), "používá ji jiný program");
    drop(writers);
    let left = pass_or_nuke(HWND::default(), Kind::Recycle, &again(Kind::Recycle, &r.failed), Ask::IntoBin, false, &mut r);
    assert_eq!((left.len(), r.facts.len(), there(&f) || there(&d.p("X"))), (0, 3, false));
}

/// Files that are held so that nobody changes them go into the bin all the same, by this door and by
/// the shell's engine. One that is held against moving does not.
#[test]
fn a_file_goes_into_the_bin_while_it_is_held_and_not_when_it_is_to_be_kept() {
    let d = Dir::new("held");
    let doors: [fn(Vec<Item>) -> Report; 2] = [|i| run_binned(HWND::default(), i), |i| silent(Kind::Recycle, &i, 0)];
    for (n, door) in doors.into_iter().enumerate() {
        let (go, empty, keep) = (d.w(&format!("go{n}.txt"), "x"), d.w(&format!("empty{n}.txt"), ""), d.w(&format!("keep{n}.txt"), "x"));
        let _held = [open(&go, false, 5), open(&empty, false, 5), open(&keep, false, 1)];
        let r = door([&go, &empty, &keep].map(Item::new).to_vec());
        assert_eq!((there(&go), there(&empty), there(&keep)), (false, false, true), "{r:?}");
        assert!(r.facts.len() == 2 && r.facts.iter().all(|f| matches!(f, Fact::Recycled(_, bin) if there(bin))), "{r:?}");
        assert!(r.failed.len() == 1 && r.failed[0].src == keep && is_locked(r.failed[0].hr), "{r:?}");
    }
}

/// A folder with names too long for the bin's own paths goes there whole and comes back whole.
#[test]
fn a_folder_with_very_long_names_comes_back_from_the_bin() {
    let d = Dir::new("deep");
    let x = d.p("X");
    let deep = ["d", "e", "f", "g"].iter().fold(x.clone(), |p, c| p.join(c.repeat(60)));
    let f = PathBuf::from(format!(r"\\?\{}", deep.join("a.txt").display()));
    std::fs::create_dir_all(f.parent().unwrap()).unwrap();
    std::fs::write(&f, "deep").unwrap();
    let r = run_binned(HWND::default(), vec![Item::new(&x)]);
    let [Fact::Recycled(_, bin)] = &r.facts[..] else { panic!("{r:?}") };
    assert!(!there(&x));
    let r = run_back(HWND::default(), Kind::Move, vec![Item::onto(bin, &x)]);
    assert_eq!((r.facts, std::fs::read_to_string(&f).unwrap()), (vec![Fact::Moved(bin.clone(), x)], "deep".to_string()));
}

/// The folder as a drive of its own, as `subst` makes one. Nobody else is told, and it goes with this.
pub(in crate::shell) struct Subst(pub PathBuf, Vec<u16>);
impl Subst {
    pub fn new(dir: &Path) -> Subst {
        // (None of those that other tests take for free.)
        let root = ["V:\\", "Y:\\", "S:\\", "R:\\", "H:\\"].iter().map(PathBuf::from).find(|p| fsys::gone(p)).unwrap();
        let s = Subst(root, fsys::wide_os(dir));
        unsafe { DefineDosDeviceW(DDD_NO_BROADCAST_SYSTEM, PCWSTR(s.drive().as_ptr()), PCWSTR(s.1.as_ptr())).unwrap() };
        s
    }
    fn drive(&self) -> Vec<u16> {
        fsys::wide(&self.0.to_str().unwrap()[..2])
    }
}
impl Drop for Subst {
    fn drop(&mut self) {
        let _ = unsafe { DefineDosDeviceW(DDD_NO_BROADCAST_SYSTEM | DDD_REMOVE_DEFINITION | DDD_EXACT_MATCH_ON_REMOVE, PCWSTR(self.drive().as_ptr()), PCWSTR(self.1.as_ptr())) };
    }
}

/// What nobody can count has no room: the bin is not to throw out others for it.
#[test]
fn what_cannot_be_counted_whole_does_not_go_into_the_bin() {
    let d = Dir::new("uncountable");
    let (x, closed) = (d.p("X"), d.w("X/closed/in.txt", "x").parent().unwrap().to_path_buf());
    let icacls = |p: &Path, args: &[&str]| assert!(crate::helper::quiet("icacls").arg(p).args(args).output().unwrap().status.success());
    icacls(&closed, &["/deny", "*S-1-1-0:(RD)"]);
    BIN.set(Some((40, 100)));
    let r = run_binned(HWND::default(), vec![Item::new(&x)]);
    let at = if let Some(Fact::Recycled(_, bin)) = r.facts.first() { bin.clone() } else { x.clone() };
    icacls(&at.join("closed"), &["/remove:d", "*S-1-1-0"]);
    assert_eq!((&r.no_bin, r.facts.len(), r.nuked.len(), r.failed.len(), there(&x)), (&vec![x.clone()], 0, 0, 0, true), "{r:?}");
}

/// Nor what is only online, all of it or a folder in it. An ordinary deletion keeps such folders with the
/// others.
#[test]
fn what_is_only_online_does_not_go_into_the_bin_uncounted() {
    let d = Dir::new("online");
    let its = [d.w("X/in/a.txt", "a"), d.w("Y/a.txt", "a")].map(|p| p.parent().unwrap().to_path_buf());
    let set = |a| its.iter().for_each(|p| unsafe { SetFileAttributesW(PCWSTR(fsys::wide_os(p).as_ptr()), a).unwrap() });
    let its = [d.p("X"), its[1].clone()].map(Item::new);
    set(FILE_ATTRIBUTE_OFFLINE);
    let r = run_binned(HWND::default(), its.to_vec());
    let cut = batches(&its, COUNTING);
    set(FILE_ATTRIBUTE_NORMAL);
    assert_eq!((r.no_bin.len(), r.facts.len(), cut.len()), (2, 0, 1), "{r:?} {cut:?}");
}

/// Nor does anything go into a bin nobody knows the fill or the limit of, and there is none for a server.
#[test]
fn nothing_goes_into_a_bin_that_cannot_be_read() {
    let d = Dir::new("unread");
    let its = [d.w("a.txt", ""), d.w("X/in.txt", "x").parent().unwrap().to_path_buf()];
    BIN.set(None);
    let r = run_binned(HWND::default(), its.iter().map(Item::new).collect());
    assert_eq!((&r.no_bin[..], r.facts.len(), r.nuked.len(), r.failed.len()), (&its[..], 0, 0, 0), "{r:?}");
    assert!(its.iter().all(|p| there(p)));
    // (By the path alone.)
    let disk = disks_of(&its[0]).unwrap();
    assert_eq!((disk.len(), drive_of(&disk[0])), (1, its[0].ancestors().last().map(Path::to_path_buf)));
    assert_eq!((disks_of(Path::new(r"\\localhost\nic\a.txt")), drive_of("nic")), (None, None));
}

/// The user's own limit, or else a twentieth of the disk, and never more than the administrator allows.
#[test]
fn a_bin_may_have_what_the_user_or_the_administrator_says() {
    const GB: u64 = 1 << 30;
    assert_eq!([limit(500 * GB, Some(2048), None), limit(500 * GB, None, None), limit(500 * GB, Some(0), None)], [2 * GB, 25 * GB, 0]);
    assert_eq!([limit(500 * GB, Some(51_200), Some(2)), limit(500 * GB, None, Some(2)), limit(500 * GB, Some(1024), Some(2)), limit(500 * GB, None, Some(0))], [10 * GB, 10 * GB, GB, 0]);
    // A number, none (no value and no key), and what is no number.
    let windows = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let of = |key, name| number(HKEY_LOCAL_MACHINE, key, name);
    assert_eq!((of(windows, w!("CurrentMajorVersionNumber")), of(windows, w!("fm nic")), of(r"SOFTWARE\fm nic", w!("nic")), of(windows, w!("ProductName"))), (Some(Some(10)), Some(None), Some(None), None));
}

/// Somebody else deletes things meanwhile: the bin is asked again, and fm's own count holds as well.
#[test]
fn the_bin_is_asked_again_in_a_long_operation() {
    let mut bin = Bin::default();
    BIN.set(Some((10, 100)));
    assert!(bin.takes("d", 30));
    bin.has(30);
    // (Windows has not counted it yet.)
    assert!(bin.takes("d", 60) && !bin.takes("d", 61));
    BIN.set(Some((90, 100)));
    assert!(bin.takes("d", 10) && !bin.takes("d", 11));
    BIN.set(None);
    assert!(!bin.takes("d", 0));
}

/// A disk that does not answer: nothing is known, the item is neither gone nor in the bin.
#[test]
fn nothing_goes_into_the_bin_of_a_disk_that_hangs() {
    let _ = Dir::new("hangs");
    let dead = fsys::free_drive(6);
    fsys::mark_dead(&dead);
    let p = dead.join("a.txt");
    let r = run_binned(HWND::default(), vec![Item::new(&p)]);
    assert_eq!((r.failed.iter().map(|f| (&f.src, reason(HRESULT(f.hr)))).collect::<Vec<_>>(), r.nuked.len(), r.facts.len(), r.no_bin.len()), (vec![(&p, "jednotka neodpovídá".into())], 0, 0, 0));
}

/// One bin has one count, however the paths of its things are written.
#[test]
fn one_bin_is_counted_once_however_its_paths_are_written() {
    let d = Dir::new("spelled");
    // Over 240 bytes, but not too long for the bin.
    let long = d.p(&format!("{}/{}", "ž".repeat(50), "š".repeat(50)));
    std::fs::create_dir_all(&long).unwrap();
    let s = Subst::new(&d.0);
    let upper = |p: PathBuf| PathBuf::from(p.to_str().unwrap().to_uppercase());
    let files = ["A.TXT", "B.TXT", "C.TXT", "D.TXT", "E.TXT", "F.TXT", "Dlouhé jméno.txt"].map(|n| d.w(n, &"x".repeat(30)));
    std::fs::rename(&files[1], long.join("B.TXT")).unwrap();
    assert!(crate::helper::quiet("cmd").args(["/c", "mklink", "/J"]).arg(d.p("link")).arg(&d.0).output().unwrap().status.success());
    // (A disk may have no short names, then it is the long one.)
    let mut short = [0u16; 512];
    let n = unsafe { GetShortPathNameW(PCWSTR(fsys::wide_os(&files[6]).as_ptr()), Some(&mut short)) } as usize;
    let its = [
        files[0].clone(),
        long.join("B.TXT"),
        upper(files[2].clone()),
        s.0.join("D.TXT"),
        PathBuf::from(format!(r"\\?\{}", files[4].display())),
        d.p("link/F.TXT"),
        PathBuf::from(fsys::from_wide(&short[..n])),
    ];
    assert!(its[1].to_str().unwrap().len() > 240 && !super::long(&its[1]));
    // Two have room, whichever they are.
    for first in 0..its.len() {
        let mut order = its.clone();
        order.rotate_left(first);
        BIN.set(Some((40, 100)));
        let r = run_binned(HWND::default(), order.iter().map(Item::new).collect());
        assert_eq!((r.facts.len(), r.no_bin.len(), r.nuked.len(), r.failed.len()), (2, its.len() - 2, 0, 0), "{r:?}");
        for f in &r.facts {
            if let Fact::Recycled(p, bin) = f {
                let r = run_back(HWND::default(), Kind::Move, vec![Item::onto(bin, p)]);
                assert_eq!(r.facts.len(), 1, "{r:?}");
            }
        }
    }
}

/// The user cancels while a folder is counted, or right before it goes.
#[test]
fn a_cancel_leaves_what_is_being_counted() {
    let d = Dir::new("cancelcount");
    d.w("X/in/a.txt", "a");
    d.w("a.txt", "a");
    // It is asked before each thing, for each folder in it, and at the end.
    for (it, n) in [("a.txt", 2), ("X", 2), ("X", 3), ("X", 4)] {
        let its = d.p(it);
        let (_, r) = crate::progress::tests::as_operation(|_, _| false, move |_| {
            crate::progress::tests::cancel_at(n);
            into_bin(&[Item::new(its)])
        });
        assert!(there(&d.p(it)) && r.cancelled && r.no_bin.is_empty() && r.failed.is_empty() && r.facts.is_empty(), "{it} {n}: {r:?}");
    }
    assert!(there(&d.p("X/in/a.txt")));
}

/// Through a link, and a link to a link, it is the disk where the thing really is. (Only where there is another disk;
/// nothing on it is looked at.)
#[test]
fn a_link_to_a_link_is_on_the_disk_it_leads_to() {
    let d = Dir::new("links");
    let mine = d.0.ancestors().last().unwrap().to_path_buf();
    let other = |c: char| PathBuf::from(format!("{c}:\\"));
    let Some(far) = ('C'..='Z').map(other).find(|r| *r != mine && unsafe { GetDriveTypeW(PCWSTR(fsys::wide_os(r).as_ptr())) } == 3 && disks_of(&r.join("x")).is_some()) else { return };
    let links = [d.p("one"), d.p("two")];
    for (link, to) in [(&links[0], &far), (&links[1], &links[0])] {
        assert!(crate::helper::quiet("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(to).output().unwrap().status.success());
    }
    let mut both = [disks_of(&far.join("x")), disks_of(&d.p("x"))].map(|d| d.unwrap().remove(0)).to_vec();
    both.sort();
    let of = |p: PathBuf| disks_of(&p).map(|mut d| {
        d.sort();
        d
    });
    let (through, itself) = (links.clone().map(|l| of(l.join("x"))), links.clone().map(|l| of(l)));
    // (First of all: nobody goes through them when the folder is removed.)
    links.iter().rev().for_each(|l| std::fs::remove_dir(l).unwrap());
    assert_eq!(through, [Some(both.clone()), Some(both)]);
    assert_eq!(itself, [disks_of(&d.p("x")), disks_of(&d.p("x"))]);
}

/// While the user has it paused, others go on: what was counted before that is counted again.
#[test]
fn what_grows_during_a_pause_is_counted_again() {
    let d = Dir::new("paused");
    // Asked for each folder in it, and before it goes: the inner one is counted by then.
    for (n, big) in [(3, 100), (4, 100), (4, 5)] {
        let x = d.p(&format!("X{n}{big}"));
        d.w(&format!("X{n}{big}/in/a.txt"), &"a".repeat(30));
        let (its, late) = (x.clone(), x.join("b.txt"));
        let (_, r) = crate::progress::tests::as_operation(|_, _| false, move |_| {
            BIN.set(Some((40, 100)));
            crate::progress::tests::pause_at(n, move || std::fs::write(late, "b".repeat(big)).unwrap());
            into_bin(&[Item::new(its)])
        });
        let kept = if big == 100 { vec![x.clone()] } else { vec![] };
        assert_eq!((&r.no_bin, r.facts.len(), r.failed.len(), there(&x)), (&kept, 1 - kept.len(), 0, big == 100), "{n}: {r:?}");
    }
}

/// A disk that is slow for a moment (a long listing in another tab) is waited for, before a thing and while
/// one is counted; and what was counted by then may have grown.
#[test]
fn a_slow_listing_of_the_disk_is_waited_for() {
    let d = Dir::new("slow");
    let (a, b, x) = (d.w("a.txt", "a"), d.w("b.txt", "b"), d.w("X/in/x.txt", "x"));
    let (y, late) = (d.w("Y/in/y.txt", "y"), d.p("Y/late.txt"));
    let its = [&a, &d.p("X"), &d.p("Y"), &b].map(Item::new);
    let (_, r) = crate::progress::tests::as_operation(|_, _| false, move |_| {
        fsys::HANGS.set(2);
        BIN.set(Some((40, 100)));
        // The first folder of X.
        crate::progress::tests::at_ask(6, || {
            fsys::HANGS.set(2);
            // The last one of Y.
            crate::progress::tests::at_ask(7, || {
                std::fs::write(late, "y".repeat(100)).unwrap();
                fsys::HANGS.set(2);
            });
        });
        into_bin(&its)
    });
    assert_eq!((r.no_bin, r.facts.len(), r.failed.len()), (vec![d.p("Y")], 3, 0));
    assert!(there(&y) && ![a, b, x].iter().any(|p| there(p)));
}

/// Not for ever, and once for all that is on it. It is not said that the bin does not take them, and they
/// can be tried again.
#[test]
fn a_disk_that_does_not_answer_is_said_to_and_its_things_stay() {
    let d = Dir::new("silentdisk");
    let its = ["a.txt", "b.txt", "c.txt"].map(|n| d.w(n, n));
    PATIENCE.set(Duration::from_millis(20));
    fsys::HANGS.set(usize::MAX);
    let r = into_bin(&its.clone().map(Item::new));
    let asked = usize::MAX - fsys::HANGS.replace(0);
    assert_eq!((r.no_bin.len(), r.facts.len(), r.failed.iter().map(|f| f.src.clone()).collect::<Vec<_>>()), (0, 0, its.to_vec()), "{r:?}");
    assert!(its.iter().all(|p| there(p)) && r.failed.iter().all(|f| reason(HRESULT(f.hr)) == "jednotka neodpovídá"), "{r:?}");
    assert!(asked < 10, "{asked}");
    // The user waits for it and tries again.
    fsys::HANGS.set(usize::MAX);
    AGAIN.set(Some(Box::new(|| fsys::HANGS.set(0))));
    let r = run_binned(HWND::default(), its.clone().map(Item::new).to_vec());
    assert_eq!((r.facts.len(), r.failed.len(), SAID.take()), (3, 0, "Nepodařilo se přesunout do koše 3 položky. „a.txt“: jednotka neodpovídá\n„b.txt“: jednotka neodpovídá\n„c.txt“: jednotka neodpovídá".into()), "{r:?}");
}

/// Two operations at once have one bin: what one of them has put there takes the room of the other.
#[test]
fn two_operations_share_the_room_in_a_bin() {
    let d = Dir::new("shared");
    let [a, b, c] = ["a", "b", "c"].map(|n| d.w(&format!("{n}.txt"), &n.repeat(40)));
    let (its, other) = ([&a, &c].map(Item::new), Item::new(&b));
    let (_, r) = crate::progress::tests::as_operation(|_, _| false, move |_| {
        BIN.set(Some((40, 100)));
        // The other one runs whole after the first thing of this one.
        let theirs = std::rc::Rc::new(RefCell::new(Report::default()));
        let out = theirs.clone();
        crate::progress::tests::at_ask(3, move || *out.borrow_mut() = into_bin(&[other]));
        let mut r = into_bin(&its);
        r.add(theirs.take());
        r
    });
    assert_eq!((r.facts.len(), r.no_bin, r.nuked.len(), r.failed.len()), (1, vec![c.clone(), b.clone()], 0, 0));
    assert!(!there(&a) && there(&b) && there(&c));
    // Once all of them are over, Windows alone knows: the user may have emptied it.
    BIN.set(Some((0, 100)));
    let r = into_bin(&[&b, &c].map(Item::new));
    assert_eq!((r.facts.len(), r.no_bin.len()), (2, 0), "{r:?}");
}

/// What an ordinary deletion puts there meanwhile counts at once.
#[test]
fn an_ordinary_deletion_meanwhile_takes_room_in_the_bin() {
    let d = Dir::new("ordinary");
    let [a, b, c] = ["a", "b", "c"].map(|n| d.w(&format!("{n}.txt"), &n.repeat(10)));
    let (its, other) = ([&a, &c].map(Item::new), Item::new(&b));
    let (_, r) = crate::progress::tests::as_operation(|_, _| false, move |_| {
        FRESH.set(Duration::MAX);
        BIN.set(Some((40, 100)));
        crate::progress::tests::at_ask(3, move || {
            assert_eq!(silent(Kind::Recycle, &[other], 0).facts.len(), 1);
            BIN.set(Some((95, 100)));
        });
        into_bin(&its)
    });
    assert_eq!((r.facts.len(), r.no_bin, there(&a), there(&b)), (1, vec![c], false, false));
}

/// A folder that is on another disk only after a second try has gone there all the same: as one move, like
/// one that went at once.
#[test]
fn a_folder_that_goes_on_the_second_try_has_moved() {
    let d = Dir::new("second");
    std::fs::create_dir_all(d.p("dst")).unwrap();
    // As far as the engine knows, another disk.
    let s = Subst::new(&d.p("dst"));
    // A file somebody has open, a folder inside, and the folder itself.
    for (n, held) in ["in/b.txt", "in", ""].into_iter().enumerate() {
        let x = d.w(&format!("src/S{n}/a.txt"), "a").parent().unwrap().to_path_buf();
        d.w(&format!("src/S{n}/in/b.txt"), "b");
        d.w(&format!("src/S{n}/in/deep/c.txt"), "c");
        let one = d.w(&format!("src/one{n}.txt"), "1");
        again_after(held_open(&x.join(held)));
        let r = run(HWND::default(), Kind::Move, vec![Item::into(&x, &s.0), Item::into(&one, &s.0)]);
        let to = s.0.join(format!("S{n}"));
        assert!(!there(&x) && there(&to.join("in/deep/c.txt")) && r.failed.is_empty() && AGAIN.take().is_none(), "{n}: {r:?}");
        let mut facts = r.facts;
        facts.sort_by_key(|f| format!("{f:?}"));
        assert_eq!(facts, [Fact::Moved(x, to), Fact::Moved(one.clone(), s.0.join(one.file_name().unwrap()))], "{n}");
    }
}

/// Not when one of its things went elsewhere, or something else of the operation went into the new folder:
/// undo takes back what was done, not more. Nor when it is still there.
#[test]
fn a_folder_that_went_in_other_ways_has_not_moved() {
    let p = |s: &str| PathBuf::from(s);
    let (s, to) = (p(r"C:\a\S"), p(r"D:\t\S"));
    let moved = |a: &str, b: &str| Fact::Moved(p(a), p(b));
    let went = |facts: &[Fact]| {
        let mut r = Report { facts: facts.to_vec(), ..Default::default() };
        r.whole(s.clone(), to.clone());
        r.facts
    };
    let own = [moved(r"C:\a\Sx", r"D:\t\Sx"), Fact::NewDir(to.clone()), moved(r"C:\a\S\1", r"D:\t\S\1"), Fact::NewDir(p(r"D:\t\S\in")), moved(r"C:\a\s\IN\2", r"D:\t\S\in\2"), Fact::DirGone(p(r"C:\a\S\in"))];
    let gone = Fact::DirGone(s.clone());
    assert_eq!(went(&[&own[..], &[gone.clone()]].concat()), [own[0].clone(), Fact::Moved(s.clone(), to.clone())]);
    for other in [vec![], vec![moved(r"C:\a\S\3", r"D:\t\S\3 (2)"), gone.clone()], vec![moved(r"C:\a\S\3", r"D:\t\3"), gone.clone()], vec![moved(r"C:\b\3", r"D:\t\S\3"), gone.clone()]] {
        let facts = [&own[..], &other].concat();
        assert_eq!(went(&facts), facts);
    }
}

/// Nobody can delete or move it meanwhile.
pub(in crate::shell) fn held_open(p: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::File::options().read(true).share_mode(3).custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0).open(p).unwrap()
}

/// One that waits for the bin, because another operation has it in hand, can be cancelled.
#[test]
fn a_cancel_does_not_wait_for_another_operation_at_the_bin() {
    let d = Dir::new("inhand");
    let a = d.w("a.txt", "a");
    let its = [Item::new(&a)];
    let (_, r) = crate::progress::tests::as_operation(|_, _| false, move |_| {
        let theirs = bin_of(&disks_of(&its[0].src).unwrap()[0]);
        let _hand = theirs.lock().unwrap();
        crate::progress::tests::cancel_at(5);
        into_bin(&its)
    });
    assert!(there(&a) && r.cancelled && r.facts.is_empty() && r.no_bin.is_empty() && r.failed.is_empty(), "{r:?}");
}

/// Not the user's bin: a folder that holds `room` bytes and says when more is put into it, as when Windows
/// throws the oldest things out. Two operations use it at once, each on its thread, as those of the app do.
struct Fake {
    d: Dir,
    room: u64,
    bins: &'static Bins,
    used: Arc<Mutex<(u64, bool)>>,
}

impl Fake {
    fn new(tag: &str, room: u64) -> Fake {
        let d = Dir::new(tag);
        std::fs::create_dir(d.p("bin")).unwrap();
        Fake { d, room, bins: Box::leak(Box::default()), used: Arc::default() }
    }

    /// `run` on these files; `begin` before it on its thread, `put` before each goes in. The report, and what
    /// was asked. Windows says all the time that the bin is empty: it is late.
    fn go(&self, run: fn(HWND, Vec<Item>) -> Report, files: &[PathBuf], begin: impl FnOnce() + Send + 'static, put: impl Fn() + Send + 'static) -> (Report, String) {
        let (bins, room, used, dir, said) = (self.bins, self.room, self.used.clone(), self.d.p("bin"), Arc::<Mutex<String>>::default());
        let (its, files) = (said.clone(), files.iter().map(Item::new).collect());
        let (_, r) = crate::progress::tests::as_operation(|_, _| false, move |h| {
            BINS.set(bins);
            BIN.set(Some((0, room)));
            PUT.set(Some(Box::new(move |p, n| {
                put();
                let mut u = used.lock().unwrap();
                *u = (u.0 + n, u.1 || u.0 + n > room);
                let to = dir.join(p.file_name().unwrap());
                std::fs::rename(p, &to).unwrap();
                Some(Ok(to))
            })));
            begin();
            let r = run(h, files);
            *its.lock().unwrap() = SAID.take();
            r
        });
        let said = said.lock().unwrap().clone();
        (r, said)
    }
}

/// How long something is waited for that must come, on a machine as slow as you like.
const LONG: Duration = Duration::from_secs(600);

/// Two threads at one bin, the second one at the very moment when the first has asked for room and is about
/// to put its file in: it waits for that and no longer, and is told of the room that is left then. That it had
/// to wait is no reason for the question whether to delete for good.
#[test]
fn a_second_operation_waits_until_the_first_has_put_its_file_into_the_bin() {
    use std::sync::mpsc::channel;
    for (n, (run, room)) in [run_binned as fn(HWND, Vec<Item>) -> Report, run_bin_first].into_iter().flat_map(|r| [(r, 100), (r, 70)]).enumerate() {
        let f = Fake::new(&format!("atonce{n}"), room);
        let [a, b] = ["a.txt", "b.txt"].map(|n| f.d.w(n, &"x".repeat(40)));
        let ((inside, comes), (waits, waited), (ended, end)) = (channel(), channel(), channel());
        let (first, second) = std::thread::scope(|s| {
            let (f, a, b, over) = (&f, &a, &b, ended.clone());
            let first = s.spawn(move || {
                let r = f.go(run, std::slice::from_ref(a), || (), move || {
                    inside.send(()).unwrap();
                    // (It ends without having waited: an error at once.)
                    waited.recv_timeout(LONG).expect("the other one did not wait");
                });
                over.send(()).unwrap();
                r
            });
            comes.recv_timeout(LONG).unwrap();
            // Asked before its file, before the bin and after each time it had to wait.
            let second = s.spawn(move || {
                let r = f.go(run, std::slice::from_ref(b), move || crate::progress::tests::at_ask(4, move || waits.send(()).unwrap()), || ());
                ended.send(()).unwrap();
                r
            });
            // Neither waits for ever.
            (0..2).for_each(|_| end.recv_timeout(LONG).unwrap());
            (first.join().unwrap(), second.join().unwrap())
        });
        let both = room == 100;
        assert_eq!(*f.used.lock().unwrap(), (if both { 80 } else { 40 }, false), "{n}");
        assert_eq!((first.0.facts.len(), first.0.no_bin.len(), first.1.as_str(), there(&a)), (1, 0, "", false), "{n}: {first:?}");
        assert_eq!((second.0.facts.len(), there(&b)), (both as usize, !both), "{n}: {second:?}");
        assert!([&first.0, &second.0].iter().all(|r| !r.cancelled && r.failed.is_empty() && r.nuked.is_empty()), "{n}: {first:?} {second:?}");
        // Only where the room is really gone, and only for old versions of a comparison, there is a question.
        assert_eq!(second.1, if both || n < 2 { "" } else { "Trvale odstranit „b.txt“? Do koše se to nevejde, vrátit to nepůjde." }, "{n}");
    }
}

/// And whoever comes first each time: together they never put in more than there is room for, nor less.
#[test]
fn two_operations_at_once_fill_the_bin_and_no_more() {
    let f = Fake::new("race", 95);
    let files = ["a", "b"].map(|k| (0..12).map(|i| f.d.w(&format!("{k}{i}.txt"), &"x".repeat(10))).collect::<Vec<_>>());
    BINS.set(f.bins);
    // (It ends with the last operation. Later Windows would know, but here it never does.)
    let _account = bin_of(&disks_of(&files[0][0]).unwrap()[0]);
    let start = Arc::new(std::sync::Barrier::new(2));
    let r = std::thread::scope(|s| {
        let t = files.each_ref().map(|v| {
            let (f, start) = (&f, start.clone());
            s.spawn(move || f.go(run_binned, v, move || drop(start.wait()), || ()))
        });
        t.map(|t| t.join().unwrap())
    });
    assert_eq!(*f.used.lock().unwrap(), (90, false));
    let sum = |n: fn(&Report) -> usize| r.iter().map(|r| n(&r.0)).sum::<usize>();
    assert_eq!((sum(|r| r.facts.len()), sum(|r| r.no_bin.len()), sum(|r| r.failed.len() + r.nuked.len())), (9, 15, 0), "{r:?}");
    assert!(r.iter().all(|r| !r.0.cancelled && r.1.is_empty()) && files.iter().flatten().filter(|p| there(p)).count() == 15);
}

/// An exchange of two files in `d`: the old one lies in "bin" and waits as "aside".
fn exchange(d: &Dir) -> Report {
    let (old, aside) = (d.p("bin/a.txt"), d.p("aside.txt"));
    run_exchange(HWND::default(), vec![Item::new(d.p("a.txt"))], move |p| {
        crate::shell::rename_raw(&old, &aside).map_err(|hr| (old.clone(), hr))?;
        let (p, aside) = (p.to_path_buf(), aside.clone());
        Ok(Box::new(move |_| {
            // Told of it now, the shell takes the old one for the one that is gone.
            fileops::TOLD.with_borrow(|t| assert!(t.contains(&(p.clone(), SHCNE_DELETE.0)), "{t:?}"));
            crate::shell::rename_raw(&aside, &p).unwrap();
            0
        }))
    })
}

/// The shell hears that the new version is gone before the old one takes its name, and not once more after that.
#[test]
fn the_shell_hears_of_an_exchange_in_the_order_it_was_made() {
    let d = Dir::new("told");
    d.w("bin/a.txt", "stará");
    let p = d.w("a.txt", "nová");
    let r = exchange(&d);
    assert!(d.r("a.txt") == "stará" && matches!(&r.facts[..], [Fact::Recycled(..)]), "{r:?}");
    assert_eq!(fileops::TOLD.take(), [(p, SHCNE_DELETE.0)]);
}

/// The one in the bin is what a program has open: that program is looked for, and the file is known by its name.
#[test]
fn who_has_the_old_version_open_is_asked_and_not_who_has_the_new_one() {
    use std::os::windows::fs::OpenOptionsExt;
    let d = Dir::new("whose");
    let old = d.w("bin/a.txt", "stará");
    let p = d.w("a.txt", "nová");
    let held = |p: &Path| std::fs::File::options().read(true).share_mode(1).open(p).unwrap();
    for (used, by) in [(held(&old), &old), (held(&p), &p)] {
        let r = run_exchange(HWND::default(), vec![Item::new(&p)], { let old = old.clone(); let aside = d.p("aside.txt"); move |_| {
            crate::shell::rename_raw(&old, &aside).map_err(|hr| (old.clone(), hr))?;
            let (old, aside) = (old.clone(), aside.clone());
            Ok(Box::new(move |_| { crate::shell::rename_raw(&aside, &old).unwrap(); 0 }))
        }});
        drop(used);
        assert_eq!((r.failed.len(), &r.failed[0].src, in_use(Kind::Recycle, &r.failed)), (1, &p, vec![by.clone()]), "{r:?}");
        assert!(SAID.take().starts_with("Položku „a.txt“ se nepodařilo přesunout do koše."));
        assert_eq!((d.r("a.txt"), d.r("bin/a.txt")), ("nová".into(), "stará".into()));
    }
}

/// Each file of a copy asks whether the engine took it before: that must not cost more with every file.
/// (Counted in the thread's own cycles, the best of many, so a busy machine changes nothing.)
#[test]
fn the_last_file_of_a_big_copy_costs_as_much_as_the_first() {
    windows_core::link!("kernel32.dll" "system" fn QueryThreadCycleTime(thread: windows::Win32::Foundation::HANDLE, cycles: *mut u64) -> windows_core::BOOL);
    let cycles = || {
        let mut c = 0;
        assert!(unsafe { QueryThreadCycleTime(windows::Win32::System::Threading::GetCurrentThread(), &mut c) }.as_bool());
        c
    };
    let d = Dir::new("many");
    let from = d.w("src/a.txt", "a");
    std::fs::create_dir(d.p("dst")).unwrap();
    let (i, dir) = (Items::default().get(&from).unwrap(), Items::default().get(&d.p("dst")).unwrap());
    let one = |earlier: usize| {
        let sink = windows_core::ComObject::new(Sink { kind: Kind::Copy, open: Default::default(), events: Default::default(), taken: Default::default(), replacing: Default::default(), work: Default::default(), to_bin: Default::default(), refused: Default::default(), stray: Default::default(), warns: false });
        sink.events.borrow_mut().extend((0..earlier).map(|k| Event { src: d.p(&format!("src/{k}")), want: Some(d.p(&format!("dst/{k}"))), before: None, to: None, dir: false, hr: 0 }));
        let says = sink.to_interface::<IFileOperationProgressSink>();
        (0..20).map(|_| {
            let was = cycles();
            unsafe { says.PreCopyItem(0, &i, &dir, PCWSTR::null()) }.unwrap();
            cycles() - was
        }).min().unwrap()
    };
    let (first, last) = (one(0), one(50_000));
    println!("cycles: {first} for the first file, {last} after 50000");
    assert!(last < 20 * first, "{first}, after 50000 files {last}");
}
