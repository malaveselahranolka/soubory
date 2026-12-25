//! The shelf with real files: what undo, redo and the Bin do, and what each command may touch.
use super::tests::Bench;
use super::ops::Fact;
use super::*;
use crate::app::{App, Loc};
use crate::shelf;

fn names() -> Vec<String> {
    shelf::paths().iter().map(|p| ops::name(p)).collect()
}

fn shelve(b: &mut Bench, files: &[&str]) {
    let paths: Vec<PathBuf> = files.iter().map(|f| b.p(f)).collect();
    shelf::add(&mut b.app, paths, files.len());
}

/// „Polička“ in the tab, with these rows selected.
fn shown(b: &mut Bench, pick: &[&str]) {
    b.app.go(Loc::Shelf);
    b.select(pick);
}

#[test]
fn what_goes_to_the_bin_leaves_the_shelf_until_it_is_back() {
    let mut b = Bench::new("shelf-bin");
    b.w("a/1.txt", "one");
    b.w("a/S/in.txt", "in");
    b.w("a/2.txt", "two");
    shelve(&mut b, &["a/1.txt", "a/S/in.txt", "a/2.txt"]);
    let before = b.tree();
    b.app.go(Loc::Folder(b.p("a")));
    b.select(&["S", "1.txt"]);
    delete(&mut b.app, false);
    assert_eq!((names(), b.tree()), (vec!["2.txt".into()], vec!["a/".to_string(), "a/2.txt=two".into()]));
    for _ in 0..2 {
        b.undo();
        assert_eq!((names(), b.tree()), (vec!["1.txt".into(), "in.txt".into(), "2.txt".into()], before.clone()));
        b.redo();
        assert_eq!(names(), ["2.txt"]);
    }
    // Its name was taken meanwhile: the file is back under another one, and so is the row.
    b.w("a/1.txt", "other");
    b.undo();
    let paths = shelf::paths();
    assert_eq!(paths.iter().map(|p| std::fs::read_to_string(p).unwrap()).collect::<Vec<_>>(), ["one", "in", "two"], "{paths:?}");
}

/// Windows' own „Obnovit“ in the Bin.
#[test]
fn restoring_from_the_bin_puts_it_back_on_the_shelf() {
    let mut b = Bench::new("shelf-restore");
    let p = b.w("a/1.txt", "one");
    shelve(&mut b, &["a/1.txt"]);
    let r = ops::silent(Kind::Recycle, &[Item::new(&p)], 0);
    let Some(ops::Fact::Recycled(_, bin)) = r.facts.first().cloned() else { panic!("{r:?}") };
    shelf::follow(None, 1, None, &r);
    assert_eq!(shelf::count(), 0);
    crate::undo::out_of_bin(&[bin.clone()], None, || {
        std::fs::rename(&bin, &p).unwrap();
    });
    assert_eq!(shelf::paths(), [p]);
}

/// What fm renames and moves by its other commands is followed, there and back.
#[test]
fn a_rename_is_followed() {
    let mut b = Bench::new("shelf-rename");
    b.w("a/1.txt", "one");
    b.w("a/S/in.txt", "in");
    shelve(&mut b, &["a/1.txt", "a/S/in.txt"]);
    let (one, s) = (b.p("a/1.txt"), b.p("a/S"));
    rename(&mut b.app, &one, "jedna.txt", |_, _, _, r| r.unwrap());
    rename(&mut b.app, &s, "Složka", |_, _, _, r| r.unwrap());
    assert_eq!(shelf::paths(), [b.p("a/jedna.txt"), b.p("a/Složka/in.txt")]);
    b.undo();
    b.undo();
    assert_eq!(shelf::paths(), [b.p("a/1.txt"), b.p("a/S/in.txt")]);
    b.redo();
    assert_eq!(names(), ["jedna.txt", "in.txt"]);
}

