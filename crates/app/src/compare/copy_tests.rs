//! Whatever happens while differences are copied: every old version is in its place, or in the
//! Recycle Bin with the new one in its place, and nothing of fm's own is left behind.
use super::*;
use crate::app::Loc;
use crate::compare::tests::Trees;
use crate::compare::{LEFT, RIGHT, Walk};
use crate::shell::long_form;
use std::collections::BTreeMap;

/// Takes what the test has put into the bin out of it again. One at a time: with eight deletions into
/// the bin at once in one process Windows' shell itself crashed now and then.
struct Own(Trees, #[expect(dead_code)] std::sync::MutexGuard<'static, ()>);

pub static ONE: Mutex<()> = Mutex::new(());

impl Own {
    fn new(tag: &str) -> Own {
        let _ = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
        // First the turn: a test with the same tag would empty the folder of the one that runs.
        let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        Own(Trees::new(&format!("copy-{tag}")), one)
    }

    fn p(&self, side: usize, rel: &str) -> PathBuf {
        self.0.root(side).join(rel)
    }

    fn roots(&self) -> [PathBuf; 2] {
        [LEFT, RIGHT].map(|s| self.0.root(s))
    }

    fn plan(&self, side: usize) -> Vec<Diff> {
        self.0.walk().found().plan(side)
    }

    /// Everything on one side: names, contents and times.
    fn all(&self, side: usize) -> BTreeMap<String, (String, u64)> {
        let root = self.0.root(side);
        let (mut v, mut todo) = (BTreeMap::new(), vec![root.clone()]);
        while let Some(d) = todo.pop() {
            for e in fsys::list_all(&d).unwrap() {
                let (p, name) = (d.join(&e.name), d.join(&e.name).strip_prefix(&root).unwrap().to_string_lossy().into_owned());
                let text = if e.is_dir || e.size > 1 << 20 { format!("{} B", e.size) } else { std::fs::read_to_string(&p).unwrap() };
                // The time of a folder is that of its last change, which undo makes too.
                v.insert(name, (text, if e.is_dir { 0 } else { e.modified }));
                if e.is_dir {
                    todo.push(p);
                }
            }
        }
        v
    }

    /// What must hold after every end, `was` being the target before; `left`: the names under which
    /// new versions wait.
    fn safe(&self, was: &BTreeMap<String, (String, u64)>, r: &Report, left: &[&str]) {
        assert!(r.replaced.is_empty() && r.torn.is_empty() && r.half.is_empty(), "{r:?}");
        let is = self.all(RIGHT);
        for (name, old) in was {
            if is.get(name) == Some(old) {
                continue;
            }
            let bin = r.facts.iter().find_map(|f| if let Fact::Recycled(p, b) = f { ops::same(p, &long_form(&self.p(RIGHT, name))).then_some(b) } else { None });
            let bin = bin.unwrap_or_else(|| panic!("„{name}“ is neither here nor in the bin: {is:?} {r:?}"));
            assert_eq!(std::fs::read_to_string(bin).unwrap(), old.0, "{name}");
        }
        let ours: Vec<&str> = is.keys().map(|k| k.rsplit('\\').next().unwrap()).filter(|n| n.starts_with("~fm-")).collect();
        assert_eq!(ours, left);
    }
}

impl Drop for Own {
    fn drop(&mut self) {
        crate::undo::empty_bin_of(&long_form(&self.0.0));
    }
}

/// Newer files, missing files and folders, and all that must stay as it is.
fn mixed(tag: &str) -> Own {
    let t = Own::new(tag);
    for (rel, age) in [("novy.txt", 0.0), (r"spolu\novy.txt", 0.0), (r"spolu\hluboko\Zpráva.docx", 5.0)] {
        t.0.file(LEFT, rel, "nová verze", age);
        t.0.file(RIGHT, rel, "stará", 50.0);
    }
    for rel in ["chybi.txt", r"spolu\hluboko\chybi.txt", r"cela\a\b.txt"] {
        t.0.file(LEFT, rel, "jen vlevo", 7.0);
    }
    t.0.dir(LEFT, "prazdna");
    t.0.both("stejny.txt", "x");
    // Never copied from the left.
    t.0.file(LEFT, "starsi.txt", "starší vlevo", 90.0);
    t.0.file(RIGHT, "starsi.txt", "novější vpravo", 0.0);
    t.0.file(LEFT, "velikost.txt", "1", 0.0);
    t.0.file(RIGHT, "velikost.txt", "22", 0.0);
    t.0.file(LEFT, "druh", "soubor", 0.0);
    t.0.dir(RIGHT, "druh");
    t.0.file(RIGHT, r"spolu\jen vpravo.txt", "zůstane", 0.0);
    t
}

/// Names that Windows reads as others ([`fsys::odd`]): the pairs are the right ones, and copying one says
/// that it cannot be done and leaves both twins as they are.
#[test]
fn a_name_that_windows_reads_as_another_one_is_not_copied() {
    let t = Own::new("odd");
    for (side, rel, text) in [(LEFT, "x.txt", "stejný"), (RIGHT, "x.txt", "stejný"), (LEFT, "x.txt.", "s tečkou"), (LEFT, r"D\a", "v D"), (RIGHT, r"D\a", "v D"), (LEFT, r"D.\b", "v D s tečkou")] {
        let p = fsys::exact(&t.p(side, rel));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        std::fs::File::options().write(true).open(&p).unwrap().set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)).unwrap();
    }
    let files = |side: usize| ["x.txt", "x.txt.", r"D\a", r"D.\b"].map(|n| std::fs::read_to_string(fsys::exact(&t.p(side, n))).ok());
    let was = [files(LEFT), files(RIGHT)];
    let plan = t.plan(LEFT);
    let mut rels: Vec<_> = plan.iter().map(|d| d.rel.to_string_lossy().into_owned()).collect();
    rels.sort();
    assert_eq!(rels, ["D.", "x.txt."]);
    let (r, o) = go(&t, plan, never);
    assert_eq!((o.copied, r.failed.len(), [files(LEFT), files(RIGHT)]), (0, 2, was), "{r:?}");
    assert!(r.failed.iter().all(|f| ops::reason(HRESULT(f.hr)).contains("Windows")), "{r:?}");
}

/// `run` on this thread as an operation the user cancels when `cancel` says so.
fn go(t: &Own, plan: Vec<Diff>, cancel: impl Fn(u64, u64) -> bool + Send + 'static) -> (Report, Outcome) {
    let (roots, out) = (t.roots(), Arc::new(Mutex::new(Outcome::default())));
    let its = out.clone();
    let (_, r) = progress::tests::as_operation(cancel, move |h| {
        let (r, o) = run(h, &roots, LEFT, &plan);
        *its.lock().unwrap() = o;
        r
    });
    let o = out.lock().unwrap().clone();
    (r, o)
}

fn never(_: u64, _: u64) -> bool {
    false
}

#[test]
fn missing_and_newer_items_go_there_and_one_undo_brings_all_back() {
    let t = mixed("whole");
    let was = [t.all(LEFT), t.all(RIGHT)];
    let tagged = long_form(&t.p(RIGHT, r"spolu\novy.txt"));
    let fresh = long_form(&t.p(LEFT, r"spolu\novy.txt"));
    crate::tags::add(&[tagged.clone()], 2);
    crate::tags::add(&[tagged.clone()], 4);
    let masks = || [crate::tags::mask(&tagged), crate::tags::mask(&fresh)];
    let mut app = App::new(Loc::Computer);
    app.offscreen = true;
    let roots = t.roots().map(|r| long_form(&r));
    let plan = t.plan(LEFT);
    let names: Vec<String> = plan.iter().map(|d| d.rel.to_string_lossy().into_owned()).collect();
    assert_eq!(names, ["cela", "chybi.txt", "novy.txt", "prazdna", r"spolu\hluboko\chybi.txt", r"spolu\hluboko\Zpráva.docx", r"spolu\novy.txt"]);
    start(&app, roots.clone(), LEFT, plan);
    let copied = t.all(RIGHT);
    assert_eq!(t.all(LEFT), was[0]);
    for (name, text) in [("novy.txt", "nová verze"), (r"spolu\novy.txt", "nová verze"), (r"spolu\hluboko\Zpráva.docx", "nová verze"), ("chybi.txt", "jen vlevo"), (r"cela\a\b.txt", "jen vlevo"), ("starsi.txt", "novější vpravo"), ("velikost.txt", "22"), (r"spolu\jen vpravo.txt", "zůstane")] {
        assert_eq!(copied[name].0, text, "{name}");
    }
    assert!(copied.contains_key("prazdna") && copied.contains_key("druh") && copied.len() == was[1].len() + 6, "{copied:?}");
    assert!(copied.keys().all(|k| !k.contains("~fm-")));
    // Nothing left to copy, and what was copied reads as the same.
    assert!(t.plan(LEFT).is_empty());
    assert_eq!(masks(), [0b10100, 0]);
    for _ in 0..2 {
        crate::undo::undo(&mut app);
        assert_eq!([t.all(LEFT), t.all(RIGHT)], was, "{:?}", app.status_note.as_ref().map(|n| &n.text));
        assert_eq!(masks(), [0b10100, 0]);
        crate::undo::redo(&mut app);
        assert_eq!([t.all(LEFT), t.all(RIGHT)], [was[0].clone(), copied.clone()], "{:?}", app.status_note.as_ref().map(|n| &n.text));
        assert_eq!(masks(), [0b10100, 0]);
    }
    crate::tags::clear(&[tagged.clone()]);
}

#[test]
fn the_report_and_the_words_say_what_was_done() {
    let t = mixed("words");
    let root = PathBuf::new();
    let was = t.all(RIGHT);
    let (r, o) = go(&t, t.plan(LEFT), never);
    t.safe(&was, &r, &[]);
    // Undo goes from the end: the new versions leave, the old ones come back, then the rest leaves.
    let kinds: Vec<bool> = r.facts.iter().map(|f| matches!(f, Fact::Recycled(..))).collect();
    assert_eq!(kinds, [false, false, false, false, true, true, true, false, false, false]);
    assert_eq!((o.copied, o.kept, o.changed), (7, 0, 0));
    assert_eq!(o.note(&root, false), ("Zkopírováno 7 položek.".into(), false));
    let o = Outcome { copied: 13, kept: 2, ..Default::default() };
    assert_eq!(o.note(&root, false).0, "Zkopírováno 13 položek. 2 starší verze zůstaly beze změny.");
    let o = Outcome { copied: 1, kept: 5, changed: 1, ..Default::default() };
    assert_eq!(o.note(&root, true).0, "Zrušeno. Zkopírována 1 položka. Vrátíte je Ctrl+Z. 5 starších verzí zůstalo beze změny. 1 položka se mezitím změnila a zůstala, jak je.");
}

