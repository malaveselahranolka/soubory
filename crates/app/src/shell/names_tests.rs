//! Names that Windows reads as others: a dot or a space at the end (from Linux, a Mac, an archive), what it
//! keeps for devices, and half of an emoji. Each item here has something else in it, so the disk tells
//! which one an operation took.
use super::*;
use crate::app::{App, Loc};
use ops::{Fact, Item, Kind, Report};

const FLAGS: u32 = FOF_NOCONFIRMATION.0 as u32;
const WHY: &str = "Windows s tímto názvem neumí pracovat, nejdřív ho změňte";
const INSIDE: &str = "je ve složce s názvem, se kterým Windows neumí pracovat, nejdřív ho změňte";
const TARGET: &str = "cílová složka má název, se kterým Windows neumí pracovat, nejdřív ho změňte";

/// A folder of the test's own, by the path fm knows it by.
struct Dir(PathBuf);

/// The path that Windows takes word for word (not `fsys::exact`: that is what is tested).
fn real(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if s.starts_with(r"\\?\") { p.into() } else { [OsStr::new(r"\\?\"), p.as_os_str()].into_iter().collect::<OsString>().into() }
}

impl Dir {
    fn new(n: &str) -> Dir {
        let _ = unsafe { OleInitialize(None) };
        let d = std::env::temp_dir().join(format!("fm-names-{n}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        Dir(long_form(&d))
    }

    /// These files, each with its own path in it, and nothing else.
    fn fill(&self, files: &[&str]) -> &Dir {
        for e in std::fs::read_dir(real(&self.0)).unwrap() {
            let p = real(&self.0).join(e.unwrap().file_name());
            if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) }.unwrap();
        }
        std::fs::create_dir(self.0.join("cil")).unwrap();
        for f in files {
            let p = real(&self.0).join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, f).unwrap();
        }
        self
    }

    /// Every file, and what is in it.
    fn all(&self) -> Vec<(String, String)> {
        let (top, mut todo, mut v) = (real(&self.0), vec![real(&self.0)], Vec::new());
        while let Some(d) = todo.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let p = d.join(e.unwrap().file_name());
                if p.is_dir() { todo.push(p) } else { v.push((p.strip_prefix(&top).unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(&p).unwrap())) }
            }
        }
        v.sort();
        v
    }

    /// The item of the list of `dir` that is called `name`, by the path everything gets.
    fn row(&self, dir: &str, name: &str) -> PathBuf {
        let d = if dir.is_empty() { self.0.clone() } else { self.row("", dir) };
        fsys::list_dir(&d, true).unwrap().iter().find(|e| e.name == name).unwrap_or_else(|| panic!("{name:?} in {d:?}")).path_in(&d)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        crate::undo::empty_bin_of(&self.0);
        let _ = std::fs::remove_dir_all(real(&self.0));
    }
}

fn why(r: &Report) -> Vec<String> {
    r.failed.iter().map(|f| ops::reason(HRESULT(f.hr))).collect()
}

const KINDS: [Kind; 6] = [Kind::Move, Kind::Copy, Kind::Rename, Kind::Delete, Kind::Recycle, Kind::NewDir];

/// `kind` of `p` as fm does it (`NewDir`: into the bin or not at all, as an undo does it).
fn act(d: &Dir, kind: Kind, p: &Path) -> Report {
    let to = d.0.join("cil");
    match kind {
        Kind::Move | Kind::Copy => ops::silent(kind, &[Item::into(p, &to)], FLAGS),
        Kind::Rename => ops::silent(kind, &[Item { src: p.into(), name: Some("novy".into()), dir: None }], FLAGS),
        Kind::NewDir => ops::run_binned(HWND::default(), vec![Item::new(p)]),
        _ => ops::silent(kind, &[Item::new(p)], FLAGS),
    }
}

