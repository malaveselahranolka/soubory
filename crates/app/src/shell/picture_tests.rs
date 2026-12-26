//! The quick actions on pictures as the menu and the palette run them, with undo and redo.
use super::super::ops::{Fact, Item, Kind, Report};
use super::super::*;
use super::tests::Bench;
use crate::actions::tests::ANSWER;
use crate::picture::tests::{by_hand, colours, file, jpeg, seen};
use crate::png::{Size, tests as png};
use windows::Win32::Graphics::Imaging::*;

fn run(b: &mut Bench, names: &[&str], id: u32) -> String {
    b.select(names);
    b.note();
    run_command(&mut b.app, id);
    b.note()
}

impl Bench {
    pub(super) fn put(&self, s: &str, bytes: &[u8]) -> PathBuf {
        std::fs::create_dir_all(self.p(s).parent().unwrap()).unwrap();
        std::fs::write(self.p(s), bytes).unwrap();
        self.p(s)
    }
    pub(super) fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(&self.root).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into()).collect();
        v.sort();
        v
    }
    pub(super) fn picked(&self) -> Vec<String> {
        self.app.tab().selected_paths().iter().map(|p| ops::name(p)).collect()
    }
}

fn a_png() -> Vec<u8> {
    let s = Size { w: 21, h: 12, bits: 24 };
    png::file(s, 8, 2, &png::pixels(s), &[], &[])
}

pub(super) fn a_bmp() -> Vec<u8> {
    file(&GUID_ContainerFormatBmp, GUID_WICPixelFormat24bppBGR, (24, 10), &[&colours(24, 10)], &[])
}

#[test]
fn turned_pictures_go_back_and_forth_as_one_step() {
    let mut b = Bench::new("pic-turn");
    let files = [b.put("a.jpg", &jpeg(Some(6), 40, 24)), b.put("b.jpg", &jpeg(None, 40, 24)), b.put("c.png", &a_png())];
    let was = files.each_ref().map(|p| seen(p));
    let times = files.each_ref().map(|p| std::fs::metadata(p).unwrap().modified().unwrap());
    let all = |q: u8| files.iter().zip(&was).all(|(p, w)| seen(p) == by_hand(w, q));
    crate::tags::toggle(&files[1..], 2);
    assert_eq!(run(&mut b, &["a.jpg", "b.jpg", "c.png"], C_TURN_RIGHT), "");
    assert!(all(1));
    assert_eq!(crate::undo::next(true).as_deref(), Some("otočení 3 obrázků"));
    assert_eq!(b.undo(), "Vráceno: otočení 3 obrázků");
    assert!(all(0));
    assert_eq!(b.picked(), ["a.jpg", "b.jpg", "c.png"]);
    assert_eq!(b.redo(), "Opakováno: otočení 3 obrázků");
    assert!(all(1));
    assert_eq!(run(&mut b, &["b.jpg"], C_TURN_LEFT), "");
    assert_eq!(seen(&files[1]), was[1]);
    assert_eq!(crate::undo::next(true).as_deref(), Some("otočení „b.jpg“"));
    assert_eq!(b.undo(), "Vráceno: otočení „b.jpg“");
    // The older step knows the file again, and so do both on the way forth.
    assert_eq!(b.undo(), "Vráceno: otočení 3 obrázků");
    assert!(all(0));
    assert_eq!([b.redo(), b.redo()], ["Opakováno: otočení 3 obrázků", "Opakováno: otočení „b.jpg“"]);
    assert_eq!((seen(&files[0]), seen(&files[1])), (by_hand(&was[0], 1), was[1].clone()));
    b.undo();
    b.undo();
    assert!(all(0));
    // As it was, also for programs that go by the time.
    assert_eq!(files.each_ref().map(|p| std::fs::metadata(p).unwrap().modified().unwrap()), times);
    // The tags know a file by its path, which has not changed.
    assert_eq!(files.each_ref().map(|p| crate::tags::mask_of_all(&[p.clone()])), [0, 4, 4]);
    crate::tags::clear(&files);
    assert_eq!(b.names(), ["a.jpg", "b.jpg", "c.png"]);
}

