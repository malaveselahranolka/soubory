//! „Sloučit do PDF“ and „Vytvořit PDF“ as the menu, the palette and the sheet run them, with undo.
use super::super::*;
use super::picture_tests::{a_bmp, listed};
use super::tests::Bench;
use crate::actions::merge::{self, Is};
use crate::actions::tests::ANSWER;
use crate::app::Hit;
use crate::pdfmerge;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

/// A document of empty pages, with more in its catalog and its trailer.
fn pdf(pages: usize, catalog: &str, trailer: &str) -> Vec<u8> {
    let kids: String = (0..pages).map(|k| format!("{} 0 R ", k + 3)).collect();
    let mut all = vec![format!("<</Type/Catalog/Pages 2 0 R{catalog}>>"), format!("<</Type/Pages/Count {pages}/Kids[{kids}]/MediaBox[0 0 200 300]>>")];
    all.resize(pages + 2, "<</Type/Page/Parent 2 0 R>>".into());
    let (mut s, mut table) = (String::from("%PDF-1.7\n"), format!("xref\n0 {}\n0000000000 65535 f \n", pages + 3));
    for (i, o) in all.iter().enumerate() {
        table += &format!("{:010} 00000 n \n", s.len());
        s += &format!("{} 0 obj\n{o}\nendobj\n", i + 1);
    }
    let at = s.len();
    format!("{s}{table}trailer\n<</Size {}/Root 1 0 R{trailer}>>\nstartxref\n{at}\n%%EOF\n", pages + 3).into_bytes()
}

const LOCKED: &str = "/Encrypt<</Filter/Standard/V 1/R 2/P -4>>";
const ATTACHED: &str = "/Names<</EmbeddedFiles<</Names[(a.txt)<</Type/Filespec/F(a.txt)>>]>>>>";

fn pages(p: &Path) -> usize {
    pdfmerge::look(p, &|| false).unwrap()
}

/// What the rows say, as a reader hears them.
fn said(b: &Bench) -> Vec<String> {
    merge::controls(&b.app).into_iter().filter(|c| c.picked.is_some()).map(|c| c.name).collect()
}

fn opened(b: &mut Bench, names: &[&str]) {
    b.select(names);
    b.note();
    run_command(&mut b.app, C_MERGE);
    assert_eq!((b.note().as_str(), b.app.merge.is_some()), ("", true));
}

fn press(b: &mut Bench, keys: &[(VIRTUAL_KEY, bool)]) {
    keys.iter().for_each(|k| assert!(b.app.key(k.0, k.1, false, false)));
}

/// Four that can be merged, and two that cannot.
fn bench(tag: &str) -> Bench {
    let b = Bench::new(tag);
    b.put("a.pdf", &pdf(12, "", ""));
    b.put("b.bmp", &a_bmp());
    b.put("c.pdf", &pdf(1, ATTACHED, ""));
    b.put("d.pdf", &pdf(2, "", LOCKED));
    b.put("e.pdf", b"nic");
    b.put("f.pdf", &pdf(3, "", ""));
    b
}
const ALL: [&str; 6] = ["a.pdf", "b.bmp", "c.pdf", "d.pdf", "e.pdf", "f.pdf"];

#[test]
fn the_menu_offers_a_merge_for_pictures_and_pdfs() {
    let mut b = bench("merge-menu");
    b.put("g.txt", b"");
    b.put("h.jpg", b"");
    std::fs::create_dir(b.p("i.pdf")).unwrap();
    for (names, id) in [(&["a.pdf", "c.pdf"][..], Some(C_MERGE)), (&["a.pdf", "b.bmp"], Some(C_MERGE)), (&["b.bmp", "h.jpg"], Some(C_MERGE)), (&["b.bmp"], Some(C_TO_PDF)), (&["a.pdf"], None), (&["a.pdf", "g.txt"], None), (&["a.pdf", "i.pdf"], None), (&[], None)] {
        b.select(names);
        assert_eq!(crate::actions::rows(&b.app).last().copied().flatten().map(|r| r.0), id, "{names:?}");
        menudev::log();
        item_menu(&mut b.app, POINT::default());
        let log = menudev::log();
        let has = |s: &str| log.lines().any(|l| l.trim_start().starts_with(s));
        assert_eq!((has("Rychlé akce"), has("Sloučit do PDF…"), has("Vytvořit PDF")), (id.is_some(), id == Some(C_MERGE), id == Some(C_TO_PDF)), "{names:?}\n{log}");
        assert_eq!(has("Otočit doprava"), names.iter().all(|n| n.ends_with("bmp") || n.ends_with("jpg")) && !names.is_empty(), "{names:?}");
    }
    // From the palette, which offers it everywhere.
    for (names, note) in [(&["a.pdf", "g.txt"][..], "Vybrané jsou i jiné položky než obrázky a PDF."), (&[], "Nejdřív vyberte obrázky nebo PDF."), (&["i.pdf", "a.pdf"], "Vybrané jsou i jiné položky než obrázky a PDF."), (&["g.txt", "i.pdf"], "Nejdřív vyberte obrázky nebo PDF."), (&["a.pdf"], "Ke sloučení jsou potřeba aspoň dva soubory.")] {
        b.select(names);
        run_command(&mut b.app, C_MERGE);
        assert_eq!((b.note().as_str(), b.app.merge.is_none()), (note, true), "{names:?}");
    }
}