#[test]
fn a_cancel_leaves_old_versions_or_new_ones_with_the_old_in_the_bin() {
    // Before the first, among the 40 copies, after the last, and among the 20 on their way to the bin.
    let mut partly = 0;
    for (tag, all, upto) in [("c0", 40, 0), ("c1", 40, 1), ("c39", 40, 39), ("c40", 40, 40), ("b0", 20, 0), ("b1", 20, 1), ("b10", 20, 10), ("b20", 20, 20)] {
        let t = Own::new(tag);
        for i in 0..20 {
            t.0.file(LEFT, &format!("novy{i}.txt"), "nová verze", 0.0);
            t.0.file(RIGHT, &format!("novy{i}.txt"), "stará", 50.0);
            t.0.file(LEFT, &format!(r"spolu\chybi{i}.txt"), "jen vlevo", 0.0);
        }
        t.0.dir(RIGHT, "spolu");
        let was = t.all(RIGHT);
        let (r, o) = go(&t, t.plan(LEFT), move |done, n| n == all && done >= upto);
        t.safe(&was, &r, &[]);
        let is = t.all(RIGHT);
        let new = is.iter().filter(|(k, v)| k.starts_with("novy") && v.0 == "nová verze").count();
        assert_eq!((new, o.kept), (20 - o.kept, 20 - new), "{tag}: {o:?}");
        assert_eq!(o.copied, new + is.keys().filter(|k| k.starts_with(r"spolu\")).count(), "{tag}: {o:?}");
        assert!(r.cancelled || o.copied == 40, "{tag}: {r:?}");
        partly += (1..20).contains(&new) as usize;
        eprintln!("{tag}: copied {} kept {} cancelled {}", o.copied, o.kept, r.cancelled);
    }
    assert!(partly > 0, "no cancel came among the exchanges");
}

/// Opened as a program has it that lets nobody delete it.
fn held(p: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::File::options().read(true).share_mode(1).open(p).unwrap()
}

#[test]
fn an_old_version_in_use_stays_and_the_others_are_exchanged() {
    let t = mixed("locked");
    let root = t.p(RIGHT, "");
    // Its copy is read-only, like the source.
    let mut readonly = std::fs::metadata(t.p(LEFT, "novy.txt")).unwrap().permissions();
    readonly.set_readonly(true);
    std::fs::set_permissions(t.p(LEFT, "novy.txt"), readonly.clone()).unwrap();
    let was = t.all(RIGHT);
    let used = held(&t.p(RIGHT, "novy.txt"));
    let (r, o) = go(&t, t.plan(LEFT), never);
    drop(used);
    #[allow(clippy::permissions_set_readonly_false)]
    readonly.set_readonly(false);
    std::fs::set_permissions(t.p(LEFT, "novy.txt"), readonly).unwrap();
    t.safe(&was, &r, &[]);
    let is = t.all(RIGHT);
    assert_eq!((is["novy.txt"].0.as_str(), is[r"spolu\novy.txt"].0.as_str()), ("stará", "nová verze"));
    assert_eq!((o.copied, o.kept, o.note(&root, false).0.as_str()), (6, 1, "Zkopírováno 6 položek. 1 starší verze zůstala beze změny."));
}

/// The disk fails near the end of a big file.
#[test]
fn a_file_that_cannot_be_read_to_its_end_leaves_the_old_version() {
    use std::os::windows::io::AsRawHandle;
    let t = Own::new("diskerror");
    for rel in ["velky.bin", "maly.txt"] {
        t.0.file(LEFT, rel, "nová verze", 0.0);
        t.0.file(RIGHT, rel, "stará", 50.0);
    }
    std::fs::write(t.p(LEFT, "velky.bin"), vec![7u8; 64 << 20]).unwrap();
    t.0.touch(LEFT, "velky.bin", 0.0);
    let was = t.all(RIGHT);
    let plan = t.plan(LEFT);
    assert_eq!(plan.len(), 2);
    let f = std::fs::File::open(t.p(LEFT, "velky.bin")).unwrap();
    unsafe { windows::Win32::Storage::FileSystem::LockFile(windows::Win32::Foundation::HANDLE(f.as_raw_handle()), 48 << 20, 0, 1 << 20, 0).unwrap() };
    let (r, o) = go(&t, plan, never);
    drop(f);
    t.safe(&was, &r, &[]);
    let is = t.all(RIGHT);
    assert_eq!((is["velky.bin"].0.as_str(), is["maly.txt"].0.as_str()), ("stará", "nová verze"));
    assert_eq!((o.copied, o.kept, r.failed.len()), (1, 1, 1));
}

/// Somebody makes a file of the same name in the moment between the bin and the new version.
#[test]
fn a_name_taken_in_between_keeps_all_three_files() {
    let t = Own::new("taken");
    t.0.file(LEFT, r"b\a.txt", "nová verze", 0.0);
    t.0.file(RIGHT, r"b\a.txt", "stará", 50.0);
    let was = t.all(RIGHT);
    let (name, roots, root) = (t.p(RIGHT, r"b\a.txt"), t.roots(), t.p(RIGHT, ""));
    let theirs = name.clone();
    BETWEEN.set(Some(Box::new(move || std::fs::write(theirs, "cizí").unwrap())));
    let (r, o) = run(HWND::default(), &roots, LEFT, &t.plan(LEFT));
    assert_eq!(std::fs::read_to_string(&name).unwrap(), "cizí");
    std::fs::remove_file(&name).unwrap();
    t.safe(&was, &r, &["~fm-a.txt"]);
    let waits = long_form(&t.p(RIGHT, r"b\~fm-a.txt"));
    assert_eq!(std::fs::read_to_string(&waits).unwrap(), "nová verze");
    assert_eq!((o.copied, o.kept, &o.stuck), (0, 0, &vec![(waits, true)]));
    assert_eq!(o.note(&root, false), ("Zkopírováno 0 položek. Nová verze zůstala jako „b\\~fm-a.txt“, přejmenovat ji nešlo, původní je v koši.".into(), true));
}

/// Somebody saves an old version at the last moment, as while a question stands.
#[test]
fn an_old_version_somebody_works_on_meanwhile_stays() {
    let t = mixed("worked");
    let was = t.all(RIGHT);
    let p = t.p(RIGHT, "novy.txt");
    let theirs = p.clone();
    BEFORE.set(Some(Box::new(move || std::fs::write(theirs, "právě uložená").unwrap())));
    let (r, o) = run(HWND::default(), &t.roots(), LEFT, &t.plan(LEFT));
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "právě uložená");
    assert_eq!((o.copied, o.kept, r.failed.len(), &o.litter), (6, 1, 0, &vec![]));
    std::fs::write(&p, "stará").unwrap();
    t.0.touch(RIGHT, "novy.txt", 50.0);
    t.safe(&was, &r, &[]);
}

/// Ctrl+Z while a program has one of the new versions open: both versions of it wait for the next one.
#[test]
fn an_undo_that_cannot_take_a_new_version_away_leaves_the_old_one_in_the_bin() {
    let t = mixed("undo");
    let was = t.all(RIGHT);
    let mut app = App::new(Loc::Computer);
    app.offscreen = true;
    start(&app, t.roots(), LEFT, t.plan(LEFT));
    let copied = t.all(RIGHT);
    let used = held(&t.p(RIGHT, "novy.txt"));
    crate::undo::undo(&mut app);
    drop(used);
    let mut half = was.clone();
    half.insert("novy.txt".into(), copied["novy.txt"].clone());
    assert_eq!(t.all(RIGHT), half);
    crate::undo::undo(&mut app);
    assert_eq!(t.all(RIGHT), was);
}

#[test]
fn what_changed_since_the_walk_is_asked_again() {
    let t = mixed("since");
    let plan = t.plan(LEFT);
    // The old version was worked on, one is the same by now, a missing one came, a source went.
    t.0.file(RIGHT, "novy.txt", "právě upravená", 0.0);
    t.0.touch(LEFT, "novy.txt", 30.0);
    t.0.touch(RIGHT, r"spolu\novy.txt", 1.5);
    t.0.file(RIGHT, "chybi.txt", "cizí", 0.0);
    std::fs::remove_file(t.p(LEFT, r"spolu\hluboko\chybi.txt")).unwrap();
    let was = t.all(RIGHT);
    let (r, o) = go(&t, plan, never);
    t.safe(&was, &r, &[]);
    let is = t.all(RIGHT);
    for name in ["novy.txt", r"spolu\novy.txt", "chybi.txt"] {
        assert_eq!(is[name], was[name], "{name}");
    }
    assert_eq!((o.copied, o.kept, o.changed), (3, 0, 4));
}

/// Where there is no room in a bin, or none, the operation asks before anything goes for good.
#[test]
fn a_no_to_deleting_for_good_leaves_the_old_versions_and_a_yes_does_not() {
    let t = mixed("nobin");
    let was = t.all(RIGHT);
    ops::bin_holds(0, 0);
    let (r, o) = run(HWND::default(), &t.roots(), LEFT, &t.plan(LEFT));
    t.safe(&was, &r, &[]);
    assert_eq!((t.all(RIGHT)["novy.txt"].clone(), o.copied, o.kept, r.nuked.len()), (was["novy.txt"].clone(), 4, 3, 0), "{r:?}");
    // Somebody saves one of them while the question stands: the yes was not about that.
    let p = t.p(RIGHT, "novy.txt");
    let theirs = p.clone();
    ops::next_answer(move || std::fs::write(theirs, "právě uložená").unwrap());
    let (r, o) = run(HWND::default(), &t.roots(), LEFT, &t.plan(LEFT));
    assert_eq!((std::fs::read_to_string(&p).unwrap().as_str(), t.all(RIGHT)[r"spolu\novy.txt"].0.as_str()), ("právě uložená", "nová verze"));
    assert_eq!((o.copied, o.kept, r.nuked.len(), r.facts.len()), (2, 1, 2, 0), "{r:?}");
}

/// What went for good after a yes is not promised back when the rest is cancelled.
#[test]
fn a_cancel_after_a_yes_to_deleting_for_good_says_what_no_undo_brings_back() {
    let t = Own::new("lostcancel");
    for i in 0..20 {
        t.0.file(LEFT, &format!("novy{i}.txt"), "nová verze", 0.0);
        t.0.file(RIGHT, &format!("novy{i}.txt"), "stará", 50.0);
    }
    (0..3).for_each(|i| t.0.file(LEFT, &format!("chybi{i}.txt"), "jen vlevo", 0.0));
    let (roots, plan, dir) = (t.roots(), t.plan(LEFT), t.p(RIGHT, ""));
    let out = Arc::new(Mutex::new(Outcome::default()));
    let its = out.clone();
    // The user cancels when half of the old versions are gone.
    let half = move |_, _| (0..20).filter(|i| ops::there(&dir.join(format!("novy{i}.txt")))).count() <= 10;
    let (_, r) = progress::tests::as_operation(half, move |h| {
        ops::bin_holds(0, 0);
        ops::next_answer(|| ());
        let (r, o) = run(h, &roots, LEFT, &plan);
        *its.lock().unwrap() = o;
        r
    });
    let (o, lost) = (out.lock().unwrap().clone(), r.nuked.len());
    assert!(r.cancelled && lost >= 10 && (o.copied, o.kept, r.facts.len()) == (3 + lost, 20 - lost, 3), "{o:?} {r:?}");
    let kept = if lost < 20 { format!(" {}", Outcome { kept: 20 - lost, ..Default::default() }.note(&t.p(RIGHT, ""), true).0.trim_start_matches("Zrušeno. ")) } else { String::new() };
    assert_eq!(o.note(&t.p(RIGHT, ""), true).0, format!("Zrušeno. Zkopírováno {} položek. Ctrl+Z vrátí 3 z nich. {lost} starších verzí je smazaných natrvalo.{kept}", 3 + lost));
}

/// Files that look like fm's own but are the user's.
#[test]
fn names_like_ours_are_not_touched() {
    let t = Own::new("names");
    for rel in ["a.txt", "a (2).txt"] {
        t.0.file(LEFT, rel, &format!("nová {rel}"), 0.0);
        t.0.file(RIGHT, rel, "stará", 50.0);
    }
    t.0.file(RIGHT, "~fm-a.txt", "uživatelův", 0.0);
    // And two that come with the same operation.
    t.0.file(LEFT, "~fm-a (2).txt", "také", 0.0);
    t.0.file(LEFT, "~fm-~fm-a (2).txt", "i ten", 0.0);
    let was = t.all(RIGHT);
    let (r, o) = go(&t, t.plan(LEFT), never);
    t.safe(&was, &r, &["~fm-a (2).txt", "~fm-a.txt", "~fm-~fm-a (2).txt"]);
    let is = t.all(RIGHT);
    assert_eq!(["a.txt", "a (2).txt", "~fm-a.txt", "~fm-a (2).txt", "~fm-~fm-a (2).txt"].map(|n| is[n].0.as_str()), ["nová a.txt", "nová a (2).txt", "uživatelův", "také", "i ten"]);
    assert_eq!((o.copied, o.kept, is.len()), (4, 0, 5));
}

/// The engine reports real names: a folder opened by its short one must not confuse the two.
#[test]
fn a_folder_known_by_its_short_name_is_copied_too() {
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    let t = Own::new("dlouhejmenoslozky");
    t.0.file(LEFT, "a.txt", "nová verze", 0.0);
    t.0.file(RIGHT, "a.txt", "stará", 50.0);
    let short = t.roots().map(|p| {
        let mut buf = [0u16; 1024];
        let n = unsafe { GetShortPathNameW(windows::core::PCWSTR(fsys::wide_os(&p).as_ptr()), Some(&mut buf)) } as usize;
        PathBuf::from(String::from_utf16_lossy(&buf[..n]))
    });
    if short == t.roots() {
        return eprintln!("this disk has no short names");
    }
    let was = t.all(RIGHT);
    let (r, o) = run(HWND::default(), &short, LEFT, &t.plan(LEFT));
    t.safe(&was, &r, &[]);
    assert_eq!((t.all(RIGHT)["a.txt"].0.as_str(), o.copied, o.kept), ("nová verze", 1, 0));
}

#[test]
fn a_folder_that_cannot_be_reached_is_said() {
    let out = crate::fsys::free_drive(0).join("x");
    let t = Own::new("away");
    let root = PathBuf::new();
    t.0.file(LEFT, "a.txt", "x", 0.0);
    let (r, o) = run(HWND::default(), &[t.0.root(LEFT), out], LEFT, &t.plan(LEFT));
    assert!(r.facts.is_empty() && r.failed.len() == 1);
    assert_eq!(o.note(&root, false), ("Zkopírovat se nepodařilo: jednotka není připojená.".into(), true));
}

/// Its drive is there, only the folder is not: every file stays for that one reason.
#[test]
fn a_folder_that_is_gone_is_said_once() {
    for side in [RIGHT, LEFT] {
        let t = mixed(&format!("deleted{side}"));
        let plan = t.plan(LEFT);
        assert!(plan.iter().any(|d| d.kind == Kind::Newer(LEFT)));
        std::fs::rename(t.0.root(side), t.0.0.join("jinde")).unwrap();
        let (r, o) = run(HWND::default(), &t.roots(), LEFT, &plan);
        let name = ops::name(&t.0.root(side));
        assert_eq!(o.note(&o.to, false), (format!("Zkopírovat se nepodařilo: složka „{name}“ neexistuje nebo byla přesunuta."), true));
        assert!(r.facts.is_empty() && r.failed.len() == 1 && !t.0.root(side).exists(), "{r:?}");
    }
}

/// A bin throws out its oldest things for good when it gets too full: in the end the old versions this
/// very copy has put there.
#[test]
fn old_versions_do_not_push_one_another_out_of_the_bin() {
    let t = mixed("fullbin");
    let was = t.all(RIGHT);
    // Two of the three (six bytes each) fit beside what is there.
    ops::bin_holds(100, 112);
    let (r, o) = run(HWND::default(), &t.roots(), LEFT, &t.plan(LEFT));
    t.safe(&was, &r, &[]);
    let stayed = t.all(RIGHT).values().filter(|v| v.0 == "stará").count();
    assert_eq!((stayed, o.copied, o.kept, r.nuked.len()), (1, 6, 1, 0), "{r:?}");
}

/// A queue and a pause last for minutes, and others go on meanwhile.
#[test]
fn what_came_into_the_target_while_the_copy_waited_stays_as_it_is() {
    let t = mixed("waited");
    let plan = t.plan(LEFT);
    let (file, dir) = (t.p(RIGHT, "chybi.txt"), t.p(RIGHT, "cela"));
    QUEUED.set(Some(Box::new(move || {
        std::fs::write(file, "novější cizí").unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("cizi.txt"), "x").unwrap();
    })));
    let was = t.all(RIGHT);
    let (r, o) = run(HWND::default(), &t.roots(), LEFT, &plan);
    t.safe(&was, &r, &[]);
    let is = t.all(RIGHT);
    assert_eq!((is["chybi.txt"].0.as_str(), is.keys().filter(|k| k.starts_with("cela")).count()), ("novější cizí", 2), "{is:?}");
    assert_eq!((o.copied, o.kept, o.changed), (5, 0, 2), "{r:?}");
}

/// Exchanged is exchanged: a cancel that comes once the old version is in the bin does not leave its
/// place empty, though a virus scan has the new one open for a moment.
#[test]
fn a_cancel_among_the_names_still_ends_what_was_begun() {
    let t = mixed("begun");
    let was = t.all(RIGHT);
    let (roots, plan, tmp) = (t.roots(), t.plan(LEFT), t.p(RIGHT, "~fm-novy.txt"));
    let out = Arc::new(Mutex::new(Outcome::default()));
    let its = out.clone();
    let (_, r) = progress::tests::as_operation(never, move |h| {
        let scan = std::rc::Rc::new(std::cell::Cell::new(None));
        let ends = scan.clone();
        BETWEEN.set(Some(Box::new(move || {
            scan.set(Some(held(&tmp)));
            progress::tests::cancel_mine();
        })));
        LATER.set(Some(Box::new(move || drop(ends.take()))));
        let (r, o) = run(h, &roots, LEFT, &plan);
        *its.lock().unwrap() = o;
        r
    });
    t.safe(&was, &r, &[]);
    let o = out.lock().unwrap();
    assert_eq!((t.all(RIGHT)["novy.txt"].0.as_str(), o.copied, o.kept, &o.stuck), ("nová verze", 7, 0, &vec![]), "{r:?}");
}

/// And when the new one never becomes free, the old one is not left in the bin.
#[test]
fn an_old_version_whose_new_one_cannot_take_its_name_comes_back() {
    let t = mixed("comesback");
    let was = t.all(RIGHT);
    let tagged = long_form(&t.p(RIGHT, "novy.txt"));
    icacls(&t.p(RIGHT, ""), &["/grant", "*S-1-5-32-546:(OI)(CI)(RX)"]);
    let had = all_of(&tagged);
    crate::tags::add(&[tagged.clone()], 3);
    let tmp = t.p(RIGHT, "~fm-novy.txt");
    let scan = std::rc::Rc::new(std::cell::Cell::new(None));
    let its = scan.clone();
    BETWEEN.set(Some(Box::new(move || its.set(Some(held(&tmp))))));
    let (r, o) = run(HWND::default(), &t.roots(), LEFT, &t.plan(LEFT));
    drop(scan.take());
    t.safe(&was, &r, &["~fm-novy.txt"]);
    assert_eq!(t.all(RIGHT).get("novy.txt"), Some(&was["novy.txt"]), "{r:?}");
    assert_eq!(all_of(&tagged), had);
    assert_eq!((o.copied, o.kept, o.stuck.len(), o.litter.len(), crate::tags::mask(&tagged)), (6, 1, 0, 1, 0b1000), "{r:?}");
    assert!(!r.facts.iter().any(|f| matches!(f, Fact::Recycled(p, _) if ops::same(p, &tagged))));
    crate::tags::clear(&[tagged]);
}

/// Nobody may delete the old version, as in a folder only an administrator may write to.
#[test]
fn an_old_version_nobody_may_delete_stays_and_leaves_no_copy() {
    let t = mixed("denied");
    let was = t.all(RIGHT);
    let plan = t.plan(LEFT);
    let icacls = |p: &Path, args: &[&str]| assert!(crate::helper::quiet("icacls").arg(p).args(args).output().unwrap().status.success());
    icacls(&t.p(RIGHT, "novy.txt"), &["/deny", "*S-1-1-0:(DE)"]);
    icacls(&t.p(RIGHT, ""), &["/deny", "*S-1-1-0:(DC)"]);
    let (r, o) = run(HWND::default(), &t.roots(), LEFT, &plan);
    icacls(&t.p(RIGHT, ""), &["/remove:d", "*S-1-1-0"]);
    icacls(&t.p(RIGHT, "novy.txt"), &["/remove:d", "*S-1-1-0"]);
    t.safe(&was, &r, &[]);
    assert_eq!(t.all(RIGHT)["novy.txt"], was["novy.txt"]);
    assert_eq!((o.copied, o.kept, o.litter.len(), r.failed.len()), (6, 1, 0, 1), "{r:?}");
}

#[test]
fn an_exchanged_file_keeps_the_name_it_had_there() {
    let t = Own::new("case");
    t.0.file(LEFT, r"Spolu\Zpráva.docx", "nová verze", 0.0);
    t.0.file(RIGHT, r"SPOLU\ZPRÁVA.docx", "stará", 50.0);
    let (_, o) = run(HWND::default(), &t.roots(), LEFT, &t.plan(LEFT));
    let is = t.all(RIGHT);
    assert_eq!(is[r"SPOLU\ZPRÁVA.docx"].0, "nová verze", "{is:?} {o:?}");
}

fn app() -> App {
    let mut app = App::new(Loc::Computer);
    app.offscreen = true;
    app
}

fn said(app: &App) -> String {
    app.status_note.as_ref().map(|n| n.text.clone()).unwrap_or_default()
}

/// One Ctrl+Z takes the copies away also when they are too big for the bin (Windows asks about them).
#[test]
fn an_undo_takes_copies_away_that_are_too_big_for_the_bin() {
    let t = Own::new("bigcopy");
    t.0.file(LEFT, "novy.txt", "nová verze", 0.0);
    t.0.file(RIGHT, "novy.txt", "stará", 50.0);
    t.0.file(LEFT, "velky.bin", &"x".repeat(100), 0.0);
    let was = t.all(RIGHT);
    let mut app = app();
    start(&app, t.roots(), LEFT, t.plan(LEFT));
    let copied = t.all(RIGHT);
    assert_eq!(copied.len(), 2);
    // (On the thread that does it.)
    progress::hook_next(|_| ops::bin_holds(0, 30));
    crate::undo::undo(&mut app);
    assert_eq!(t.all(RIGHT), was, "{}", said(&app));
    crate::undo::redo(&mut app);
    assert_eq!(t.all(RIGHT), copied, "{}", said(&app));
}

/// The user has emptied the bin since: the only version left stays, whichever it is.
#[test]
fn an_undo_after_the_bin_was_emptied_leaves_the_version_that_is_there() {
    let t = mixed("emptied");
    let mut app = app();
    let was = t.all(RIGHT);
    start(&app, t.roots(), LEFT, t.plan(LEFT));
    let copied = t.all(RIGHT);
    let root = long_form(&t.0.0);
    crate::undo::empty_bin_of(&root);
    crate::undo::undo(&mut app);
    // What was only copied goes, what took the place of another stays.
    let mut half = was.clone();
    let swapped = ["novy.txt", r"spolu\novy.txt", r"spolu\hluboko\Zpráva.docx"];
    swapped.iter().for_each(|n| drop(half.insert(n.to_string(), copied[*n].clone())));
    assert_eq!(t.all(RIGHT), half, "{}", said(&app));
    assert_eq!(said(&app), "Vráceno: kopírování 7 položek (3 položky zůstávají, druhé verze už v koši nejsou)");
    crate::undo::redo(&mut app);
    assert_eq!(t.all(RIGHT), copied, "{}", said(&app));
}

/// Or while the undo waited, paused or for a disk: that is seen right before a new version goes.
#[test]
fn an_undo_during_which_the_bin_is_emptied_leaves_the_version_that_is_there() {
    let t = mixed("emptying");
    let mut app = app();
    let was = t.all(RIGHT);
    start(&app, t.roots(), LEFT, t.plan(LEFT));
    let copied = t.all(RIGHT);
    let mut root = Some(long_form(&t.0.0));
    progress::hook_next(move |_| root.take().into_iter().for_each(|r| crate::undo::empty_bin_of(&r)));
    crate::undo::undo(&mut app);
    let mut half = was.clone();
    ["novy.txt", r"spolu\novy.txt", r"spolu\hluboko\Zpráva.docx"].iter().for_each(|n| drop(half.insert(n.to_string(), copied[*n].clone())));
    assert_eq!(t.all(RIGHT), half, "{}", said(&app));
    assert_eq!(said(&app), "Vráceno: kopírování 7 položek (3 položky zůstávají, druhé verze už v koši nejsou)");
    assert_eq!(crate::undo::next(true), None);
    crate::undo::redo(&mut app);
    assert_eq!(t.all(RIGHT), copied, "{}", said(&app));
}

/// Also one that could not take the name of the old one, and an old one that came back under another name:
/// the two belong together, whatever they are called.
#[test]
fn versions_of_other_names_belong_together_too() {
    for redo in [false, true] {
        let t = Own::new(&format!("stuck{redo}"));
        t.0.file(LEFT, "a.txt", "nová verze", 0.0);
        t.0.file(RIGHT, "a.txt", "stará", 50.0);
        let (mut app, name) = (app(), t.p(RIGHT, "a.txt"));
        // Somebody makes a file of that name in between.
        progress::hook_next(move |_| {
            let theirs = name.clone();
            BETWEEN.set(Some(Box::new(move || std::fs::write(theirs, "cizí").unwrap())));
        });
        start(&app, t.roots(), LEFT, t.plan(LEFT));
        let texts = |t: &Own| t.all(RIGHT).into_iter().map(|(n, v)| (n, v.0)).collect::<Vec<_>>();
        assert_eq!(texts(&t), [("a.txt".into(), "cizí".into()), ("~fm-a.txt".into(), "nová verze".into())], "{}", said(&app));
        if redo {
            crate::undo::undo(&mut app);
        }
        let had = texts(&t);
        // (Windows gives the old one a name in its own language.)
        assert!(had.len() == 2 && (!redo || had.iter().any(|f| f.1 == "stará")), "{had:?} {}", said(&app));
        crate::undo::empty_bin_of(&long_form(&t.0.0));
        if redo { crate::undo::redo(&mut app) } else { crate::undo::undo(&mut app) };
        assert_eq!(texts(&t), had, "{}", said(&app));
        assert!(said(&app).ends_with("(1 položka zůstává, druhá verze už v koši není)"), "{}", said(&app));
    }
}

/// Eight exchanged files, copied by the operation `app` can undo.
fn eight(tag: &str) -> (Own, App) {
    let t = Own::new(tag);
    for i in 0..8 {
        t.0.file(LEFT, &format!("a{i}.txt"), "nová verze", 0.0);
        t.0.file(RIGHT, &format!("a{i}.txt"), "stará", 50.0);
    }
    let app = app();
    start(&app, t.roots(), LEFT, t.plan(LEFT));
    assert!(t.all(RIGHT).values().all(|v| v.0 == "nová verze"), "{}", said(&app));
    (t, app)
}

/// Taken back (or done again) in two parts, because the first one was cancelled. With the bin emptied since,
/// each file still has the version that is there.
#[test]
fn a_way_back_in_two_parts_keeps_the_versions_together() {
    for redo in [false, true] {
        let (t, mut app) = eight(&format!("parts{redo}"));
        let (there, back): (fn(&mut App), fn(&mut App)) = if redo { (crate::undo::redo, crate::undo::undo) } else { (crate::undo::undo, crate::undo::redo) };
        if redo {
            back(&mut app);
        }
        progress::tests::cancel_next(|done, _| done >= 3);
        there(&mut app);
        // Not even now is there a file with no version.
        assert_eq!(t.all(RIGHT).len(), 8, "{}", said(&app));
        there(&mut app);
        let half = t.all(RIGHT);
        assert!(half.len() == 8 && half.values().all(|v| v.0 == if redo { "nová verze" } else { "stará" }), "{half:?} {}", said(&app));
        crate::undo::empty_bin_of(&long_form(&t.0.0));
        for _ in 0..2 {
            back(&mut app);
            assert_eq!(t.all(RIGHT), half, "{redo} {}", said(&app));
        }
    }
}

/// The bin emptied in the middle of the undo, in a pause: neither version is missing for that.
#[test]
fn a_bin_emptied_in_the_middle_of_an_undo_costs_no_file() {
    let (t, mut app) = eight("middle");
    let (root, mut n) = (long_form(&t.0.0), 0);
    progress::hook_next(move |_| {
        n += 1;
        if n == 4 {
            crate::undo::empty_bin_of(&root);
        }
    });
    crate::undo::undo(&mut app);
    let is = t.all(RIGHT);
    let of = |text: &str| is.values().filter(|v| v.0 == text).count();
    assert_eq!((of("stará"), of("nová verze")), (3, 5), "{is:?} {}", said(&app));
    assert_eq!(said(&app), "Vráceno: kopírování 8 položek (5 položek zůstává, druhé verze už v koši nejsou, trvale odstraněno, opakovat to nepůjde)");
    // The three that came back are the only ones now.
    assert_eq!(crate::undo::next(true), None);
    crate::undo::redo(&mut app);
    assert_eq!(t.all(RIGHT), is, "{}", said(&app));
}

/// A folder listed in the middle of the undo looks for tagged files that came out of the bin (`trace`): the old
/// ones have their tags already.
#[test]
fn a_listing_in_the_middle_of_an_undo_takes_no_tags_away() {
    let t = Own::new("tags");
    let p: Vec<PathBuf> = (0..4).map(|i| long_form(&t.p(RIGHT, &format!("a{i}.txt")))).collect();
    for i in 0..4 {
        t.0.file(LEFT, &format!("a{i}.txt"), "nová verze", 0.0);
        t.0.file(RIGHT, &format!("a{i}.txt"), "stará", 50.0);
    }
    crate::tags::add(&p, 2);
    let mut app = app();
    start(&app, t.roots(), LEFT, t.plan(LEFT));
    let masks = || p.iter().map(|p| crate::tags::mask(p)).collect::<Vec<_>>();
    assert_eq!(masks(), [0b100; 4]);
    // Then also with the bin emptied: the tags of what was thrown out are not those of what came back.
    for (step, emptied) in [(crate::undo::undo as fn(&mut App), false), (crate::undo::redo, false), (crate::undo::undo, true)] {
        let (mut n, root) = (0, long_form(&t.0.0));
        progress::hook_next(move |_| {
            n += 1;
            if n == 3 {
                emptied.then(|| crate::undo::empty_bin_of(&root));
                crate::trace::sweep();
            }
        });
        step(&mut app);
        assert_eq!(masks(), [0b100; 4], "{}", said(&app));
    }
    crate::tags::clear(&p);
}

/// A program has an old version open in the bin: its new one stays in its place, and the next Ctrl+Z has both.
#[test]
fn a_new_version_stays_while_the_old_one_cannot_come_back() {
    let (t, mut app) = eight("noway");
    let p = long_form(&t.p(RIGHT, "a3.txt"));
    let bin = crate::undo::BINNED.lock().unwrap().iter().find(|b| crate::undo::info_record(b).is_some_and(|r| long_form(&r.0) == p)).cloned().unwrap();
    let used = held(&bin);
    crate::undo::undo(&mut app);
    drop(used);
    let is = t.all(RIGHT);
    assert!(is.len() == 8 && is.iter().all(|(n, v)| v.0 == if n == "a3.txt" { "nová verze" } else { "stará" }), "{is:?} {}", said(&app));
    crate::undo::undo(&mut app);
    let is = t.all(RIGHT);
    assert!(is.len() == 8 && is.values().all(|v| v.0 == "stará"), "{is:?} {}", said(&app));
}

/// Exchanged, and undone too with `back`: which way it goes next, and the way after that.
type Way = fn(&mut App);
fn one(tag: &str, back: bool) -> (Own, App, [Way; 2]) {
    one_in(Own::new(tag), back)
}
fn one_in(t: Own, back: bool) -> (Own, App, [Way; 2]) {
    crate::undo::forget_steps();
    t.0.file(LEFT, "a.txt", "nová verze", 0.0);
    t.0.file(RIGHT, "a.txt", "stará", 50.0);
    let mut app = app();
    start(&app, t.roots(), LEFT, t.plan(LEFT));
    if back {
        crate::undo::undo(&mut app);
    }
    let ways: [Way; 2] = [crate::undo::undo, crate::undo::redo];
    (t, app, if back { [ways[1], ways[0]] } else { ways })
}

/// The version in the folder was deleted since: the other one takes its place, and is the only one from then on.
#[test]
fn a_version_in_the_place_of_a_deleted_one_is_the_only_one() {
    for back in [false, true] {
        let (t, mut app, [go, again]) = one(&format!("only{back}"), back);
        std::fs::remove_file(t.p(RIGHT, "a.txt")).unwrap();
        go(&mut app);
        let is = t.all(RIGHT);
        assert_eq!(is["a.txt"].0, if back { "nová verze" } else { "stará" }, "{}", said(&app));
        again(&mut app);
        assert_eq!(t.all(RIGHT), is, "{}", said(&app));
        assert!(said(&app).ends_with("(1 položka zůstává, druhá verze tu už není)"), "{}", said(&app));
    }
}

/// Both are gone: nothing is said to stay.
#[test]
fn a_file_with_no_version_left_is_not_said_to_stay() {
    for back in [false, true] {
        let (t, mut app, [go, _]) = one(&format!("none{back}"), back);
        std::fs::remove_file(t.p(RIGHT, "a.txt")).unwrap();
        crate::undo::empty_bin_of(&long_form(&t.0.0));
        go(&mut app);
        let head = if back { "Zopakovat se nepodařilo" } else { "Vrátit se nepodařilo" };
        assert_eq!(said(&app), format!("{head}: kopírování „a.txt“ („a.txt“ tu už není, „a.txt“ už v koši není)"));
    }
}

/// How many messages the next operation shows.
fn messages() -> Arc<Mutex<usize>> {
    let n = Arc::new(Mutex::new(0));
    let its = n.clone();
    progress::hook_next(move |_| {
        let its = its.clone();
        ops::tests::ANSWER.set(Some(Box::new(move || {
            *its.lock().unwrap() += 1;
            0
        })));
    });
    n
}

/// Nothing may be made in the folder any more, but deleted: a new version goes only when the old one can come.
#[test]
fn an_undo_into_a_folder_that_takes_no_files_costs_none() {
    let (t, mut app) = eight("nofiles");
    let was = t.all(RIGHT);
    let icacls = |args: &[&str]| assert!(crate::helper::quiet("icacls").arg(t.p(RIGHT, "")).args(args).output().unwrap().status.success());
    icacls(&["/deny", "*S-1-1-0:(WD)"]);
    let n = messages();
    crate::undo::undo(&mut app);
    let (is, text) = (t.all(RIGHT), said(&app));
    icacls(&["/remove:d", "*S-1-1-0"]);
    assert_eq!((is, *n.lock().unwrap()), (was, 1), "{text}");
    assert!(text.starts_with("Vrátit se nepodařilo: kopírování 8 položek („a") && text.ends_with("chybí oprávnění)"), "{text}");
    crate::undo::undo(&mut app);
    let is = t.all(RIGHT);
    assert!(is.len() == 8 && is.values().all(|v| v.0 == "stará"), "{is:?} {}", said(&app));
}

/// Old versions somebody has open in the bin are told together, with the reason.
#[test]
fn what_keeps_old_versions_in_the_bin_is_said_once() {
    let (t, mut app) = eight("once");
    let bins = crate::undo::BINNED.lock().unwrap().clone();
    let used = [2, 5].map(|i| {
        let p = long_form(&t.p(RIGHT, &format!("a{i}.txt")));
        held(bins.iter().find(|b| crate::undo::info_record(b).is_some_and(|r| long_form(&r.0) == p)).unwrap())
    });
    let n = messages();
    crate::undo::undo(&mut app);
    assert_eq!(*n.lock().unwrap(), 1, "{}", said(&app));
    assert_eq!(said(&app), "Vráceno jen zčásti: kopírování 8 položek („a5.txt“: používá ji jiný program, „a2.txt“: používá ji jiný program)");
    let is = t.all(RIGHT);
    assert!(is.len() == 8 && is.iter().all(|(n, v)| v.0 == if ["a2.txt", "a5.txt"].contains(&&**n) { "nová verze" } else { "stará" }), "{is:?}");
    // „Zkusit znovu“, once the other program is done.
    let mut used = Some(used);
    progress::hook_next(move |_| used.take().into_iter().for_each(|u| ops::next_answer(move || drop(u))));
    crate::undo::undo(&mut app);
    let is = t.all(RIGHT);
    assert!(is.len() == 8 && is.values().all(|v| v.0 == "stará"), "{is:?} {}", said(&app));
    assert_eq!(said(&app), "Vráceno: kopírování 8 položek");
}

/// A new version that is in use stays, and the old one is in the bin as before, with its tags and its note.
#[test]
fn an_old_version_goes_back_into_the_bin_when_the_new_one_stays() {
    let (t, mut app, _) = one("goback", false);
    let p = long_form(&t.p(RIGHT, "a.txt"));
    let bin = crate::undo::BINNED.lock().unwrap().iter().find(|b| crate::undo::info_record(b).is_some_and(|r| long_form(&r.0) == p)).cloned().unwrap();
    crate::tags::add(&[bin.clone()], 3);
    let (was, used) = (t.all(RIGHT), held(&p));
    crate::undo::undo(&mut app);
    drop(used);
    assert_eq!(t.all(RIGHT), was, "{}", said(&app));
    assert_eq!((std::fs::read_to_string(&bin).unwrap().as_str(), crate::undo::info_record(&bin).is_some(), crate::tags::mask(&bin)), ("stará", true, 0b1000));
    crate::undo::undo(&mut app);
    assert_eq!((t.all(RIGHT)["a.txt"].0.as_str(), crate::tags::mask(&p)), ("stará", 0b1000), "{}", said(&app));
    crate::tags::clear(&[p]);
}

/// In the next operation somebody opens the old versions of these files as soon as each waits beside its new one, and
/// has them open until what this returns is emptied. The new ones go into the bin, or cannot, as is said for each
/// try. `again`: „Zkusit znovu“, once the files are closed.
fn stuck(how: &'static [(&'static str, &'static [bool])], again: bool) -> Arc<Mutex<Vec<std::fs::File>>> {
    let open = Arc::new(Mutex::new(Vec::new()));
    let its = open.clone();
    progress::hook_next(move |_| {
        if ops::tests::PUT.with_borrow(Option::is_some) {
            return;
        }
        if again {
            let its = its.clone();
            ops::next_answer(move || its.lock().unwrap().clear());
        }
        let (its, tries) = (its.clone(), std::cell::RefCell::new(HashMap::new()));
        ops::tests::PUT.set(Some(Box::new(move |p, _| {
            let (name, goes) = how.iter().find(|h| h.0 == ops::name(p))?;
            let mut tries = tries.borrow_mut();
            let n = tries.entry(*name).or_insert(0);
            *n += 1;
            if *n == 1 {
                its.lock().unwrap().push(held(&p.with_file_name(format!("~fm-{name}"))));
            }
            (!goes[*n - 1]).then(|| Err(HRESULT::from_win32(32).into()))
        })));
    });
    open
}

fn texts(t: &Own) -> Vec<(String, String)> {
    if let Ok(d) = std::fs::read_dir(t.0.0.join("venku")) {
        let mut all: Vec<_> = d.map(|e| e.unwrap()).map(|e| (e.file_name().into_string().unwrap(), std::fs::read_to_string(e.path()).unwrap())).collect();
        all.sort();
        return all;
    }
    t.all(RIGHT).into_iter().map(|(n, v)| (n, v.0)).collect()
}

/// The disk with the right side is taken out, or is back: its files are in „venku“ meanwhile, and a link leads to a
/// drive that is not there.
fn plug(dir: &Path, out: bool) {
    let (p, away) = (long_form(dir).join("vpravo"), dir.join("venku"));
    if out {
        // (Somebody may just be reading it.)
        assert!(patiently(|| std::fs::rename(&p, &away).is_ok()));
        crate::links::tests::junction(&p, &fsys::free_drive(0).join("nic").to_string_lossy());
    } else {
        std::fs::remove_dir(&p).unwrap();
        assert!(patiently(|| std::fs::rename(&away, &p).is_ok()));
    }
    assert_eq!((crate::links::leaves(&p), fsys::Ways::default().blocked(&p.join("a.txt")).is_some()), (out, out));
}

/// After a press: what is in the folder, what was said, and what each stack has, the one `one` goes on with first.
#[track_caller]
fn after(t: &Own, app: &App, back: bool, files: &[(&str, &str)], note: &str, steps: [&[&[&str]]; 2]) {
    let mut stacks = crate::undo::stacks();
    if back {
        stacks.reverse();
    }
    let said = said(app);
    assert_eq!(texts(t).iter().map(|f| (&*f.0, &*f.1)).collect::<Vec<_>>(), files, "{said} {stacks:?}");
    assert_eq!(said, note, "{stacks:?}");
    assert_eq!(stacks, steps.map(|s| s.iter().map(|f| f.iter().map(|f| f.to_string()).collect::<Vec<_>>()).collect::<Vec<_>>()), "{said}");
}

/// What `one` has on the first of its ways and the words for both, the first way's first: done, in part, not at all.
type Words = [[&'static str; 3]; 2];
fn words(back: bool) -> (&'static [&'static str], Words) {
    let (z, y) = (["Vráceno", "Vráceno jen zčásti", "Vrátit se nepodařilo"], ["Opakováno", "Opakováno jen zčásti", "Zopakovat se nepodařilo"]);
    if back { (BACK, [y, z]) } else { (&["a.txt > koš", "+ a.txt"], [z, y]) }
}
/// An exchange that was undone, or done again, on the other stack.
const BACK: &[&str] = &["a.txt > koš", "koš > a.txt"];
const IN_USE: &str = "používá ji jiný program";
const A: &str = "kopírování „a.txt“";

/// The new version cannot go, nor can the old one get back into the bin: both are in the folder, that is said, and
/// the next try goes on from there. Then it is an exchange like any other.
#[test]
fn two_versions_left_beside_each_other_stay_on_ctrl_z() {
    for back in [false, true] {
        for emptied in [false, true] {
            let (t, mut app, [go, again]) = one(&format!("beside{back}{emptied}"), back);
            let (first, [w, v]) = words(back);
            let (is, comes) = if back { ("stará", "nová verze") } else { ("nová verze", "stará") };
            let open = stuck(&[("a.txt", &[false])], false);
            go(&mut app);
            let both = [("a.txt", is), ("~fm-a.txt", comes)];
            let waits = "druhá verze „a.txt“ je teď ve složce jako „~fm-a.txt“";
            after(&t, &app, back, &both, &format!("{}: {A} ({waits}, „a.txt“: {IN_USE})", w[1]), [&[first], &[]]);
            // The other way there is nothing to do.
            again(&mut app);
            after(&t, &app, back, &both, if back { "Není co vrátit." } else { "Není co opakovat." }, [&[first], &[]]);
            open.lock().unwrap().clear();
            // Still into the bin or not at all.
            progress::hook_next(|_| ops::bin_holds(0, 1));
            go(&mut app);
            let dir = long_form(&t.p(RIGHT, ""));
            after(&t, &app, back, &both, &format!("{}: {A} ({waits}, „a.txt“ nejde bezpečně dát do koše, zůstává v „{}“)", w[2], dir.display().to_string().trim_end_matches('\\')), [&[first], &[]]);
            go(&mut app);
            after(&t, &app, back, &[("a.txt", comes)], &format!("{}: {A}", w[0]), [&[], &[BACK]]);
            if emptied {
                crate::undo::empty_bin_of(&long_form(&t.0.0));
                again(&mut app);
                after(&t, &app, back, &[("a.txt", comes)], &format!("{}: {A} (1 položka zůstává, druhá verze už v koši není)", v[2]), [&[], &[]]);
                continue;
            }
            again(&mut app);
            after(&t, &app, back, &[("a.txt", is)], &format!("{}: {A}", v[0]), [&[BACK], &[]]);
            go(&mut app);
            after(&t, &app, back, &[("a.txt", comes)], &format!("{}: {A}", w[0]), [&[], &[BACK]]);
        }
    }
}

/// The new version is gone and only the renaming fails: nothing has the name, and the next try finishes it, how ever
/// many that takes. Then it is an exchange like any other.
#[test]
fn an_old_version_that_could_not_be_renamed_gets_its_name_back() {
    for back in [false, true] {
        for emptied in [false, true] {
            let (t, mut app, [go, again]) = one(&format!("noname{back}{emptied}"), back);
            let (_, [w, v]) = words(back);
            let (is, comes) = if back { ("stará", "nová verze") } else { ("nová verze", "stará") };
            let open = stuck(&[("a.txt", &[true])], false);
            let waits = format!("„a.txt“ je teď „~fm-a.txt“, přejmenovat ji nešlo: {IN_USE}");
            for n in 0..4 {
                go(&mut app);
                after(&t, &app, back, &[("~fm-a.txt", comes)], &format!("{}: {A} ({waits})", w[if n == 0 { 1 } else { 2 }]), [&[&["a.txt > koš"]], &[]]);
            }
            again(&mut app);
            after(&t, &app, back, &[("~fm-a.txt", comes)], if back { "Není co vrátit." } else { "Není co opakovat." }, [&[&["a.txt > koš"]], &[]]);
            open.lock().unwrap().clear();
            go(&mut app);
            after(&t, &app, back, &[("a.txt", comes)], &format!("{}: {A}", w[0]), [&[], &[BACK]]);
            if emptied {
                crate::undo::empty_bin_of(&long_form(&t.0.0));
                again(&mut app);
                after(&t, &app, back, &[("a.txt", comes)], &format!("{}: {A} (1 položka zůstává, druhá verze už v koši není)", v[2]), [&[], &[]]);
                continue;
            }
            again(&mut app);
            after(&t, &app, back, &[("a.txt", is)], &format!("{}: {A}", v[0]), [&[BACK], &[]]);
        }
    }
}

/// After an exchange in two parts the other version still waits in the bin while its place is taken.
#[test]
fn a_version_waits_in_the_bin_also_after_an_exchange_in_two_parts() {
    for goes in [&[false], &[true]] as [&'static [bool; 1]; 2] {
        let (t, mut app, [go, again]) = one(&format!("taken{}", goes[0]), false);
        let open = stuck(if goes[0] { &[("a.txt", &[true])] } else { &[("a.txt", &[false])] }, false);
        go(&mut app);
        open.lock().unwrap().clear();
        go(&mut app);
        let used = held(&t.p(RIGHT, "a.txt"));
        again(&mut app);
        after(&t, &app, false, &[("a.txt", "stará")], &format!("Zopakovat se nepodařilo: {A} („a.txt“: {IN_USE})"), [&[], &[BACK]]);
        drop(used);
        again(&mut app);
        after(&t, &app, false, &[("a.txt", "nová verze")], &format!("Opakováno: {A}"), [&[BACK], &[]]);
    }
}

/// These files, exchanged by one step.
fn some(tag: &str, names: &[&str]) -> (Own, App) {
    let t = Own::new(tag);
    for n in names {
        t.0.file(LEFT, n, "nová verze", 0.0);
        t.0.file(RIGHT, n, "stará", 50.0);
    }
    let app = app();
    start(&app, t.roots(), LEFT, t.plan(LEFT));
    assert!(t.all(RIGHT).values().all(|v| v.0 == "nová verze"), "{}", said(&app));
    (t, app)
}

/// Where an old version waits is said whatever else went wrong. The next presses are about all the files again.
#[test]
fn every_version_that_waits_in_the_folder_is_named() {
    let (t, mut app) = some("named", &["a.txt", "b.txt", "c.txt", "d.txt"]);
    let open = stuck(&[("a.txt", &[false]), ("d.txt", &[true])], false);
    let used = held(&t.p(RIGHT, "b.txt"));
    crate::undo::undo(&mut app);
    let (new, old) = ("nová verze", "stará");
    let texts_are = |files: &[(&str, &str)], app: &App| assert_eq!(texts(&t).iter().map(|f| (&*f.0, &*f.1)).collect::<Vec<_>>(), files, "{}", said(app));
    texts_are(&[("a.txt", new), ("b.txt", new), ("c.txt", old), ("~fm-a.txt", old), ("~fm-d.txt", old)], &app);
    let note = said(&app);
    for part in ["Vráceno jen zčásti: ", "druhá verze „a.txt“ je teď ve složce jako „~fm-a.txt“", "„d.txt“ je teď „~fm-d.txt“, přejmenovat ji nešlo", "„b.txt“: používá ji jiný program"] {
        assert!(note.contains(part), "{note}");
    }
    open.lock().unwrap().clear();
    drop(used);
    crate::undo::undo(&mut app);
    texts_are(&["a.txt", "b.txt", "c.txt", "d.txt"].map(|n| (n, old)), &app);
    assert_eq!(said(&app), "Vráceno: kopírování 4 položek");
    for (way, text, head) in [(crate::undo::redo as Way, new, "Opakováno"), (crate::undo::undo, old, "Vráceno"), (crate::undo::redo, new, "Opakováno")] {
        way(&mut app);
        texts_are(&["a.txt", "b.txt", "c.txt", "d.txt"].map(|n| (n, text)), &app);
        assert_eq!(said(&app), format!("{head}: kopírování 4 položek"));
        let [z, y] = crate::undo::stacks();
        assert_eq!((z.len(), y.len()), if head == "Vráceno" { (0, 1) } else { (1, 0) }, "{z:?} {y:?}");
    }
}

/// Some files of the step go the other way while one waits: the note says that this one does.
#[test]
fn the_other_way_says_which_version_still_waits() {
    for goes in [false, true] {
        crate::undo::forget_steps();
        let (t, mut app) = some(&format!("still{goes}"), &["a.txt", "b.txt"]);
        let open = stuck(if goes { &[("a.txt", &[true])] } else { &[("a.txt", &[false])] }, false);
        crate::undo::undo(&mut app);
        crate::undo::redo(&mut app);
        open.lock().unwrap().clear();
        let waits = if goes { "„a.txt“ je teď „~fm-a.txt“, přejmenovat ji nešlo: používá ji jiný program" } else { "druhá verze „a.txt“ je teď ve složce jako „~fm-a.txt“" };
        assert_eq!(said(&app), format!("Opakováno jen zčásti: kopírování 2 položek ({waits})"));
        assert!(app.status_note.as_ref().unwrap().bad);
        crate::undo::undo(&mut app);
        assert_eq!(texts(&t), ["a.txt", "b.txt"].map(|n| (n.to_string(), "stará".to_string())), "{}", said(&app));
        assert_eq!(said(&app), "Vráceno: kopírování 2 položek");
    }
}

/// With many of them their number is said.
#[test]
fn many_versions_that_wait_in_the_folder_are_counted() {
    let (_t, mut app) = some("counted", &["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"]);
    let open = stuck(&[("a.txt", &[false]), ("b.txt", &[false]), ("c.txt", &[false]), ("d.txt", &[false]), ("e.txt", &[false])], false);
    crate::undo::undo(&mut app);
    open.lock().unwrap().clear();
    let of = |n: &str| format!("druhá verze „{n}.txt“ je teď ve složce jako „~fm-{n}.txt“");
    let note = said(&app);
    assert!(note.starts_with(&format!("Vráceno jen zčásti: kopírování 5 položek ({}, {}, stejně tak 3 položky, „", of("a"), of("b"))), "{note}");
}

/// The row of a file on the shelf stays with the file, after every press.
#[test]
fn a_file_exchanged_in_two_parts_stays_on_the_shelf() {
    for back in [false, true] {
        for goes in [false, true] {
            let (t, mut app, [go, again]) = one(&format!("shelf{back}{goes}"), back);
            let (p, waits) = (long_form(&t.p(RIGHT, "a.txt")), long_form(&t.p(RIGHT, "")).join("~fm-a.txt"));
            crate::shelf::add(&mut app, vec![p.clone()], 1);
            let open = stuck(if goes { &[("a.txt", &[true])] } else { &[("a.txt", &[false])] }, false);
            // The second time the new version can go, but the old one is still open.
            for goes in [goes, true] {
                go(&mut app);
                assert_eq!(crate::shelf::paths(), [if goes { &waits } else { &p }.clone()], "{back} {goes} {}", said(&app));
            }
            open.lock().unwrap().clear();
            for way in [go, again, go, again] {
                way(&mut app);
                assert_eq!(crate::shelf::paths(), [p.clone()], "{back} {goes} {}", said(&app));
            }
            crate::shelf::empty(&mut app);
        }
    }
}

/// Any presses, with a program that has now this and now that open: each file has a version under its name, or a note
/// that says under which name; both versions are there, in the folder and in the bin; and in the end everything goes
/// back and forth at once.
#[test]
fn whatever_is_in_use_no_version_and_no_name_is_lost() {
    const NAMES: [&str; 3] = ["a.txt", "b.txt", "c.txt"];
    for seed in 1..=3 {
        crate::undo::forget_steps();
        let (t, mut app) = some(&format!("any{seed}"), &NAMES);
        let (mut dice, mut log): (u64, _) = (seed, Vec::new());
        let mut roll = |n: u64| {
            dice = dice.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (dice >> 33) % n
        };
        let mut given_up = false;
        for _ in 0..8 {
            let (mut used, mut how) = (Vec::new(), Vec::new());
            for n in NAMES {
                let what = roll(5);
                match what {
                    1 => how.push((n, &[false][..])),
                    2 => how.push((n, &[true][..])),
                    3 | 4 => {
                        let p = t.p(RIGHT, &if what == 3 { n.to_string() } else { format!("~fm-{n}") });
                        used.extend(p.exists().then(|| held(&p)));
                    }
                    _ => {}
                }
                log.push(format!("{n} {what}"));
            }
            let open = stuck(how.leak(), false);
            let steps = crate::undo::stacks();
            let back = !steps[0].is_empty() && (steps[1].is_empty() || roll(3) > 0);
            if back { crate::undo::undo(&mut app) } else { crate::undo::redo(&mut app) };
            open.lock().unwrap().clear();
            drop(used);
            log.push(format!("{back}: {} {:?}", said(&app), texts(&t)));
            let (is, log) = (t.all(RIGHT), log.join("\n"));
            let bins = crate::undo::BINNED.lock().unwrap().clone();
            for n in NAMES {
                let (p, waits) = (long_form(&t.p(RIGHT, "")).join(n), format!("~fm-{n}"));
                let here = [is.get(n), is.get(&waits)].into_iter().flatten().map(|v| v.0.clone());
                let binned = bins.iter().filter(|b| ops::there(b) && crate::undo::info_record(b).is_some_and(|r| ops::same(&long_form(&r.0), &p)));
                let mut all: Vec<String> = here.chain(binned.map(|b| std::fs::read_to_string(b).unwrap())).collect();
                all.sort();
                assert_eq!(all, ["nová verze", "stará"], "{n}\n{log}");
                assert!(is.contains_key(n) || is.contains_key(&waits), "{n}\n{log}");
                assert!(steps[!back as usize].is_empty() || !is.contains_key(&waits) || said(&app).contains(&waits) || said(&app).contains("stejně tak"), "{n}\n{log}");
            }
            assert!(crate::undo::stacks().iter().all(|s| s.len() < 2), "{:?}\n{log}", crate::undo::stacks());
            given_up = said(&app).contains("Znovu se to už zkoušet nebude");
            if given_up {
                break;
            }
        }
        if !given_up {
            crate::undo::undo(&mut app);
            for (way, text) in [(crate::undo::redo as Way, "nová verze"), (crate::undo::undo, "stará"), (crate::undo::redo, "nová verze")] {
                way(&mut app);
                assert_eq!(texts(&t), NAMES.map(|n| (n.to_string(), text.to_string())), "{} {}", said(&app), log.join("\n"));
            }
        }
    }
}

/// Also beside a file whose old version somebody had deleted before its turn: that one has no other version.
#[test]
fn an_exchange_in_two_parts_never_goes_past_a_full_bin() {
    let t = Own::new("fullbin");
    for n in ["a.txt", "x.txt"] {
        t.0.file(LEFT, n, "nová verze", 0.0);
        t.0.file(RIGHT, n, "stará", 50.0);
    }
    let (mut app, x) = (app(), t.p(RIGHT, "x.txt"));
    let gone = x.clone();
    progress::hook_next(move |_| {
        let gone = gone.clone();
        BEFORE.set(Some(Box::new(move || drop(std::fs::remove_file(gone)))));
    });
    start(&app, t.roots(), LEFT, t.plan(LEFT));
    let step: &[&str] = &["a.txt > koš", "+ a.txt", "+ x.txt"];
    let (new, old) = ("nová verze", "stará");
    assert_eq!(crate::undo::stacks()[0], [step]);
    let (open, used) = (stuck(&[("a.txt", &[false])], false), held(&x));
    crate::undo::undo(&mut app);
    open.lock().unwrap().clear();
    drop(used);
    let all = [("a.txt", new), ("x.txt", new), ("~fm-a.txt", old)];
    let are = |app: &App| assert_eq!(texts(&t).iter().map(|f| (&*f.0, &*f.1)).collect::<Vec<_>>(), all, "{}", said(app));
    are(&app);
    progress::hook_next(|_| ops::bin_holds(0, 1));
    crate::undo::undo(&mut app);
    are(&app);
    assert_eq!(crate::undo::stacks()[0], [step]);
}

/// The user takes the version that waits for rubbish and deletes it: the other one stays, and nobody says anything of
/// the bin, where the deleted one may be.
#[test]
fn a_waiting_version_that_was_deleted_is_not_said_to_be_gone_from_the_bin() {
    for back in [false, true] {
        let (t, mut app, [go, _]) = one(&format!("rubbish{back}"), back);
        let (first, [w, _]) = words(back);
        let is = if back { "stará" } else { "nová verze" };
        stuck(&[("a.txt", &[false])], false);
        go(&mut app);
        assert_eq!(crate::undo::stacks()[back as usize], [first]);
        std::fs::remove_file(t.p(RIGHT, "~fm-a.txt")).unwrap();
        go(&mut app);
        after(&t, &app, back, &[("a.txt", is)], &format!("{}: {A} („a.txt“ zůstává, druhá verze „~fm-a.txt“ tu už není)", w[2]), [&[], &[]]);
    }
}

/// Deleted while it waited for its name: the other version is in the bin, that is said, and it can come back.
#[test]
fn a_nameless_version_that_was_deleted_leaves_the_one_in_the_bin() {
    for back in [false, true] {
        let (t, mut app, [go, again]) = one(&format!("lost{back}"), back);
        let (_, [w, v]) = words(back);
        let is = if back { "stará" } else { "nová verze" };
        let open = stuck(&[("a.txt", &[true])], false);
        go(&mut app);
        open.lock().unwrap().clear();
        std::fs::remove_file(t.p(RIGHT, "~fm-a.txt")).unwrap();
        go(&mut app);
        after(&t, &app, back, &[], &format!("{}: {A} („~fm-a.txt“ tu už není, druhá verze „a.txt“ je v koši)", w[0]), [&[], &[&["a.txt > koš"]]]);
        again(&mut app);
        after(&t, &app, back, &[("a.txt", is)], &format!("{}: {A}", v[0]), [&[&["koš > a.txt"]], &[]]);
        // Of the bin nothing is said: who deleted the other one may have put it there.
        go(&mut app);
        after(&t, &app, back, &[("a.txt", is)], &format!("{}: {A} (1 položka zůstává, druhá verze tu už není)", w[2]), [&[], &[]]);
    }
}

/// The user deletes the version that has the name: the one that waits beside it gets it. When somebody else has it by
/// then, it gets the next free one.
#[test]
fn the_only_version_left_gets_the_name() {
    for taken in [false, true] {
        let (t, mut app, [go, again]) = one(&format!("onlyleft{taken}"), false);
        let open = stuck(if taken { &[("a.txt", &[true])] } else { &[("a.txt", &[false])] }, false);
        go(&mut app);
        open.lock().unwrap().clear();
        let p = t.p(RIGHT, "a.txt");
        if taken { std::fs::write(&p, "cizí").unwrap() } else { std::fs::remove_file(&p).unwrap() }
        go(&mut app);
        let files: &[(&str, &str)] = if taken { &[("a (2).txt", "stará"), ("a.txt", "cizí")] } else { &[("a.txt", "stará")] };
        assert_eq!(texts(&t).iter().map(|f| (&*f.0, &*f.1)).collect::<Vec<_>>(), files, "{}", said(&app));
        if taken {
            assert_eq!(said(&app), format!("Vráceno: {A} („a.txt“ je teď „a (2).txt“, to jméno už tu bylo)"));
            continue;
        }
        assert_eq!(said(&app), format!("Vráceno: {A}"));
        again(&mut app);
        after(&t, &app, false, files, &format!("Zopakovat se nepodařilo: {A} (1 položka zůstává, druhá verze tu už není)"), [&[], &[]]);
    }
}

/// While the file with the name cannot be taken away, one more try is all there is, as with any step. What lies where
/// is said then too.
#[test]
fn two_versions_beside_each_other_do_not_stand_in_the_way_for_ever() {
    let (t, mut app, [go, _]) = one("forever", false);
    let open = stuck(&[("a.txt", &[false])], false);
    go(&mut app);
    open.lock().unwrap().clear();
    let used = held(&t.p(RIGHT, "a.txt"));
    let both = [("a.txt", "nová verze"), ("~fm-a.txt", "stará")];
    let note = format!("Vrátit se nepodařilo: {A} (druhá verze „a.txt“ je teď ve složce jako „~fm-a.txt“, „a.txt“: {IN_USE})");
    go(&mut app);
    after(&t, &app, false, &both, &note, [&[&["a.txt > koš", "+ a.txt"]], &[]]);
    go(&mut app);
    after(&t, &app, false, &both, &format!("{note}. Znovu se to už zkoušet nebude."), [&[], &[]]);
    drop(used);
}

/// Another file has the name of the one that waits, which is still open: the step stays for it all the same, or it
/// would be „~fm-a.txt“ for ever.
#[test]
fn a_version_whose_name_was_taken_is_not_given_up() {
    for back in [false, true] {
        let (t, mut app, [go, _]) = one(&format!("nametaken{back}"), back);
        let (_, [w, _]) = words(back);
        let comes = if back { "nová verze" } else { "stará" };
        let open = stuck(&[("a.txt", &[true])], false);
        let note = |head: &str| format!("{head}: {A} („a.txt“ je teď „~fm-a.txt“, přejmenovat ji nešlo: {IN_USE})");
        go(&mut app);
        after(&t, &app, back, &[("~fm-a.txt", comes)], &note(w[1]), [&[&["a.txt > koš"]], &[]]);
        std::fs::write(t.p(RIGHT, "a.txt"), "cizí").unwrap();
        for _ in 0..3 {
            go(&mut app);
            after(&t, &app, back, &[("a.txt", "cizí"), ("~fm-a.txt", comes)], &note(w[2]), [&[&["a.txt > koš"]], &[]]);
        }
        open.lock().unwrap().clear();
        go(&mut app);
        let note = format!("{}: {A} („a.txt“ je teď „a (2).txt“, to jméno už tu bylo)", w[0]);
        after(&t, &app, back, &[("a (2).txt", comes), ("a.txt", "cizí")], &note, [&[], &[&["a.txt > koš", "koš > a (2).txt"]]]);
    }
}

/// But on a disk that is out: it may never come back, and the older steps wait behind this one. Its note names the
/// file to the last.
#[test]
fn a_version_that_waits_on_a_disk_that_is_out_makes_way() {
    let (t, mut app, [go, _]) = one("nameout", false);
    let open = stuck(&[("a.txt", &[true])], false);
    let old = [("~fm-a.txt", "stará")];
    let held = format!("{A} („a.txt“ je teď „~fm-a.txt“, přejmenovat ji nešlo: {IN_USE})");
    // (A try while it is only in use is not one of the two.)
    for said in ["Vráceno jen zčásti", "Vrátit se nepodařilo"] {
        go(&mut app);
        after(&t, &app, false, &old, &format!("{said}: {held}"), [&[&["a.txt > koš"]], &[]]);
    }
    open.lock().unwrap().clear();
    plug(&t.0.0, true);
    let out = ops::reason(HRESULT::from_win32(15));
    let note = format!("Vrátit se nepodařilo: {A} („a.txt“ je teď „~fm-a.txt“, přejmenovat ji nešlo: {IN_USE}, „~fm-a.txt“: {out})");
    go(&mut app);
    after(&t, &app, false, &old, &note, [&[&["a.txt > koš"]], &[]]);
    go(&mut app);
    after(&t, &app, false, &old, &format!("{note}. Znovu se to už zkoušet nebude."), [&[], &[]]);
    plug(&t.0.0, false);
}

/// The disk goes out in the middle: what was exchanged by then is done, and the other way takes it back.
#[test]
fn files_done_before_their_disk_went_out_can_go_the_other_way() {
    let (new, old, all) = ("nová verze", "stará", "kopírování 2 položek");
    for back in [false, true] {
        crate::undo::forget_steps();
        let (t, mut app) = some(&format!("pulled{back}"), &["a.txt", "b.txt"]);
        if back {
            crate::undo::undo(&mut app);
        }
        let ([go, again], (is, comes)): ([Way; 2], _) = if back { ([crate::undo::redo, crate::undo::undo], (old, new)) } else { ([crate::undo::undo, crate::undo::redo], (new, old)) };
        let (_, [w, v]) = words(back);
        let (dir, mut n) = (t.0.0.clone(), 0);
        progress::hook_next(move |_| {
            n += 1;
            if n == 2 {
                plug(&dir, true);
            }
        });
        go(&mut app);
        // (Last first.)
        let [first, second] = if back { ["a.txt", "b.txt"] } else { ["b.txt", "a.txt"] };
        let half = [("a.txt", if back { comes } else { is }), ("b.txt", if back { is } else { comes })];
        let mut stacks = crate::undo::stacks();
        if back {
            stacks.reverse();
        }
        let done = vec![vec![format!("{first} > koš"), format!("koš > {first}")]];
        assert_eq!(texts(&t).iter().map(|f| (&*f.0, &*f.1)).collect::<Vec<_>>(), half, "{}", said(&app));
        assert_eq!(stacks[1], done, "{}", said(&app));
        assert!(stacks[0].len() == 1 && stacks[0][0].iter().all(|f| f.contains(second)), "{stacks:?}");
        assert!(said(&app).starts_with(&format!("{}: {all} („{second}“: ", w[1])) && !said(&app).contains(first), "{}", said(&app));
        for last in [false, true] {
            go(&mut app);
            assert!(said(&app).starts_with(&format!("{}: {all} (", w[2])) && said(&app).ends_with("nebude.") == last && !said(&app).contains(first), "{}", said(&app));
            let mut stacks = crate::undo::stacks();
            if back {
                stacks.reverse();
            }
            assert_eq!((stacks[0].len(), &stacks[1]), (!last as usize, &done), "{}", said(&app));
            assert_eq!(texts(&t).iter().map(|f| (&*f.0, &*f.1)).collect::<Vec<_>>(), half, "{}", said(&app));
        }
        plug(&t.0.0, false);
        again(&mut app);
        after(&t, &app, back, &["a.txt", "b.txt"].map(|n| (n, is)), &format!("{}: {all}", v[0]), [&[&[&format!("{first} > koš"), &format!("koš > {first}")]], &[]]);
    }
}

/// Two exchanges of one file and one of another between them. While the file has only half gone one way, nothing goes
/// the other way that needs it, and the note says what does; the other file is free to go.
#[test]
fn a_step_that_needs_a_file_half_exchanged_waits_for_it() {
    let b = "kopírování „b.txt“";
    let exchanged = |tag: &str| {
        crate::undo::forget_steps();
        let (t, app) = (Own::new(tag), app());
        t.0.file(RIGHT, "a.txt", "1", 90.0);
        t.0.file(RIGHT, "b.txt", "1", 90.0);
        for (n, text, age) in [("a.txt", "2", 50.0), ("b.txt", "2", 50.0), ("a.txt", "3", 10.0)] {
            t.0.file(LEFT, n, text, age);
            start(&app, t.roots(), LEFT, t.plan(LEFT));
        }
        assert_eq!(texts(&t), [("a.txt", "3"), ("b.txt", "2")].map(|(n, v)| (n.to_string(), v.to_string())), "{}", said(&app));
        (t, app)
    };
    let (undo, redo): (Way, Way) = (crate::undo::undo, crate::undo::redo);
    let (half, bb, waits): (&[&str], &[&str], _) = (&["a.txt > koš"], &["b.txt > koš", "koš > b.txt"], "„a.txt“ zatím čeká jako „~fm-a.txt“, dokončí to Ctrl+");
    let [afirst, bfirst]: [&[&str]; 2] = [&["a.txt > koš", "+ a.txt"], &["b.txt > koš", "+ b.txt"]];
    let stays = format!("(„a.txt“ je teď „~fm-a.txt“, přejmenovat ji nešlo: {IN_USE})");

    let (t, mut app) = exchanged("needs");
    undo(&mut app);
    after(&t, &app, false, &[("a.txt", "2"), ("b.txt", "2")], &format!("Vráceno: {A}"), [&[bfirst, afirst], &[BACK]]);
    undo(&mut app);
    after(&t, &app, false, &[("a.txt", "2"), ("b.txt", "1")], &format!("Vráceno: {b}"), [&[afirst], &[bb, BACK]]);
    let open = stuck(&[("a.txt", &[true])], false);
    undo(&mut app);
    after(&t, &app, false, &[("b.txt", "1"), ("~fm-a.txt", "1")], &format!("Vráceno jen zčásti: {A} {stays}"), [&[half], &[bb, BACK]]);
    redo(&mut app);
    after(&t, &app, false, &[("b.txt", "2"), ("~fm-a.txt", "1")], &format!("Opakováno: {b}"), [&[bb, half], &[BACK]]);
    for _ in 0..2 {
        redo(&mut app);
        after(&t, &app, false, &[("b.txt", "2"), ("~fm-a.txt", "1")], &format!("Nejde zopakovat {A} ({waits}Z)."), [&[bb, half], &[BACK]]);
    }
    open.lock().unwrap().clear();
    undo(&mut app);
    after(&t, &app, false, &[("b.txt", "1"), ("~fm-a.txt", "1")], &format!("Vráceno: {b}"), [&[half], &[bb, BACK]]);
    undo(&mut app);
    after(&t, &app, false, &[("a.txt", "1"), ("b.txt", "1")], &format!("Vráceno: {A}"), [&[], &[BACK, bb, BACK]]);
    redo(&mut app);
    after(&t, &app, false, &[("a.txt", "2"), ("b.txt", "1")], &format!("Opakováno: {A}"), [&[BACK], &[bb, BACK]]);
    redo(&mut app);
    after(&t, &app, false, &[("a.txt", "2"), ("b.txt", "2")], &format!("Opakováno: {b}"), [&[bb, BACK], &[BACK]]);
    redo(&mut app);
    after(&t, &app, false, &[("a.txt", "3"), ("b.txt", "2")], &format!("Opakováno: {A}"), [&[BACK, bb, BACK], &[]]);

    // (One such folder at a time.)
    drop(t);
    let (t, mut app) = exchanged("needsback");
    undo(&mut app);
    after(&t, &app, true, &[("a.txt", "2"), ("b.txt", "2")], &format!("Vráceno: {A}"), [&[BACK], &[bfirst, afirst]]);
    let open = stuck(&[("a.txt", &[true])], false);
    redo(&mut app);
    after(&t, &app, true, &[("b.txt", "2"), ("~fm-a.txt", "3")], &format!("Opakováno jen zčásti: {A} {stays}"), [&[half], &[bfirst, afirst]]);
    undo(&mut app);
    after(&t, &app, true, &[("b.txt", "1"), ("~fm-a.txt", "3")], &format!("Vráceno: {b}"), [&[bb, half], &[afirst]]);
    undo(&mut app);
    after(&t, &app, true, &[("b.txt", "1"), ("~fm-a.txt", "3")], &format!("Nejde vrátit {A} ({waits}Y)."), [&[bb, half], &[afirst]]);
    open.lock().unwrap().clear();
    redo(&mut app);
    after(&t, &app, true, &[("b.txt", "2"), ("~fm-a.txt", "3")], &format!("Opakováno: {b}"), [&[half], &[bb, afirst]]);
    redo(&mut app);
    after(&t, &app, true, &[("a.txt", "3"), ("b.txt", "2")], &format!("Opakováno: {A}"), [&[], &[BACK, bb, afirst]]);
}

/// The same with the folder renamed between the two exchanges: that step waits too, or the file would have another path.
#[test]
fn a_renamed_folder_waits_for_a_file_half_exchanged_in_it() {
    crate::undo::forget_steps();
    let (t, mut app) = (Own::new("needsdir"), app());
    let (undo, redo): (Way, Way) = (crate::undo::undo, crate::undo::redo);
    t.0.file(RIGHT, r"D\a.txt", "1", 90.0);
    for (dir, text, age) in [("D", "2", 50.0), ("E", "3", 10.0)] {
        if dir == "E" {
            crate::shell::rename(&mut app, &t.p(RIGHT, "D"), "E", |_, _, _, r| assert_eq!(r, Ok(())));
            std::fs::rename(t.p(LEFT, "D"), t.p(LEFT, "E")).unwrap();
        }
        t.0.file(LEFT, &format!(r"{dir}\a.txt"), text, age);
        start(&app, t.roots(), LEFT, t.plan(LEFT));
    }
    let is = |f: &str, v: &str, app: &App| assert_eq!(texts(&t).pop(), Some((f.to_string(), v.to_string())), "{} {:?}", said(app), crate::undo::stacks());
    is(r"E\a.txt", "3", &app);
    undo(&mut app);
    is(r"E\a.txt", "2", &app);
    undo(&mut app);
    is(r"D\a.txt", "2", &app);
    let open = stuck(&[("a.txt", &[true])], false);
    undo(&mut app);
    is(r"D\~fm-a.txt", "1", &app);
    redo(&mut app);
    assert!(said(&app).ends_with("(„a.txt“ zatím čeká jako „~fm-a.txt“, dokončí to Ctrl+Z)."), "{}", said(&app));
    is(r"D\~fm-a.txt", "1", &app);
    open.lock().unwrap().clear();
    undo(&mut app);
    is(r"D\a.txt", "1", &app);
    for (f, v) in [(r"D\a.txt", "2"), (r"E\a.txt", "2"), (r"E\a.txt", "3")] {
        redo(&mut app);
        is(f, v, &app);
    }
}

/// Two sticks take turns under one letter while a file waits on the first: it is not touched on the other, the note
/// names it, and it gets its name once the first is back. The other stick may stay, so this step makes way as any does.
#[test]
fn a_file_that_waits_on_a_disk_that_was_swapped_is_kept() {
    use crate::undo::DISKS;
    for (back, goes) in [(false, false), (false, true), (true, false), (true, true)] {
        let t = Own::new(&format!("swapped{back}{goes}"));
        let drive = long_form(&t.0.root(RIGHT));
        let stick = |n: u32| {
            let mut v = DISKS.lock().unwrap();
            v.retain(|d| d.0 != drive);
            v.push((drive.clone(), n));
        };
        stick(1);
        let (t, mut app, [go, again]) = one_in(t, back);
        let (first, [w, v]) = words(back);
        let (is, comes) = if back { ("stará", "nová verze") } else { ("nová verze", "stará") };
        let open = stuck(if goes { &[("a.txt", &[true])] } else { &[("a.txt", &[false])] }, false);
        go(&mut app);
        let half: &[(&str, &str)] = if goes { &[("~fm-a.txt", comes)] } else { &[("a.txt", is), ("~fm-a.txt", comes)] };
        let left: &[&str] = if goes { &["a.txt > koš"] } else { first };
        let waits = if goes { format!("„a.txt“ je teď „~fm-a.txt“, přejmenovat ji nešlo: {IN_USE}") } else { "druhá verze „a.txt“ je teď ve složce jako „~fm-a.txt“".into() };
        let note = format!("{}: {A} ({waits}, v jednotce {} je teď jiný disk)", w[2], drive.display().to_string().to_uppercase());
        let first_note = format!("{}: {A} ({waits}{})", w[1], if goes { String::new() } else { format!(", „a.txt“: {IN_USE}") });
        after(&t, &app, back, half, &first_note, [&[left], &[]]);
        open.lock().unwrap().clear();
        stick(2);
        go(&mut app);
        after(&t, &app, back, half, &note, [&[left], &[]]);
        stick(1);
        go(&mut app);
        after(&t, &app, back, &[("a.txt", comes)], &format!("{}: {A}", w[0]), [&[], &[BACK]]);
        again(&mut app);
        after(&t, &app, back, &[("a.txt", is)], &format!("{}: {A}", v[0]), [&[BACK], &[]]);
        let open = stuck(if goes { &[("a.txt", &[true])] } else { &[("a.txt", &[false])] }, false);
        let left: &[&str] = if goes { &["a.txt > koš"] } else { BACK };
        go(&mut app);
        after(&t, &app, back, half, &first_note, [&[left], &[]]);
        open.lock().unwrap().clear();
        stick(2);
        go(&mut app);
        after(&t, &app, back, half, &note, [&[left], &[]]);
        go(&mut app);
        after(&t, &app, back, half, &format!("{note}. Znovu se to už zkoušet nebude."), [&[], &[]]);
        DISKS.lock().unwrap().retain(|d| d.0 != drive);
    }
}

/// „Zkusit znovu“ in the message: the old version is not taken for one that is gone from the bin, and it can still go
/// back there.
#[test]
fn another_try_knows_the_version_that_waits_in_the_folder() {
    let (t, mut app, _) = one("beside-again", false);
    let p = long_form(&t.p(RIGHT, "a.txt"));
    let bin = crate::undo::BINNED.lock().unwrap().iter().find(|b| crate::undo::info_record(b).is_some_and(|r| long_form(&r.0) == p)).cloned().unwrap();
    stuck(&[("a.txt", &[false, false])], true);
    crate::undo::undo(&mut app);
    after(&t, &app, false, &[("a.txt", "nová verze")], &format!("Vrátit se nepodařilo: {A} („a.txt“: {IN_USE})"), [&[&["a.txt > koš", "+ a.txt"]], &[]]);
    assert!(ops::there(&bin) && crate::undo::info_record(&bin).is_some());
    stuck(&[("a.txt", &[false, true])], true);
    crate::undo::undo(&mut app);
    after(&t, &app, false, &[("a.txt", "stará")], &format!("Vráceno: {A}"), [&[], &[BACK]]);
    assert!(!ops::there(&bin) && crate::undo::info_record(&bin).is_none());
}

/// Rights (with the owner), attributes, times and named streams of a file.
fn all_of(p: &Path) -> [String; 4] {
    use std::os::windows::fs::MetadataExt;
    let out = crate::helper::quiet("powershell").args(["-NoProfile", "-Command", "(Get-Acl -LiteralPath $env:FM_P).Sddl"]).env("FM_P", p).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let m = std::fs::metadata(p).unwrap();
    let stream = std::fs::read_to_string(format!("{}:poznamka", p.display())).unwrap_or_else(|e| e.to_string());
    [String::from_utf8_lossy(&out.stdout).trim().into(), format!("{:x}", m.file_attributes()), format!("{} {}", m.creation_time(), m.last_write_time()), stream]
}

fn icacls(p: &Path, args: &[&str]) {
    assert!(crate::helper::quiet("icacls").arg(p).args(args).output().unwrap().status.success());
}

/// In a folder others have rights in: a file gets them back when it comes out of the bin, which has its own. Beside
/// what it inherits it may have rights of its own, or inherit nothing.
#[test]
fn an_exchanged_file_comes_back_with_all_it_had() {
    let t = Own::new("whole");
    icacls(&t.p(RIGHT, ""), &["/grant", "*S-1-5-32-546:(OI)(CI)(RX)"]);
    let names = ["a.txt", "b.txt", "c.txt"];
    for n in names {
        t.0.file(LEFT, n, "nová verze", 0.0);
        t.0.file(RIGHT, n, "stará", 50.0);
        std::fs::write(format!("{}:poznamka", t.p(RIGHT, n).display()), "stará poznámka").unwrap();
        t.0.touch(RIGHT, n, 50.0);
    }
    icacls(&t.p(RIGHT, "b.txt"), &["/grant", "*S-1-1-0:(R)"]);
    icacls(&t.p(RIGHT, "c.txt"), &["/inheritance:d"]);
    assert!(crate::helper::quiet("attrib").args(["+H", "+R"]).arg(t.p(RIGHT, "b.txt")).status().unwrap().success());
    let is = || names.map(|n| all_of(&t.p(RIGHT, n)));
    let old = is();
    let mut app = app();
    start(&app, t.roots(), LEFT, t.plan(LEFT));
    let new = is();
    crate::undo::undo(&mut app);
    assert_eq!(is(), old, "{}", said(&app));
    crate::undo::redo(&mut app);
    assert_eq!(is(), new, "{}", said(&app));
}

/// What came out of the bin has given its room back, for Windows too, which counts the notes.
#[test]
fn old_versions_that_leave_the_bin_make_room_for_the_new_ones() {
    let (t, mut app) = eight("room");
    let (root, notes) = (long_form(&t.0.0), Arc::new(Mutex::new(0)));
    let its = notes.clone();
    progress::hook_next(move |_| {
        // Eight of 6 bytes are there, and eight of 11 are to come.
        ops::bin_holds(48, 94);
        let bins = crate::undo::BINNED.lock().unwrap();
        *its.lock().unwrap() += bins.iter().filter(|b| !ops::there(b) && crate::undo::info_record(b).is_some_and(|r| long_form(&r.0).starts_with(&root))).count();
    });
    crate::undo::undo(&mut app);
    let is = t.all(RIGHT);
    assert!(is.len() == 8 && is.values().all(|v| v.0 == "stará"), "{is:?} {}", said(&app));
    assert_eq!(*notes.lock().unwrap(), 0);
}

/// An old version that comes back under the name another exchanged file had is not taken for one of that.
#[test]
fn a_version_under_the_name_of_another_file_is_still_its_own() {
    let t = Own::new("names");
    // The name Windows gives to a file whose own is taken.
    let (from, to) = (t.p(LEFT, r"zkouska\a.txt"), t.p(RIGHT, "a.txt"));
    t.0.file(LEFT, r"zkouska\a.txt", "x", 0.0);
    t.0.file(RIGHT, "a.txt", "x", 0.0);
    let r = ops::run_back(HWND::default(), ops::Kind::Move, vec![Item::onto(&from, &to)]);
    assert_eq!(r.made.len(), 1, "{} {:?}", r.cancelled, r.failed.iter().map(|f| (f.hr, &f.src)).collect::<Vec<_>>());
    let other = ops::name(&r.made[0]);
    std::fs::remove_file(&r.made[0]).unwrap();
    std::fs::remove_dir(t.p(LEFT, "zkouska")).unwrap();
    for name in ["a.txt", &other] {
        t.0.file(LEFT, name, "nová verze", 0.0);
        t.0.file(RIGHT, name, &format!("stará {name}"), 50.0);
    }
    let mut app = app();
    progress::hook_next(move |_| {
        let theirs = to.clone();
        BETWEEN.set(Some(Box::new(move || std::fs::write(theirs, "cizí").unwrap())));
    });
    start(&app, t.roots(), LEFT, t.plan(LEFT));
    crate::undo::undo(&mut app);
    let texts = |t: &Own| t.all(RIGHT).into_iter().map(|(n, v)| (n, v.0)).collect::<Vec<_>>();
    let had = texts(&t);
    assert!(had.len() == 3 && ["a.txt", &other].iter().all(|n| had.iter().any(|f| f.1 == format!("stará {n}"))), "{had:?} {}", said(&app));
    crate::undo::empty_bin_of(&long_form(&t.0.0));
    crate::undo::redo(&mut app);
    assert_eq!(texts(&t), had, "{}", said(&app));
}

/// The way forward: the old versions are back, and the new ones are gone from the bin.
#[test]
fn a_redo_after_the_bin_was_emptied_leaves_the_version_that_is_there() {
    let t = mixed("emptied2");
    let mut app = app();
    let was = t.all(RIGHT);
    start(&app, t.roots(), LEFT, t.plan(LEFT));
    crate::undo::undo(&mut app);
    assert_eq!(t.all(RIGHT), was, "{}", said(&app));
    crate::undo::empty_bin_of(&long_form(&t.0.0));
    crate::undo::redo(&mut app);
    assert_eq!(t.all(RIGHT), was, "{}", said(&app));
}

/// Ctrl+Y while a program has an old version open: no second file beside it.
#[test]
fn a_redo_that_cannot_take_an_old_version_away_leaves_the_new_one_in_the_bin() {
    let t = mixed("redo");
    let mut app = app();
    let was = t.all(RIGHT);
    start(&app, t.roots(), LEFT, t.plan(LEFT));
    let copied = t.all(RIGHT);
    crate::undo::undo(&mut app);
    let used = held(&t.p(RIGHT, "novy.txt"));
    crate::undo::redo(&mut app);
    drop(used);
    let mut half = copied.clone();
    half.insert("novy.txt".into(), was["novy.txt"].clone());
    assert_eq!(t.all(RIGHT), half, "{}", said(&app));
    crate::undo::redo(&mut app);
    assert_eq!(t.all(RIGHT), copied, "{}", said(&app));
}

/// A file on the shelf is there with its new version, and once.
#[test]
fn an_exchanged_file_stays_on_the_shelf() {
    let t = mixed("shelf");
    let mut app = app();
    let p = long_form(&t.p(RIGHT, "novy.txt"));
    crate::shelf::add(&mut app, vec![p.clone()], 1);
    start(&app, t.roots(), LEFT, t.plan(LEFT));
    assert_eq!(crate::shelf::paths(), [p.clone()]);
    for _ in 0..2 {
        crate::undo::undo(&mut app);
        assert_eq!(crate::shelf::paths(), [p.clone()]);
        crate::undo::redo(&mut app);
        assert_eq!(crate::shelf::paths(), [p.clone()]);
    }
}

/// Windows keeps a saved page and the folder of its pictures together, whatever is done with one of them.
/// Here each is compared by itself.
#[test]
fn a_saved_page_does_not_take_its_folder_along() {
    let t = Own::new("page");
    for name in ["stránka", "page"] {
        let dir = if name == "page" { "page_files" } else { "stránka_soubory" };
        t.0.file(LEFT, &format!("{name}.htm"), "nová verze", 0.0);
        t.0.file(RIGHT, &format!("{name}.htm"), "stará", 50.0);
        t.0.file(LEFT, &format!(r"{dir}\obr.txt"), "starší vlevo", 90.0);
        t.0.file(RIGHT, &format!(r"{dir}\obr.txt"), "novější vpravo", 0.0);
        t.0.file(RIGHT, &format!(r"{dir}\jen vpravo.txt"), "zůstane", 0.0);
    }
    // A page that is missing there, whose folder is not.
    t.0.file(LEFT, "web.htm", "jen vlevo", 0.0);
    t.0.file(LEFT, r"web_soubory\obr.txt", "starší vlevo", 90.0);
    t.0.file(RIGHT, r"web_soubory\obr.txt", "novější vpravo", 0.0);
    let was = t.all(RIGHT);
    let mut app = app();
    start(&app, t.roots(), LEFT, t.plan(LEFT));
    let mut want = was.clone();
    let left = t.all(LEFT);
    ["stránka.htm", "page.htm", "web.htm"].iter().for_each(|n| drop(want.insert(n.to_string(), left[*n].clone())));
    assert_eq!(t.all(RIGHT), want, "{}", said(&app));
    crate::undo::undo(&mut app);
    assert_eq!(t.all(RIGHT), was, "{}", said(&app));
    crate::undo::redo(&mut app);
    assert_eq!(t.all(RIGHT), want, "{}", said(&app));
}

/// A place with no bin at all: this computer over the network, by its own name.
#[test]
fn on_a_server_old_versions_go_for_good_only_after_a_yes() {
    let t = mixed("server");
    let local = t.0.root(RIGHT).to_string_lossy().into_owned();
    let far = PathBuf::from(format!(r"\\localhost\{}${}", &local[..1], &local[2..]));
    if std::fs::metadata(&far).is_err() {
        return eprintln!("this computer has no share of its disk");
    }
    let was = t.all(RIGHT);
    let roots = [t.0.root(LEFT), far];
    let (r, o) = run(HWND::default(), &roots, LEFT, &t.plan(LEFT));
    t.safe(&was, &r, &[]);
    assert_eq!((o.copied, o.kept, r.nuked.len(), r.failed.len()), (4, 3, 0, 0), "{r:?}");
    let asked = std::rc::Rc::new(std::cell::Cell::new(false));
    let its = asked.clone();
    ops::next_answer(move || its.set(true));
    let w = Walk::new(roots.clone());
    w.run(|| {});
    let (r, o) = run(HWND::default(), &roots, LEFT, &w.found().plan(LEFT));
    assert!(asked.get());
    assert_eq!((o.copied, o.kept, r.nuked.len(), r.facts.len()), (3, 0, 3, 0), "{r:?}");
    assert!(t.plan(LEFT).is_empty() && t.all(RIGHT).keys().all(|k| !k.contains("~fm-")));
}

/// The target is there no longer: a drive pulled out while the copy runs, before the old versions go into
/// the bin, and before the new ones take their names. (A junction stands for the drive, then a file: the
/// engine would make a folder again.)
#[test]
fn a_target_that_vanishes_on_the_way_loses_no_version() {
    for when in 0..3 {
        let t = mixed(&format!("vanish{when}"));
        let (was, plan, disk) = ([t.all(LEFT), t.all(RIGHT)], t.plan(LEFT), t.0.0.join("disk"));
        let made = crate::helper::quiet("cmd").args(["/c", "mklink", "/J"]).arg(&disk).arg(t.0.root(RIGHT)).output().unwrap();
        assert!(made.status.success());
        let roots = [t.0.root(LEFT), disk.clone()];
        let it = disk.clone();
        let pull = move || std::fs::remove_dir(&it).and_then(|_| std::fs::write(&it, "")).unwrap();
        let mid = pull.clone();
        let cancel = move |done, _| {
            if when == 0 && done > 0 && disk.is_dir() {
                mid();
            }
            false
        };
        let (_, r) = progress::tests::as_operation(cancel, move |h| {
            match when {
                1 => BEFORE.set(Some(Box::new(pull))),
                2 => BETWEEN.set(Some(Box::new(pull))),
                _ => {}
            }
            run(h, &roots, LEFT, &plan).0
        });
        eprintln!("{when}: failed {} facts {}", r.failed.len(), r.facts.len());
        assert!(t.0.0.join("disk").is_file() && r.replaced.is_empty() && r.nuked.is_empty(), "{when} {r:?}");
        let is = t.all(RIGHT);
        let bins: Vec<(String, String)> = r.facts.iter().filter_map(|f| if let Fact::Recycled(p, b) = f { Some((ops::name(p), std::fs::read_to_string(b).unwrap())) } else { None }).collect();
        assert_eq!(bins.len(), if when == 2 { 3 } else { 0 }, "{r:?}");
        for (name, old) in &was[1] {
            if is.get(name) != Some(old) {
                let (dir, own) = name.rsplit_once('\\').map_or((String::new(), name.as_str()), |(d, n)| (format!("{d}\\"), n));
                assert!(bins.contains(&(own.to_string(), old.0.clone())), "{when} {name} {r:?}");
                assert_eq!(is[&format!("{dir}~fm-{own}")].0, "nová verze", "{when} {name}");
            }
        }
        assert_eq!(t.all(LEFT), was[0]);
    }
}