#[test]
fn what_cannot_be_turned_without_a_loss_gets_a_copy_in_the_same_step() {
    let mut b = Bench::new("pic-mixed");
    let (jpg, bmp) = (b.put("a.jpg", &jpeg(Some(1), 40, 24)), b.put("b.bmp", &a_bmp()));
    let was = [seen(&jpg), seen(&bmp)];
    assert_eq!(run(&mut b, &["a.jpg", "b.bmp"], C_TURN_RIGHT), "1 obrázek nejde otočit beze ztráty. Vedle originálu je otočená kopie.");
    assert_eq!(b.names(), ["a.jpg", "b – otočené.png", "b.bmp"]);
    assert_eq!([seen(&jpg), seen(&b.p("b – otočené.png")), seen(&bmp)], [by_hand(&was[0], 1), by_hand(&was[1], 1), was[1].clone()]);
    assert_eq!(b.picked(), ["b – otočené.png"]);
    assert_eq!(b.undo(), "Vráceno: otočení 2 obrázků");
    assert_eq!((b.names(), seen(&jpg)), (vec!["a.jpg".to_string(), "b.bmp".into()], was[0].clone()));
    assert_eq!(b.redo(), "Opakováno: otočení 2 obrázků");
    assert_eq!((seen(&b.p("b – otočené.png")), seen(&jpg)), (by_hand(&was[1], 1), by_hand(&was[0], 1)));
    b.undo();
    // Alone, and one whose other name would stay as it was.
    assert_eq!(run(&mut b, &["b.bmp"], C_TURN_LEFT), "Tento formát nejde otočit beze ztráty. Vedle originálu je otočená kopie.");
    let png = b.put("c.png", &a_png());
    std::fs::hard_link(&png, b.p("d.png")).unwrap();
    assert_eq!(run(&mut b, &["c.png"], C_TURN_LEFT), "„c.png“ má na disku víc názvů. Vedle originálu je otočená kopie.");
    assert_eq!(seen(&b.p("c – otočené.png")), by_hand(&seen(&png), 3));
    assert!(std::fs::read(&png).unwrap() == a_png() && std::fs::read(b.p("d.png")).unwrap() == a_png());
}

#[test]
fn a_file_that_changed_meanwhile_is_not_turned_back() {
    let mut b = Bench::new("pic-changed");
    let p = b.put("a.jpg", &jpeg(Some(1), 40, 24));
    // Another file under the name.
    run(&mut b, &["a.jpg"], C_TURN_RIGHT);
    let other = jpeg(Some(3), 30, 30);
    b.put("a.jpg", &other);
    assert_eq!(b.undo(), "Vrátit se nepodařilo: otočení „a.jpg“ („a.jpg“ se mezitím změnil, otočení se nevrátilo)");
    assert_eq!(std::fs::read(&p).unwrap(), other);
    assert_eq!(crate::undo::next(true), None, "no second try helps");
    // As long as before and turned as before, only written later.
    run(&mut b, &["a.jpg"], C_TURN_RIGHT);
    let now = std::fs::read(&p).unwrap();
    std::fs::File::options().write(true).open(&p).unwrap().set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
    assert!(b.undo().contains("se mezitím změnil"));
    assert_eq!(std::fs::read(&p).unwrap(), now);
    // Gone.
    run(&mut b, &["a.jpg"], C_TURN_RIGHT);
    std::fs::remove_file(&p).unwrap();
    assert_eq!(b.undo(), "Vrátit se nepodařilo: otočení „a.jpg“ („a.jpg“ tu už není)");
    // In use: the step stays for one more try.
    b.put("a.jpg", &other);
    run(&mut b, &["a.jpg"], C_TURN_RIGHT);
    let held = std::os::windows::fs::OpenOptionsExt::share_mode(std::fs::OpenOptions::new().read(true), 1).open(&p).unwrap();
    assert_eq!(b.undo(), "Vrátit se nepodařilo: otočení „a.jpg“ („a.jpg“ používá jiný program)");
    drop(held);
    assert_eq!(b.undo(), "Vráceno: otočení „a.jpg“");
    assert_eq!(std::fs::read(&p).unwrap(), other);
}

/// Two names of one file among the selected: it is turned once, and once back.
#[test]
fn a_file_selected_by_two_names_is_turned_once() {
    let mut b = Bench::new("pic-names");
    let p = b.put("a.jpg", &jpeg(Some(1), 40, 24));
    let was = seen(&p);
    std::fs::hard_link(&p, b.p("b.jpg")).unwrap();
    std::fs::hard_link(&p, b.p("c.jpg")).unwrap();
    let mut names = vec!["a.jpg", "b.jpg", "c.jpg"];
    // (Without the right to make a link only the hard ones are tried.)
    if std::os::windows::fs::symlink_file(&p, b.p("d.jpg")).is_ok() {
        names.push("d.jpg");
    }
    assert_eq!(run(&mut b, &names, C_TURN_RIGHT), "");
    assert_eq!(seen(&p), by_hand(&was, 1));
    assert!(b.undo().starts_with("Vráceno: otočení "));
    assert_eq!(seen(&p), was);
    assert_eq!(crate::undo::next(true), None);
}