#[test]
fn the_files_are_merged_as_they_are_ordered_and_undo_takes_the_new_one_away() {
    let mut b = bench("merge-order");
    let was: Vec<_> = ALL.map(|n| std::fs::read(b.p(n)).unwrap()).into();
    opened(&mut b, &ALL);
    assert_eq!(b.app.merge.as_ref().unwrap().title(), "Sloučit do PDF: 6 souborů");
    assert_eq!(said(&b), ["1 z 6, a.pdf, 12 stránek", "2 z 6, b.bmp, obrázek", "3 z 6, c.pdf, 1 stránka", "4 z 6, d.pdf, zabezpečené", "5 z 6, e.pdf, nejde přečíst", "6 z 6, f.pdf, 3 stránky"]);
    // The first one goes below the picture, the last one to the front.
    press(&mut b, &[(VK_UP, true), (VK_DOWN, true), (VK_END, false), (VK_DOWN, true)]);
    press(&mut b, &[(VK_UP, true); 5]);
    assert_eq!(said(&b).iter().map(|s| &s[7..12]).collect::<Vec<_>>(), ["f.pdf", "b.bmp", "a.pdf", "c.pdf", "d.pdf", "e.pdf"]);
    press(&mut b, &[(VK_RETURN, false)]);
    let name = format!("{}.pdf", ops::name(&b.root));
    let new = b.p(&name);
    assert_eq!((b.app.merge.is_none(), b.note().as_str(), b.picked()), (true, "V PDF chybí 2 soubory: „d.pdf“ (zabezpečené) a „e.pdf“ (nejde přečíst).\nPřílohy souboru „c.pdf“ se nepřenesly.", vec![name]));
    assert_eq!(pages(&new), 3 + 1 + 12 + 1);
    // Its bookmarks are the names of the files, in their order.
    let text = std::fs::read(&new).unwrap();
    let at = |s: &str| {
        let utf16: String = s.encode_utf16().map(|u| format!("{u:04X}")).collect();
        let plain = format!("({s})");
        text.windows(plain.len()).position(|w| w == plain.as_bytes()).or_else(|| text.windows(utf16.len()).position(|w| w.eq_ignore_ascii_case(utf16.as_bytes())))
    };
    if let (Some(f), Some(b), Some(a), Some(c)) = (at("f"), at("b"), at("a"), at("c")) {
        assert!(f < b && b < a && a < c);
    } else {
        panic!("no bookmarks");
    }
    assert_eq!(b.undo(), "Vráceno: sloučení 4 souborů do PDF");
    assert_eq!(b.names(), ALL);
    b.redo();
    assert_eq!(pages(&new), 17);
    b.undo();
    assert!(ALL.iter().zip(&was).all(|(n, w)| std::fs::read(b.p(n)).unwrap() == *w), "the originals");
}

/// What has the name already stays, in the folder and where only an administrator may write.
#[test]
fn a_taken_name_stays_as_it_is() {
    let mut b = bench("merge-name");
    let name = ops::name(&b.root);
    b.w(&format!("{name}.pdf"), "somebody's");
    b.w("b.pdf", "somebody's");
    for denied in [false, true] {
        if denied {
            b.w("bez práv", "");
        }
        for (names, id, new, undone) in [(&["a.pdf", "f.pdf"][..], C_MERGE, format!("{name} (2).pdf"), "Vráceno: sloučení 2 souborů do PDF".to_string()), (&["b.bmp"], C_TO_PDF, "b (2).pdf".into(), "Vráceno: vytvoření PDF z „b.bmp“".into())] {
            b.select(names);
            b.note();
            run_command(&mut b.app, id);
            if id == C_MERGE {
                press(&mut b, &[(VK_RETURN, false)]);
            }
            assert_eq!((b.note().as_str(), b.picked()), ("", vec![new.clone()]), "{denied}");
            assert_eq!(pages(&b.p(&new)), if id == C_MERGE { 15 } else { 1 });
            assert_eq!(b.undo(), undone);
            assert!(!b.p(&new).exists());
        }
        for n in [format!("{name}.pdf"), "b.pdf".into()] {
            assert_eq!(std::fs::read(b.p(&n)).unwrap(), b"somebody's");
        }
    }
    assert!(b.names().iter().all(|n| !n.starts_with("~fm-")));
}

