use super::ops::Fact;
use super::*;
use crate::app::App;

/// What was copied is selected in the pane with its folder, although the other one lists first.
#[test]
fn what_was_made_is_selected_in_its_own_pane() {
    let (mut app, d) = crate::panes::tests::real("made");
    let (a, b) = (d.join("a"), d.join("b"));
    std::fs::write(b.join("a0.txt"), "x").unwrap();
    app.tab_mut().sel.select_only(0);
    let made = |p: PathBuf| Report { made: vec![p], ..Default::default() };
    select_made(b.clone(), Instant::now())(Some(&mut app), &made(b.join("a0.txt")));
    let picked = |app: &App| [0, 1].map(|k| app.tabs[k].selected_paths());
    assert_eq!((picked(&app), app.cur), ([vec![a.join("a0.txt")], vec![b.join("a0.txt")]], 0));
    // Not there yet when the panes list: the request waits for its own.
    show(&mut app, vec![b.join("late.txt")], false);
    app.reload(None);
    std::fs::write(b.join("late.txt"), "x").unwrap();
    crate::panes::beside(&mut app, |app| app.reload(None));
    assert_eq!(picked(&app), [vec![a.join("a0.txt")], vec![b.join("late.txt")]]);
    std::fs::remove_dir_all(&d).unwrap();
}

/// A window-less App in a fresh folder; operations run through and undo is this thread's own.
pub(super) struct Bench {
    pub(super) app: App,
    pub(super) root: PathBuf,
}

