use super::ops::Fact;
use super::*;
use crate::app::App;

/// A window-less App in a fresh folder; operations run through and undo is this thread's own.
struct Bench {
    app: App,
    root: PathBuf,
}

impl Bench {
    fn new(tag: &str) -> Bench {
        let _ = unsafe { OleInitialize(None) };
        let root = std::env::temp_dir().join(format!("fm-undo-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let root = long_form(&root);
        let mut app = App::new(Loc::Folder(root.clone()));
        app.offscreen = true;
        Bench { app, root }
    }
    fn p(&self, s: &str) -> PathBuf {
        self.root.join(s.replace('/', r"\"))
    }
    fn w(&self, s: &str, text: &str) -> PathBuf {
        let p = self.p(s);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        p
    }
    /// Every file with its text and every folder below the root.
    fn tree(&self) -> Vec<String> {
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
    fn note(&mut self) -> String {
        self.app.status_note.take().map(|n| n.text).unwrap_or_default()
    }
    fn undo(&mut self) -> String {
        crate::undo::undo(&mut self.app);
        self.note()
    }
    fn redo(&mut self) -> String {
        crate::undo::redo(&mut self.app);
        self.note()
    }
    fn select(&mut self, names: &[&str]) {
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