/// Between the list and the merge: one that is gone is named, and nothing is left of the new file.
/// One that has changed goes in as it is now.
#[test]
fn files_that_change_meanwhile() {
    let mut b = bench("merge-gone");
    opened(&mut b, &["a.pdf", "c.pdf", "f.pdf"]);
    b.put("f.pdf", &pdf(5, "", ""));
    std::fs::remove_file(b.p("c.pdf")).unwrap();
    press(&mut b, &[(VK_END, false), (VK_UP, true), (VK_UP, true), (VK_RETURN, false)]);
    assert_eq!(b.note(), "PDF se nepodařilo vytvořit: „c.pdf“ – nejde přečíst.");
    // The order that the user made is not lost with it.
    assert!(b.app.merge.is_some(), "the sheet is back");
    assert_eq!(said(&b), ["1 z 3, f.pdf, 3 stránky", "2 z 3, a.pdf, 12 stránek", "3 z 3, c.pdf, nejde přečíst"]);
    assert_eq!((merge::focused(&b.app), b.app.merge.as_ref().unwrap().line().as_str()), (Some(merge::C_ROW + 2), "1 soubor se nesloučí"));
    press(&mut b, &[(VK_ESCAPE, false)]);
    assert_eq!((b.names(), crate::undo::next(true)), (["a.pdf", "b.bmp", "d.pdf", "e.pdf", "f.pdf"].map(String::from).to_vec(), None));
    opened(&mut b, &["a.pdf", "f.pdf"]);
    b.put("f.pdf", &pdf(6, "", ""));
    press(&mut b, &[(VK_RETURN, false)]);
    assert_eq!(pages(&b.p(&format!("{}.pdf", ops::name(&b.root)))), 18);
}

/// Nothing is merged before every row is read, nor with fewer than two.
#[test]
fn a_merge_waits_for_its_files() {
    let mut b = bench("merge-few");
    opened(&mut b, &["a.pdf", "d.pdf", "e.pdf"]);
    let ok = |b: &Bench| merge::control(&b.app, merge::C_OK).unwrap().on;
    assert!(!ok(&b));
    press(&mut b, &[(VK_RETURN, false)]);
    assert_eq!((b.note().as_str(), b.app.merge.is_some()), ("Ke sloučení jsou potřeba aspoň dva soubory.", true));
    press(&mut b, &[(VK_ESCAPE, false)]);
    opened(&mut b, &["a.pdf", "f.pdf", "c.pdf"]);
    assert!(ok(&b));
    b.app.merge.as_mut().unwrap().rows[2].is = Is::Loading;
    assert!(!ok(&b) && said(&b)[2] == "3 z 3, f.pdf, Načítá se…");
    press(&mut b, &[(VK_RETURN, false)]);
    assert_eq!((b.note().as_str(), b.app.merge.is_some()), ("Soubory se ještě načítají.", true));
    // Esc also while they load; the reading ends with it.
    press(&mut b, &[(VK_ESCAPE, false)]);
    assert_eq!((b.app.merge.is_none(), b.names().len(), crate::undo::next(true)), (true, 6, None));
}

/// From a search the new file goes into the searched folder, from the shelf beside the first one; the
/// note says where. With that folder in the other pane it is selected there.
#[test]
fn files_from_several_folders() {
    let mut b = Bench::new("merge-places");
    for p in ["Dovolená/a.pdf", "Jinde/c.pdf"] {
        b.put(p, &pdf(2, "", ""));
    }
    let root = b.root.clone();
    let go = |b: &mut Bench, loc: Loc, files: &[&str]| {
        listed(b, loc, files);
        run_command(&mut b.app, C_MERGE);
        press(b, &[(VK_RETURN, false)]);
        b.note()
    };
    let both = ["Dovolená/a.pdf", "Jinde/c.pdf"];
    let here = ops::name(&root);
    assert_eq!(go(&mut b, Loc::Search { text: "a".into(), scope: Some(root.clone()) }, &both), format!("Uloženo do složky „{here}“."));
    assert!(b.p(&format!("{here}.pdf")).exists());
    assert_eq!(go(&mut b, Loc::Shelf, &both), "Uloženo do složky „Dovolená“.");
    assert_eq!(b.tree_names("Dovolená"), ["Dovolená.pdf", "a.pdf"]);
    let dir = b.p("Jinde");
    listed(&mut b, Loc::Shelf, &["Jinde/c.pdf", "Dovolená/a.pdf"]);
    crate::panes::open(&mut b.app, Loc::Folder(dir));
    assert_eq!(go(&mut b, Loc::Shelf, &["Jinde/c.pdf", "Dovolená/a.pdf"]), "");
    assert_eq!((b.app.cur, b.app.tabs[1].selected_paths()), (0, vec![b.p("Jinde/Jinde.pdf")]));
}