impl Bench {
    pub(super) fn new(tag: &str) -> Bench {
        let _ = unsafe { OleInitialize(None) };
        let root = std::env::temp_dir().join(format!("fm-undo-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let root = long_form(&root);
        let mut app = App::new(Loc::Folder(root.clone()));
        app.offscreen = true;
        Bench { app, root }
    }
    pub(super) fn p(&self, s: &str) -> PathBuf {
        self.root.join(s.replace('/', r"\"))
    }
    pub(super) fn w(&self, s: &str, text: &str) -> PathBuf {
        let p = self.p(s);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        p
    }
    /// Every file with its text and every folder below the root.
    pub(super) fn tree(&self) -> Vec<String> {
        fn walk(root: &Path, d: &Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                let r = p.strip_prefix(root).unwrap().display().to_string().replace('\\', "/");
                if p.is_dir() {
                    out.push(r + "/");
                    walk(root, &p, out);
                } else {
                    out.push(format!("{r}={}", std::fs::read_to_string(&p).unwrap()));
                }
            }
        }
        let mut v = Vec::new();
        walk(&self.root, &self.root, &mut v);
        v.sort();
        v
    }
    /// What is right in a folder.
    pub(super) fn tree_names(&self, dir: &str) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.p(dir)).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }
    pub(super) fn note(&mut self) -> String {
        self.app.status_note.take().map(|n| n.text).unwrap_or_default()
    }
    pub(super) fn undo(&mut self) -> String {
        crate::undo::undo(&mut self.app);
        self.note()
    }
    pub(super) fn redo(&mut self) -> String {
        crate::undo::redo(&mut self.app);
        self.note()
    }
    pub(super) fn select(&mut self, names: &[&str]) {
        self.app.reload(None);
        let hits: Vec<usize> = (0..self.app.tab().entries.len()).filter(|&i| names.contains(&self.app.tab().entries[i].name.as_str())).collect();
        assert_eq!(hits.len(), names.len());
        self.app.tab_mut().sel.set_many(hits, &[]);
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        crate::undo::empty_bin_of(&self.root);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn report(b: &mut Bench, r: Report) {
    let _ = b;
    crate::undo::record("zkouška".into(), r);
}

/// Windows says "not found" of a drive that is out too, and of the target as of the item. What is told
/// is what cannot be reached.
#[test]
fn what_cannot_be_reached_is_not_called_missing() {
    let mut b = Bench::new("away");
    let a = b.w("a.txt", "a");
    let (away, dead) = (crate::fsys::free_drive(0), crate::fsys::free_drive(2));
    crate::fsys::mark_dead(&dead);
    let why = |r: &Report| r.failed.iter().map(|f| ops::reason(HRESULT(f.hr))).collect::<Vec<_>>();
    let none = HWND::default();
    for kind in [Kind::Copy, Kind::Move] {
        for (src, dir, text) in [
            (&a, away.join("cil"), "jednotka není připojená"),
            (&a, away.clone(), "jednotka není připojená"),
            (&away.join("a.txt"), b.root.clone(), "jednotka není připojená"),
            (&a, dead.join("cil"), "jednotka neodpovídá"),
            (&dead.join("a.txt"), b.root.clone(), "jednotka neodpovídá"),
            (&a, b.p("neni"), "cílová složka tu už není"),
            (&b.p("neni.txt"), b.p("neni"), "položka tu už není"),
            (&b.p("neni.txt"), b.root.clone(), "položka tu už není"),
        ] {
            assert_eq!(why(&ops::run(none, kind, vec![Item::into(src, &dir)])), [text], "{} -> {}", src.display(), dir.display());
        }
    }
    let gone = away.join("a.txt");
    for kind in [Kind::Recycle, Kind::Delete, Kind::Rename] {
        assert_eq!(why(&ops::run(none, kind, vec![Item { name: Some("b.txt".into()), ..Item::new(&gone) }])), ["jednotka není připojená"]);
    }
    assert_eq!(why(&ops::run_binned(none, vec![Item::new(&gone)])), ["jednotka není připojená"]);
    // Also when the user cancels meanwhile.
    let two = [&gone, &away.join("b.txt")].map(Item::new).to_vec();
    let (_, r) = crate::progress::tests::as_operation(|done, _| done == 1, move |h| ops::run_binned(h, two));
    assert_eq!((r.cancelled, why(&r)), (true, vec!["jednotka není připojená".to_string(); 2]));
    assert_eq!(why(&rename_now(none, &gone, "b.txt")), ["jednotka není připojená"]);
    assert_eq!(why(&make_named_dir(none, &away, "Nová složka")), ["jednotka není připojená"]);
    make_links(none, vec![gone.clone()], b.root.clone(), nothing_after());
    make_links(none, vec![a.clone()], away.clone(), nothing_after());
    assert!(a.exists() && b.tree() == ["a.txt=a"]);

    // Copied or dragged, from the shelf too.
    for (paths, text) in [
        (vec![gone.clone()], "Vybrané položky nejde přečíst: jednotka není připojená."),
        (vec![dead.join("a.txt")], "Vybrané položky nejde přečíst: jednotka neodpovídá."),
        (vec![a.clone(), gone.clone()], "Použito 1 položka z 2, ostatní nejde přečíst: jednotka není připojená."),
        (vec![b.p("neni.txt")], "Vybrané položky tu už nejsou."),
    ] {
        crate::shell::files_to_drag(&mut b.app, paths);
        assert_eq!(b.note(), text);
    }

    // Ctrl+Z of what lies there waits for one more try, as after any other failure. Then it goes, and says so.
    for (n, fact) in [Fact::Created(gone.clone()), Fact::Moved(b.p("c.txt"), gone.clone()), Fact::Moved(away.join("b.txt"), gone.clone()), Fact::NewDir(gone.clone())].into_iter().enumerate() {
        report(&mut b, Report { facts: vec![fact], ..Default::default() });
        assert_eq!(b.undo(), "Vrátit se nepodařilo: zkouška („a.txt“: jednotka není připojená)", "{n}");
        assert_eq!(crate::undo::next(true).as_deref(), Some("zkouška"), "{n}");
        assert_eq!(b.undo(), "Vrátit se nepodařilo: zkouška („a.txt“: jednotka není připojená). Znovu se to už zkoušet nebude.", "{n}");
        assert_eq!(crate::undo::next(true), None, "{n}");
    }
}

/// The matrix of the old bug: undo of a move took the wrong, older file away.
#[test]
fn undo_of_keep_both_replace_and_merge_touches_only_its_own_files() {
    let mut b = Bench::new("matrix");
    for f in ["src/a.txt", "src/X/n.txt", "src/X/same.txt", "src/X/in/q.txt"] {
        b.w(f, "new");
    }
    for f in ["dst/a.txt", "dst/X/same.txt", "dst/X/old.txt"] {
        b.w(f, "old");
    }
    let before = b.tree();
    let items = |b: &Bench| ["src/a.txt", "src/X"].map(|p| Item::into(b.p(p), &b.p("dst"))).to_vec();
    // Keep both.
    let r = ops::silent(Kind::Move, &items(&b), FOF_RENAMEONCOLLISION.0 as u32);
    report(&mut b, r);
    assert!(b.p("dst/a (2).txt").exists() || b.p("dst/a - kopie.txt").exists());
    assert!(b.undo().starts_with("Vráceno: "));
    assert_eq!(b.tree(), before);
    assert!(b.redo().starts_with("Opakováno: "));
    assert!(b.p("dst/a.txt").exists() && !b.p("src/a.txt").exists());
    b.undo();
    assert_eq!(b.tree(), before);
    // Merge and replace: the moved files come back, the replaced ones are said to be gone.
    let r = ops::silent(Kind::Move, &items(&b), FOF_NOCONFIRMATION.0 as u32);
    report(&mut b, r);
    assert!(!b.p("src/X").exists());
    let note = b.undo();
    assert!(note.contains("nahrazené soubory vrátit nejde"), "{note}");
    assert_eq!(b.tree(), ["dst/", "dst/X/", "dst/X/old.txt=old", "src/", "src/X/", "src/X/in/", "src/X/in/q.txt=new", "src/X/n.txt=new", "src/X/same.txt=new", "src/a.txt=new"]);
}

/// „Kopírovat (Přesunout) do druhého panelu“, and what stands in the way of it.
#[test]
fn the_other_pane_gets_the_selection() {
    let mut b = Bench::new("across");
    for (f, text) in [("a/x.txt", "1"), ("a/y.txt", "2"), ("b/old.txt", "3")] {
        b.w(f, text);
    }
    let before = b.tree();
    let (left, right) = (b.p("a"), b.p("b"));
    let says = |b: &mut Bench, moving| {
        crate::panes::send(&mut b.app, moving);
        b.note()
    };
    b.app.go(Loc::Folder(left.clone()));
    b.select(&["x.txt"]);
    assert_eq!(says(&mut b, false), "Druhý panel není otevřený. Otevřete ho klávesami Ctrl+Shift+D.");
    crate::panes::open(&mut b.app, Loc::Folder(left.clone()));
    assert_eq!(says(&mut b, true), "Oba panely ukazují stejnou složku.");
    crate::panes::open(&mut b.app, Loc::Computer);
    assert_eq!(says(&mut b, false), "V druhém panelu není složka, do které by šlo kopírovat.");
    crate::panes::open(&mut b.app, Loc::Search { text: "x".into(), scope: Some(right.clone()) });
    assert_eq!(says(&mut b, true), "V druhém panelu není složka, do které by šlo kopírovat.");
    crate::panes::open(&mut b.app, Loc::Folder(right.clone()));
    b.app.tab_mut().sel.clear();
    assert_eq!(says(&mut b, false), "Nejdřív vyberte, co chcete kopírovat.");
    assert_eq!(says(&mut b, true), "Nejdřív vyberte, co chcete přesunout.");
    b.select(&["x.txt"]);
    b.app.tab_mut().loc = Loc::Computer;
    assert_eq!(says(&mut b, true), "Tyto položky nejsou soubory na disku.");
    b.app.tab_mut().loc = Loc::Folder(left.clone());
    assert_eq!(b.tree(), before);
    // Each is one step for undo, and the work stays where it was.
    assert_eq!((says(&mut b, true), b.app.cur), (String::new(), 0));
    assert_eq!(b.tree(), ["a/", "a/y.txt=2", "b/", "b/old.txt=3", "b/x.txt=1"]);
    assert!(b.undo().starts_with("Vráceno: "));
    assert_eq!(b.tree(), before);
    // What a search found is a source as well: its rows know where they are.
    b.app.tab_mut().loc = Loc::Search { text: "y".into(), scope: Some(left.clone()) };
    b.app.tab_mut().entries = crate::fsys::entries_of(vec![left.join("y.txt")]);
    b.app.tab_mut().sel = crate::sel::Selection::new(1);
    b.app.tab_mut().sel.select_only(0);
    assert_eq!(says(&mut b, false), "");
    assert_eq!(b.tree(), ["a/", "a/x.txt=1", "a/y.txt=2", "b/", "b/old.txt=3", "b/y.txt=2"]);
    b.undo();
    assert_eq!(b.tree(), before);
}

/// Names are given so that nothing selected can end up in the place of something else selected.
#[test]
fn names_for_a_folder_are_shared_out_before_anything_starts() {
    let b = Bench::new("names");
    for f in ["one/a.txt", "two/a.txt", "one/X/in.txt", "dst/a.txt", "dst/a (2).txt", "dst/own.txt", "one/own.txt", ".git/x", "one/.env", "two/.env"] {
        b.w(f, f);
    }
    let of = |from: &[&str], moving| {
        let paths: Vec<PathBuf> = from.iter().map(|p| b.p(p)).collect();
        let short = |i: &Item| (i.src.strip_prefix(&b.root).unwrap().to_string_lossy().replace('\\', "/"), i.name.as_ref().map(|n| n.to_string_lossy().into_owned()));
        distinct(&paths, &b.p("dst"), moving).iter().map(short).collect::<Vec<_>>()
    };
    let plain = |s: &str| (s.to_string(), None);
    let named = |s: &str, n: &str| (s.to_string(), Some(n.to_string()));
    // Alone it is Windows' question, as ever; the second one is not. The question comes last: "keep
    // both" looks for a free name when all the others have theirs.
    assert_eq!(of(&["one/a.txt"], true), [plain("one/a.txt")]);
    assert_eq!(of(&["one/a.txt", "two/a.txt"], true), [named("two/a.txt", "a (3).txt"), plain("one/a.txt")]);
    // One of them is there already: nothing takes its place, moved or copied.
    assert_eq!(of(&["one/own.txt", "dst/own.txt"], true), [named("one/own.txt", "own (2).txt")]);
    assert_eq!(of(&["one/own.txt", "dst/own.txt"], false), [named("one/own.txt", "own (2).txt"), named("dst/own.txt", "own - kopie.txt")]);
    // What lies in a folder that goes too, goes with it; a copy of both is what was asked for.
    assert_eq!(of(&["one/X/in.txt", "one/X"], true), [plain("one/X")]);
    assert_eq!(of(&["one/X/in.txt", "one/X"], false), [plain("one/X/in.txt"), plain("one/X")]);
    // The same item twice is one.
    assert_eq!(of(&["one/a.txt", "ONE/A.txt"], true).len(), 1);
    assert_eq!(of(&["one/.env", "two/.env"], false), [plain("one/.env"), named("two/.env", ".env (2)")]);
}

/// Two files of one name from two folders (a search, a tag), moved into a third one: with "replace"
/// as the answer the second took the place of the first, which was the only one there is.
#[test]
fn items_of_one_name_never_replace_each_other() {
    let mut b = Bench::new("twins");
    for f in ["one/a.txt", "two/a.txt", "three/A.TXT", "one/a (2).txt", "one/X/n.txt", "two/X/n.txt"] {
        b.w(f, f);
    }
    std::fs::create_dir_all(b.p("dst")).unwrap();
    let before = b.tree();
    let all = ["one/a.txt", "two/a.txt", "three/A.TXT", "one/a (2).txt", "one/X", "two/X"].map(|p| b.p(p)).to_vec();
    let after = |b: &Bench| b.tree().into_iter().filter(|l| l.starts_with("dst/") && l.contains('=')).collect::<Vec<_>>();
    let apart = ["dst/A (4).TXT=three/A.TXT", "dst/X (2)/n.txt=two/X/n.txt", "dst/X/n.txt=one/X/n.txt", "dst/a (2).txt=one/a (2).txt", "dst/a (3).txt=two/a.txt", "dst/a.txt=one/a.txt"];
    for moving in [true, false] {
        transfer(HWND::default(), all.clone(), b.p("dst"), moving, nothing_after());
        assert_eq!(after(&b), apart, "moving: {moving}");
        let done = b.tree();
        assert!(b.undo().starts_with("Vráceno: "));
        assert_eq!(b.tree(), before);
        assert!(b.redo().starts_with("Opakováno: "));
        assert_eq!(b.tree(), done);
        b.undo();
        assert_eq!(b.tree(), before);
    }
}

/// A search shows a file and also the folder it is in. The engine reports the file twice then, for
/// itself and inside the folder: both copies are taken back, whichever came first.
#[test]
fn a_file_copied_beside_its_folder_is_undone_too() {
    let mut b = Bench::new("twice");
    b.w("X/in.txt", "1");
    b.w("X/sub/deep.txt", "2");
    std::fs::create_dir(b.p("dst")).unwrap();
    let before = b.tree();
    for from in [["X/in.txt", "X/sub/deep.txt", "X"], ["X", "X/in.txt", "X/sub/deep.txt"]] {
        transfer(HWND::default(), from.map(|f| b.p(f)).to_vec(), b.p("dst"), false, Box::new(|_, r| assert_eq!(r.made.len(), 3, "{r:?}")));
        assert!(b.p("dst/in.txt").exists() && b.p("dst/deep.txt").exists() && b.p("dst/X/sub/deep.txt").exists());
        assert_eq!(b.undo(), "Vráceno: kopírování 3 položek");
        assert_eq!(b.tree(), before, "{from:?}");
    }
}

/// A file that was to be replaced and is gone now: Ctrl+Z says so, instead of taking back something
/// older without a word.
#[test]
fn undo_does_not_reach_past_a_replacement_that_tore() {
    let mut b = Bench::new("torn");
    b.w("a/x.txt", "x");
    std::fs::create_dir(b.p("b")).unwrap();
    b.w("dst/b.bin", "old");
    std::fs::write(b.p("b.bin"), vec![7u8; 64 << 20]).unwrap();
    transfer(HWND::default(), vec![b.p("a/x.txt")], b.p("b"), true, nothing_after());
    let lock = ops::tests::end_locked(&b.p("b.bin"));
    transfer(HWND::default(), vec![b.p("b.bin")], b.p("dst"), false, nothing_after());
    drop(lock);
    assert!(!b.p("dst/b.bin").exists());
    assert_eq!(b.undo(), "Nejde vrátit kopírování „b.bin“ (co v cíli chybí, vrátit nejde). Další Ctrl+Z vrátí přesun „x.txt“.");
    assert!(b.p("b/x.txt").exists());
    // The same after a cancel, with something that was finished before it.
    b.w("dst/a.txt", "a");
    let r = Report { cancelled: true, torn: vec![b.p("dst/b.bin")], facts: vec![Fact::Created(b.p("dst/a.txt"))], ..Default::default() };
    report(&mut b, r);
    assert_eq!(b.undo(), "Vráceno: zkouška (co v cíli chybí, vrátit nejde)");
    assert!(b.undo().starts_with("Vráceno: přesun „x.txt“"));
}

#[test]
fn copies_are_undone_to_the_bin_and_come_back() {
    let mut b = Bench::new("copy");
    b.w("a.txt", "1");
    b.w("d/x.txt", "2");
    b.select(&["a.txt", "d"]);
    let before = b.tree();
    duplicate(&mut b.app);
    let after = b.tree();
    assert!(b.p("a - kopie.txt").exists() && b.p("d - kopie/x.txt").exists());
    b.undo();
    assert_eq!(b.tree(), before);
    b.redo();
    assert_eq!(b.tree(), after);
    b.undo();
    assert_eq!(b.tree(), before);
    assert_eq!(b.undo(), "Není co vrátit.");
}

#[test]
fn deleting_and_undo_with_the_name_taken_again() {
    let mut b = Bench::new("del");
    b.w("a.txt", "first");
    b.select(&["a.txt"]);
    b.app.prefs.ask_delete = false;
    delete(&mut b.app, false);
    assert!(b.tree().is_empty());
    b.w("a.txt", "second");
    let note = b.undo();
    assert!(note.contains("to jméno už tu bylo"), "{note}");
    let t = b.tree();
    assert_eq!(t.len(), 2);
    assert!(t.contains(&"a.txt=second".to_string()) && t.iter().any(|l| l.ends_with("=first")));
    // Redo throws away the one that came back, not the new one.
    b.redo();
    assert_eq!(b.tree(), ["a.txt=second"]);
    b.undo();
    let back: Vec<PathBuf> = std::fs::read_dir(&b.root).unwrap().flatten().map(|e| e.path()).collect();
    assert_eq!(back.len(), 2);
}

#[test]
fn a_new_folder_with_something_inside_is_never_thrown_away() {
    let mut b = Bench::new("dir");
    new_folder(&mut b.app);
    assert!(b.p("Nová složka").is_dir());
    b.w("Nová složka/x.txt", "x");
    let note = b.undo();
    assert!(note.contains("zůstala, něco v ní je"), "{note}");
    assert!(b.p("Nová složka/x.txt").exists());
    // The step waits: once the folder is empty, Ctrl+Z removes it.
    std::fs::remove_file(b.p("Nová složka/x.txt")).unwrap();
    assert!(b.undo().starts_with("Vráceno: "));
    assert!(b.tree().is_empty());
}

#[test]
fn grouping_is_undone_as_far_as_it_goes() {
    use std::os::windows::fs::OpenOptionsExt;
    let mut b = Bench::new("group");
    b.w("a.txt", "a");
    b.w("b.txt", "b");
    b.select(&["a.txt", "b.txt"]);
    new_folder_with_selection(&mut b.app);
    let grouped = b.tree();
    assert_eq!(grouped, ["Nová složka s položkami/", "Nová složka s položkami/a.txt=a", "Nová složka s položkami/b.txt=b"]);
    // b is open elsewhere: a goes back, b and the folder stay, and it can be finished later.
    let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(b.p("Nová složka s položkami/b.txt")).unwrap();
    let note = b.undo();
    assert!(note.starts_with("Vráceno jen zčásti: "), "{note}");
    assert_eq!(b.tree(), ["Nová složka s položkami/", "Nová složka s položkami/b.txt=b", "a.txt=a"]);
    drop(held);
    b.undo();
    assert_eq!(b.tree(), ["a.txt=a", "b.txt=b"]);
}

#[test]
fn a_missing_item_is_named_and_the_rest_is_done() {
    let mut b = Bench::new("part");
    let a = b.w("a.txt", "a");
    let c = b.w("c.txt", "c");
    std::fs::create_dir_all(b.p("dst")).unwrap();
    transfer(HWND::default(), vec![a, b.p("neni.txt"), c], b.p("dst"), true, nothing_after());
    assert_eq!(b.tree(), ["dst/", "dst/a.txt=a", "dst/c.txt=c"]);
    // One was deleted by hand since.
    std::fs::remove_file(b.p("dst/a.txt")).unwrap();
    let note = b.undo();
    assert!(note.contains("„a.txt“ tu už není"), "{note}");
    assert_eq!(b.tree(), ["c.txt=c", "dst/"]);
}

#[test]
fn renames_links_and_barriers() {
    let mut b = Bench::new("ren");
    let a = b.w("a.txt", "a");
    b.w("b.txt", "b");
    rename(&mut b.app, &a, "b.txt", |app, _, _, r| app.note(&r.unwrap_err()));
    assert_eq!(b.note(), "Položka s názvem „b.txt“ už existuje.");
    rename(&mut b.app, &a, "c.txt", |_, _, _, r| r.unwrap());
    make_links(HWND::default(), vec![b.p("c.txt"), b.root.clone()], b.root.clone(), nothing_after());
    assert_eq!(link_target(&b.p("c.txt – zástupce.lnk")), Some(b.p("c.txt")));
    b.undo();
    assert_eq!(b.tree(), ["b.txt=b", "c.txt=a"]);
    crate::undo::barrier("vložení");
    let note = b.undo();
    assert_eq!(note, "Nejde vrátit vložení (udělal to systém Windows sám). Další Ctrl+Z vrátí přejmenování na „c.txt“.");
    b.undo();
    assert_eq!(b.tree(), ["a.txt=a", "b.txt=b"]);
}

#[test]
fn a_deep_undo_makes_the_missing_folder_again() {
    let mut b = Bench::new("deep");
    let f = b.w("one/two/a.txt", "a");
    std::fs::create_dir_all(b.p("dst")).unwrap();
    transfer(HWND::default(), vec![f], b.p("dst"), true, nothing_after());
    std::fs::remove_dir_all(b.p("one")).unwrap();
    b.undo();
    assert_eq!(b.tree(), ["dst/", "one/", "one/two/", "one/two/a.txt=a"]);
}

#[test]
fn text_and_pictures_become_files() {
    let mut b = Bench::new("new");
    let r = write_new(&b.root, "Text ze schránky", "txt", "Žluťoučký".as_bytes());
    assert_eq!(r.facts, [Fact::Created(b.p("Text ze schránky.txt"))]);
    assert_eq!(b.tree(), ["Text ze schránky.txt=Žluťoučký"]);
    unsafe {
        use windows::Win32::Graphics::Gdi::*;
        let dc = GetDC(None);
        let bmp = CreateCompatibleBitmap(dc, 7, 5);
        let png = png_of(bmp).unwrap();
        let _ = DeleteObject(bmp.into());
        ReleaseDC(None, dc);
        assert!(png.starts_with(b"\x89PNG"));
        assert_eq!(png[19], 7); // width
    }
    b.note();
}

/// Taking a swap back is all or nothing, whichever of the two is held; the step waits for it.
#[test]
fn undo_of_swapped_names_never_leaves_a_temporary_one() {
    use std::os::windows::fs::OpenOptionsExt;
    for held in ["1.jpg", "3.jpg"] {
        let mut b = Bench::new(&format!("swap{}", &held[..1]));
        b.w("1.jpg", "one");
        b.w("3.jpg", "three");
        let aside = b.p(".fm-rename-77-0");
        let steps = [(b.p("1.jpg"), aside.clone()), (b.p("3.jpg"), b.p("1.jpg")), (aside, b.p("3.jpg"))];
        let r = crate::batch::rename_all(HWND::default(), &steps);
        assert_eq!(r.facts.len(), 3);
        let swapped = b.tree();
        assert_eq!(swapped, ["1.jpg=three", "3.jpg=one"]);
        report(&mut b, r);
        let h = std::fs::OpenOptions::new().read(true).share_mode(1).open(b.p(held)).unwrap();
        let note = b.undo();
        assert!(note.starts_with("Vrátit se nepodařilo: ") && note.contains("používá ji jiný program"), "{note}");
        assert_eq!(b.tree(), swapped);
        drop(h);
        assert!(b.undo().starts_with("Vráceno: "));
        assert_eq!(b.tree(), ["1.jpg=one", "3.jpg=three"]);
        assert!(b.redo().starts_with("Opakováno: "));
        assert_eq!(b.tree(), swapped);
        // One of them was deleted since: the other gets its name back.
        std::fs::remove_file(b.p(held)).unwrap();
        let note = b.undo();
        assert!(note.starts_with("Vráceno: ") && note.contains(&format!("„{held}“ tu už není")), "{note}");
        assert_eq!(b.tree(), [if held == "1.jpg" { "1.jpg=one" } else { "3.jpg=three" }]);
    }
}

#[test]
fn a_step_that_cannot_be_taken_back_does_not_block_the_older_ones() {
    let mut b = Bench::new("block");
    let f = b.w("faktura.pdf", "f");
    b.select(&["faktura.pdf"]);
    discard(HWND::default(), vec![f], false, nothing_after());
    new_folder(&mut b.app);
    b.w("Nová složka/x.txt", "x");
    let first = b.undo();
    assert!(first.ends_with("něco v ní je)"), "{first}");
    let second = b.undo();
    assert!(second.ends_with("něco v ní je). Další Ctrl+Z vrátí přesun do koše „faktura.pdf“."), "{second}");
    b.undo();
    assert_eq!(b.tree(), ["Nová složka/", "Nová složka/x.txt=x", "faktura.pdf=f"]);
    // The last one there is.
    new_folder(&mut b.app);
    b.w("Nová složka (2)/x.txt", "x");
    b.undo();
    assert!(b.undo().ends_with(". Znovu se to už zkoušet nebude."));
    assert_eq!(b.undo(), "Není co vrátit.");
}

/// A new file at the path of a deleted one starts without its tags; undo gives them back to the
/// item, also under another name.
#[test]
fn tags_go_to_the_bin_with_the_item_and_come_back() {
    let mut b = Bench::new("tags");
    let (a, dir) = (b.w("a.txt", "first"), b.p("d"));
    let inside = b.w("d/in.txt", "in");
    crate::tags::toggle(&[a.clone(), inside.clone()], 0);
    discard(HWND::default(), vec![a.clone(), dir.clone()], false, nothing_after());
    assert_eq!((crate::tags::mask(&a), crate::tags::mask(&inside)), (0, 0));
    assert!(crate::tags::items_with(0).iter().all(|p| !p.to_string_lossy().contains("Recycle.Bin")));
    b.w("a.txt", "second");
    let note = b.undo();
    assert!(note.contains("to jméno už tu bylo"), "{note}");
    assert_eq!((crate::tags::mask(&a), crate::tags::mask(&inside)), (0, 1));
    let back = std::fs::read_dir(&b.root).unwrap().flatten().map(|e| e.path()).find(|p| p.is_file() && *p != a).unwrap();
    assert_eq!((crate::tags::mask(&back), std::fs::read_to_string(&back).unwrap().as_str()), (1, "first"));
    // For good: nothing is left of them.
    let items = [Item::new(&back), Item::new(&dir)];
    run(HWND::default(), "zkouška".into(), move |_| ops::silent(Kind::Delete, &items, FOF_NOCONFIRMATION.0 as u32), nothing_after());
    assert_eq!((crate::tags::mask(&back), crate::tags::mask(&inside)), (0, 0));
}

/// Deletes `p` and says what it is called in the bin.
fn to_bin(p: &Path) -> PathBuf {
    let (tx, rx) = std::sync::mpsc::channel();
    discard(HWND::default(), vec![p.to_path_buf()], false, Box::new(move |_, r| tx.send(r.facts.clone()).unwrap()));
    match &rx.recv().unwrap()[..] {
        [Fact::Recycled(_, bin)] => bin.clone(),
        f => panic!("{f:?}"),
    }
}

/// The preview follows the selection: what an undo or a redo put back is selected.
#[test]
fn what_an_undo_brings_back_is_selected() {
    let mut b = Bench::new("backsel");
    let a = b.w("a.txt", "a");
    b.w("b.txt", "b");
    b.w("cil/c.txt", "c");
    b.app.prefs.ask_delete = false;
    let picked = |b: &Bench| b.app.tab().selected_paths().iter().map(|p| ops::name(p)).collect::<Vec<_>>();
    rename(&mut b.app, &a, "x.txt", |_, _, _, r| r.unwrap());
    b.undo();
    assert_eq!(picked(&b), ["a.txt"]);
    b.redo();
    assert_eq!(picked(&b), ["x.txt"]);
    b.select(&["b.txt", "x.txt"]);
    transfer(HWND::default(), b.app.tab().selected_paths(), b.p("cil"), true, nothing_after());
    b.undo();
    assert_eq!(picked(&b), ["b.txt", "x.txt"]);
    delete(&mut b.app, false);
    b.app.reload(None);
    assert_eq!(picked(&b), [""; 0]);
    b.undo();
    assert_eq!(picked(&b), ["b.txt", "x.txt"]);
    // Nothing of it lies here: what is selected stays.
    b.redo();
    b.app.go(crate::app::Loc::Folder(b.p("cil")));
    b.select(&["c.txt"]);
    b.undo();
    assert_eq!(picked(&b), ["c.txt"]);
    // It took so long that something else was selected meanwhile: the next key is meant for that. What
    // came back is in the list all the same.
    b.app.go(crate::app::Loc::Folder(b.root.clone()));
    b.select(&["b.txt"]);
    let late = b.w("late.txt", "l");
    let r = Report { facts: vec![Fact::Moved(b.p("cil/late.txt"), late)], ..Default::default() };
    crate::undo::select_back(Some(&mut b.app), &r, Instant::now().checked_sub(SOON).unwrap(), 0);
    assert_eq!((picked(&b), b.app.tab().entries.iter().any(|e| e.name == "late.txt")), (vec!["b.txt".to_string()], true));
    crate::undo::select_back(Some(&mut b.app), &r, Instant::now(), 0);
    assert_eq!(picked(&b), ["late.txt"]);
}

/// A deleted folder may be opened by its path. What is renamed or moved in it is no deleted item of
/// its own: Ctrl+Z does the same thing back, and throws nothing away.
#[test]
fn what_was_done_inside_a_deleted_folder_is_taken_back_there() {
    let mut b = Bench::new("inbin");
    b.w("X/a.txt", "a");
    b.w("X/sub/c.txt", "c");
    let bin = to_bin(&b.p("X"));
    let of = |p: &str| std::fs::read_to_string(bin.join(p)).unwrap_or_else(|_| "-".into());
    rename(&mut b.app, &bin.join("a.txt"), "b.txt", |_, _, _, r| r.unwrap());
    assert_eq!(b.undo(), "Vráceno: přejmenování na „b.txt“");
    assert_eq!((of("a.txt").as_str(), of("b.txt").as_str()), ("a", "-"));
    b.redo();
    assert_eq!((of("a.txt").as_str(), of("b.txt").as_str()), ("-", "a"));
    b.undo();
    // Many at once, and into another folder there.
    let steps = [("a.txt", "1.txt"), ("sub", "2")].map(|(x, y)| (bin.join(x), bin.join(y)));
    run(HWND::default(), "hromadné přejmenování".into(), move |h| crate::batch::rename_all(h, &steps), nothing_after());
    assert_eq!((of("1.txt").as_str(), of("2/c.txt").as_str()), ("a", "c"));
    assert_eq!(b.undo(), "Vráceno: hromadné přejmenování");
    assert_eq!((of("a.txt").as_str(), of("sub/c.txt").as_str()), ("a", "c"));
    transfer(HWND::default(), vec![bin.join("a.txt")], bin.join("sub"), true, nothing_after());
    assert_eq!((of("sub/a.txt").as_str(), b.undo().as_str(), of("a.txt").as_str()), ("a", "Vráceno: přesun „a.txt“", "a"));
    // Out of it, and back into it.
    std::fs::create_dir(b.p("cil")).unwrap();
    transfer(HWND::default(), vec![bin.join(r"sub\c.txt")], b.p("cil"), true, nothing_after());
    assert_eq!(b.tree(), ["cil/", "cil/c.txt=c"]);
    std::fs::remove_dir(bin.join("sub")).unwrap();
    assert_eq!((b.undo().as_str(), of("sub/c.txt").as_str()), ("Vráceno: přesun „c.txt“", "c"));
    assert_eq!(b.redo(), "Opakováno: přesun „c.txt“");
    // The folder is in the bin no more: the file becomes a deleted item itself, as it was one, and
    // nobody makes a folder in the bin.
    by_explorer(&bin, Some(&b.p("X")));
    assert_eq!(b.undo(), "Vráceno: přesun „c.txt“");
    assert!(!bin.exists() && b.tree() == ["X/", "X/a.txt=a", "cil/"], "{:?}", b.tree());
    b.redo();
    assert_eq!(b.tree(), ["X/", "X/a.txt=a", "cil/", "cil/c.txt=c"]);
}

/// The bin's note about the deleted item `bin`, which was at `was`.
fn note(bin: &Path, was: &str) {
    let was: Vec<u16> = was.encode_utf16().chain([0]).collect();
    let head = [2u64, 5, 99].map(u64::to_le_bytes).concat();
    let record = [head, (was.len() as u32).to_le_bytes().to_vec(), was.iter().flat_map(|u| u.to_le_bytes()).collect()].concat();
    std::fs::write(bin.with_file_name(ops::name(bin).replacen("$R", "$I", 1)), record).unwrap();
}

/// The bin of a disk without owners of files: `$R…` lies right in it. Two of one name are told apart
/// there as well.
#[test]
fn a_bin_without_a_folder_for_each_user_gives_names_too() {
    let mut b = Bench::new("flatbin");
    std::fs::create_dir(b.p("cil")).unwrap();
    let mut bins = Vec::new();
    for (n, from) in [("$RAAAAAA.txt", "jedna"), ("$RBBBBBB.txt", "dva")] {
        let bin = b.w(&format!("$RECYCLE.BIN/{n}"), from);
        note(&bin, &format!(r"X:\{from}\smlouva.txt"));
        bins.push(bin);
    }
    assert!(crate::archive::twins(&bins).unwrap().contains("„smlouva.txt“"));
    let was = b.tree();
    transfer(HWND::default(), bins, b.p("cil"), true, nothing_after());
    let out = ["cil/", "cil/smlouva (2).txt=dva", "cil/smlouva.txt=jedna"];
    assert_eq!(b.tree()[3..], out);
    // Here it is no bin of Windows': the files go back into it, and their notes are still there.
    assert_eq!((b.undo().as_str(), b.tree()), ("Vráceno: přesun z koše", was));
    b.redo();
    assert_eq!(b.tree()[3..], out);
}

/// An old disk was copied into a folder, with its bin. That is no bin of Windows': what was moved out
/// of it goes back exactly there, its note stays, and a tag there is one like any other.
#[test]
fn what_was_in_the_backup_of_a_bin_goes_back_there() {
    let mut b = Bench::new("oldbin");
    let bin = |n: &str| format!("zaloha/$RECYCLE.BIN/S-1-5-21-9/{n}");
    let (file, dir) = (b.w(&bin("$RAAAAAA.doc"), "smlouva"), b.p(&bin("$RBBBBBB")));
    b.w(&bin("$RBBBBBB/in.txt"), "uvnitř");
    std::fs::create_dir(dir.join("prazdna")).unwrap();
    std::fs::create_dir_all(b.p("cil/X/prazdna")).unwrap();
    note(&file, r"X:\smlouva.doc");
    note(&dir, r"X:\X");
    let was = b.tree();
    transfer(HWND::default(), vec![file.clone()], b.p("cil"), true, nothing_after());
    assert!(b.p("cil/smlouva.doc").exists() && !file.exists());
    assert_eq!((b.undo().as_str(), b.tree()), ("Vráceno: přesun z koše", was.clone()));
    // A folder that joins the one there, with an empty one in it.
    transfer(HWND::default(), vec![dir.clone()], b.p("cil"), true, nothing_after());
    assert!(b.p("cil/X/in.txt").exists() && !dir.exists());
    assert_eq!((b.undo().as_str(), b.tree()), ("Vráceno: přesun z koše", was));
    crate::tags::toggle(&[file.clone()], 3);
    crate::trace::sweep();
    assert!(crate::tags::items_with(3).contains(&file));
    let notes = std::fs::read_to_string(crate::tags::dir().join("bin.tsv")).unwrap_or_default();
    crate::tags::clear(&[file.clone()]);
    assert!(!notes.contains(&file.display().to_string()));
}

/// The window does not wait for a bin whose disk is silent: the drop is refused instead.
#[test]
fn a_silent_bin_does_not_hold_the_window() {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;
    use windows::Win32::System::{IO::{DeviceIoControl, OVERLAPPED}, Ioctl::FSCTL_REQUEST_OPLOCK_LEVEL_1};
    let b = Bench::new("silentbin");
    let bins = [b.w("$RECYCLE.BIN/$RAAAAAA.txt", "a"), b.w("$RECYCLE.BIN/$RBBBBBB.txt", "b")];
    let note = b.w("$RECYCLE.BIN/$IAAAAAA.txt", "x");
    // Whoever opens it now waits until it is let go.
    let held = std::fs::OpenOptions::new().read(true).share_mode(7).custom_flags(FILE_FLAG_OVERLAPPED.0).open(&note).unwrap();
    let mut o = Box::new(OVERLAPPED::default());
    let r = unsafe { DeviceIoControl(HANDLE(held.as_raw_handle()), FSCTL_REQUEST_OPLOCK_LEVEL_1, None, 0, None, 0, None, Some(&mut *o)) };
    assert_eq!(r.unwrap_err().code(), windows::Win32::Foundation::ERROR_IO_PENDING.to_hresult());
    let (done, wait) = std::sync::mpsc::channel::<()>();
    let t = std::thread::spawn(move || {
        let _ = wait.recv_timeout(std::time::Duration::from_secs(30));
        drop(held);
    });
    let said = crate::archive::twins(&bins);
    drop(done);
    t.join().unwrap();
    assert_eq!(said.as_deref(), Some(crate::shell::HUNG));
    assert_eq!(crate::archive::twins(&bins), None);
}

/// What the bin has no readable note about is still there: it keeps the name it has in the bin.
/// (Files saved from an old disk.)
#[test]
fn a_deleted_file_without_its_note_is_not_lost() {
    let mut b = Bench::new("nonote");
    std::fs::create_dir(b.p("cil")).unwrap();
    let bin = |b: &Bench, n: &str| b.w(&format!("$RECYCLE.BIN/$R{n}"), n);
    let bins = [bin(&b, "AAAAAA.txt"), bin(&b, "BBBBBB.txt"), b.p("$RECYCLE.BIN/$RCCCCCC.txt")];
    std::fs::write(b.p("$RECYCLE.BIN/$IBBBBBB.txt"), "x").unwrap();
    let said = std::sync::Arc::new(std::sync::Mutex::new(0));
    let says = said.clone();
    transfer(HWND::default(), bins.to_vec(), b.p("cil"), false, Box::new(move |_, r| *says.lock().unwrap() = r.failed.len()));
    assert_eq!(({ let mut v: Vec<String> = std::fs::read_dir(b.p("cil")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect(); v.sort(); v }, *said.lock().unwrap()), (["$RAAAAAA.txt", "$RBBBBBB.txt"].map(String::from).to_vec(), 1), "only the third is gone");
    // The same when undo looks for it.
    let a = b.p("puvodni.txt");
    report(&mut b, Report { facts: vec![Fact::Recycled(a.clone(), bins[1].clone())], ..Default::default() });
    assert_eq!((b.undo().as_str(), a.exists()), ("Vráceno: zkouška", true));
}

/// A deleted folder joins the one of its name: that one has the tags of both, and so do those inside.
#[test]
fn a_deleted_folder_that_joins_another_keeps_its_tags() {
    let b = Bench::new("dirtags");
    b.w("X/sub/a.txt", "a");
    for d in ["cil/X/sub", "X/prazdna", "cil/X/prazdna"] {
        std::fs::create_dir_all(b.p(d)).unwrap();
    }
    let (x, sub, empty) = (b.p("cil/X"), b.p("cil/X/sub"), b.p("cil/X/prazdna"));
    crate::tags::toggle(&[b.p("X"), b.p("X/prazdna"), sub.clone()], 1);
    crate::tags::toggle(&[x.clone(), b.p("X/sub")], 2);
    let bin = to_bin(&b.p("X"));
    transfer(HWND::default(), vec![bin.clone()], b.p("cil"), true, nothing_after());
    assert!(!bin.exists() && sub.join("a.txt").exists());
    let masks = [&x, &sub, &empty].map(|p| crate::tags::mask(p));
    crate::tags::clear(&[x, sub, empty]);
    assert_eq!(masks, [6, 6, 2]);
}

/// A deleted folder without anything in it, moved to where one of its name is: there is nothing to
/// take back, and Ctrl+Z is for what was done before.
#[test]
fn an_empty_deleted_folder_that_joins_another_leaves_no_step() {
    let mut b = Bench::new("emptydir");
    std::fs::create_dir_all(b.p("X/prazdna")).unwrap();
    std::fs::create_dir_all(b.p("cil/X/prazdna")).unwrap();
    let bin = to_bin(&b.p("X"));
    let a = b.w("a.txt", "a");
    rename(&mut b.app, &a, "b.txt", |_, _, _, r| r.unwrap());
    transfer(HWND::default(), vec![bin.clone()], b.p("cil"), true, nothing_after());
    assert_eq!((bin.exists(), b.tree()), (false, ["b.txt=a", "cil/", "cil/X/", "cil/X/prazdna/"].map(String::from).to_vec()));
    assert_eq!(b.undo(), "Vráceno: přejmenování na „b.txt“");
}

/// Something that came out of the bin is the only one there is. Where the bin does not take it back,
/// undo says so and where it is; nobody is asked whether it should be deleted for good.
#[test]
fn undo_never_offers_to_delete_for_good_what_came_out_of_the_bin() {
    let mut b = Bench::new("onlyone");
    let name = format!("smlouva-{}.txt", std::process::id());
    // A path the bin does not take, as if there was none.
    let far = b.p(&["slozka s hodne dlouhym jmenem ".repeat(4).trim(), "druha slozka s dlouhym jmenem ".repeat(4).trim()].join("/"));
    std::fs::create_dir_all(format!(r"\\?\{}", far.display())).unwrap();
    let bin = to_bin(&b.w(&name, "jediná"));
    transfer(HWND::default(), vec![bin.clone()], far.clone(), true, nothing_after());
    let f = far.join(&name);
    let there = || std::fs::read_to_string(format!(r"\\?\{}", f.display())).unwrap_or_default();
    let why = format!("Vrátit se nepodařilo: přesun z koše („{name}“ nejde bezpečně dát do koše, zůstává v „{}“)", far.display());
    assert_eq!((b.undo(), there().as_str()), (why.clone(), "jediná"));
    assert_eq!((b.undo(), there().as_str()), (format!("{why}. Další Ctrl+Z vrátí přesun do koše „{name}“."), "jediná"));
    // Nor a copy, when the bin was emptied since.
    let bin = to_bin(&b.w("a.txt", "kopie"));
    transfer(HWND::default(), vec![bin.clone()], far.clone(), false, nothing_after());
    by_explorer(&bin, None);
    assert_eq!(b.undo(), format!("Vrátit se nepodařilo: kopírování z koše („a.txt“ nejde bezpečně dát do koše, zůstává v „{}“)", far.display()));
    // Nor something too big for it, alone or with others that go.
    let big = b.p(&format!("velky-{}.bin", std::process::id()));
    ops::tests::too_big(&big);
    let bins = [bin.clone(), bin.with_file_name("$RFMTEST")];
    let small = b.w("maly.txt", "m");
    report(&mut b, Report { facts: vec![Fact::Moved(bins[0].clone(), big.clone()), Fact::Moved(bins[1].clone(), small.clone())], ..Default::default() });
    let note = b.undo();
    assert_eq!(note, format!("Vráceno jen zčásti: zkouška („{}“ nejde bezpečně dát do koše, zůstává v „{}“)", ops::name(&big), b.root.display()));
    assert_eq!((big.exists(), small.exists()), (true, false));
    let log = std::fs::read_to_string(std::env::temp_dir().join("fm-test-log/fm.log")).unwrap_or_default();
    assert!(!log.lines().any(|l| l.contains("dialog: ") && (l.contains(&name) || l.contains(&ops::name(&big)))));
}

/// A folder that came out of the bin goes there again with all that is in it, also when the names in it
/// are too long where it is now. One that does not fit stays as it is, and nobody is asked. The others go.
#[test]
fn a_folder_goes_back_into_the_bin_whole_or_not_at_all() {
    let mut b = Bench::new("wholedir");
    let far = b.p(&"x".repeat(100));
    std::fs::create_dir(&far).unwrap();
    let tail = Path::new("Projekt").join("d".repeat(60)).join("e".repeat(60)).join("jediny.txt");
    let long = |p: PathBuf| PathBuf::from(format!(r"\\?\{}", p.display()));
    std::fs::create_dir_all(long(b.root.join(tail.parent().unwrap()))).unwrap();
    std::fs::write(long(b.root.join(&tail)), "jediný").unwrap();
    b.w("Projekt/a/maly.txt", "m");
    b.w("Druhy/c.txt", "c");
    let bins = ["Projekt", "Druhy"].map(|n| to_bin(&b.p(n)));
    transfer(HWND::default(), bins.to_vec(), far.clone(), true, nothing_after());
    let there = |b: &Bench| [far.join(&tail), far.join(r"Projekt\a\maly.txt"), far.join("Druhy"), b.p("Velky/a/v.bin"), b.p("Velky/b.txt")].map(|p| ops::there(&p));
    assert_eq!(there(&b), [true, true, true, false, false]);
    assert_eq!(b.undo(), "Vráceno: přesun z koše");
    assert_eq!(there(&b), [false; 5]);
    assert_eq!(b.redo(), "Opakováno: přesun z koše");
    assert_eq!(there(&b), [true, true, true, false, false]);
    assert_eq!(std::fs::read_to_string(long(far.join(&tail))).unwrap(), "jediný");
    // One with something too big in it.
    b.w("Velky/a/x.txt", "x");
    b.w("Velky/b.txt", "b");
    ops::tests::too_big(&b.p("Velky/a/v.bin"));
    let moved = |bin: &str, p: PathBuf| Fact::Moved(Path::new(r"X:\$Recycle.Bin\S-1-5-21-1").join(bin), p);
    let facts = vec![moved("$RAAAAAA", b.p("Velky")), moved("$RBBBBBB", far.join("Druhy"))];
    report(&mut b, Report { facts, ..Default::default() });
    assert_eq!(b.undo(), format!("Vráceno jen zčásti: zkouška („Velky“ nejde bezpečně dát do koše, zůstává v „{}“)", b.root.display()));
    assert_eq!(there(&b), [true, true, false, true, true]);
    let log = std::fs::read_to_string(std::env::temp_dir().join("fm-test-log/fm.log")).unwrap_or_default();
    assert!(!log.lines().any(|l| l.contains("dialog: ") && (l.contains("„Projekt“") || l.contains("„Velky“"))));
}

/// What Explorer does to bring an item back, without a word to fm. None: it empties the bin.
fn by_explorer(bin: &Path, to: Option<&Path>) {
    match to {
        Some(to) => std::fs::rename(bin, to).unwrap(),
        None => std::fs::remove_file(bin).unwrap(),
    }
    std::fs::remove_file(bin.with_file_name(ops::name(bin).replacen("$R", "$I", 1))).unwrap();
}

#[test]
fn tags_come_back_with_an_item_that_another_program_restores() {
    let mut b = Bench::new("tagsout");
    std::fs::create_dir(b.p("jinam")).unwrap();
    // Where it was, elsewhere, and next to a new file of its name.
    for (tag, to) in [(0, "a.txt"), (1, "jinam/b.txt"), (2, "a (2).txt")] {
        let a = b.w("a.txt", "first");
        crate::tags::toggle(&[a.clone()], tag);
        let bin = to_bin(&a);
        if tag == 2 {
            b.w("a.txt", "second");
        }
        by_explorer(&bin, Some(&b.p(to)));
        b.app.reload(None);
        assert_eq!((crate::tags::mask(&b.p(to)), crate::tags::mask(&bin)), (1 << tag, 0), "{to}");
        assert_eq!(crate::tags::mask(&a), if tag == 0 { 1 } else { 0 });
        crate::tags::clear(&[b.p(to)]);
    }
    // A folder takes along what is in it.
    let inside = b.w("d/in.txt", "in");
    crate::tags::toggle(&[inside.clone(), b.p("d")], 3);
    by_explorer(&to_bin(&b.p("d")), Some(&b.p("jinam/d")));
    b.app.reload(None);
    assert_eq!(["d", "d/in.txt", "jinam/d", "jinam/d/in.txt"].map(|p| crate::tags::mask(&b.p(p))), [0, 0, 8, 8]);
    // The bin was emptied: a new file at the old place is another one, and nothing is left behind.
    let a = b.p("a.txt");
    crate::tags::toggle(&[a.clone()], 4);
    let bin = to_bin(&a);
    by_explorer(&bin, None);
    b.w("a.txt", "third");
    b.app.reload(None);
    assert_eq!((crate::tags::mask(&a), crate::tags::mask(&bin)), (0, 0));
    crate::tags::clear(&["jinam/d", "jinam/d/in.txt"].map(|p| b.p(p)));
    // What is in the bin of a disk that is unplugged waits for it.
    let away = PathBuf::from(r"B:\$Recycle.Bin\S-1-5-21-1\$RFMTEST.txt");
    crate::tags::toggle(&[away.clone()], 0);
    b.app.reload(None);
    assert_eq!(crate::tags::mask(&away), 1);
    crate::tags::clear(&[away]);
}

/// "Obnovit" and a drag out of the bin where the name is taken: Windows asks, and either the new
/// file goes or the old one gets another name. Each keeps its own tags.
#[test]
fn a_restored_item_keeps_its_tags_where_its_name_is_taken() {
    let b = Bench::new("tagstaken");
    std::fs::create_dir(b.p("cil")).unwrap();
    let restore = |bin: &PathBuf, to: PathBuf, dir: Option<PathBuf>, flags: u32| {
        let (item, mut made) = (Item::onto(bin, &to), Vec::new());
        crate::undo::out_of_bin(&[bin.clone()], dir.as_deref(), || made = ops::silent(Kind::Move, &[item], flags).made);
        assert!(!bin.exists());
        made.remove(0)
    };
    const REPLACE: u32 = FOF_NOCONFIRMATION.0 as u32;
    const KEEP: u32 = FOF_RENAMEONCOLLISION.0 as u32;
    for dir in [None, Some(b.p("cil"))] {
        for (mine, flags) in [(1, REPLACE), (1, KEEP), (0, REPLACE), (0, KEEP)] {
            let a = b.w("a.txt", "old");
            crate::tags::clear(&[a.clone()]);
            if mine != 0 {
                crate::tags::toggle(&[a.clone()], 0);
            }
            let bin = to_bin(&a);
            let to = dir.clone().unwrap_or(b.root.clone()).join("a.txt");
            std::fs::write(&to, "new").unwrap();
            crate::tags::clear(&[to.clone()]);
            crate::tags::toggle(&[to.clone()], 1);
            let at = restore(&bin, to.clone(), dir.clone(), flags);
            assert_eq!((std::fs::read_to_string(&at).unwrap().as_str(), at == to), ("old", flags == REPLACE));
            assert_eq!(crate::tags::mask(&at), mine, "{dir:?} {mine} {flags}");
            if flags == KEEP {
                assert_eq!(crate::tags::mask(&to), 2);
                std::fs::remove_file(&at).unwrap();
            }
            crate::tags::clear(&[at, to, bin]);
        }
    }
    // On another disk it is a new file: under its name, in the place of the one there, next to it.
    for (taken, name) in [(false, "x.txt"), (true, "x.txt"), (true, "x (2).txt")] {
        let x = b.w("x.txt", "old");
        crate::tags::toggle(&[x.clone()], 0);
        let (bin, to) = (to_bin(&x), b.p("cil/x.txt"));
        if taken {
            b.w("cil/x.txt", "newer");
            crate::tags::toggle(&[to.clone()], 1);
        }
        let at = b.p("cil").join(name);
        crate::undo::out_of_bin(&[bin.clone()], Some(&b.p("cil")), || {
            std::fs::copy(&bin, &at).unwrap();
            std::fs::remove_file(&bin).unwrap();
        });
        assert_eq!((crate::tags::mask(&at), crate::tags::mask(&to), crate::tags::mask(&bin)), (1, if at == to { 1 } else { 2 }, 0), "{taken} {name}");
        crate::tags::clear(&[at.clone(), to.clone()]);
        std::fs::remove_file(&at).unwrap();
        let _ = std::fs::remove_file(&to);
    }
    // A folder merged into one that is there: nothing loses its tags.
    let (old, kept) = (b.w("d/old.txt", "old"), b.p("d/kept.txt"));
    crate::tags::toggle(&[old.clone(), b.p("d")], 2);
    let bin = to_bin(&b.p("d"));
    b.w("d/kept.txt", "kept");
    crate::tags::toggle(&[kept.clone(), b.p("d")], 3);
    let from = [Item::into(&bin.join("old.txt"), &b.p("d"))];
    crate::undo::out_of_bin(&[bin.clone()], None, || {
        ops::silent(Kind::Move, &from, REPLACE);
        std::fs::remove_dir(&bin).unwrap();
    });
    assert_eq!([&old, &kept, &b.p("d")].map(|p| crate::tags::mask(p)), [4, 8, 12]);
    crate::tags::clear(&[old, kept, b.p("d")]);
}

/// A downloader cut a name inside an emoji; next to it lies a file that is really called the way
/// that name looks. Each operation touches exactly the one it was asked for.
#[test]
fn a_name_that_is_no_valid_text_is_not_its_lookalike() {
    use std::os::windows::ffi::OsStringExt;
    let mut b = Bench::new("odd");
    let half: std::ffi::OsString = [std::ffi::OsString::from("lone"), std::ffi::OsString::from_wide(&[0xD83D]), ".txt".into()].into_iter().collect();
    let (odd, alike) = (b.root.join(half), b.p("lone\u{FFFD}.txt"));
    std::fs::write(&odd, "half1").unwrap();
    std::fs::write(&alike, "lookalike").unwrap();
    b.app.reload(None);
    let row = |b: &Bench, size: u64| b.app.tab().entries.iter().position(|e| e.size == size).unwrap();
    for (size, path) in [(5, &odd), (9, &alike)] {
        assert_eq!(&b.app.tab().path_of(row(&b, size)), path);
        assert_eq!(crate::droptarget::hdrop_paths(&data_object(HWND::default(), &[path.clone()]).unwrap()), [path.clone()]);
    }
    let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
    let i = row(&b, 5);
    b.app.tab_mut().sel.select_only(i);
    b.app.prefs.ask_delete = false;
    delete(&mut b.app, false);
    assert_eq!((odd.exists(), read(&alike).as_str()), (false, "lookalike"));
    assert!(b.undo().starts_with("Vráceno: "));
    assert_eq!((read(&odd).as_str(), read(&alike).as_str()), ("half1", "lookalike"));
    b.app.reload(None);
    let i = row(&b, 5);
    b.app.tab_mut().sel.select_only(i);
    duplicate(&mut b.app);
    assert_eq!(read(&b.p("lone\u{FFFD} - kopie.txt")), "half1");
    b.undo();
    rename(&mut b.app, &odd, "celé.txt", |_, _, _, r| r.unwrap());
    assert_eq!(read(&b.p("celé.txt")), "half1");
    b.undo();
    std::fs::create_dir(b.p("dst")).unwrap();
    transfer(HWND::default(), vec![odd.clone(), alike.clone()], b.p("dst"), true, nothing_after());
    assert_eq!((odd.exists(), alike.exists(), names(&b.p("dst")).len()), (false, false, 1), "both names read the same");
    assert_eq!(std::fs::read_dir(b.p("dst")).unwrap().count(), 2);
    b.undo();
    assert_eq!((read(&odd).as_str(), read(&alike).as_str()), ("half1", "lookalike"));
}

/// Dokumenty, Plocha and Obrázky moved into OneDrive are found also while its client is off and
/// the folder they are in cannot be opened. Only asks, changes nothing.
#[test]
fn known_folders_have_a_menu_and_can_be_a_destination() {
    let _ = unsafe { OleInitialize(None) };
    for g in [&FOLDERID_Documents, &FOLDERID_Desktop, &FOLDERID_Pictures, &FOLDERID_Music] {
        let Some(p) = fsys::known_folder(g).filter(|p| p.is_dir()) else { continue };
        let i = ids(&[p.clone()]);
        assert_eq!((i.count(), &i.missing), (1, &vec![]), "{}", p.display());
        assert!(item_cm(HWND::default(), &[p.clone()]).is_some());
        assert!(Items::default().get(&p).is_ok());
    }
}

/// The two places that only show their files, and the shelf, which does not, with the same rows:
/// two files and a folder of the bench, and a drive.
impl Bench {
    fn shown_in(&mut self, loc: Loc) {
        let t = self.app.tab_mut();
        t.loc = loc;
        crate::viewstore::enter(t, false);
        // Not by fsys::entries_of: while another test has it ask the drive, it knows only names.
        self.app.fill(vec![row("a.txt", self.p("one/a.txt"), 0x20), row("b.jpg", self.p("two/b.jpg"), 0x20), row("sub", self.p("sub"), 0x10), row("Data (Q:)", r"Q:\".into(), 0x10)]);
    }
    /// Exactly these rows are selected, and there are no notes.
    fn pick(&mut self, names: &[&str]) {
        self.note();
        let t = self.app.tab_mut();
        t.sel.clear();
        let rows: Vec<usize> = names.iter().map(|n| t.entries.iter().position(|e| e.name == *n).unwrap()).collect();
        t.sel.set_many(rows, &[]);
    }
}

fn row(name: &str, full: PathBuf, attrs: u32) -> fsys::Entry {
    fsys::Entry { is_dir: attrs == 0x10, attrs, full: Some(full), ..crate::app::tests::test_entry(name) }
}

/// Two sticks take turns under one letter, with files of the same names: nothing of what was done on one is
/// taken back or done again on the other.
#[test]
fn undo_knows_the_disk_it_is_for() {
    use crate::undo::{DISKS, next};
    let mut b = Bench::new("disks");
    b.w("e/smlouva.txt", "na první");
    b.w("e/pryc.txt", "p");
    b.w("e/jmeno.txt", "j");
    b.w("d/kopie.txt", "k");
    let (e, d) = (b.p("e"), b.p("d"));
    let drive = e.clone();
    let stick = move |n: u32| {
        let mut v = DISKS.lock().unwrap();
        v.retain(|d| d.0 != drive);
        v.push((drive.clone(), n));
    };
    stick(1);
    transfer(HWND::default(), vec![e.join("smlouva.txt")], d.clone(), true, nothing_after());
    transfer(HWND::default(), vec![d.join("kopie.txt")], e.clone(), false, nothing_after());
    b.app.go(Loc::Folder(e.clone()));
    b.select(&["pryc.txt"]);
    delete(&mut b.app, false);
    rename(&mut b.app, &e.join("jmeno.txt"), "nove.txt", |_, _, _, r| assert_eq!(r, Ok(())));
    let first = b.tree();
    assert_eq!(first, ["d/", "d/kopie.txt=k", "d/smlouva.txt=na první", "e/", "e/kopie.txt=k", "e/nove.txt=j"]);
    // Another one comes, which has them all.
    stick(2);
    let what = next(true).unwrap();
    for again in [true, false] {
        let said = b.undo();
        assert!(said.starts_with(&format!("Vrátit se nepodařilo: {what} (v jednotce ")) && said.contains(" je teď jiný disk)"), "{said}");
        assert_eq!(b.tree(), first, "{said}");
        // (Like one on a drive that is out, it gets one more try and then makes way.)
        assert_eq!(next(true).as_ref() == Some(&what), again);
    }
    // Back is the first.
    stick(1);
    b.undo();
    assert!(b.p("e/pryc.txt").is_file());
    b.undo();
    b.undo();
    let back = ["d/", "d/kopie.txt=k", "e/", "e/nove.txt=j", "e/pryc.txt=p", "e/smlouva.txt=na první"];
    assert_eq!(b.tree(), back);
    // Nor is anything done again there.
    stick(2);
    assert!(b.redo().contains("je teď jiný disk"));
    assert_eq!(b.tree(), back);
    stick(1);
    b.redo();
    assert_eq!(b.tree_names("e"), ["nove.txt", "pryc.txt"]);
    DISKS.lock().unwrap().retain(|d| d.0 != e);
}

/// "Rozbalit do…" makes a folder of its own in the chosen one and mixes nothing into what is there;
/// where none can be made, the reason is told and nothing comes out.
#[test]
fn an_archive_unpacks_into_a_chosen_folder() {
    let mut b = Bench::new("unpackto");
    b.w("in/kun.txt", "ahoj");
    b.w("cil/a/kun.txt", "můj");
    b.w("cil/x.txt", "x");
    let zip = b.p("a.zip");
    assert!(crate::helper::quiet(r"C:\Windows\System32\tar.exe").args(["-a", "-cf", "a.zip", "-C", "in", "kun.txt"]).current_dir(&b.root).status().unwrap().success());
    let tree = |b: &Bench| b.tree_names("cil");
    unsafe { std::env::set_var("FM_FAKE_FOLDER", b.p("cil")) };
    crate::archive::unpack_to(&mut b.app, zip.clone());
    assert_eq!(tree(&b), ["a", "a (2)", "x.txt"]);
    assert_eq!((std::fs::read(b.p("cil/a (2)/kun.txt")).unwrap(), std::fs::read(b.p("cil/a/kun.txt")).unwrap()), (b"ahoj".to_vec(), "můj".into()));
    assert_eq!(b.app.tab().loc, Loc::Folder(b.p("cil/a (2)")), "what came out is shown");
    b.undo();
    assert_eq!(tree(&b), ["a", "x.txt"]);
    // Nobody may write there.
    let cil = b.p("cil");
    let icacls = |args: &[&str]| assert!(crate::helper::quiet("icacls").arg(&cil).args(args).output().unwrap().status.success());
    icacls(&["/deny", "*S-1-1-0:(AD,WD)"]);
    crate::archive::unpack_to(&mut b.app, zip);
    icacls(&["/remove:d", "*S-1-1-0"]);
    unsafe { std::env::remove_var("FM_FAKE_FOLDER") };
    let note = b.note();
    assert!(note.starts_with("Do složky „cil“ nelze rozbalovat: "), "{note}");
    assert_eq!(tree(&b), ["a", "x.txt"]);
}

const FILES: [&str; 2] = ["a.txt", "b.jpg"];

fn doors_bench(tag: &str) -> (Bench, [Loc; 2]) {
    let mut b = Bench::new(tag);
    b.w("one/a.txt", "a");
    b.w("two/b.jpg", "b");
    b.w("sub/in.txt", "in");
    let places = [Loc::Duplicates(b.root.clone()), Loc::Home];
    b.shown_in(places[0].clone());
    (b, places)
}

/// A command given at both places on the files, on one file and on the folder says why it does
/// nothing, and does nothing.
fn refused(tag: &str, command: impl Fn(&mut App)) {
    let (mut b, places) = doors_bench(tag);
    let before = b.tree();
    for loc in places {
        b.shown_in(loc.clone());
        for picked in [&FILES[..], &FILES[..1], &["sub"], &["sub", "a.txt"]] {
            b.pick(picked);
            command(&mut b.app);
            assert_eq!(b.note(), loc.refusal().unwrap(), "{loc:?} {picked:?}");
        }
    }
    assert_eq!(b.tree(), before);
    assert_eq!((crate::undo::next(true), b.app.batch.is_none(), b.app.resize.is_none()), (None, true, true));
}

#[test]
fn door_cut() {
    refused("door-cut", |app| verb_on_selection(app, "cut"));
}

/// Windows' own commands that change a file or put one beside it.
#[test]
fn door_verbs_of_windows() {
    for verb in ["link", "rotate90", "rotate270"] {
        refused(&format!("door-{verb}"), |app| {
            let paths = app.tab().sel.indices().into_iter().map(|i| app.tab().path_of(i)).collect::<Vec<_>>();
            assert!(own_verb(app, verb, &paths), "{verb} goes to Windows");
        });
    }
}

#[test]
fn door_rename() {
    // What a field already open does at its end: win/edits.rs.
    refused("door-rename", crate::win::begin_rename);
}

#[test]
fn door_pictures() {
    for c in (C_TURN_RIGHT..=C_TO_PNG).chain([C_MERGE, C_TO_PDF]) {
        refused(&format!("door-picture-{c}"), |app| run_command(app, c));
    }
}

#[test]
fn door_batch() {
    refused("door-batch", crate::batch::open);
    // The shelf lists files as Nedávné does: there the sheet opens.
    let (mut b, _) = doors_bench("door-batch2");
    b.shown_in(Loc::Shelf);
    b.pick(&FILES);
    crate::batch::open(&mut b.app);
    assert_eq!(b.app.batch.take().map(|s| s.items.len()), Some(2));
}

#[test]
fn door_new_folder_with_selection() {
    refused("door-group", new_folder_with_selection);
}

#[test]
fn door_pack() {
    refused("door-pack", crate::archive::pack);
}

/// What needs a folder of its own to work in has none in these places, nor on the shelf.
#[test]
fn door_duplicate_and_new_folder() {
    let (mut b, places) = doors_bench("door-dup");
    let before = b.tree();
    for loc in places.into_iter().chain([Loc::Shelf]) {
        b.shown_in(loc);
        b.pick(&["a.txt"]);
        duplicate(&mut b.app);
        new_folder(&mut b.app);
        assert_eq!((b.tree(), b.note()), (before.clone(), "Tady nelze vytvořit složku.".into()));
    }
}

/// In results every copy lies beside its own original, in one step for undo.
#[test]
fn duplicate_in_results_goes_beside_each_original() {
    let (mut b, _) = doors_bench("dup-found");
    b.shown_in(Loc::Shelf);
    b.app.tab_mut().loc = Loc::Search { text: "x".into(), scope: None };
    b.pick(&["a.txt", "b.jpg"]);
    duplicate(&mut b.app);
    assert!(b.p("one/a - kopie.txt").exists() && b.p("two/b - kopie.jpg").exists(), "{:?} {}", b.tree(), b.note());
    assert_eq!(b.note(), "Duplikáty leží vedle originálů.");
    let mut waits = b.app.tab_mut().find.expected.take().unwrap().0;
    waits.sort();
    assert_eq!(waits, [b.p("one/a - kopie.txt"), b.p("two/b - kopie.jpg")]);
    b.shown_in(Loc::Shelf);
    b.pick(&["a.txt"]);
    duplicate(&mut b.app);
    assert_eq!(b.note(), "Tady nelze duplikovat.");
}

#[test]
fn door_delete() {
    refused("door-delete", |app| {
        // Duplicates have a door of their own, for what is ticked (dups::discard).
        for (permanent, says) in [(false, "Nejdřív označte, co se má přesunout do koše (Insert)."), (true, "Odsud jdou soubory jen do koše.")] {
            delete(app, permanent);
            if matches!(app.tab().loc, Loc::Duplicates(_)) {
                assert_eq!(app.status_note.take().unwrap().text, says);
                app.refuses();
            }
        }
    });
    // Neither key touches a file on the shelf.
    let (mut b, _) = doors_bench("door-delete2");
    let before = b.tree();
    b.shown_in(Loc::Shelf);
    b.pick(&["a.txt", "sub"]);
    delete(&mut b.app, false);
    assert_eq!(b.note(), "");
    delete(&mut b.app, true);
    assert!(b.note().starts_with("Klávesy Shift+Delete tu nic neodstraňují."));
    assert_eq!((b.tree(), crate::undo::next(true)), (before, None));
}

/// Moving to the other pane is refused, copying there is not.
#[test]
fn door_other_pane() {
    let (mut b, places) = doors_bench("door-pane");
    let dst = b.p("dst");
    std::fs::create_dir_all(&dst).unwrap();
    crate::panes::open(&mut b.app, Loc::Folder(dst));
    let before = b.tree();
    for loc in places {
        b.shown_in(loc.clone());
        b.pick(&FILES);
        crate::panes::send(&mut b.app, true);
        assert_eq!((b.note(), b.tree()), (loc.refusal().unwrap().to_string(), before.clone()));
        assert_eq!(crate::panes::across(&b.app, false), Ok((vec![b.p("one/a.txt"), b.p("two/b.jpg")], b.p("dst"))));
    }
    b.pick(&["Data (Q:)"]);
    assert_eq!(crate::panes::across(&b.app, false), Err("Tyto položky nejsou soubory na disku."), "a drive in Domů");
    b.shown_in(Loc::Shelf);
    b.pick(&FILES);
    crate::panes::send(&mut b.app, true);
    assert_eq!(b.tree(), ["dst/", "dst/a.txt=a", "dst/b.jpg=b", "one/", "sub/", "sub/in.txt=in", "two/"], "{}", b.note());
}

/// Files go out as a copy or a link, never as a move; with a folder or a drive only as a link.
#[test]
fn door_drag_out() {
    let (mut b, places) = doors_bench("door-drag");
    let all = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
    for loc in places.into_iter().chain([Loc::Shelf]) {
        b.shown_in(loc.clone());
        for (picked, only) in [(&FILES[..], DROPEFFECT_COPY | DROPEFFECT_LINK), (&["sub"], DROPEFFECT_LINK), (&["a.txt", "Data (Q:)"], DROPEFFECT_LINK)] {
            b.pick(picked);
            assert_eq!(crate::shell::drag_effects(&b.app), if loc == Loc::Shelf { all } else { only }, "{loc:?} {picked:?}");
        }
        // Its server says nothing: it may be a folder.
        b.app.fill(vec![row("a.txt", r"\\server\a.txt".into(), 0)]);
        b.pick(&["a.txt"]);
        assert_eq!(crate::shell::drag_effects(&b.app), if loc == Loc::Shelf { all } else { DROPEFFECT_LINK });
    }
}

/// What a folder window of Windows makes of a drag from „Domů“, and of what Ctrl+C there gives it:
/// a folder dragged out leaves only a shortcut, a file its copy, and nothing leaves its place.
#[test]
fn what_leaves_the_home_page_for_a_folder_of_windows() {
    use windows::Win32::{Foundation::POINTL, System::SystemServices::MK_LBUTTON};
    let (mut b, _) = doors_bench("out");
    b.app = crate::home::tests::page(&[b.p("sub")], &[b.p("one/a.txt"), b.p("two/b.jpg")]);
    let before = b.tree();
    let there = |b: &Bench, dst: &str| b.tree_names(dst);
    for (n, (picked, expected)) in [(&["sub"][..], &["sub"][..]), (&FILES, &FILES), (&["sub", "a.txt"], &["a.txt", "sub"])].into_iter().enumerate() {
        b.pick(picked);
        let (dragged, copied) = (b.p(&format!("dragged{n}")), b.p(&format!("copied{n}")));
        [&dragged, &copied].iter().for_each(|d| std::fs::create_dir_all(d).unwrap());
        let effects = crate::shell::drag_effects(&b.app);
        let data = || ids(&b.app.tab().selected_paths()).data_object(HWND::default()).unwrap();
        unsafe {
            let (to, mut e) = (folder_target(HWND::default(), &dragged).unwrap(), effects);
            to.DragEnter(&data(), MK_LBUTTON, POINTL::default(), &mut e).unwrap();
            assert!(effects.contains(e) && e.0 != 0, "{picked:?} {e:?}");
            let mut e = effects;
            to.Drop(&data(), MK_LBUTTON, POINTL::default(), &mut e).unwrap();
            crate::shellns::put(&folder_target(HWND::default(), &copied).unwrap(), &data(), false).unwrap();
        }
        let until = Instant::now() + std::time::Duration::from_secs(60);
        while there(&b, &format!("copied{n}")).len() < expected.len() || there(&b, &format!("dragged{n}")).len() < expected.len() {
            assert!(Instant::now() < until, "{picked:?}: {:?}", b.tree());
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(there(&b, &format!("copied{n}")), expected, "{picked:?}");
        let linked = there(&b, &format!("dragged{n}"));
        if effects == DROPEFFECT_LINK {
            assert!(linked.len() == expected.len() && linked.iter().all(|f| f.ends_with(".lnk")), "{picked:?}: {linked:?}");
        } else {
            assert_eq!(linked, expected);
        }
        [&dragged, &copied].iter().for_each(|d| std::fs::remove_dir_all(d).unwrap());
    }
    assert_eq!(b.tree(), before);
}

/// Back in the left column after a look into a folder, the place is still itself.
#[test]
fn door_columns() {
    type Back = fn(&mut App);
    let ways: [Back; 2] = [|app| assert!(crate::views::column_left(app)), |app| {
        let sub = app.tab().cols_left[0].entries.iter().position(|e| e.name == "sub");
        crate::views::column_click(app, 0, sub);
    }];
    for (n, back) in ways.into_iter().enumerate() {
        let (mut b, _) = doors_bench(&format!("door-columns{n}"));
        let before = b.tree();
        let looked_into = |b: &mut Bench, loc: &Loc| {
            b.shown_in(loc.clone());
            b.app.tab_mut().view = crate::app::View::Columns;
            let sub = b.app.tab().entries.iter().position(|e| e.name == "sub").unwrap();
            b.app.tab_mut().sel.select_only(sub);
            crate::views::sync_columns(&mut b.app);
            assert!(crate::views::column_right(&mut b.app, true));
            assert_eq!((b.app.tab().loc.clone(), b.app.tab().focused_name().as_deref()), (Loc::Folder(b.p("sub")), Some("in.txt")));
        };
        for loc in [Loc::Home, Loc::Shelf, Loc::Recents] {
            looked_into(&mut b, &loc);
            // Listed again while it is not the active one: it is no folder, nothing to read there.
            if loc == Loc::Recents {
                crate::views::refresh_columns(&mut b.app);
                assert_eq!(b.app.tab().cols_left[0].entries.len(), 4);
                b.app.tab_mut().cols_left[0].due = false;
            }
            back(&mut b.app);
            let t = b.app.tab();
            assert_eq!((t.loc.clone(), t.loc.title(), t.entries.len(), t.focused_name().as_deref()), (loc.clone(), loc.title(), 4, Some("sub")));
        }
        looked_into(&mut b, &Loc::Home);
        back(&mut b.app);
        for command in [(|app| delete(app, false)) as Back, |app| delete(app, true), crate::win::begin_rename, |app| verb_on_selection(app, "cut")] {
            b.note();
            command(&mut b.app);
            assert_eq!(b.note(), Loc::Home.refusal().unwrap());
        }
        looked_into(&mut b, &Loc::Shelf);
        back(&mut b.app);
        delete(&mut b.app, false);
        assert_eq!((b.tree(), crate::undo::next(true)), (before, None));
        // Two folders deep and back by the history: the columns are the folders'.
        std::fs::create_dir_all(b.p("sub/deep/er")).unwrap();
        looked_into(&mut b, &Loc::Home);
        b.app.go(Loc::Folder(b.p("sub/deep")));
        b.app.back();
        assert!(b.app.tab().cols_left.iter().all(|p| p.dir.is_absolute()));
    }
}

/// A drive in „Domů“ is no file for the commands that take files, alone or among them.
#[test]
fn door_selected_files() {
    let (mut b, _) = doors_bench("door-files");
    b.shown_in(Loc::Home);
    for loc in [Loc::Home, Loc::Computer] {
        b.app.tab_mut().loc = loc.clone();
        for (picked, n) in [(&["a.txt", "sub"][..], Some(2)), (&["Data (Q:)"], None), (&["a.txt", "Data (Q:)"], None)] {
            b.pick(picked);
            assert_eq!(crate::shellns::selected_files(&b.app).map(|f| f.len()), n.filter(|_| loc == Loc::Home), "{loc:?} {picked:?}");
            // The palette offers tags where the menu does.
            assert_eq!(crate::shell::can_tag(&b.app), n.is_some() && loc == Loc::Home, "{loc:?} {picked:?}");
        }
    }
}

/// The menu of files has no row that changes them, or makes something beside them; the rest is there.
#[test]
fn door_item_menu() {
    // Windows' own rows come later and are taken out by their verbs: elsewhere these stay.
    let changes = ["cut", "delete", "rename", "extract", "link", "rotate90", "rotate270"];
    let out = |v: &[&str]| changes.iter().filter(|c| v.contains(c)).count();
    // Files, files with a drive, a phone with a drive. "Kopírovat" of a drive is refused there.
    for (files, paths) in [(true, true), (false, true), (false, false)] {
        let v = menus::own_verbs(files, true, paths, false);
        assert_eq!((out(v), v.contains(&"copy")), (changes.len(), true));
        // fm's own rows need a path.
        assert_eq!(["properties", "copyaspath"].map(|s| v.contains(&s)), [paths; 2]);
    }
    assert_eq!([(true, true), (false, true)].map(|(files, paths)| out(menus::own_verbs(files, false, paths, false))), [4, 0]);
    // Pictures: turning is fm's own (actions.rs), Windows' shortcut stays.
    let v = menus::own_verbs(true, false, true, true);
    assert_eq!((out(v), v.contains(&"rotate90"), v.contains(&"rotate270"), v.contains(&"link")), (6, true, true, false));
    let (mut b, places) = doors_bench("door-menu");
    let changes = ["Vyjmout", "Přejmenovat", "Přesunout do koše", "Přesunout do druhého panelu", "Zabalit do ZIP", "Zabalit do jiného formátu", "Rozbalit vše", "Rozbalit do…"];
    let stays = ["Otevřít", "Otevřít umístění souboru", "Rychlý náhled", "Kopírovat", "Kopírovat do druhého panelu", "Kopírovat cestu", "Vlastnosti"];
    b.w("one/c.zip", "");
    let other = b.p("sub");
    crate::panes::open(&mut b.app, Loc::Folder(other));
    let menu = |b: &mut Bench, loc: Loc| {
        b.shown_in(loc);
        let zip = b.p("one/c.zip");
        b.app.fill(vec![row("c.zip", zip, 0x20)]);
        b.pick(&["c.zip"]);
        crate::shell::menudev::log();
        item_menu(&mut b.app, POINT::default());
        let log = crate::shell::menudev::log();
        let has = |name: &&&str| log.lines().any(|l| l.strip_prefix(**name).is_some_and(|r| r.starts_with(" | ") || r.starts_with(" [")));
        (changes.iter().filter(has).count(), stays.iter().filter(has).count(), log.clone())
    };
    let (n, m, log) = menu(&mut b, Loc::Shelf);
    assert_eq!((n, m), (changes.len(), stays.len()), "{log}");
    // (Duplicates have a menu of their own, with a test beside it.)
    let (n, m, log) = menu(&mut b, places[1].clone());
    assert_eq!((n, m), (0, stays.len()), "{log}");
}

/// The ⋯ menu edits what is selected, and its rows are grey where they could do nothing.
#[test]
fn the_more_menu_edits_the_selection() {
    let mut b = Bench::new("more");
    b.w("a.txt", "a");
    b.w("sub/in.txt", "in");
    let grey = |b: &mut Bench| {
        menudev::log();
        more_menu_at(&mut b.app, POINT::default());
        let log = menudev::log();
        ["Vyjmout |", "Kopírovat |", "Přejmenovat |", "Přesunout do koše", "Aktualizovat |"].map(|s| log.lines().find(|l| l.starts_with(s)).unwrap().contains("šedá"))
    };
    b.app.reload(None);
    assert_eq!(grey(&mut b), [true, true, true, true, false], "nothing is selected");
    b.select(&["a.txt", "sub"]);
    assert_eq!(grey(&mut b), [false; 5]);
    // The rows do what the keys do.
    b.app.prefs.ask_delete = false;
    b.select(&["a.txt"]);
    own_command(&mut b.app, C_DELETE);
    assert_eq!(b.tree(), ["sub/", "sub/in.txt=in"]);
    b.undo();
    let (mut b, places) = doors_bench("more2");
    for loc in places.into_iter().chain([Loc::Shelf, Loc::Recents]) {
        b.shown_in(loc.clone());
        b.pick(&["a.txt"]);
        let shows = loc.only_shows();
        assert_eq!(grey(&mut b), [shows, false, shows, shows, false], "{loc:?}");
        assert!(!takes_paste(&b.app));
        b.pick(&["sub"]);
        assert!(takes_paste(&b.app), "into the selected folder");
    }
    // From the Bin a thing goes for good, though it has a path; from a library it goes there.
    let bin = crate::shellns::ShellId::known(&windows::Win32::UI::Shell::FOLDERID_RecycleBinFolder).unwrap();
    let other = crate::shellns::ShellId::parse(&b.root.to_string_lossy()).unwrap();
    for (id, says) in [(bin, "Trvale odstranit…"), (other, "Přesunout do koše")] {
        // (Rows of our own: the real Bin is not listed.)
        super::picture_tests::listed(&mut b, Loc::Shell { id: id.clone(), name: "x".into() }, &["one/a.txt"]);
        b.app.tab_mut().entries[0].shell = Some(id);
        menudev::log();
        more_menu_at(&mut b.app, POINT::default());
        let log = menudev::log();
        assert!(log.lines().any(|l| l.starts_with(says)), "{says}: {log}");
    }
    // A network location, a drive: what they are called is asked of nobody, their server may be off.
    b.shown_in(Loc::Computer);
    let mut e = b.app.tab().entries[0].clone();
    for (at, off) in [(b.root.clone(), true), (fsys::free_drive(0), false)] {
        (e.full, e.shell) = (Some(at), None);
        b.app.tab_mut().entries[0] = e.clone();
        b.app.tab_mut().sel.select_only(0);
        crate::shellns::ASKED.set(0);
        assert_eq!((grey(&mut b)[2], crate::shellns::ASKED.get()), (off, 0), "{:?}", e.full);
    }
    // It lists the real drives; only the label of one can be edited.
    b.shown_in(Loc::Computer);
    b.app.tab_mut().sel.select_only(0);
    assert_eq!(grey(&mut b), [true, true, false, true, false]);
    more_menu_at(&mut b.app, POINT::default());
    assert!(menudev::log().lines().any(|l| l.starts_with("Přidat síťové umístění…") && !l.contains("šedá")));
}

/// „Domů“ as it lists itself, with folders of the bench as favourites, two of its files as the
/// recent ones and a drive: whatever is selected and whoever asks, nothing on it changes.
#[test]
fn doors_of_the_home_page() {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let (mut b, _) = doors_bench("home");
    b.app = crate::home::tests::page(&[b.p("sub"), b.p("one")], &[b.p("one/a.txt"), b.p("two/b.jpg")]);
    let dst = b.p("dst");
    std::fs::create_dir_all(&dst).unwrap();
    crate::panes::open(&mut b.app, Loc::Folder(dst));
    let before = b.tree();
    type Door = fn(&mut App);
    let doors: [(&str, Door); 22] = [
        ("Delete", |a| assert!(a.key(VK_DELETE, false, false, false))),
        ("Shift+Delete", |a| assert!(a.key(VK_DELETE, false, true, false))),
        ("Ctrl+X", |a| assert!(a.key(VK_X, true, false, false))),
        ("F2", |a| assert!(a.key(VK_F2, false, false, false))),
        ("Ctrl+Shift+M", |a| assert!(a.key(VK_M, true, true, false))),
        ("batch rename", crate::batch::open),
        ("new folder with the selection", new_folder_with_selection),
        ("ZIP", crate::archive::pack),
        ("move across", |a| crate::panes::send(a, true)),
        ("the menu's shortcut", |a| assert!(own_verb(a, "link", &a.tab().selected_paths()))),
        ("turn left", |a| assert!(own_verb(a, "rotate270", &a.tab().selected_paths()))),
        ("turn right", |a| assert!(own_verb(a, "rotate90", &a.tab().selected_paths()))),
        ("picture right", |a| run_command(a, C_TURN_RIGHT)),
        ("picture left", |a| run_command(a, C_TURN_LEFT)),
        ("picture size", |a| run_command(a, C_RESIZE)),
        ("picture JPG", |a| run_command(a, C_TO_JPG)),
        ("picture PNG", |a| run_command(a, C_TO_PNG)),
        ("picture crop", |a| run_command(a, C_CROP)),
        ("merge", |a| run_command(a, C_MERGE)),
        ("picture PDF", |a| run_command(a, C_TO_PDF)),
        ("cut", |a| verb_on_selection(a, "cut")),
        ("Ctrl+D", |a| assert!(a.key(VK_D, true, false, false))),
    ];
    let (file, any) = (DROPEFFECT_COPY | DROPEFFECT_LINK, DROPEFFECT_LINK);
    for (picked, drag) in [(&["sub"][..], any), (&["Data (Q:)"], any), (&["a.txt"], file), (&FILES, file), (&["sub", "one"], any), (&["sub", "Data (Q:)", "a.txt"], any)] {
        for (name, door) in doors {
            b.pick(picked);
            door(&mut b.app);
            assert_eq!(b.note(), Loc::Home.refusal().unwrap(), "{name} {picked:?}");
        }
        // A folder of its own to work in it has none.
        b.pick(picked);
        new_folder(&mut b.app);
        assert_eq!(b.note(), "Tady nelze vytvořit složku.", "{picked:?}");
        b.pick(picked);
        assert_eq!(crate::shell::drag_effects(&b.app), drag, "{picked:?}");
        // A drive goes to no command for files, alone or among them; nor is it copied.
        verb_on_selection(&mut b.app, "copy");
        assert_eq!(b.note(), if picked.contains(&"Data (Q:)") { "Tyto položky nejsou soubory na disku." } else { "" }, "{picked:?}");
        assert_eq!(crate::shellns::selected_files(&b.app).is_some(), !picked.contains(&"Data (Q:)"), "{picked:?}");
        assert_eq!((b.tree(), crate::undo::next(true), b.app.batch.is_none() && b.app.resize.is_none() && b.app.merge.is_none(), crate::win::renaming(&b.app)), (before.clone(), None, true, false), "{picked:?}");
    }
}

/// A new file comes whole and under a free name, and what is there stays.
#[test]
fn a_new_file_never_takes_the_place_of_another() {
    let b = Bench::new("put-new");
    b.w("d/foto.jpg", "old");
    b.w("d/~fm-foto.jpg", "somebody's");
    let d = b.p("d");
    assert_eq!(aside(&d, "foto.jpg"), d.join("~fm-foto (2).jpg"));
    assert_eq!(aside(&d, "nové"), d.join("~fm-nové"));
    assert_eq!(put_new(&d, "foto.jpg", b"one").unwrap(), d.join("foto (2).jpg"));
    assert_eq!(put_new(&d, "FOTO.JPG", b"two").unwrap(), d.join("FOTO (3).JPG"));
    assert_eq!(put_new(&d, ".gitignore", b"").unwrap(), d.join(".gitignore"));
    let there = ["d/", "d/.gitignore=", "d/FOTO (3).JPG=two", "d/foto (2).jpg=one", "d/foto.jpg=old", "d/~fm-foto.jpg=somebody's"];
    assert_eq!(b.tree(), there);
    // What cannot be put there leaves nothing behind.
    assert_eq!(put_new(&d.join("gone"), "a.txt", b"x").unwrap_err().kind(), std::io::ErrorKind::NotFound);
    assert!(put_new(&d, "a?.txt", b"x").is_err());
    assert_eq!(b.tree(), there);
}

/// Two at once for one name: each gets its own.
#[test]
fn new_files_made_at_once_share_no_name() {
    let b = Bench::new("put-new-both");
    let d = b.root.clone();
    let made: Vec<PathBuf> = std::thread::scope(|s| {
        let t: Vec<_> = (0..8).map(|k| (k, &d)).map(|(k, d)| s.spawn(move || (0..10).map(|n| put_new(d, "a.txt", format!("{k} {n}").as_bytes()).unwrap()).collect::<Vec<_>>())).collect();
        t.into_iter().flat_map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(made.iter().collect::<HashSet<_>>().len(), 80);
    let texts: HashSet<String> = made.iter().map(|p| std::fs::read_to_string(p).unwrap()).collect();
    assert_eq!((texts.len(), std::fs::read_dir(&d).unwrap().count()), (80, 80));
}

/// What of a cut stays on the clipboard comes from the operation's own report: the disk it was on
/// may be slow or gone.
#[test]
fn what_stayed_of_a_cut_is_known_without_asking_the_disk() {
    let p = |s: &str| PathBuf::from(format!(r"Q:\není\{s}"));
    let cut = [p("a.txt"), p("Složka"), p(r"Složka\uvnitř.txt"), p("sloučená"), p("b.txt")];
    let r = Report {
        facts: vec![Fact::Moved(p("A.txt"), p("x")), Fact::Moved(p("složka"), p("y")), Fact::Moved(p(r"sloučená\in.txt"), p("z")), Fact::DirGone(p("sloučená"))],
        ..Default::default()
    };
    assert_eq!(clip::stayed(&cut, &r), [p("b.txt")]);
    assert_eq!(clip::stayed(&cut, &Report::default()), cut);
}

#[test]
fn a_slow_copy_gives_way_to_a_newer_one() {
    let b = Bench::new("copies");
    let seq = unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() };
    let first = copy_begins(&b.app);
    assert!(copy_is_last(first, seq));
    assert!(!copy_is_last(first, seq.wrapping_sub(1)), "another program copied something");
    let second = copy_begins(&b.app);
    assert!(!copy_is_last(first, seq) && copy_is_last(second, seq));
}

#[test]
fn undo_after_a_cancel_takes_back_exactly_what_was_finished() {
    // Between two files, inside a folder, and a move.
    for (tag, kind, after) in [("cancel-a", Kind::Copy, 2), ("cancel-b", Kind::Copy, 8), ("cancel-c", Kind::Move, 2)] {
        let mut b = Bench::new(tag);
        for i in 0..40 {
            b.w(&format!("src/X/{i}.txt"), "new");
            b.w(&format!("src/{}.txt", i % 4), "new");
        }
        b.w("dst/old.txt", "old");
        let before = b.tree();
        let items = ["src/0.txt", "src/1.txt", "src/2.txt", "src/3.txt", "src/X"].map(|p| Item::into(b.p(p), &b.p("dst"))).to_vec();
        let (_, r) = crate::progress::tests::as_operation(move |done, _| done >= after, move |h| ops::run(h, kind, items));
        assert!(r.cancelled && !r.facts.is_empty(), "{tag}: {r:?}");
        assert_ne!(b.tree(), before, "{tag}");
        assert!((0..40).any(|i| !b.p(&format!("dst/X/{i}.txt")).exists()), "{tag}: it was over before the cancel");
        report(&mut b, r);
        let said = b.undo();
        assert!(said.starts_with("Vráceno: "), "{tag}: {said}");
        assert_eq!(b.tree(), before, "{tag}");
    }
}