/// It was freed from the disk since: undo downloads nothing by itself and waits for another try.
#[test]
fn undo_leaves_what_is_only_online_alone() {
    let mut b = Bench::new("pic-freed");
    let p = b.put("a.jpg", &jpeg(Some(1), 40, 24));
    run(&mut b, &["a.jpg"], C_TURN_RIGHT);
    let turned = std::fs::read(&p).unwrap();
    let offline = |on: &str| assert!(crate::helper::quiet("attrib").arg(on).arg(&p).status().unwrap().success());
    offline("+o");
    assert_eq!(b.undo(), "Vrátit se nepodařilo: otočení „a.jpg“ („a.jpg“ je jen v cloudu)");
    assert_eq!(std::fs::read(&p).unwrap(), turned);
    offline("-o");
    assert_eq!(b.undo(), "Vráceno: otočení „a.jpg“");
}

#[test]
fn converted_pictures_lie_beside_and_replace_nothing() {
    let mut b = Bench::new("pic-convert");
    b.put("a.bmp", &a_bmp());
    b.put("a.jpg", b"somebody's");
    b.put("b.png", &a_png());
    assert_eq!(run(&mut b, &["a.bmp", "a.jpg", "b.png"], C_TO_JPG), "");
    assert_eq!(b.names(), ["a (2).jpg", "a.bmp", "a.jpg", "b.jpg", "b.png"]);
    assert_eq!((std::fs::read(b.p("a.jpg")).unwrap(), std::fs::read(b.p("a.bmp")).unwrap()), (b"somebody's".to_vec(), a_bmp()));
    assert_eq!(b.picked(), ["a (2).jpg", "b.jpg"]);
    assert_eq!(crate::undo::next(true).as_deref(), Some("převedení 2 obrázků"));
    assert_eq!(b.undo(), "Vráceno: převedení 2 obrázků");
    assert_eq!(b.names(), ["a.bmp", "a.jpg", "b.png"]);
    assert_eq!(b.redo(), "Opakováno: převedení 2 obrázků");
    assert_eq!(b.names(), ["a (2).jpg", "a.bmp", "a.jpg", "b.jpg", "b.png"]);
    b.undo();
    // Nothing to do, and what cannot be read.
    assert_eq!(run(&mut b, &["a.jpg"], C_TO_JPG), "Obrázek už je JPG.");
    assert_eq!(run(&mut b, &["a.jpg", "a.bmp"], C_TO_PNG), "Převeden 1 obrázek. „a.jpg“ se nepodařilo přečíst.");
    assert_eq!(b.names(), ["a.bmp", "a.jpg", "a.png", "b.png"]);
    assert_eq!(seen(&b.p("a.png")), seen(&b.p("a.bmp")));
    b.undo();
    assert_eq!(run(&mut b, &["a.jpg"], C_TO_PNG), "„a.jpg“ se nepodařilo přečíst.");
    b.w("c.txt", "text");
    std::fs::create_dir(b.p("d.png")).unwrap();
    let (none, mixed) = ("Nejdřív vyberte obrázky.", "Vybrané jsou i jiné položky než obrázky.");
    for (names, says) in [(&["c.txt"][..], none), (&["a.bmp", "c.txt"], mixed), (&["d.png"], none), (&[], none)] {
        assert_eq!(run(&mut b, names, C_TURN_RIGHT), says, "{names:?}");
    }
    // Two from one name.
    b.put("a.gif", &file(&GUID_ContainerFormatGif, GUID_WICPixelFormat8bppIndexed, (10, 10), &[&[7; 100]], &[]));
    std::fs::remove_file(b.p("a.jpg")).unwrap();
    assert_eq!(run(&mut b, &["a.bmp", "a.gif"], C_TO_JPG), "");
    assert_eq!(b.names(), ["a (2).jpg", "a.bmp", "a.gif", "a.jpg", "b.png", "c.txt", "d.png"]);
}