/// Nothing is opened before the user has said yes, and without it nothing happens.
#[test]
fn files_that_are_only_online_are_asked_about() {
    let mut b = bench("merge-cloud");
    b.select(&["a.pdf", "b.bmp", "c.pdf"]);
    let far = |b: &mut Bench, name: &str| b.app.tab_mut().entries.iter_mut().filter(|e| e.name == name).for_each(|e| e.attrs |= 0x40_0000);
    far(&mut b, "a.pdf");
    far(&mut b, "c.pdf");
    let ask = "2 soubory jsou jen v cloudu. Stáhnout je a pokračovat?";
    ANSWER.set(Some((ask, false)));
    run_command(&mut b.app, C_MERGE);
    assert_eq!((b.app.merge.is_none(), b.note().as_str()), (true, ""));
    ANSWER.set(Some((ask, true)));
    run_command(&mut b.app, C_MERGE);
    assert_eq!((ANSWER.take(), said(&b).len()), (None, 3));
    press(&mut b, &[(VK_ESCAPE, false)]);
    b.select(&["b.bmp"]);
    far(&mut b, "b.bmp");
    ANSWER.set(Some(("1 soubor je jen v cloudu. Stáhnout ho a pokračovat?", false)));
    run_command(&mut b.app, C_TO_PDF);
    assert_eq!((b.note().as_str(), b.names().len()), ("", 6));
}