#[test]
fn nothing_happens_to_the_twin_of_a_name_that_windows_cannot_write() {
    let d = Dir::new("twins");
    let files = ["x.txt", "x.txt.", "y", "y ", r"D\a.txt", r"D.\b.txt", r"E\a.txt", r"E \a.txt", "sam.", r"T \a.txt"];
    let own = ["x.txt.", "y ", "D.", "E ", "sam.", "T "].map(|n| ("", n, WHY));
    let inside = [("D.", "b.txt"), ("E ", "a.txt"), ("T ", "a.txt")].map(|(in_, n)| (in_, n, INSIDE));
    for (in_, n, said) in own.into_iter().chain(inside) {
        for kind in KINDS {
            let before = d.fill(&files).all();
            let r = act(&d, kind, &d.row(in_, n));
            assert_eq!(d.all(), before, "{kind:?} {in_:?} {n:?}");
            assert_eq!((why(&r), r.facts.len(), r.nuked.len(), r.unsure), (vec![said.to_string()], 0, 0, false), "{kind:?} {in_:?} {n:?}");
        }
        // What a drag, the clipboard and Windows' menu get.
        let i = ids(&[d.0.join("x.txt"), d.row(in_, n)]);
        assert_eq!((i.count(), i.away().map(|c| ops::reason(HRESULT::from_win32(c)))), (1, Some(said.to_string())), "{n:?}");
        assert_eq!(ops::reason(crate::shell::fileops::write_link(&d.row(in_, n), &d.0.join("cil").join("a.lnk")).unwrap_err().code()), said);
        assert!(data_object(HWND::default(), &[d.row(in_, n)]).is_none() && drop_target(HWND::default(), &d.row(in_, n)).is_none());
    }
    // And into such a folder.
    for n in ["D.", "E "] {
        for kind in [Kind::Move, Kind::Copy] {
            let before = d.fill(&files).all();
            let r = ops::silent(kind, &[Item::into(d.0.join("x.txt"), &d.row("", n))], FLAGS);
            assert_eq!((d.all(), why(&r)), (before, vec![TARGET.to_string()]), "{kind:?} {n:?}");
        }
    }
}

#[test]
fn the_twin_itself_and_names_of_devices_work() {
    use std::os::windows::ffi::OsStringExt;
    let d = Dir::new("normal");
    let half = OsString::from_wide(&[0x73, 0xD800, 0x2E, 0x74, 0x78, 0x74]);
    for n in ["x.txt", "con", "aux", "nul.txt", "com1.txt", ".dot"].map(OsString::from).into_iter().chain([half]) {
        for kind in KINDS {
            d.fill(&["x.txt.", "stay"]);
            std::fs::write(real(&d.0).join(&n), "mine").unwrap();
            let row = fsys::list_dir(&d.0, true).unwrap().into_iter().find(|e| e.id() == n || e.path_in(&d.0).file_name() == Some(&n)).unwrap();
            let r = act(&d, kind, &row.path_in(&d.0));
            assert!(r.failed.is_empty(), "{kind:?} {n:?} {r:?}");
            let left = d.all();
            assert_eq!(std::fs::symlink_metadata(real(&d.0).join(&n)).is_ok(), kind == Kind::Copy, "{kind:?} {n:?}");
            assert!([("x.txt.", "x.txt."), ("stay", "stay")].iter().all(|(n, t)| left.contains(&(n.to_string(), t.to_string()))), "{kind:?} {n:?} {left:?}");
        }
    }
}