/// In „Polička“ the keys touch no file; „Přesunout do koše“ does.
#[test]
fn only_the_row_for_the_bin_deletes_files() {
    let mut b = Bench::new("shelf-delete");
    b.w("a/1.txt", "one");
    b.w("a/2.txt", "two");
    b.w("a/3.txt", "three");
    shelve(&mut b, &["a/1.txt", "a/2.txt", "a/3.txt"]);
    let before = b.tree();
    shown(&mut b, &["1.txt"]);
    delete(&mut b.app, true);
    assert!(b.note().starts_with("Klávesy Shift+Delete tu nic neodstraňují."));
    assert_eq!(shelf::count(), 3);
    b.app.tab_mut().sel.select_only(0);
    delete(&mut b.app, false);
    assert_eq!((names(), b.tree()), (vec!["2.txt".into(), "3.txt".into()], before));
    // The list is the shelf's, and the keyboard goes on from the row that took the place.
    let t = b.app.tab();
    assert_eq!((t.entries.len(), t.focused_name().as_deref()), (2, Some("2.txt")));
    assert_eq!(crate::undo::next(true), None);
    b.app.prefs.ask_delete = false;
    b.select(&["2.txt"]);
    shelf::recycle_selection(&mut b.app);
    assert_eq!((names(), b.p("a/2.txt").exists()), (vec!["3.txt".into()], false));
    b.undo();
    assert_eq!((names(), b.p("a/2.txt").exists()), (vec!["2.txt".into(), "3.txt".into()], true));
}

