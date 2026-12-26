//! „Zabalit do jiného formátu“: what goes in comes out, nothing is lost and no half archive stays.
use super::super::*;
use super::tests::Bench;
use crate::archive::{pack_as, unpack_into};
use crate::pack::{Format, can, pack};
use crate::progress::{self, Plan};
use std::os::windows::fs::OpenOptionsExt;

const NONE: HWND = HWND(std::ptr::null_mut());

/// `f` as the thread of an operation runs it.
fn op<R>(f: impl FnOnce() -> R) -> R {
    progress::work(&progress::begin(NONE, "zabalení".into(), None, Plan::default()), |_| f())
}

/// Names of any script, empty files and folders, a path longer than Windows used to take, times; Windows' own
/// archive folder reads them back.
#[test]
fn seven_zip_and_tar_keep_everything() {
    assert!(can(), "this Windows has the library");
    let mut b = Bench::new("pack");
    let deep = format!("Příliš žluťoučký/{}/{}", "a".repeat(120), "b".repeat(120));
    let big: String = (0..300_000u64).map(|i| char::from(b'a' + (i * i % 23) as u8)).collect();
    let files = [("Příliš žluťoučký/kůň.txt", "ahoj"), ("Příliš žluťoučký/日本語/🐎.txt", "uma"), ("Příliš žluťoučký/prázdný.txt", ""), ("Příliš žluťoučký/velký.bin", &big), ("sám.txt", "x")];
    files.iter().for_each(|(n, t)| drop(b.w(n, t)));
    std::fs::create_dir_all(b.p(&deep)).unwrap();
    std::fs::write(b.p(&deep).join("dole.txt"), "dole").unwrap();
    std::fs::create_dir(b.p("Příliš žluťoučký/prázdná")).unwrap();
    std::fs::create_dir(b.p("jinde")).unwrap();
    std::fs::write(b.p("jinde/cizí.txt"), "cizí").unwrap();
    let made = crate::helper::quiet("cmd").args(["/c", "mklink", "/J"]).arg(b.p("Příliš žluťoučký/odkaz")).arg(b.p("jinde")).output().unwrap();
    assert!(made.status.success());
    let then = std::fs::metadata(b.p("sám.txt")).unwrap().modified().unwrap();
    for f in [Format::SevenZip, Format::Tar] {
        b.select(&["Příliš žluťoučký", "sám.txt"]);
        let dir = b.root.file_name().unwrap().to_string_lossy().into_owned();
        let had = b.tree_names(".");
        pack_as(&mut b.app, Some(f));
        let zip = b.p(&format!("{dir}.{}", f.ext()));
        assert!(zip.is_file(), "{:?}", b.tree_names("."));
        assert_eq!(b.note(), "Vynechány jsou odkazy jinam (1).");
        b.select(&["sám.txt", "Příliš žluťoučký"]);
        pack_as(&mut b.app, Some(f));
        assert!(b.p(&format!("{dir} (2).{}", f.ext())).is_file(), "never over an existing one");
        assert_eq!(b.tree_names(".").len(), had.len() + 2, "nothing lies aside");
        std::fs::create_dir_all(b.p("ven")).unwrap();
        let out = unpack_into(NONE, &zip, &b.p("ven"), false).unwrap().unwrap();
        for (n, t) in files {
            assert_eq!(std::fs::read_to_string(out.join(n.replace('/', r"\"))).unwrap_or_else(|e| format!("{n}: {e}")), t, "{f:?}");
        }
        assert_eq!(std::fs::read_to_string(out.join(&deep).join("dole.txt")).unwrap(), "dole");
        assert!(out.join(r"Příliš žluťoučký\prázdná").is_dir() && !out.join(r"Příliš žluťoučký\odkaz").exists());
        let now = std::fs::metadata(out.join("sám.txt")).unwrap().modified().unwrap();
        let off = now.duration_since(then).unwrap_or_else(|e| e.duration());
        assert!(off.as_secs() <= 2, "{f:?} {off:?}");
        std::fs::remove_dir_all(format!(r"\\?\{}", b.p("ven").display())).unwrap();
        for k in ["", " (2)"] {
            // Windows' archive folder opens it with a handle that programs started meanwhile inherit: a
            // console tool of another test keeps it until it ends.
            let (zip, since) = (b.p(&format!("{dir}{k}.{}", f.ext())), std::time::Instant::now());
            while let Err(e) = std::fs::remove_file(&zip) {
                assert!(e.raw_os_error() == Some(32) && since.elapsed().as_secs() < 10, "{e}");
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
    std::fs::remove_dir(b.p("Příliš žluťoučký/odkaz")).unwrap();
    std::fs::remove_dir_all(format!(r"\\?\{}", b.p("Příliš žluťoučký").display())).unwrap();
}

/// Photos and films go the quick way, which Windows reads as well.
#[test]
fn packed_kinds_are_packed_too() {
    let b = Bench::new("packjpg");
    let text = "ne tak docela náhodné ".repeat(20_000);
    b.w("s/foto.JPG", &text);
    b.w("s/a.txt", "a");
    let made = op(|| pack(NONE, &b.root, "x", Format::SevenZip, &[b.p("s")])).unwrap().unwrap();
    let out = unpack_into(NONE, &made.path, &b.root, false).unwrap().unwrap();
    assert_eq!(std::fs::read_to_string(out.join(r"s\foto.JPG")).unwrap(), text);
}

/// A file somebody holds, and a stop anywhere: no archive, nothing aside, the reason with the name.
#[test]
fn a_packing_that_fails_or_stops_leaves_nothing() {
    let b = Bench::new("packbad");
    for i in 0..3 {
        b.w(&format!("s/{i}.txt"), &"text ".repeat(300_000));
    }
    let (before, all) = (b.tree_names("."), [b.p("s")]);
    for f in [Format::SevenZip, Format::Tar] {
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(b.p("s/1.txt")).unwrap();
        let e = op(|| pack(NONE, &b.root, "x", f, &all)).err().unwrap();
        assert!(e.starts_with("„1.txt“ nelze přečíst: ") && e.ends_with(". Archiv nevznikl."), "{e}");
        drop(held);
        for n in [1, 3, 6, 9] {
            let r = op(|| {
                progress::tests::cancel_at(n);
                pack(NONE, &b.root, "x", f, &all)
            });
            assert!(matches!(r, Ok(None)), "{f:?} {n}");
            assert_eq!(b.tree_names("."), before, "{f:?} {n}");
        }
        assert!(op(|| pack(NONE, &b.p("není"), "x", f, &all)).err().unwrap().starts_with("Archiv tu nelze vytvořit: "));
    }
    assert_eq!(b.tree_names("."), before);
}

/// What is only in the cloud is not fetched without a word, nor left out without one.
#[test]
fn files_in_the_cloud_are_asked_about() {
    let b = Bench::new("packfar");
    let p = b.w("s/v cloudu.txt", "x");
    assert!(crate::helper::quiet("attrib").arg("+O").arg(&p).status().unwrap().success());
    let before = b.tree_names(".");
    assert!(matches!(op(|| pack(NONE, &b.root, "x", Format::SevenZip, &[b.p("s")])), Ok(None)), "the answer was no");
    assert_eq!(b.tree_names("."), before);
    ops::tests::ANSWER.set(Some(Box::new(|| 100)));
    assert!(op(|| pack(NONE, &b.root, "x", Format::SevenZip, &[b.p("s")])).unwrap().is_some());
    ops::tests::ANSWER.set(None);
}