#[test]
fn a_copied_folder_says_which_of_its_files_are_missing() {
    let d = Dir::new("nested");
    for (files, missing) in [(&["F/x.txt", "F/x.txt.", "F/z"][..], "x.txt."), (&["F/sam.", "F/z"], "sam."), (&["F/D/a", "F/D./b", "F/z"], "D.")] {
        d.fill(&files.iter().map(|f| f.replace('/', r"\")).collect::<Vec<_>>().iter().map(|s| s.as_str()).collect::<Vec<_>>());
        let before = d.all();
        let r = act(&d, Kind::Copy, &d.0.join("F"));
        assert_eq!(why(&r), [WHY], "{missing} {r:?}");
        assert_eq!(r.failed[0].src.file_name().unwrap(), missing);
        let after = d.all();
        assert!(before.iter().all(|f| after.contains(f)));
        // Nothing got what belongs to another file.
        for (n, t) in after.iter().filter(|(n, _)| n.starts_with("cil")) {
            assert_eq!(n, &format!(r"cil\{t}"));
        }
        assert_eq!(after.len(), before.len() * 2 - 1, "{after:?}");
    }
}

/// The engine does not find such an item in a folder: then the folder stays, and what is in the way is named.
#[test]
fn a_folder_goes_whole_or_says_what_is_in_the_way() {
    let d = Dir::new("whole");
    for (files, odd) in [([r"F\x.txt", r"F\x.txt."], "x.txt."), ([r"F\S\sam.", r"F\z"], "sam."), ([r"F\y ", r"F\z"], "y "), ([r"F\D.\a", r"F\z"], "D.")] {
        let before = d.fill(&files).all();
        let r = act(&d, Kind::Move, &d.0.join("F"));
        assert!(r.failed.is_empty(), "{r:?}");
        assert_eq!(d.all().into_iter().map(|(n, t)| (n.replacen(r"cil\", "", 1), t)).collect::<Vec<_>>(), before);
        for kind in [Kind::Recycle, Kind::NewDir, Kind::Delete] {
            d.fill(&files);
            let r = act(&d, kind, &d.0.join("F"));
            let (left, told) = (d.all(), r.failed.iter().map(|f| (ops::name(&f.src), ops::reason(HRESULT(f.hr)))).collect::<Vec<_>>());
            // (With a twin beside it the bin takes the folder.)
            if odd == "x.txt." && kind != Kind::Delete {
                let [Fact::Recycled(_, bin)] = &r.facts[..] else { panic!("{kind:?} {r:?}") };
                let there = files.map(|f| std::fs::read_to_string(real(bin).join(&f[2..])).ok());
                assert_eq!((left.len(), told.len(), there), (0, 0, files.map(|f| Some(f.to_string()))), "{kind:?} {r:?}");
                continue;
            }
            assert!(told.contains(&(odd.into(), WHY.into())) && told.iter().all(|t| t.0 != "F"), "{kind:?} {told:?}");
            // For good things go one by one, and this one stays.
            let stays: Vec<_> = before.iter().filter(|b| kind != Kind::Delete || format!(r"{}\", b.0).contains(&format!(r"\{odd}\"))).cloned().collect();
            assert_eq!(left, stays, "{kind:?} {told:?}");
        }
    }
}

/// The way out: under another name everything works. And back.
#[test]
fn such_an_item_gets_a_name_that_works() {
    let d = Dir::new("rename");
    for n in ["x.txt.", "y ", "sam.", "D."] {
        d.fill(&["x.txt", "x.txt.", "y", "y ", "sam.", r"D\a", r"D.\b"]);
        let (before, old) = (d.all(), d.row("", n));
        let r = rename_now(HWND::default(), &old, "novy");
        assert!(r.failed.is_empty(), "{r:?}");
        let after = d.all();
        let moved = if n == "D." { (r"novy\b".into(), r"D.\b".into()) } else { ("novy".into(), n.to_string()) };
        assert!(after.contains(&moved) && after.len() == before.len(), "{after:?}");
        assert_eq!(after.iter().filter(|f| before.contains(f)).count(), before.len() - 1);
        let [Fact::Moved(a, b)] = &r.facts[..] else { panic!("{r:?}") };
        assert_eq!((a, b), (&old, &d.0.join("novy")));
        // (As undo does it.)
        assert!(rename_raw(b, a).is_ok() && d.all() == before, "{n}");
    }
}

#[test]
fn a_folder_lists_what_is_in_it_and_not_in_its_twin() {
    let d = Dir::new("list");
    d.fill(&[r"D\a.txt", r"D.\b.txt", r"D.\in\c.txt", r"T \a.txt"]);
    let mut app = Box::new(App::new(Loc::Folder(d.0.clone())));
    app.offscreen = true;
    app.reload(None);
    let names = |a: &App| a.tab().entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
    for (n, has) in [("D.", &["in", "b.txt"][..]), ("D", &["a.txt"]), ("T ", &["a.txt"])] {
        app.go(Loc::Folder(d.0.clone()));
        let i = app.tab().entries.iter().position(|e| e.name == n).unwrap();
        app.open(i, false);
        assert_eq!(names(&app), has, "{n:?}");
        assert_eq!(fsys::crumbs(app.tab().loc.folder().unwrap()).last().unwrap().1, n);
        app.up();
        assert_eq!(app.tab().loc, Loc::Folder(d.0.clone()));
        assert_eq!(app.tab().sel.focus, Some(i), "{n:?}");
    }
    // A new name in there is given in there.
    app.go(Loc::Folder(d.row("", "D.")));
    let old = app.tab().path_of(1);
    rename(&mut app, &old, "novy.txt", |_, _, _, r| assert_eq!(r, Ok(())));
    assert!(d.all().contains(&(r"D.\novy.txt".into(), r"D.\b.txt".into())), "{:?}", d.all());
}

/// Nothing of Windows' gets a path that it takes for another one.
#[test]
fn no_program_opens_the_twin() {
    let d = Dir::new("open");
    d.fill(&["x.txt", "x.txt."]);
    for f in [|p: &Path| open_path(HWND::default(), p), |p: &Path| open_together(HWND::default(), vec![p.into(), p.into()]), |p: &Path| show_properties(HWND::default(), p)] {
        ops::said();
        f(&d.row("", "x.txt."));
        assert!(ops::said().contains(WHY));
    }
    assert!(!refused(HWND::default(), &[d.0.join("x.txt")]));
    let mut app = App::new(Loc::Folder(d.0.clone()));
    app.offscreen = true;
    app.reload(None);
    let i = app.tab().entries.iter().position(|e| e.name == "x.txt.").unwrap();
    app.tab_mut().sel.select_only(i);
    ops::said();
    crate::share::share(&mut app);
    assert!(ops::said().contains(WHY));
}

/// What fm makes by itself in such a folder is made in it.
#[test]
fn new_things_come_into_the_folder_on_show() {
    let _com = crate::picture::tests::com();
    let d = Dir::new("new");
    d.fill(&[r"D\a.txt", r"D.\b.txt"]);
    let dir = d.row("", "D.");
    let r = crate::shell::fileops::make_named_dir(HWND::default(), &dir, "Nová složka");
    assert!(r.failed.is_empty() && r.made[0].is_dir(), "{r:?}");
    std::fs::write(r.made[0].join("c.txt"), "c").unwrap();
    std::fs::write(dir.join("o.jpg"), crate::picture::tests::jpeg(None, 40, 24)).unwrap();
    crate::pdfmerge::write(&[dir.join("o.jpg")], &dir.join("o.pdf"), &|_, _, _| (), &|| false).unwrap();
    let names = |n: &str| fsys::list_dir(&d.row("", n), true).unwrap().into_iter().map(|e| e.name).collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>();
    assert_eq!((names("D"), names("D.")), (vec!["a.txt".to_string()], ["Nová složka", "b.txt", "o.jpg", "o.pdf"].map(String::from).to_vec()));
    assert_eq!(std::fs::read_to_string(real(&d.0).join(r"D.\Nová složka\c.txt")).unwrap(), "c");
}

/// Search, what is behind a path in the index, the compared folders: all read the item itself.
#[test]
fn lists_of_other_kinds_mean_the_same_item() {
    let d = Dir::new("lists");
    d.fill(&["x.txt", "x.txt.", r"D\a.txt", r"D.\b.txt"]);
    let mut hits = Vec::new();
    crate::walk::run(std::slice::from_ref(&d.0), &fm_index::parse_query("txt"), true, &fm_index::CancelToken::new(), |v, _| {
        hits.extend(v.into_iter().map(|e| std::fs::read_to_string(e.full.unwrap()).unwrap()));
        true
    });
    hits.sort();
    assert_eq!(hits, [r"D.\b.txt", r"D\a.txt", "x.txt", "x.txt."]);
    for n in ["x.txt.", r"D.\b.txt"] {
        let p = crate::compare::at(&d.0, Path::new(n));
        assert_eq!((std::fs::read_to_string(&p).unwrap(), std::fs::read_to_string(crate::tags::at(&d.0, Path::new(n))).unwrap()), (n.into(), n.into()));
        assert!(ops::same(&p, &d.0.join(n)));
    }
}

/// Several at once and back again; the undo of a rename never asks Windows' engine for the old name.
#[test]
fn many_such_items_are_renamed_and_the_undo_gives_the_names_back() {
    let d = Dir::new("batch");
    let before = d.fill(&["x.txt", "x.txt.", "y", "y ", r"D\a", r"D.\b"]).all();
    let mut app = Box::new(App::new(Loc::Folder(d.0.clone())));
    app.offscreen = true;
    app.reload(None);
    let steps: Vec<_> = [("x.txt.", "1"), ("y ", "2"), ("D.", "3"), ("y", "4")].map(|(n, to)| (d.row("", n), d.0.join(to))).to_vec();
    crate::undo::run_quick(&mut app, "test".into(), move |h| crate::batch::rename_all(h, &steps), nothing_after());
    let has = |v: &[(&str, &str)]| v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
    assert_eq!(d.all(), has(&[("1", "x.txt."), ("2", "y "), (r"3\b", r"D.\b"), ("4", "y"), (r"D\a", r"D\a"), ("x.txt", "x.txt")]));
    crate::undo::undo(&mut app);
    assert_eq!(d.all(), before);
}

#[test]
fn what_takes_up_space_counts_each_folder_by_itself() {
    let d = Dir::new("sizes");
    d.fill(&["x.txt", "x.txt.", r"D\a", r"D.\much longer", r"D.\in\c"]);
    let mut app = Box::new(App::new(Loc::Usage { dir: d.0.clone(), files: false }));
    app.offscreen = true;
    app.reload(None);
    let size = |a: &App, n: &str| a.tab().entries.iter().find(|e| e.name == n).map(|e| (e.size, e.path_in(Path::new("?")))).unwrap();
    assert_eq!((size(&app, "D").0, size(&app, "D.")), (3, (r"D.\much longerD.\in\c".len() as u64, d.row("", "D."))));
    assert_eq!(size(&app, "x.txt.").1, d.row("", "x.txt."));
    let i = app.tab().entries.iter().position(|e| e.name == "D.").unwrap();
    app.open(i, false);
    assert_eq!((app.tab().loc.clone(), size(&app, "in")), (Loc::Usage { dir: d.row("", "D."), files: false }, (r"D.\in\c".len() as u64, d.row("D.", "in"))));
}

/// Also where no other folder lies at the path without the dot, and after a change in it.
#[test]
fn what_takes_up_space_in_a_folder_without_a_twin() {
    let d = Dir::new("sizes-alone");
    d.fill(&[r"D.\much longer", r"D.\in\c"]);
    let at = d.row("", "D.");
    let mut app = Box::new(App::new(Loc::Usage { dir: at.clone(), files: false }));
    app.offscreen = true;
    app.reload(None);
    let names = |a: &App| a.tab().entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
    assert_eq!((names(&app), app.tab().error.clone()), (vec!["much longer".to_string(), "in".into()], None));
    let old = d.row("D.", "in");
    let new = old.with_file_name("out");
    std::fs::rename(&old, &new).unwrap();
    crate::usage::changed(&crate::shell::ops::Report { facts: vec![crate::shell::ops::Fact::Moved(old, new)], ..Default::default() });
    crate::usage::after_operation(&mut app);
    assert_eq!(names(&app), ["much longer", "out"]);
}

/// What is shown of a file is its own: a picture (decoded by its path) and a text.
#[test]
fn a_preview_shows_the_file_itself() {
    let d = Dir::new("preview");
    d.fill(&["a.bmp", "a.bmp."]);
    let bmp = |w: i32| {
        let mut b = b"BM".to_vec();
        for n in [54 + 4 * w, 0, 54, 40, w, 1, 1 | 32 << 16, 0, 4 * w, 0, 0, 0, 0] {
            b.extend(n.to_le_bytes());
        }
        b.extend(vec![255; 4 * w as usize]);
        b
    };
    for (n, w) in [("a.bmp", 3), ("a.bmp.", 5)] {
        std::fs::write(real(&d.0).join(n), bmp(w)).unwrap();
        assert_eq!(crate::preview::decode_image(&d.row("", n), 100).map(|p| p.0), Some(w as u32), "{n}");
    }
}

/// An archive would have the twin in it, or nothing.
#[test]
fn packing_says_which_name_is_in_the_way() {
    let d = Dir::new("pack");
    let before = d.fill(&["x.txt", "x.txt."]).all();
    let mut app = Box::new(App::new(Loc::Folder(d.0.clone())));
    app.offscreen = true;
    app.reload(None);
    let i = app.tab().entries.iter().position(|e| e.name == "x.txt.").unwrap();
    app.tab_mut().sel.select_only(i);
    crate::archive::pack(&mut app);
    assert!(app.status_note.as_ref().unwrap().text.contains(WHY));
    assert_eq!(d.all(), before);
}

/// The menu of the path bar, a path an older fm or a library kept, a search below it: whatever leads to
/// a place, it is written so that all that is done there by its path is done in the folder on show.
#[test]
fn every_way_to_such_a_folder_leads_into_it() {
    let d = Dir::new("ways");
    d.fill(&[r"D\a.txt", r"D.\b.txt", "x.txt."]);
    let (row, spelt) = (d.row("", "D."), d.0.join("D."));
    let mut app = Box::new(App::new(Loc::Folder(spelt.clone())));
    app.offscreen = true;
    assert_eq!(app.tab().loc, Loc::Folder(row.clone()));
    let menu = menus::subfolders(&d.0, false).into_iter().find(|s| s.0 == "D.").unwrap().1;
    for loc in [menu, Loc::Folder(spelt.clone())] {
        app.go(Loc::Computer);
        app.go(loc);
        let dir = app.tab().loc.folder().unwrap().to_path_buf();
        assert_eq!(app.tab().entries.iter().map(|e| std::fs::read_to_string(dir.join(&e.name)).unwrap()).collect::<Vec<_>>(), [r"D.\b.txt"]);
    }
    let of = |p: &Path| [Loc::Usage { dir: p.into(), files: true }, Loc::Duplicates(p.into()), Loc::Search { text: "b".into(), scope: Some(p.into()) }];
    for (loc, want) in of(&spelt).into_iter().zip(of(&row)) {
        app.go(loc);
        assert_eq!(app.tab().loc, want);
    }
    assert_eq!(fsys::entry_of(&spelt.join("b.txt")).unwrap().full, Some(row.join("b.txt")));
    // The columns that lead to it, too.
    let mut chain = vec![PathBuf::new()];
    crate::follow::lead(&mut chain, &Loc::Folder(row.clone()));
    assert_eq!((chain, crate::views::Pane::new(spelt).dir), (vec![d.0.clone()], row));
    // (No drive: nothing but its prefix says what it is.)
    let volume = Path::new(r"\\?\Volume{0a}\x");
    assert_eq!(fsys::named(volume), volume);
}

/// The way from a found item to its folder: that is an ordinary one, though the item is not.
#[test]
fn the_folder_of_such_an_item_is_written_the_usual_way() {
    let d = Dir::new("reveal");
    d.fill(&["x.txt."]);
    let mut app = Box::new(App::new(Loc::Search { text: "x".into(), scope: None }));
    app.offscreen = true;
    app.tab_mut().entries = vec![fsys::entry_of(&d.row("", "x.txt.")).unwrap()];
    app.tab_mut().sel = crate::sel::Selection::new(1);
    app.tab_mut().sel.select_only(0);
    menus::reveal(&mut app);
    assert_eq!((&app.tab().loc, app.tab().focused_name().as_deref()), (&Loc::Folder(d.0.clone()), Some("x.txt.")));
}

/// What the address field offers is what it opens, with a twin and without.
#[test]
fn the_address_field_opens_what_it_offers() {
    use crate::address::{Found, resolve};
    use crate::target::{Target, existing, parse};
    let d = Dir::new("address");
    let place = |p: &Path| Found::Place(Target::Open { loc: Loc::Folder(p.into()), select: None });
    for files in [&[r"D\a", r"D.\in\b", r"E\a", r"E \b", "x", "x."][..], &[r"D.\in\b", r"E \b", "x."]] {
        d.fill(files);
        let at = |n: &str| d.0.join(n).to_string_lossy().into_owned();
        for n in ["D.", "E "] {
            assert_eq!(resolve(&at(n), None), place(&d.row("", n)), "{n:?}");
            assert_eq!(resolve(n, Some(&d.0)), place(&d.row("", n)), "{n:?}");
        }
        for s in [r"D.\in", r"cil\..\D.\in\.", "D./in/"] {
            assert_eq!(resolve(&at(s), None), place(&d.row("D.", "in")), "{s}");
        }
        assert_eq!(resolve("..", Some(&d.row("", "D."))), place(&d.0));
        assert_eq!(resolve(&at("x."), None), Found::File(d.row("", "x.")));
        assert_eq!(parse(&format!("/select,\"{}\"", at("x.")), &d.0), Target::Open { loc: Loc::Folder(d.0.clone()), select: Some("x.".into()) });
        assert_eq!(parse(&format!("\"{}\"", at("E ")), &d.0), Target::Open { loc: Loc::Folder(d.row("", "E ")), select: None });
    }
    // Typed into the field, whose space at the end is mostly a slip: only such a folder keeps it.
    let e = d.0.join("E ").to_string_lossy().into_owned();
    let mut app = Box::new(App::new(Loc::Folder(d.0.clone())));
    app.offscreen = true;
    crate::address::enter(&mut app, &e, crate::address::How::Here);
    assert_eq!(app.tab().loc, Loc::Folder(d.row("", "E ")));
    assert!(!crate::history::list(crate::history::Kind::Address).iter().any(|s| s == e.trim()));
    // The twin by its own name, and by Windows' way of reading a name that is not there.
    d.fill(&[r"D\a"]);
    for n in ["D", "D.", "D "] {
        assert_eq!(resolve(&d.0.join(n).to_string_lossy(), None), place(&d.0.join("D")), "{n:?}");
    }
    assert_eq!(existing(&format!(r"\\?\{}", d.0.join("D").display()), &d.0), Some(d.0.join("D")));
}

/// Nothing is unpacked from the archive's twin, nor changed in it.
#[test]
fn an_archive_in_such_a_folder_is_not_opened_as_its_twin() {
    let d = Dir::new("archive");
    d.fill(&[r"D\a.txt", r"D.\b.txt"]);
    let zip = |n: &[u8]| crate::listing::tests::zip(&[(n, 0)]);
    std::fs::write(d.row("", "D").join("a.zip"), zip(b"twin.txt")).unwrap();
    std::fs::write(d.row("", "D.").join("a.zip"), zip(b"own.txt")).unwrap();
    let p = d.row("D.", "a.zip");
    let shell = |p: &Path| crate::open::as_folder(p).map(|l| match l {
        Loc::Shell { id, .. } => crate::shellns::list(HWND::default(), &id, true).map(|v| v.into_iter().map(|e| e.name).collect::<Vec<_>>()),
        l => panic!("{l:?}"),
    });
    assert_eq!(shell(&d.row("D", "a.zip")), Some(Ok(vec!["twin.txt".into()])));
    // (It finds nothing there by the exact path: seen, not documented.)
    assert_eq!(shell(&p), None);
    assert_eq!(crate::open::place(&p), None);
    let mut app = Box::new(App::new(Loc::Folder(d.row("", "D."))));
    app.offscreen = true;
    app.reload(None);
    let was = |d: &Dir| (fsys::list_all(&d.row("", "D")).unwrap().len(), fsys::list_all(&d.row("", "D.")).unwrap().len());
    let before = was(&d);
    for f in [crate::archive::unpack, crate::open::browse] {
        ops::said();
        f(&mut app, p.clone());
        assert!(ops::said().contains(INSIDE) || app.status_note.take().is_some_and(|n| n.text.contains(INSIDE)));
    }
    assert_eq!((was(&d), app.tab().loc.clone()), (before, Loc::Folder(d.row("", "D."))));
}

/// Asked for by the exact path the shell finds nothing at all (seen, not documented): a plain icon, not
/// the picture of the twin.
#[test]
fn no_thumbnail_is_the_one_of_the_twin() {
    let _com = crate::picture::tests::com();
    let d = Dir::new("thumbs");
    d.fill(&[r"D\x", r"D.\x", r"E\x", r"E \x"]);
    let files = [r"D\a.jpg", r"D.\a.jpg", r"E\a.jpg", r"E \a.jpg", "b.jpg", "b.jpg.", "c.jpg", "c.jpg "];
    for (k, n) in files.iter().enumerate() {
        std::fs::write(real(&d.0).join(n), crate::picture::tests::jpeg(None, [40, 60][k % 2], 24)).unwrap();
        let size = crate::thumbs::load(&fsys::named(&d.0.join(n)), 256, false, true).map(|i| i.w);
        assert_eq!(size, [Some(40), None][k % 2], "{n:?}");
    }
}