/// Through the sheet, as people do it.
#[test]
fn smaller_pictures_lie_beside() {
    let mut b = Bench::new("pic-size");
    let big = |w: u32, h: u32| file(&GUID_ContainerFormatBmp, GUID_WICPixelFormat24bppBGR, (w, h), &[&colours(w, h)], &[]);
    b.put("a.bmp", &big(200, 100));
    b.put("b.bmp", &big(30, 60));
    b.put("c.bmp", &big(10, 20));
    let small = |b: &mut Bench, names: &[&str], side: &str| {
        b.select(names);
        run_command(&mut b.app, C_RESIZE);
        let r = b.app.resize.as_ref().unwrap();
        assert_eq!((r.title(), r.picked), (format!("Změnit velikost: {}", crate::actions::count(names.len())), 1));
        crate::resize::typed(&mut b.app, side.into());
        crate::resize::apply(&mut b.app);
        b.note()
    };
    assert_eq!(small(&mut b, &["a.bmp", "b.bmp", "c.bmp"], "40"), "1 obrázek je menší, zůstal beze změny.");
    assert_eq!(b.names(), ["a – 40 px.png", "a.bmp", "b – 40 px.png", "b.bmp", "c.bmp"]);
    assert_eq!([crate::picture::size(&b.p("a – 40 px.png")), crate::picture::size(&b.p("b – 40 px.png"))], [Some((40, 20)), Some((20, 40))]);
    assert_eq!(b.picked(), ["a – 40 px.png", "b – 40 px.png"]);
    assert_eq!(b.undo(), "Vráceno: zmenšení 3 obrázků");
    assert_eq!(b.names(), ["a.bmp", "b.bmp", "c.bmp"]);
    assert_eq!(small(&mut b, &["c.bmp"], "20"), "Obrázek je menší, zůstal beze změny.");
    // A wrong number starts nothing.
    small(&mut b, &["a.bmp"], "7");
    assert!(b.app.resize.is_some());
    assert_eq!(b.names(), ["a.bmp", "b.bmp", "c.bmp"]);
}

/// Without rights for the folder the engine moves the files in: it can ask for an administrator.
#[test]
fn where_fm_may_not_write_the_engine_does() {
    let mut b = Bench::new("pic-rights");
    b.put("a.bmp", &a_bmp());
    b.put("a.gif", &file(&GUID_ContainerFormatGif, GUID_WICPixelFormat8bppIndexed, (10, 10), &[&[7; 100]], &[]));
    b.put("a.jpg", b"somebody's");
    b.w("bez práv", "");
    assert_eq!(run(&mut b, &["a.bmp", "a.gif"], C_TO_JPG), "");
    assert_eq!(b.names(), ["a (2).jpg", "a (3).jpg", "a.bmp", "a.gif", "a.jpg", "bez práv"]);
    assert_eq!(std::fs::read(b.p("a.jpg")).unwrap(), b"somebody's");
    assert_eq!(b.undo(), "Vráceno: převedení 2 obrázků");
    assert_eq!(b.names(), ["a.bmp", "a.gif", "a.jpg", "bez práv"]);
}

#[test]
fn a_stopped_one_says_how_far_it_got_and_goes_back() {
    let mut b = Bench::new("pic-stop");
    let names: Vec<String> = (0..30).map(|k| format!("{k:02}.bmp")).collect();
    names.iter().for_each(|n| drop(b.put(n, &a_bmp())));
    b.w("dost", "");
    let note = run(&mut b, &names.iter().map(|n| &**n).collect::<Vec<_>>(), C_TO_PNG);
    let made = b.names().iter().filter(|n| n.ends_with(".png")).count();
    assert!((1..=4).contains(&made), "one for each thread at most: {made}");
    assert_eq!(note, format!("Zastaveno. Hotovo {made} z 30."));
    assert_eq!(b.undo(), "Vráceno: převedení 30 obrázků");
    assert_eq!(b.names().len(), 31);
}

/// Nothing is opened before the user has said yes.
#[test]
fn files_that_are_only_online_are_asked_about() {
    let mut b = Bench::new("pic-cloud");
    b.put("a.bmp", &a_bmp());
    b.put("b.bmp", &a_bmp());
    b.select(&["a.bmp", "b.bmp"]);
    let far = |b: &mut Bench| b.app.tab_mut().entries.iter_mut().filter(|e| e.name == "a.bmp").for_each(|e| e.attrs |= 0x40_0000);
    far(&mut b);
    ANSWER.set(Some(("1 soubor je jen v cloudu. Stáhnout ho a pokračovat?", false)));
    run_command(&mut b.app, C_TO_JPG);
    assert_eq!((b.note(), b.names(), crate::undo::next(true)), (String::new(), vec!["a.bmp".to_string(), "b.bmp".into()], None));
    ANSWER.set(Some(("1 soubor je jen v cloudu. Stáhnout ho a pokračovat?", true)));
    run_command(&mut b.app, C_TO_JPG);
    assert_eq!((ANSWER.take(), b.names()), (None, ["a.bmp", "a.jpg", "b.bmp", "b.jpg"].map(String::from).to_vec()));
}