#[test]
fn what_the_shelf_takes_and_says() {
    let mut b = Bench::new("shelf-add");
    for i in 1..=5 {
        b.w(&format!("a/{i}.txt"), "x");
    }
    std::fs::create_dir_all(b.p("a/S")).unwrap();
    let add = |app: &mut App, v: &[PathBuf]| {
        shelf::add(app, v.to_vec(), v.len());
        app.status_note.take().map(|n| (n.text, n.bad)).unwrap()
    };
    let p = |s: &str| b.root.join("a").join(s);
    assert_eq!(add(&mut b.app, &[p("1.txt")]), ("Na poličce je 1 položka.".into(), false));
    assert_eq!(add(&mut b.app, &[p("1.TXT")]), ("Na poličce už je.".into(), false));
    assert_eq!(add(&mut b.app, &[p("2.txt"), p("S")]), ("Na poličce jsou 3 položky.".into(), false));
    assert_eq!(add(&mut b.app, &[p("2.txt"), p("S")]), ("Na poličce už jsou.".into(), false));
    let bin = PathBuf::from(r"C:\$Recycle.Bin\S-1-5\$R1.txt");
    let bad = [PathBuf::from(r"C:\"), PathBuf::from(r"\\nas\data"), bin.clone(), PathBuf::from("neco")];
    assert_eq!(add(&mut b.app, &bad), ("Na poličku lze dát jen soubory a složky na disku.".into(), true));
    assert_eq!(add(&mut b.app, &[p("3.txt"), p("4.txt"), bin]), ("Odloženy 2 položky, 1 na poličku dát nelze.".into(), false));
    assert_eq!(shelf::count(), 5);
    // The command takes the selection as it is and leaves it; a picker has no shelf.
    b.app.go(Loc::Folder(b.p("a")));
    b.select(&["5.txt", "1.txt"]);
    shelf::add_selection(&mut b.app);
    assert_eq!((shelf::count(), b.app.tab().sel.count(), b.note()), (6, 2, "Na poličce je 6 položek.".into()));
    b.app.pick = Some(crate::pick::Picker::offline(Default::default()));
    b.select(&["2.txt"]);
    shelf::add_selection(&mut b.app);
    assert_eq!((shelf::takes_selection(&b.app), b.note()), (false, String::new()));
}

/// The bin of an old disk in its backup is a folder like any other: what is in it can be put aside,
/// and what is moved there stays on the shelf.
#[test]
fn a_copy_of_a_bin_is_no_bin_for_the_shelf() {
    let mut b = Bench::new("shelf-oldbin");
    const OLD: &str = "záloha/$RECYCLE.BIN/S-1-5-21-1";
    let one = format!("{OLD}/1.txt");
    b.w(&one, "one");
    b.w("a/2.txt", "two");
    b.w("a/3.txt", "three");
    shelve(&mut b, &[&one, "a/2.txt", "a/3.txt"]);
    assert_eq!(names(), ["1.txt", "2.txt", "3.txt"], "{}", b.note());
    let moved = |b: &Bench, from: &str, to: &str| Report { facts: vec![Fact::Moved(b.p(from), b.p(to))], ..Default::default() };
    let (from, to) = (b.p("a/2.txt"), b.p(OLD));
    transfer(HWND::default(), vec![from], to, true, nothing_after());
    assert_eq!(shelf::paths(), [b.p(&one), b.p(OLD).join("2.txt"), b.p("a/3.txt")]);
    // One that left with a move from the shelf comes back with an undo or from the Bin, not on its
    // way out of a folder that only looks like it.
    let old = format!("{OLD}/3.txt");
    shelf::at_work(vec![b.p("a/3.txt")], true)(None, &Report::default());
    for (op, (from, to)) in [("a/3.txt", "c/3.txt"), ("c/3.txt", &old), (&old, "a/3.txt")].into_iter().enumerate() {
        shelf::follow(None, op as u64 + 1, None, &moved(&b, from, to));
    }
    assert_eq!(names(), ["1.txt", "2.txt"]);
}

/// Nobody waits for a disk that does not answer: what the path calls a bin counts as one then.
#[test]
fn a_bin_on_a_silent_disk_is_the_bin() {
    let mut b = Bench::new("shelf-silent");
    let p = PathBuf::from(r"K:\záloha\$RECYCLE.BIN\1.txt");
    shelve(&mut b, &["a.txt"]);
    fsys::pretend_dead(r"K:\");
    // A drag over the window asks no disk.
    assert!(shelf::takes(&[p.clone()]) && !shelf::takes(&[PathBuf::from(r"K:\$RECYCLE.BIN\1.txt")]));
    b.note();
    shelf::add(&mut b.app, vec![p.clone()], 1);
    assert_eq!((names(), b.note()), (vec!["a.txt".to_string()], "Na poličku lze dát jen soubory a složky na disku.".into()));
    shelf::follow(None, 1, None, &Report { facts: vec![Fact::Moved(b.p("a.txt"), p)], ..Default::default() });
    assert_eq!(shelf::count(), 0);
}

/// What is gone or on a drive that is away stays as a row that says so, and comes back by itself.
#[test]
fn a_missing_item_stays_and_comes_back() {
    let mut b = Bench::new("shelf-missing");
    let p = b.w("a/1.txt", "one");
    let away = PathBuf::from(r"Q:\pryč\2.txt");
    shelf::add(&mut b.app, vec![p.clone(), away.clone()], 2);
    b.app.go(Loc::Shelf);
    let rows = |app: &App| app.tab().entries.iter().map(|e| (e.name.clone(), e.missing(), fsys::kind_name(e) == "Nenalezeno", crate::columns::text(e, crate::layout::Col::Size))).collect::<Vec<_>>();
    assert_eq!(rows(&b.app), [("1.txt".into(), false, false, fsys::format_size(3)), ("2.txt".into(), true, true, "—".into())]);
    std::fs::rename(&p, b.p("a/x")).unwrap();
    b.app.reload(None);
    assert_eq!(rows(&b.app)[0].1, true);
    assert_eq!(shelf::paths(), [p.clone(), away]);
    std::fs::rename(b.p("a/x"), &p).unwrap();
    b.app.reload(None);
    assert_eq!(rows(&b.app)[0].1, false);
}

/// „Přesunout sem“ or „Kopírovat sem“ with this folder open.
fn put(b: &mut Bench, dir: &str, moving: bool) -> String {
    std::fs::create_dir_all(b.p(dir)).unwrap();
    b.app.go(Loc::Folder(b.p(dir)));
    b.app.reload(None);
    shelf::put_here(&mut b.app, moving);
    b.app.reload(None);
    b.note()
}

/// Two files and two folders of the same names from two folders: all of them arrive, nothing asks,
/// and the shelf agrees with the disk after each undo and redo.
#[test]
fn a_move_from_the_shelf_and_back_again_and_again() {
    let mut b = Bench::new("shelf-move");
    for f in ["a/1.txt", "b/1.txt", "a/S/in.txt", "b/S/in.txt", "a/T/x.txt"] {
        b.w(f, &format!("z {f}"));
    }
    std::fs::create_dir_all(b.p("cíl")).unwrap();
    // One of them lies in a folder that goes too.
    shelve(&mut b, &["b/1.txt", "a/S", "a/1.txt", "b/S", "a/T/x.txt", "a/T"]);
    let (before, all) = (b.tree(), shelf::paths());
    put(&mut b, "cíl", true);
    let moved = b.tree();
    assert_eq!(moved, ["a/", "b/", "cíl/", "cíl/1 (2).txt=z a/1.txt", "cíl/1.txt=z b/1.txt", "cíl/S (2)/", "cíl/S (2)/in.txt=z b/S/in.txt", "cíl/S/", "cíl/S/in.txt=z a/S/in.txt", "cíl/T/", "cíl/T/x.txt=z a/T/x.txt"]);
    assert_eq!((shelf::count(), shelf::running()), (0, false));
    for _ in 0..3 {
        b.undo();
        assert_eq!((b.tree(), shelf::paths()), (before.clone(), all.clone()));
        b.redo();
        assert_eq!((b.tree(), shelf::count()), (moved.clone(), 0));
    }
    // Put on the shelf again where it is now: an undo of the move takes the file, and the shelf
    // follows it home, without a second row for it.
    shelve(&mut b, &["cíl/1.txt"]);
    b.undo();
    assert_eq!((b.tree(), shelf::count()), (before, all.len()));
    assert!(shelf::paths().iter().all(|p| p.exists()));
}

/// Copies leave the shelf as it is; so do their undo and redo.
#[test]
fn a_copy_from_the_shelf_keeps_everything_on_it() {
    let mut b = Bench::new("shelf-copy");
    b.w("a/1.txt", "a");
    b.w("b/1.txt", "b");
    b.w("cíl/2.txt", "c");
    b.w("a/S/in.txt", "in");
    // The folder and what is in it both go: the user asked for both.
    shelve(&mut b, &["a/1.txt", "b/1.txt", "cíl/2.txt", "a/S", "a/S/in.txt"]);
    let (before, all) = (b.tree(), shelf::paths());
    put(&mut b, "cíl", false);
    let copied = b.tree();
    let made: Vec<_> = copied.iter().filter(|l| !before.contains(l)).cloned().collect();
    assert_eq!(made, ["cíl/1 (2).txt=b", "cíl/1.txt=a", "cíl/2 - kopie.txt=c", "cíl/S/", "cíl/S/in.txt=in", "cíl/in.txt=in"]);
    assert_eq!(shelf::paths(), all);
    b.undo();
    assert_eq!((b.tree(), shelf::paths()), (before, all.clone()));
    b.redo();
    assert_eq!((b.tree(), shelf::paths()), (copied, all));
}

/// Cancelled in the middle, or failed: what was not moved is still on the shelf, and nothing else.
#[test]
fn what_was_not_moved_stays_on_the_shelf() {
    let mut b = Bench::new("shelf-cancel");
    let files: Vec<String> = (0..30).map(|i| format!("a/{i:02}.txt")).collect();
    files.iter().for_each(|f| {
        b.w(f, f);
    });
    shelve(&mut b, &files.iter().map(|f| f.as_str()).collect::<Vec<_>>());
    crate::progress::tests::cancel_next(|done, _| done >= 5);
    put(&mut b, "cíl", true);
    let there = |b: &Bench, d: &str| std::fs::read_dir(b.p(d)).unwrap().count();
    let left = there(&b, "a");
    assert!((1..30).contains(&left), "{left}");
    assert_eq!((shelf::count(), there(&b, "cíl")), (left, 30 - left));
    assert!(shelf::paths().iter().all(|p| p.parent() == Some(&b.p("a")) && p.exists()));
    b.undo();
    assert_eq!((shelf::paths(), there(&b, "a")), (files.iter().map(|f| b.p(f)).collect::<Vec<_>>(), 30));
    // One that is not there fails and stays; the others go.
    std::fs::remove_file(b.p("a/03.txt")).unwrap();
    put(&mut b, "cíl2", true);
    assert_eq!((names(), there(&b, "cíl2")), (vec!["03.txt".into()], 29));
}

#[test]
fn where_the_shelf_goes_and_where_not() {
    let mut b = Bench::new("shelf-here");
    assert!(put(&mut b, "a", false).starts_with("Polička je prázdná."));
    b.w("a/1.txt", "1");
    b.w("a/2.txt", "2");
    b.w("b/3.txt", "3");
    shelve(&mut b, &["a/1.txt", "a/2.txt"]);
    let before = b.tree();
    assert_eq!(put(&mut b, "a", true), "Položky z poličky už v této složce jsou.");
    b.app.go(Loc::Shelf);
    for moving in [false, true] {
        shelf::put_here(&mut b.app, moving);
        assert_eq!(b.note(), "Nejdřív otevřete složku, kam se to má dát.");
    }
    assert_eq!((b.tree(), shelf::count(), crate::undo::next(true)), (before, 2, None));
    // Only what lies elsewhere has a way to go; what is here already stays on the shelf.
    shelve(&mut b, &["b/3.txt"]);
    put(&mut b, "a", true);
    assert_eq!((names(), b.p("a/3.txt").exists()), (vec!["1.txt".into(), "2.txt".into()], true));
    // The bar's menu says the same as its buttons.
    b.app.go(Loc::Shelf);
    shelf_menu(&mut b.app, POINT::default());
    let menu = menudev::log();
    let rows: Vec<_> = menu.lines().map(|l| (l.split(" [").next().unwrap(), l.contains("šedá"))).collect();
    assert_eq!(rows, [("Kopírovat sem | Ctrl+Shift+V", true), ("Přesunout sem", true), ("---", false), ("Zobrazit poličku", false), ("Vyprázdnit poličku", false)]);
}

/// A folder moved to another disk while somebody has a file in it open, which follows on the second try: the
/// row goes with it, like the one of a thing in it, and Ctrl+Z and Ctrl+Y do the same.
#[test]
fn a_folder_that_goes_on_the_second_try_takes_its_row_along() {
    let mut b = Bench::new("shelf-second");
    b.w("a/S/1.txt", "one");
    let held = b.w("a/S/in/2.txt", "two");
    std::fs::create_dir_all(b.p("cíl")).unwrap();
    let before = b.tree();
    let far = ops::tests::Subst::new(&b.p("cíl"));
    let home = vec![b.p("a/S"), b.p("a/S/in/2.txt"), b.p("a/S/in")];
    shelf::add(&mut b.app, home.clone(), 3);
    ops::tests::again_after(ops::tests::held_open(&held));
    let r = ops::run(HWND::default(), Kind::Move, vec![ops::Item::into(b.p("a/S"), &far.0)]);
    crate::undo::record("přesun „S“".into(), r);
    let there = ["S", r"S\in\2.txt", r"S\in"].map(|n| far.0.join(n)).to_vec();
    let after = b.tree();
    assert_eq!(after, ["a/", "cíl/", "cíl/S/", "cíl/S/1.txt=one", "cíl/S/in/", "cíl/S/in/2.txt=two"]);
    for _ in 0..2 {
        assert_eq!((shelf::paths(), b.tree()), (there.clone(), after.clone()));
        assert_eq!(b.undo(), "Vráceno: přesun „S“");
        assert_eq!((shelf::paths(), b.tree()), (home.clone(), before.clone()));
        assert_eq!(b.redo(), "Opakováno: přesun „S“");
    }
}

/// The file of the shelf's is gone when another one takes its place. That one is nobody's: the undo
/// that takes it back leaves the row where it is, as not there.
#[test]
fn another_file_in_its_place_does_not_take_the_row_along() {
    let mut b = Bench::new("shelf-replaced");
    let mine = b.w("a/1.txt", "moje");
    b.w("x/1.txt", "cizí");
    shelve(&mut b, &["a/1.txt"]);
    transfer(HWND::default(), vec![b.p("x/1.txt")], b.p("a"), true, nothing_after());
    assert_eq!(std::fs::read_to_string(&mine).unwrap(), "cizí");
    for _ in 0..2 {
        b.undo();
        assert_eq!((shelf::paths(), mine.exists(), b.p("x/1.txt").exists()), (vec![mine.clone()], false, true));
        b.redo();
        assert_eq!((shelf::paths(), mine.exists()), (vec![mine.clone()], true));
    }
    // What the new file goes through later the row goes through with it, and that taken back too.
    rename(&mut b.app, &mine, "2.txt", |_, _, _, r| r.unwrap());
    assert_eq!(names(), ["2.txt"]);
    b.undo();
    assert_eq!(names(), ["1.txt"]);
    b.undo();
    assert_eq!((shelf::paths(), b.p("x/1.txt").exists()), (vec![mine.clone()], true));
    // Put there again it is that file.
    b.redo();
    shelve(&mut b, &["a/1.txt"]);
    b.undo();
    assert_eq!(shelf::paths(), [b.p("x/1.txt")]);
}

/// The same when its file was gone before: nothing is replaced then. Also inside a folder.
#[test]
fn another_file_where_none_was_any_more_does_not_take_the_row_along() {
    let mut b = Bench::new("shelf-empty");
    let mine = vec![b.w("a/1.txt", "moje"), b.w("a/S/in.txt", "moje")];
    b.w("x/1.txt", "cizí");
    b.w("x/S/in.txt", "cizí");
    shelve(&mut b, &["a/1.txt", "a/S/in.txt"]);
    std::fs::remove_file(&mine[0]).unwrap();
    std::fs::remove_dir_all(b.p("a/S")).unwrap();
    let before = b.tree();
    transfer(HWND::default(), vec![b.p("x/1.txt"), b.p("x/S")], b.p("a"), true, nothing_after());
    for _ in 0..2 {
        assert_eq!((shelf::paths(), mine.iter().all(|p| p.exists())), (mine.clone(), true));
        b.undo();
        assert_eq!((shelf::paths(), b.tree()), (mine.clone(), before.clone()));
        b.redo();
    }
}

/// Both are on the shelf, and one goes over the other.
#[test]
fn one_of_the_shelf_replaces_another_one() {
    let mut b = Bench::new("shelf-over");
    b.w("a/1.txt", "one");
    b.w("t/1.txt", "old");
    shelve(&mut b, &["t/1.txt", "a/1.txt"]);
    transfer(HWND::default(), vec![b.p("a/1.txt")], b.p("t"), true, nothing_after());
    // The row that is left is the one whose file it is; the other one comes back as not there.
    let after = (vec![b.p("t/1.txt")], vec!["a/".to_string(), "t/".into(), "t/1.txt=one".into()]);
    assert_eq!((shelf::paths(), b.tree()), after);
    for _ in 0..2 {
        b.undo();
        assert_eq!((shelf::paths(), b.p("t/1.txt").exists()), (vec![b.p("t/1.txt"), b.p("a/1.txt")], false));
        b.redo();
        assert_eq!((shelf::paths(), b.tree()), after);
    }
}

/// The one that goes over the other was replaced itself before, where it lay then.
#[test]
fn one_of_the_shelf_that_was_replaced_replaces_another_one() {
    for rows in [["t/1.txt", "x/1.txt"], ["x/1.txt", "t/1.txt"]] {
        let mut b = Bench::new("shelf-over-twice");
        for (f, text) in [("t/1.txt", "t"), ("x/1.txt", "x"), ("n/1.txt", "newer")] {
            b.w(f, text);
        }
        shelve(&mut b, &rows);
        transfer(HWND::default(), vec![b.p("n/1.txt")], b.p("x"), false, nothing_after());
        transfer(HWND::default(), vec![b.p("x/1.txt")], b.p("t"), true, nothing_after());
        for _ in 0..2 {
            assert_eq!((shelf::paths(), b.p("x/1.txt").exists()), (vec![b.p("t/1.txt")], false), "{rows:?}");
            b.undo();
            assert_eq!((shelf::paths(), b.p("x/1.txt").exists()), (rows.map(|r| b.p(r)).to_vec(), true), "{rows:?}");
            b.redo();
        }
        shelf::empty(&mut b.app);
    }
}

/// A folder may be opened by its short name (`SLOKA-~1`); the engine reports long ones.
#[test]
fn a_short_name_is_the_same_file() {
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    let mut b = Bench::new("shelf-short");
    let p = b.w("dlouhé jméno složky/dlouhé jméno souboru.txt", "x");
    let mut buf = [0u16; 1024];
    let n = unsafe { GetShortPathNameW(PCWSTR(fsys::wide_os(&p).as_ptr()), Some(&mut buf)) } as usize;
    let short = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
    if ops::same(&short, &p) {
        return; // This disk makes none.
    }
    // The folder it is opened in has its real name too.
    assert_eq!(crate::target::existing(&short.to_string_lossy(), &b.root), Some(p.clone()));
    std::fs::create_dir(b.p("cil")).unwrap();
    shelf::add(&mut b.app, vec![short.clone()], 1);
    shelf::add(&mut b.app, vec![p.clone()], 1);
    assert_eq!(shelf::paths(), [p]);
    put(&mut b, "cil", true);
    assert_eq!((shelf::count(), b.p("cil/dlouhé jméno souboru.txt").exists()), (0, true));
}

/// What lies in a folder that goes into the Bin too goes there with it.
#[test]
fn a_folder_and_a_file_in_it_go_into_the_bin_together() {
    let mut b = Bench::new("shelf-nested");
    b.w("a/S/in.txt", "in");
    b.w("a/S/dalsi.txt", "dalsi");
    let before = b.tree();
    shelve(&mut b, &["a/S/in.txt", "a/S"]);
    let r = std::sync::Arc::new(std::sync::Mutex::new(Report::default()));
    let its = r.clone();
    discard(HWND::default(), shelf::paths(), false, Box::new(move |_, r| *its.lock().unwrap() = r.clone()));
    let r = r.lock().unwrap().clone();
    assert!(r.facts.len() == 1 && r.failed.is_empty() && !r.unsure && !r.cancelled, "{r:?}");
    assert_eq!((shelf::count(), b.tree()), (0, vec!["a/".to_string()]));
    assert!(b.undo().starts_with("Vráceno: "));
    assert_eq!((names(), b.tree()), (vec!["in.txt".into(), "S".into()], before));
}

/// A row was not found only because its drive said nothing then. Once it answers, the lists on screen
/// ask again, the one beside before it is painted, and a hidden one when it is shown.
#[test]
fn a_drive_that_answers_gives_the_shelf_its_rows() {
    let mut b = Bench::new("shelf-late");
    b.w("a/1.txt", "one");
    shelve(&mut b, &["a/1.txt"]);
    let silent = |app: &mut App| {
        let e = &mut app.tab_mut().entries[0];
        (e.attrs, e.sized) = (0, true);
        assert!(e.missing());
    };
    b.app.go(Loc::Shelf);
    silent(&mut b.app);
    crate::app::paths_answered(&mut b.app);
    assert!(!b.app.tab().entries[0].missing());
    // The folder is in use, the shelf beside it.
    let dir = b.p("a");
    b.app.go(Loc::Folder(dir.clone()));
    crate::panes::open(&mut b.app, Loc::Shelf);
    crate::panes::beside(&mut b.app, |a| a.reload(None)).unwrap();
    crate::panes::beside(&mut b.app, silent);
    crate::app::paths_answered(&mut b.app);
    crate::panes::catch_up(&mut b.app);
    assert_eq!((crate::panes::beside(&mut b.app, |a| (a.tab().loc == Loc::Shelf, a.tab().entries[0].missing())), b.app.tab().dir()), (Some((true, false)), dir));
}
