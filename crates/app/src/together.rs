//! Tests of what meets in one window: two panes, running operations, what takes up space.
use crate::app::{App, Loc};
use crate::panes::{self, tests::real};
use crate::shell::nothing_after;
use std::path::{Path, PathBuf};

fn over(dir: &Path) -> Loc {
    Loc::Usage { dir: dir.to_path_buf(), files: false }
}

/// Name and size of each row of pane `k`.
fn rows(app: &App, k: usize) -> Vec<(String, u64)> {
    app.tabs[k].entries.iter().map(|e| (e.name.clone(), e.size)).collect()
}

fn is(v: &[(&str, u64)]) -> Vec<(String, u64)> {
    v.iter().map(|x| (x.0.to_string(), x.1)).collect()
}

fn pick(app: &mut App, name: &str) {
    let i = app.tab().entries.iter().position(|e| e.name == name).unwrap_or_else(|| panic!("no {name}"));
    app.tab_mut().sel.select_only(i);
}

/// Two panes: folder `a` (3 files of 1 byte) on the left, in use, and an overview of what `a` and
/// `b` (5 files) are in on the right. The index has no part in it.
fn beside_an_overview(tag: &str) -> (App, PathBuf) {
    let (mut app, d) = real(tag);
    panes::open(&mut app, over(&d));
    assert_eq!((app.cur, rows(&app, 1)), (0, is(&[("b", 5), ("a", 3)])));
    (app, d)
}

/// What the hub does for every window when an operation ends; tests have none.
fn ended(app: &mut App) {
    crate::search::after_operation(app);
}

/// An operation in one pane, deeper than the other one's overview shows.
#[test]
fn an_overview_follows_what_the_other_pane_does() {
    let (mut app, d) = beside_an_overview("follow");
    std::fs::create_dir(d.join("venku")).unwrap();
    std::fs::write(d.join("venku").join("velký.bin"), vec![b'x'; 1000]).unwrap();
    crate::shell::transfer(app.hwnd, vec![d.join("venku").join("velký.bin")], d.join("a"), false, nothing_after());
    ended(&mut app);
    assert_eq!(rows(&app, 1)[..1], is(&[("a", 1003)]));
    std::fs::remove_dir_all(&d).unwrap();
}

/// An overview as the source of „Kopírovat do druhého panelu“, and what it never does.
#[test]
fn an_overview_gives_its_rows_to_the_other_pane() {
    let (mut app, d) = beside_an_overview("across");
    // Not a target.
    pick(&mut app, "a0.txt");
    assert_eq!(panes::across(&app, false), Err("V druhém panelu není složka, do které by šlo kopírovat."));
    panes::activate(&mut app);
    pick(&mut app, "b");
    assert_eq!(panes::across(&app, false), Ok((vec![d.join("b")], d.join("a"))));
    // The folder the overview is of.
    pick(&mut app, "b");
    app.tabs[0].loc = Loc::Folder(d.clone());
    assert_eq!(panes::across(&app, false), Err("Oba panely ukazují stejnou složku."));
    // The row of the bin is nothing one could copy; with others it is left out.
    crate::usage::demo(&mut app, "folders");
    pick(&mut app, "$Recycle.Bin");
    assert_eq!(panes::across(&app, true), Err("Tyto položky nejsou soubory na disku."));
    app.tab_mut().sel.select_all();
    let files = panes::across(&app, true).unwrap().0;
    assert!(files.len() == app.tab().entries.len() - 1 && !files.contains(&PathBuf::from(r"C:\$Recycle.Bin")));
    std::fs::remove_dir_all(&d).unwrap();
}