/// A busy drive that only takes a break costs no row; one that stays silent is not asked at all.
#[test]
fn a_silent_drive() {
    let mut b = bench("merge-silent");
    opened(&mut b, &["a.pdf", "d.pdf", "f.pdf"]);
    // One that was silent to the end is not waited for again, until something was read from it: also a file
    // with a password.
    let drive = crate::links::key(&b.root).unwrap();
    for (row, silent, breaks, says, after) in [(0, false, 2, "1 z 3, a.pdf, 12 stránek", false), (0, true, 1, "1 z 3, a.pdf, 12 stránek", false), (0, true, usize::MAX, "1 z 3, a.pdf, nejde přečíst", true), (1, true, 0, "2 z 3, d.pdf, zabezpečené", false)] {
        let m = b.app.merge.as_mut().unwrap();
        m.rows[row].is = Is::Loading;
        m.silent = silent.then(|| drive.clone()).into_iter().collect();
        fsys::HANGS.set(breaks);
        merge::load(&mut b.app);
        fsys::HANGS.set(0);
        assert_eq!((said(&b)[row].as_str(), !b.app.merge.as_ref().unwrap().silent.is_empty()), (says, after));
    }
    press(&mut b, &[(VK_ESCAPE, false)]);
    let far = PathBuf::from(r"V:\");
    fsys::hangs(&far, true);
    let rows = ["a.pdf", "b.jpg"].map(|n| fsys::Entry { full: Some(far.join(n)), attrs: 0x20, ..crate::app::tests::test_entry(n) });
    b.app.tab_mut().loc = Loc::Shelf;
    b.app.fill(rows.into());
    for (all, id) in [(true, C_MERGE), (false, C_TO_PDF)] {
        if all { b.app.tab_mut().sel.select_all() } else { b.app.tab_mut().sel.select_only(1) }
        run_command(&mut b.app, id);
        assert_eq!((b.note().as_str(), b.app.merge.is_none()), (HUNG, true));
    }
    fsys::hangs(&far, false);
}

#[test]
fn places_without_files_of_their_own_offer_no_merge() {
    let mut b = bench("merge-nowhere");
    for loc in [Loc::Home, Loc::Duplicates(b.root.clone())] {
        listed(&mut b, loc.clone(), &["a.pdf", "b.bmp"]);
        assert_eq!(crate::actions::rows(&b.app), []);
        for id in [C_MERGE, C_TO_PDF] {
            run_command(&mut b.app, id);
            assert_eq!((b.note().as_str(), b.app.merge.is_none(), b.names().len()), (loc.refusal().unwrap(), true, 6));
        }
    }
}

/// So many files read are no result: there is none.
#[test]
fn a_stopped_merge_leaves_nothing() {
    let mut b = bench("merge-stop");
    opened(&mut b, &["a.pdf", "f.pdf"]);
    b.w("dost", "");
    let (tx, rx) = std::sync::mpsc::channel();
    crate::progress::hook_next(move |o| drop(tx.send(o.sources())));
    press(&mut b, &[(VK_RETURN, false)]);
    assert_eq!(b.note(), "Zastaveno.");
    // Whoever deletes one of them meanwhile waits for it.
    assert_eq!(rx.recv().unwrap(), [b.p("a.pdf"), b.p("f.pdf")]);
    assert_eq!((b.names().len(), crate::undo::next(true)), (7, None));
}

/// A fault of fm's own in the middle of it ends the merge, not fm, and is said.
#[test]
fn a_merge_that_breaks_down_is_said() {
    let mut b = bench("merge-panic");
    opened(&mut b, &["a.pdf", "f.pdf"]);
    b.w("pád", "");
    press(&mut b, &[(VK_RETURN, false)]);
    assert_eq!((b.note().as_str(), b.app.merge.is_some()), ("PDF se nepodařilo vytvořit.", true));
}

/// Cancelled while a drive is silent: that is no fault of the file that was to be read next.
#[test]
fn a_merge_stopped_at_a_silent_drive() {
    let mut b = bench("merge-stop-silent");
    opened(&mut b, &["a.pdf", "f.pdf"]);
    b.w("dost", "");
    b.w("ticho", "");
    press(&mut b, &[(VK_RETURN, false)]);
    assert_eq!((b.note().as_str(), b.app.merge.is_none()), ("Zastaveno.", true));
}

/// What stays out is also said where its row is out of sight, before the merge and after it.
#[test]
fn what_stays_out_of_a_long_list_is_said() {
    let mut b = Bench::new("merge-out");
    for k in 0..30 {
        b.put(&format!("{k:02}.pdf"), &pdf(1, "", if k == 20 { LOCKED } else { "" }));
    }
    let names: Vec<String> = (0..30).map(|k| format!("{k:02}.pdf")).collect();
    let names: Vec<_> = names.iter().map(|n| &**n).collect();
    opened(&mut b, &names[..20]);
    assert_eq!(b.app.merge.as_ref().unwrap().line(), "");
    press(&mut b, &[(VK_ESCAPE, false)]);
    opened(&mut b, &names);
    let m = b.app.merge.as_mut().unwrap();
    assert_eq!((m.line().as_str(), m.title().as_str()), ("1 soubor se nesloučí", "Sloučit do PDF: 30 souborů"));
    let was: Vec<_> = m.rows.iter().map(|r| r.is).collect();
    for (n, line) in [(3, "3 soubory se nesloučí"), (5, "5 souborů se nesloučí")] {
        m.rows[..n - 1].iter_mut().for_each(|r| r.is = Is::Out("portfolio"));
        assert_eq!(m.line(), line);
    }
    m.rows.iter_mut().zip(was).for_each(|(r, is)| r.is = is);
    press(&mut b, &[(VK_RETURN, false)]);
    let n = b.app.status_note.clone().unwrap();
    // It is there until somebody has read it, however long the merge took.
    assert_eq!((n.text.as_str(), n.bad, n.kept), ("V PDF chybí „20.pdf“ (zabezpečené).", true, true));
    assert!(b.app.key(VK_ESCAPE, false, false, false) && b.app.status_note.is_none());
    // One that only passes by leaves Esc to the list.
    b.app.note("Hotovo");
    b.app.key(VK_ESCAPE, false, false, false);
    assert!(b.app.status_note.is_some());
}

/// One sentence for all files with the same loss, and every one of them is named.
#[test]
fn what_got_lost_is_said_of_every_file() {
    let mut b = Bench::new("merge-lost");
    let names = ["a.pdf", "b.pdf", "c.pdf", "d.pdf", "e.pdf"];
    names.iter().for_each(|n| drop(b.put(n, &pdf(1, ATTACHED, ""))));
    opened(&mut b, &names);
    press(&mut b, &[(VK_RETURN, false)]);
    let n = b.app.status_note.clone().unwrap();
    assert_eq!((n.text.as_str(), n.kept), ("Přílohy 5 souborů se nepřenesly: „a.pdf“, „b.pdf“, „c.pdf“, „d.pdf“ a „e.pdf“.", true));
}

/// Together they are more than the engine takes: that is known before the merge.
#[test]
fn files_that_are_too_large_together() {
    let mut b = bench("merge-large");
    opened(&mut b, &["a.pdf", "f.pdf", "c.pdf"]);
    let ok = |b: &Bench| (merge::control(&b.app, merge::C_OK).unwrap().on, b.app.merge.as_ref().unwrap().line());
    assert_eq!(b.app.merge.as_ref().unwrap().rows[0].size, std::fs::metadata(b.p("a.pdf")).unwrap().len());
    let two = |b: &mut Bench, last: u64| b.app.merge.as_mut().unwrap().rows.iter_mut().zip([1 << 29, (1 << 29) - 1000, last]).for_each(|(r, n)| r.size = n);
    two(&mut b, 1000);
    assert_eq!(ok(&b), (true, String::new()));
    two(&mut b, 1001);
    assert_eq!(ok(&b), (false, "Příliš velké, nejvýš 1 GB".into()));
    press(&mut b, &[(VK_RETURN, false)]);
    assert_eq!((b.note().as_str(), b.app.merge.is_some()), ("Soubory jsou dohromady příliš velké, sloučit jde nejvýš 1 GB.", true));
}

/// A download can take minutes: it has to be seen, and there has to be a way to cancel it.
#[test]
fn a_download_is_part_of_the_progress() {
    use windows::Win32::Storage::FileSystem::*;
    let mut b = bench("merge-download");
    let p = b.p("b.bmp");
    let w = fsys::wide(&p.to_string_lossy());
    let mark = move |a: FILE_FLAGS_AND_ATTRIBUTES| unsafe { SetFileAttributesW(windows::core::PCWSTR(w.as_ptr()), a) }.unwrap();
    let steps = [false, true].map(|far| {
        mark(if far { FILE_ATTRIBUTE_OFFLINE } else { FILE_ATTRIBUTE_NORMAL });
        b.select(&["b.bmp"]);
        ANSWER.set(far.then_some(("1 soubor je jen v cloudu. Stáhnout ho a pokračovat?", true)));
        let (tx, rx) = std::sync::mpsc::channel();
        let mark = mark.clone();
        // (The download takes the mark away.)
        crate::progress::hook_next(move |_| {
            mark(FILE_ATTRIBUTE_NORMAL);
            tx.send(()).unwrap();
        });
        run_command(&mut b.app, C_TO_PDF);
        assert!(b.p("b.pdf").exists() && b.note().is_empty());
        std::fs::remove_file(b.p("b.pdf")).unwrap();
        rx.iter().count()
    });
    assert_eq!(steps[1], steps[0] + 1);
}

/// The disk stops in the middle of a file: the rows behind it are read all the same.
#[test]
fn a_read_that_never_ends_costs_only_its_row() {
    let mut b = bench("merge-stuck");
    merge::tests::STUCK.set(true);
    opened(&mut b, &["a.pdf", "c.pdf", "f.pdf"]);
    assert_eq!(said(&b), ["1 z 3, a.pdf, nejde přečíst", "2 z 3, c.pdf, 1 stránka", "3 z 3, f.pdf, 3 stránky"]);
    assert!(merge::control(&b.app, merge::C_OK).unwrap().on);
}

/// Enter on a focused button presses that button, as Space does.
#[test]
fn enter_presses_the_button_with_the_keyboard() {
    for key in [VK_SPACE, VK_RETURN] {
        let mut b = bench("merge-enter");
        opened(&mut b, &["a.pdf", "c.pdf", "f.pdf"]);
        let first = |b: &Bench| said(b).first().map(|s| s[7..12].to_string());
        press(&mut b, &[(VK_DOWN, false), (VK_TAB, false), (key, false)]);
        assert_eq!(first(&b).as_deref(), Some("c.pdf"));
        // It is at the top already: nothing happens.
        press(&mut b, &[(key, false)]);
        assert_eq!(first(&b).as_deref(), Some("c.pdf"));
        press(&mut b, &[(VK_TAB, false), (key, false)]);
        assert_eq!(first(&b).as_deref(), Some("a.pdf"));
        press(&mut b, &[(VK_TAB, false), (VK_TAB, false), (key, false)]);
        assert!(b.app.merge.is_none() && b.p(&format!("{}.pdf", ops::name(&b.root))).exists());
    }
}

/// Quick clicks each move the row (win.rs drops the second press of a pair when told so); on what closes
/// the sheet the second one must not reach the list below.
#[test]
fn only_a_button_that_closes_the_sheet_eats_a_double_click() {
    let mut b = bench("merge-clicks");
    for (code, eats) in [(merge::C_DOWN, false), (merge::C_UP, false), (merge::C_ROW + 1, false), (merge::C_CANCEL, true), (merge::C_OK, true)] {
        opened(&mut b, &["a.pdf", "f.pdf"]);
        b.app.eat_dblclk = false;
        b.app.activate(Hit::Merge(code));
        assert_eq!(b.app.eat_dblclk, eats, "{code}");
        merge::close(&mut b.app);
    }
}

#[test]
fn hundreds_of_rows_are_reached_by_keyboard_and_mouse() {
    let mut b = Bench::new("merge-many");
    let names: Vec<String> = (0..300).map(|k| format!("{k:03}.pdf")).collect();
    names.iter().for_each(|n| drop(b.put(n, &pdf(1, "", ""))));
    opened(&mut b, &names.iter().map(|n| &**n).collect::<Vec<_>>());
    for (w, h) in [(1000.0, 700.0), (420.0, 320.0)] {
        (b.app.w, b.app.h) = (w, h);
        b.app.relayout();
        for (key, row) in [(VK_HOME, 0), (VK_END, 299), (VK_UP, 298), (VK_DOWN, 299), (VK_DOWN, 299), (VK_HOME, 0), (VK_UP, 0)] {
            press(&mut b, &[(key, false)]);
            let all = merge::controls(&b.app);
            let on = all.iter().find(|c| c.picked == Some(true)).unwrap();
            assert_eq!((on.code, on.at.h, merge::focused(&b.app)), (merge::C_ROW + row, 28.0, Some(on.code)), "in full in view");
            assert_eq!(on.name, format!("{} z 300, {row:03}.pdf, 1 stránka", row + 1));
            for c in &all {
                assert_eq!(b.app.hit(c.at.cx(), c.at.cy()), Hit::Merge(c.code));
                assert!(c.at.x >= 0.0 && c.at.y >= 0.0 && c.at.r() <= w && c.at.b() <= h, "{} in {w} x {h}", c.name);
            }
        }
        // By mouse: the wheel, a row, and its buttons.
        let c = merge::controls(&b.app)[0].at;
        b.app.wheel(c.cx(), c.cy(), -100_000.0, false);
        assert_eq!(merge::controls(&b.app).iter().filter(|c| c.picked.is_some()).last().unwrap().code, merge::C_ROW + 299);
        let c = merge::control(&b.app, merge::C_ROW + 299).unwrap().at;
        for at in [c, merge::control(&b.app, merge::C_UP).unwrap().at, merge::control(&b.app, merge::C_DOWN).unwrap().at] {
            let hit = b.app.hit(at.cx(), at.cy());
            b.app.activate(hit);
        }
        assert_eq!(merge::control(&b.app, merge::C_ROW + 299).unwrap().name, "300 z 300, 299.pdf, 1 stránka");
        assert!(!merge::control(&b.app, merge::C_DOWN).unwrap().on);
        // Tab goes round all of it.
        let seen: Vec<_> = merge::TABS.iter().map(|_| { press(&mut b, &[(VK_TAB, false)]); merge::focused(&b.app).unwrap() }).collect();
        assert_eq!(seen, [merge::C_UP, merge::C_DOWN, merge::C_CANCEL, merge::C_OK, merge::C_ROW + 299]);
    }
    press(&mut b, &[(VK_RETURN, false)]);
    assert_eq!(pages(&b.p(&format!("{}.pdf", ops::name(&b.root)))), 300);
}

/// What a merge left out is on screen until the user has seen it: other notes come over it and go, and
/// what ends meanwhile does not take it away.
#[test]
fn what_is_missing_stays_until_the_user_has_seen_it() {
    let mut b = bench("merge-kept");
    crate::win::stand_in(&mut b.app);
    let shown = |b: &Bench| b.app.status_note.as_ref().map(|n| (n.text.clone(), n.kept));
    let one = Some(("V PDF chybí „d.pdf“ (zabezpečené).".to_string(), true));
    opened(&mut b, &["a.pdf", "f.pdf", "d.pdf"]);
    press(&mut b, &[(VK_RETURN, false)]);
    assert_eq!(shown(&b), one);
    b.app.note("Hotovo: kopírování „x“");
    assert_eq!(shown(&b), Some(("Hotovo: kopírování „x“".into(), false)));
    b.app.fail("Nejde to.");
    b.app.pass_note();
    assert_eq!(shown(&b), one);
    b.app.pass_note();
    assert_eq!(shown(&b), one, "nothing passes by");
    b.app.note("");
    assert_eq!(shown(&b), one, "nothing to say");
    // The end of an archive takes only its own note away.
    b.app.tab_mut().sel.select_only(0);
    crate::archive::pack(&mut b.app);
    b.app.pass_note();
    assert_eq!(shown(&b), one);
    // A second one that says so, too: both.
    crate::win::end_rename(&mut b.app);
    opened_over(&mut b, &["a.pdf", "f.pdf", "e.pdf"]);
    press(&mut b, &[(VK_RETURN, false)]);
    assert_eq!(shown(&b), Some(("V PDF chybí „d.pdf“ (zabezpečené).\nV PDF chybí „e.pdf“ (nejde přečíst).".into(), true)));
    // Seen: a click on what lies over it, then one on it, or Esc.
    b.app.note("Krátce.");
    for left in [true, false] {
        (b.app.w, b.app.h) = (1000.0, 700.0);
        b.app.relayout();
        let at = crate::paint::note_rect(&b.app).unwrap();
        assert_eq!(b.app.hit(at.cx(), at.cy()), Hit::Note);
        b.app.mouse_move(at.cx(), at.cy());
        b.app.mouse_down(at.cx(), at.cy(), false, false);
        b.app.mouse_up(at.cx(), at.cy(), false, false);
        assert_eq!(shown(&b).is_some_and(|n| n.1), left);
    }
    b.app.keep("Něco chybí.");
    assert!(b.app.key(VK_ESCAPE, false, false, false) && shown(&b).is_none());
}

/// [`opened`] with a note on screen.
fn opened_over(b: &mut Bench, names: &[&str]) {
    b.select(names);
    run_command(&mut b.app, C_MERGE);
    assert!(b.app.merge.is_some());
}

/// The folder below the open sheet gets another name, from another window: tab and sheet go along.
#[test]
fn the_sheet_goes_along_with_its_folder() {
    let mut b = Bench::new("merge-follow");
    for n in ["a.pdf", "b.pdf", "c.pdf"] {
        b.put(&format!("Akce/{n}"), &pdf(1, "", ""));
    }
    let (old, new) = (b.p("Akce"), b.p("Akce 2026"));
    b.app.go(Loc::Folder(old.clone()));
    opened(&mut b, &["a.pdf", "b.pdf", "c.pdf"]);
    press(&mut b, &[(VK_DOWN, true)]);
    crate::win::stand_in(&mut b.app);
    let mut other = App::new(Loc::Folder(b.root.clone()));
    other.offscreen = true;
    crate::shell::rename(&mut other, &old, "Akce 2026", |_, _, _, r| assert_eq!(r, Ok(())));
    assert_eq!(b.app.tab().loc, Loc::Folder(new.clone()));
    press(&mut b, &[(VK_RETURN, false)]);
    assert_eq!((b.note().as_str(), pages(&new.join("Akce 2026.pdf"))), ("", 3));
    let text = std::fs::read(new.join("Akce 2026.pdf")).unwrap();
    assert!(!text.is_empty() && !old.exists());
}

/// The user has opened something else before the slow folder has listed the new file: its name does not
/// take the keyboard away.
#[test]
fn no_name_field_opens_over_a_sheet() {
    let mut b = bench("merge-field");
    crate::win::stand_in(&mut b.app);
    let made = b.p("a.pdf");
    for sheet in [true, false] {
        b.app.reload(None);
        if sheet {
            crate::palette::open(&mut b.app);
            assert!(b.app.sheet_open());
        }
        show(&mut b.app, vec![made.clone()], true);
        assert_eq!((crate::win::renaming(&b.app), b.picked()), (!sheet, vec!["a.pdf".to_string()]));
        crate::win::end_rename(&mut b.app);
        // The other way to it: the list that came late.
        b.app.offscreen = false;
        b.app.tab_mut().rename_on_load = true;
        crate::app::rename_listed(&mut b.app);
        b.app.offscreen = true;
        assert_eq!(crate::win::renaming(&b.app), !sheet);
        crate::win::end_rename(&mut b.app);
        crate::palette::close(&mut b.app);
    }
}

/// It is for one picture, and says so.
#[test]
fn a_pdf_of_one_picture_from_the_palette() {
    let mut b = bench("merge-one");
    b.put("g.bmp", &a_bmp());
    crate::palette::open(&mut b.app);
    crate::palette::filter(&mut b.app, "pdf");
    let rows: Vec<String> = crate::palette::rows(&b.app).into_iter().map(|r| r.0).collect();
    assert_eq!(rows, ["Vytvořit PDF", "Sloučit do PDF…"]);
    crate::palette::close(&mut b.app);
    b.select(&["b.bmp", "g.bmp"]);
    run_command(&mut b.app, C_TO_PDF);
    assert_eq!((b.note().as_str(), b.names().len()), ("Nejdřív vyberte jeden obrázek.", 7));
}