#[test]
fn files_from_elsewhere_say_where_the_new_ones_are() {
    let mut b = Bench::new("pic-shelf");
    b.put("Dovolená/a.bmp", &a_bmp());
    b.put("Dovolená/b.bmp", &a_bmp());
    b.put("Jinde/c.bmp", &a_bmp());
    let row = |b: &Bench, s: &str| fsys::Entry { full: Some(b.p(s)), attrs: 0x20, ..crate::app::tests::test_entry(&ops::name(&b.p(s))) };
    let mut say = |names: &[&str]| {
        b.app.tab_mut().loc = Loc::Shelf;
        let rows = names.iter().map(|n| row(&b, n)).collect();
        b.app.fill(rows);
        b.app.tab_mut().sel.select_all();
        run_command(&mut b.app, C_TO_PNG);
        b.note()
    };
    assert_eq!(say(&["Dovolená/a.bmp", "Dovolená/b.bmp"]), "Uloženo do složky „Dovolená“.");
    assert_eq!(say(&["Dovolená/a.bmp", "Jinde/c.bmp"]), "");
    assert!(b.p("Jinde/c.png").exists() && b.p("Dovolená/a (2).png").exists());
}

#[test]
fn the_menu_offers_what_makes_sense() {
    let mut b = Bench::new("pic-menu");
    for n in ["a.jpg", "b.JPEG", "c.png", "d.heic", "e.txt", "f.ico"] {
        b.w(n, "");
    }
    std::fs::create_dir(b.p("g.jpg")).unwrap();
    let rows = |b: &mut Bench, names: &[&str]| {
        b.select(names);
        crate::actions::rows(&b.app).iter().map(|r| r.map_or("|", |r| r.1)).collect::<Vec<_>>()
    };
    let all = ["Otočit doprava", "Otočit doleva", "|", "Změnit velikost…", "|", "Převést na JPG", "Převést na PNG"];
    let more = ["|", "Sloučit do PDF…"];
    assert_eq!(rows(&mut b, &["a.jpg", "c.png"]), [&all[..], &more].concat());
    // Only one can be cropped and made into a PDF.
    let one = |last: &[&'static str]| [&all[..3], &["Oříznout…"], &all[3..5], last, &["|", "Vytvořit PDF"]].concat();
    assert_eq!(rows(&mut b, &["d.heic"]), one(&all[5..]));
    assert_eq!(rows(&mut b, &["a.jpg", "b.JPEG"]), [&all[..5], &all[6..], &more].concat());
    assert_eq!(rows(&mut b, &["c.png"]), one(&all[5..6]));
    for none in [&["a.jpg", "e.txt"][..], &["f.ico"], &["g.jpg"], &["a.jpg", "g.jpg"], &[]] {
        assert_eq!(rows(&mut b, none), [""; 0], "{none:?}");
    }
    let menu = |b: &mut Bench, names: &[&str]| {
        b.select(names);
        menudev::log();
        item_menu(&mut b.app, POINT::default());
        menudev::log()
    };
    let log = menu(&mut b, &["c.png"]);
    let at = |s: &str| log.lines().position(|l| l.trim_start().starts_with(s)).unwrap_or_else(|| panic!("{s}\n{log}"));
    assert!(at("Duplikovat") < at("Rychlé akce") && at("Rychlé akce") < at("Který program"), "{log}");
    assert!(!menu(&mut b, &["e.txt"]).contains("Rychlé akce"));
}

/// Rows from elsewhere, as places that list files have them.
pub(super) fn listed(b: &mut Bench, loc: Loc, files: &[&str]) {
    let rows: Vec<_> = files.iter().map(|s| fsys::Entry { full: Some(b.p(s)), attrs: 0x20, ..crate::app::tests::test_entry(&ops::name(&b.p(s))) }).collect();
    let t = b.app.tab_mut();
    (t.loc, t.sel, t.entries) = (loc, crate::sel::Selection::new(rows.len()), rows);
    t.sel.select_all();
    b.note();
}

/// Wherever the menu packs files into a ZIP it offers the quick actions too, and the new files lie by
/// their originals, which the note says: such a place does not show them.
#[test]
fn places_that_list_files_offer_the_quick_actions() {
    let mut b = Bench::new("pic-places");
    b.put("Dovolená/a.bmp", &a_bmp());
    let root = b.root.clone();
    let found = Loc::Search { text: "a".into(), scope: Some(root.clone()) };
    for loc in [found, Loc::Shelf, Loc::Tag(1), Loc::Usage { dir: root.clone(), files: true }, Loc::Usage { dir: b.p("Dovolená"), files: false }, Loc::Folder(root)] {
        listed(&mut b, loc.clone(), &["Dovolená/a.bmp"]);
        assert_eq!(crate::actions::rows(&b.app).len(), 10, "{loc:?}");
        menudev::log();
        item_menu(&mut b.app, POINT::default());
        let log = menudev::log();
        assert!(["Rychlé akce", "Otočit doprava", "Převést na PNG", "Zabalit do ZIP"].iter().all(|n| log.contains(n)), "{loc:?}\n{log}");
        b.note();
        run_command(&mut b.app, C_TO_PNG);
        assert_eq!((b.note().as_str(), b.tree_names("Dovolená")), ("Uloženo do složky „Dovolená“.", vec!["a.bmp".to_string(), "a.png".into()]), "{loc:?}");
        assert_eq!(b.undo(), "Vráceno: převedení „a.bmp“");
        assert_eq!(b.tree_names("Dovolená"), ["a.bmp"], "{loc:?}");
    }
    // With its folder in the other pane they are selected there.
    listed(&mut b, Loc::Shelf, &["Dovolená/a.bmp"]);
    let dir = b.p("Dovolená");
    crate::panes::open(&mut b.app, Loc::Folder(dir));
    b.note();
    run_command(&mut b.app, C_TO_PNG);
    assert_eq!((b.note(), b.app.cur, b.app.tabs[1].selected_paths()), (String::new(), 0, vec![b.p("Dovolená/a.png")]));
}

/// „Domů“ and duplicates only point at their files, and what has no path on a disk (a phone, an
/// archive, the Bin) is no file to work with: no rows, and the commands of the palette do nothing.
#[test]
fn places_without_files_of_their_own_offer_no_quick_actions() {
    let mut b = Bench::new("pic-nowhere");
    b.put("a.bmp", &a_bmp());
    let bin = crate::shellns::ShellId::known(&windows::Win32::UI::Shell::FOLDERID_RecycleBinFolder).unwrap();
    let shell = Loc::Shell { id: bin.clone(), name: "Telefon".into() };
    for loc in [Loc::Home, Loc::Duplicates(b.root.clone()), shell] {
        listed(&mut b, loc.clone(), &["a.bmp"]);
        if let Loc::Shell { .. } = loc {
            let e = &mut b.app.tab_mut().entries[0];
            (e.full, e.shell) = (None, Some(bin.clone()));
        }
        assert_eq!(crate::actions::rows(&b.app), [], "{loc:?}");
        for c in C_TURN_RIGHT..=C_CROP {
            run_command(&mut b.app, c);
            assert_eq!(b.note(), loc.refusal().unwrap_or("Nejdřív vyberte obrázky."), "{loc:?}");
        }
        assert_eq!((b.names(), b.app.resize.is_none(), crate::undo::next(true)), (vec!["a.bmp".to_string()], true, None), "{loc:?}");
    }
}

/// A search lists what is in the Bin as ordinary files: a new file would lie among them unseen, and a
/// turned one would come back turned. (On a drive that is not there: nothing of a real Bin is touched.)
#[test]
fn what_is_in_the_bin_is_no_picture_to_work_with() {
    let mut b = Bench::new("pic-binned");
    let disk = fsys::free_drive(0);
    for (name, offered) in [("a.jpg", true), (r"$Recycle.Bin\S-1-5-21-1\$RAB12CD.jpg", false), (r"$Recycle.Bin\S-1-5-21-1\$RAB12CE\a.jpg", false), (r"$Recycle.Bin\S-1-5-21-1\$IAB12CD.jpg", false)] {
        let p = disk.join(name);
        for loc in [Loc::Search { text: "jpg".into(), scope: None }, Loc::Usage { dir: disk.clone(), files: true }] {
            let row = |p: PathBuf| fsys::Entry { full: Some(p), attrs: 0x20, ..crate::app::tests::test_entry("a.jpg") };
            let rows = vec![row(disk.join("b.jpg")), row(p.clone())];
            let t = b.app.tab_mut();
            (t.loc, t.sel, t.entries) = (loc.clone(), crate::sel::Selection::new(2), rows);
            t.sel.select_all();
            assert_eq!(!crate::actions::rows(&b.app).is_empty(), offered, "{loc:?} {}", p.display());
            if !offered {
                for c in C_TURN_RIGHT..=C_TO_PNG {
                    b.note();
                    run_command(&mut b.app, c);
                    assert_eq!((b.note().as_str(), b.app.resize.is_none()), ("Nejdřív vyberte obrázky.", true), "{loc:?}");
                }
            }
        }
    }
}

/// Nothing is asked of a disk that does not answer, also when only a link leads there.
#[test]
fn pictures_on_a_silent_disk_are_left_alone() {
    let mut b = Bench::new("pic-silent");
    let far = PathBuf::from(r"V:\");
    crate::links::tests::junction(&b.p("jinam"), &far.join("fotky").to_string_lossy());
    assert!(crate::links::leaves(&b.p("jinam")), "as the list of its folder finds out");
    let link = b.p("jinam/a.jpg");
    fsys::hangs(&far, true);
    for p in [far.join("a.jpg"), link] {
        let rows = vec![fsys::Entry { full: Some(p.clone()), attrs: 0x20, ..crate::app::tests::test_entry("a.jpg") }];
        b.app.tab_mut().loc = Loc::Shelf;
        b.app.fill(rows);
        b.app.tab_mut().sel.select_all();
        for c in C_TURN_RIGHT..=C_CROP {
            b.note();
            run_command(&mut b.app, c);
            assert_eq!((b.note().as_str(), b.app.resize.is_none()), (HUNG, true), "{}", p.display());
        }
    }
    fsys::hangs(&far, false);
}

/// The disk is out or does not answer: that is what is said, and the step waits for it.
#[test]
fn undo_waits_for_the_disk_of_the_pictures() {
    let mut b = Bench::new("pic-out");
    let (out, silent) = (fsys::free_drive(0), PathBuf::from(r"Y:\"));
    let now = std::time::SystemTime::now();
    let turned = |p: PathBuf| Fact::Turned { path: p, quarters: 1, stamp: (1, now), before: now };
    fsys::hangs(&silent, true);
    for (disk, why) in [(&out, "jednotka není připojená"), (&silent, "jednotka neodpovídá")] {
        for fact in [turned(disk.join("a.jpg")), Fact::Created(disk.join("a.jpg"))] {
            crate::undo::record("otočení „a.jpg“".into(), Report { facts: vec![fact], ..Default::default() });
            assert_eq!(b.undo(), format!("Vrátit se nepodařilo: otočení „a.jpg“ („a.jpg“: {why})"));
            assert_eq!(crate::undo::next(true).as_deref(), Some("otočení „a.jpg“"), "{why}");
        }
    }
    fsys::hangs(&silent, false);
}

/// New files are taken back the way copies are: by Windows' engine as any deletion, for the originals are
/// there. `run_binned`, for what is the only one there is, would leave them in this bin without room.
#[test]
fn new_pictures_go_back_as_copies_do() {
    let mut b = Bench::new("pic-bin");
    b.put("a.bmp", &a_bmp());
    for picture in [true, false] {
        b.select(&["a.bmp"]);
        if picture { run_command(&mut b.app, C_TO_PNG) } else { duplicate(&mut b.app) }
        assert_eq!(b.names().len(), 2);
        crate::progress::hook_next(|_| ops::bin_holds(100, 100));
        assert!(b.undo().starts_with("Vráceno: "), "{picture}");
        assert_eq!(b.names(), ["a.bmp"]);
        b.redo();
        assert_eq!(b.names().len(), 2);
        b.undo();
    }
}

/// Quick Look keeps the picture it has read, and the rows of a search do not follow the disk: it is
/// read again when it was turned, also in the other window, and back again.
#[test]
fn a_preview_shows_a_turned_picture_whatever_its_row_says() {
    use crate::preview::{Preview, tests::told};
    let mut b = Bench::new("pic-preview");
    let p = b.put("a.jpg", &jpeg(Some(1), 40, 24));
    let _ = b.put("b.jpg", &jpeg(Some(1), 40, 24));
    b.select(&["a.jpg"]);
    let row = b.app.tab().entries[0].clone();
    let mut looks = [Preview::new(HWND::default(), false, 2560), Preview::new(HWND::default(), false, 2560)];
    looks.iter_mut().for_each(|l| l.show(&p, &row));
    let size = |l: &Preview| if let Some(p) = l.image() { (p.w, p.h) } else { panic!("{}", l.state()) };
    assert_eq!(size(&looks[0]), (40, 24));
    run_command(&mut b.app, C_TURN_RIGHT);
    looks[0].show(&p, &row);
    assert_eq!(size(&looks[0]), (40, 24), "the row is the old one");
    assert!(told(&mut looks[0]));
    assert_eq!(size(&looks[0]), (24, 40));
    b.undo();
    assert!(told(&mut looks[0]));
    assert_eq!(size(&looks[0]), (40, 24));
    // Another file, and a copy of this one, are none of its business.
    run(&mut b, &["b.jpg"], C_TURN_RIGHT);
    assert!(!told(&mut looks[1]));
    run(&mut b, &["a.jpg"], C_TO_PNG);
    assert!(!told(&mut looks[1]));
}

/// The operation says which files it reads, and has no kind.
#[test]
fn others_know_which_pictures_are_worked_with() {
    let mut b = Bench::new("pic-plan");
    let p = b.put("a.bmp", &a_bmp());
    for c in [C_TURN_RIGHT, C_TO_PNG] {
        let (tx, rx) = std::sync::mpsc::channel();
        crate::progress::hook_next(move |o| tx.send((o.sources(), o.turns())).unwrap());
        assert_ne!(run(&mut b, &["a.bmp"], c), "Nejdřív vyberte obrázky.");
        assert_eq!(rx.recv().unwrap(), (vec![p.clone()], c == C_TURN_RIGHT));
    }
}

/// The way back and the way forth read them too, also after the engine has had its part of the step.
#[test]
fn others_know_which_pictures_are_turned_back() {
    let mut b = Bench::new("pic-plan-back");
    let p = b.put("a.jpg", &jpeg(Some(1), 40, 24));
    b.put("b.bmp", &a_bmp());
    run(&mut b, &["a.jpg", "b.bmp"], C_TURN_RIGHT);
    for back in [true, false] {
        let (tx, rx) = std::sync::mpsc::channel();
        crate::progress::hook_next(move |o| tx.send(if o.turns() { o.sources() } else { Vec::new() }).unwrap());
        let note = if back { b.undo() } else { b.redo() };
        assert!(note.ends_with(": otočení 2 obrázků"), "{note}");
        let told: Vec<_> = rx.try_iter().collect();
        assert!(!told.is_empty() && told.iter().all(|s| s.contains(&p)), "{back}: {told:?}");
    }
}

/// A name is not changed under fm's own work, which knows its files by their paths: it would turn another
/// picture, or none. The reason is said, and what was typed is not lost.
#[test]
fn what_is_worked_with_keeps_its_name() {
    use crate::progress::{self, Plan};
    let mut b = Bench::new("pic-names");
    for n in ["1.jpg", "2.jpg", "3.jpg", "sub/4.jpg"] {
        b.put(n, n.as_bytes());
    }
    let wait = "Nejdřív počkejte, až doběhne otočení „2.jpg“.";
    let before = b.tree();
    let op = progress::begin(HWND::default(), "otočení „2.jpg“".into(), None, Plan { sources: vec![b.p("2.jpg"), b.p("sub/4.jpg")], turns: true, ..Default::default() });
    let rename = |b: &mut Bench, old: &str, new: &str| {
        let (tx, rx) = std::sync::mpsc::channel();
        let old = b.p(old);
        crate::shell::rename(&mut b.app, &old, new, move |_, _, _, r| tx.send(r).unwrap());
        rx.recv().unwrap()
    };
    let batch = |b: &mut Bench| {
        b.select(&["1.jpg", "2.jpg"]);
        crate::batch::open(&mut b.app);
        let s = b.app.batch.as_mut().unwrap();
        (s.mode, s.a) = (crate::batch::Mode::Add, "x".into());
        crate::batch::apply(&mut b.app);
        (b.note(), b.app.batch.take().is_some())
    };
    for n in ["2.jpg", "sub"] {
        assert_eq!(rename(&mut b, n, "jinak"), Err(wait.into()), "{n}");
    }
    assert_eq!(batch(&mut b), (wait.into(), true));
    assert_eq!((b.tree(), crate::undo::next(true)), (before, None));
    assert_eq!(rename(&mut b, "3.jpg", "33.jpg"), Ok(()));
    progress::end(&op);
    assert_eq!(rename(&mut b, "sub", "jinak"), Ok(()));
    assert_eq!(batch(&mut b).1, false);
}

/// So what takes them away (the Bin, duplicates, a move) waits until they are done, and a copy that runs
/// beside does not.
#[test]
fn what_takes_the_pictures_away_waits_for_them() {
    use crate::progress::{self, Plan};
    let p = PathBuf::from(r"C:\fotky\a.jpg");
    let begin = |plan| progress::begin(HWND::default(), "zkouška".into(), None, plan);
    for (kind, waits) in [(Kind::Copy, false), (Kind::Recycle, true), (Kind::Move, true), (Kind::Delete, true)] {
        let pictures = begin(Plan { sources: vec![p.clone()], ..Default::default() });
        let (op, its) = (begin(Plan::default()), p.clone());
        let theirs = op.clone();
        let t = std::thread::spawn(move || progress::work(&theirs, |_| progress::ready(kind, &[Item::new(its)])));
        if waits {
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert!(!t.is_finished(), "{kind:?}");
            progress::work(&pictures, |_| ());
        }
        t.join().unwrap();
        for o in [&pictures, &op] {
            progress::end(o);
        }
    }
}
