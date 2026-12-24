//! The shelf with real files: what undo, redo and the Bin do, and what each command may touch.
use super::tests::Bench;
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
    shelf::follow(None, &r, &[], None);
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
    let mut add = |app: &mut App, v: &[PathBuf]| {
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
