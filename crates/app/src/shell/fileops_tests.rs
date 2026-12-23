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

/// What of a cut stays on the clipboard comes from the operation's own report: the disk it was on
/// may be slow or gone.
#[test]
fn what_stayed_of_a_cut_is_known_without_asking_the_disk() {
    let p = |s: &str| PathBuf::from(format!(r"Q:\není\{s}"));
    let cut = [p("a.txt"), p("Složka"), p("sloučená"), p("b.txt")];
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
