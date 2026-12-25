//! Turning and cropping in Quick Look, as the keys do it, with files, undo and redo. There is no window:
//! the owner is a number that stands for one, and what the timer would do is asked for (`go_on`, `write`).
use super::*;
use crate::app::{Loc, tests::test_entry};
use crate::picture::tests::{by_hand, colours, file, jpeg, seen};
use crate::preview::tests::told;
use crate::swap::tests::Dir;
use windows::Win32::Graphics::Imaging::*;

struct Look {
    app: App,
    dir: Dir,
}

impl Look {
    fn new(tag: &str) -> Look {
        crate::picture::tests::com();
        let dir = Dir::new(tag);
        let mut app = App::new(Loc::Folder(dir.0.clone()));
        (app.offscreen, app.hwnd) = (true, HWND(1 as _));
        let theme = Theme::light(&crate::theme::AccentPalette::default());
        let mut ql = Ql::new(HWND::default(), Gfx::new().unwrap(), test_entry(""), theme);
        (ql.owner, ql.size) = (app.hwnd, (900.0, 600.0));
        OWNER.set(app.hwnd);
        QL.with(|q| *q.borrow_mut() = Some(Box::new(ql)));
        Look { app, dir }
    }

    fn put(&self, name: &str, bytes: &[u8]) -> PathBuf {
        self.dir.file(name, bytes)
    }

    /// Selects this row; the preview follows, as after a paint.
    fn on(&mut self, name: &str) {
        self.app.reload(None);
        let i = self.app.tab().entries.iter().position(|e| e.name == name).unwrap();
        self.app.tab_mut().sel.select_only(i);
        self.follow();
    }

    fn follow(&mut self) {
        follow(&mut self.app);
        ql(|q| q.settle_picture());
    }

    /// „r“, „shift+r“, „ctrl+a“ ...
    fn keys(&mut self, keys: &str) -> Vec<After> {
        let one = |k: &str| {
            let (vk, ctrl, shift, _) = crate::win::dev::combo(k).unwrap();
            ql(|q| q.key(vk, ctrl, shift))
        };
        keys.split(' ').map(one).filter(|a| *a != After::Nothing).collect()
    }

    /// The operation is over and its messages have come.
    fn done(&mut self) {
        ql(|q| told(&mut q.view));
        go_on();
        self.follow();
    }

    /// Ctrl+Z or Ctrl+Y, and what is said to it.
    fn undo(&mut self, keys: &str) -> String {
        let a = self.keys(keys);
        assert_eq!(a, [After::Undo(keys == "ctrl+z")]);
        undo(&mut self.app, keys == "ctrl+z");
        // What is to be read once the picture from before is back.
        self.done();
        said()
    }

    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(&self.dir.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into()).collect();
        v.sort();
        v
    }

    fn shown(&self) -> String {
        ql(|q| q.path.file_name().unwrap_or_default().to_string_lossy().into())
    }
}

impl Drop for Look {
    fn drop(&mut self) {
        crate::undo::empty_bin_of(&self.dir.0);
        OWNER.set(HWND::default());
        QL.with(|q| q.borrow_mut().take());
    }
}

fn ql<R>(f: impl FnOnce(&mut Ql) -> R) -> R {
    with_ql(f).unwrap()
}

/// What Quick Look shows, as [`seen`] has a file.
fn on_show() -> (u32, u32, Vec<u8>) {
    ql(|q| {
        q.settle_picture();
        q.view.image().map(|p| (p.w, p.h, p.data.clone())).unwrap()
    })
}

fn said() -> String {
    ql(|q| q.said.take()).map_or(String::new(), |s| s.0)
}

fn a_bmp() -> Vec<u8> {
    file(&GUID_ContainerFormatBmp, GUID_WICPixelFormat24bppBGR, (60, 40), &[&colours(60, 40)], &[])
}

#[test]
fn five_presses_are_one_quarter_in_the_file() {
    let mut l = Look::new("ql-turn");
    let p = l.put("a.jpg", &jpeg(Some(8), 60, 40));
    let was = seen(&p);
    l.on("a.jpg");
    let bytes = std::fs::read(&p).unwrap();
    for k in 1..=5 {
        l.keys("r");
        // At once, and only here.
        assert!(on_show() == by_hand(&was, k % 4) && std::fs::read(&p).unwrap() == bytes, "{k}");
    }
    write();
    assert!(seen(&p) == by_hand(&was, 1) && on_show() == by_hand(&was, 1));
    assert_eq!(crate::undo::next(true).as_deref(), Some("otočení „a.jpg“"));
    l.done();
    assert!(on_show() == by_hand(&was, 1) && ql(|q| q.view.settled()));
    // Undone and done again, and four presses are no step at all.
    l.keys("r r shift+r r r r");
    l.keys("shift+r shift+r shift+r");
    assert!(!turn::busy(&p) || turn::forget(&p));
    assert_eq!(l.undo("ctrl+z"), "Vráceno: otočení „a.jpg“");
    assert!(seen(&p) == was && on_show() == was);
    assert_eq!(l.undo("ctrl+y"), "Opakováno: otočení „a.jpg“");
    assert!(seen(&p) == by_hand(&was, 1) && on_show() == by_hand(&was, 1));
    // What is not written yet is taken back without the file.
    l.keys("r");
    assert_eq!(l.keys("ctrl+z"), []);
    assert!(on_show() == by_hand(&was, 1) && !turn::busy(&p));
}

/// Going on, closing and opening: the picture that is left gets its turn.
#[test]
fn a_turn_is_written_before_the_picture_is_left() {
    let mut l = Look::new("ql-leave");
    let [a, b] = ["a.jpg", "b.jpg"].map(|n| l.put(n, &jpeg(Some(1), 60, 40)));
    let was = seen(&a);
    l.on("a.jpg");
    l.keys("shift+r");
    l.on("b.jpg");
    assert!(seen(&a) == by_hand(&was, 3) && seen(&b) == was && on_show() == was);
    assert_eq!((l.shown(), l.app.status_note.take().map(|n| n.text)), ("b.jpg".into(), None));
    l.keys("r");
    close();
    assert!(seen(&b) == by_hand(&was, 1));
}

#[test]
fn a_turn_that_fails_goes_back_and_says_why() {
    let mut l = Look::new("ql-fails");
    let p = l.put("a.jpg", &jpeg(Some(1), 60, 40));
    let was = seen(&p);
    l.on("a.jpg");
    let lock = |on| {
        let mut m = std::fs::metadata(&p).unwrap().permissions();
        m.set_readonly(on);
        std::fs::set_permissions(&p, m).unwrap();
    };
    lock(true);
    l.keys("r");
    assert!(on_show() == by_hand(&was, 1));
    // Cropping would go on from there, but there is no such picture.
    let a = l.keys("c").pop().unwrap();
    assert!(ql(|q| q.crop.is_some()));
    run(a);
    assert_eq!(said(), "„a.jpg“ je jen pro čtení.");
    assert!(on_show() == was && ql(|q| q.crop.is_none()) && !turn::busy(&p));
    // The file is not opened in a program then either.
    l.keys("r");
    run(After::Press(Part::Open));
    assert!(is_open() && ql(|q| q.then.is_none()));
    lock(false);
}

/// The original stays as it is, and what is pressed next goes for the copy.
#[test]
fn a_copy_takes_the_place_of_what_cannot_be_turned() {
    let mut l = Look::new("ql-copy");
    let p = l.put("a.bmp", &a_bmp());
    let was = seen(&p);
    l.on("a.bmp");
    l.keys("r");
    write();
    assert_eq!((l.shown(), said()), ("a – otočené.png".into(), "Tento formát nejde otočit beze ztráty. Vedle originálu je otočená kopie.".into()));
    // Its row is not there yet: the one of the original does not take it away.
    assert_eq!(ql(|q| q.from.clone()), Some((p.clone(), true)));
    l.follow();
    assert_eq!(l.shown(), "a – otočené.png");
    l.keys("r");
    write();
    let copy = l.dir.0.join("a – otočené.png");
    assert!(seen(&p) == was && seen(&copy) == by_hand(&was, 2));
    assert_eq!(l.names(), ["a – otočené.png", "a.bmp"]);
    // With a row of its own it is a file like any other.
    l.done();
    l.on("a – otočené.png");
    assert_eq!(ql(|q| q.from.clone()), Some((p.clone(), false)));
    // Undo takes the turn back, then the copy, and the original is on show again.
    for (says, name) in [("Vráceno: otočení „a – otočené.png“", "a – otočené.png"), ("Vráceno: otočení „a.bmp“", "a.bmp")] {
        assert_eq!(l.undo("ctrl+z"), says);
        l.app.reload(None);
        l.follow();
        assert_eq!(l.shown(), name);
    }
    assert_eq!(l.names(), ["a.bmp"]);
}

/// A place whose rows do not follow the disk: the copy has none.
#[test]
fn a_copy_without_a_row_is_shown_until_the_user_goes_on() {
    let mut l = Look::new("ql-search");
    for n in ["a.bmp", "b.bmp"] {
        l.put(n, &a_bmp());
    }
    l.app.reload(None);
    let rows: Vec<_> = l.app.tab().entries.iter().map(|e| Entry { full: Some(l.dir.0.join(&e.name)), ..e.clone() }).collect();
    l.app.tab_mut().loc = Loc::Search { text: "bmp".into(), scope: Some(l.dir.0.clone()) };
    l.app.fill(rows);
    l.app.tab_mut().sel.select_only(0);
    l.follow();
    l.keys("r");
    write();
    l.done();
    assert_eq!(l.shown(), "a – otočené.png");
    l.undo("ctrl+z");
    assert_eq!((l.shown(), l.names()), ("a.bmp".into(), vec!["a.bmp".to_string(), "b.bmp".into()]));
    l.keys("r");
    l.app.tab_mut().sel.select_only(1);
    l.follow();
    // It is said where the user looks for it now.
    assert_eq!(l.shown(), "b.bmp");
    assert!(l.app.tab().sel.is(1) && l.names().contains(&"a – otočené.png".to_string()));
}

/// Eight ways to hold a camera, and each turned once more here before the crop.
#[test]
fn a_crop_is_what_was_in_the_frame() {
    let mut l = Look::new("ql-crop");
    for n in 1..=8 {
        let name = format!("{n}.jpg");
        let p = l.put(&name, &jpeg(Some(n), 90, 60));
        let was = std::fs::read(&p).unwrap();
        let upright = seen(&p);
        l.on(&name);
        let turned = by_hand(&upright, 1);
        l.keys("r");
        let a = l.keys("c").pop().unwrap();
        run(a);
        // 30 from the left, the right edge 10 further in, and the lower one 21.
        l.keys("ctrl+shift+left ctrl+shift+left ctrl+shift+left ctrl+shift+left ctrl+right ctrl+right ctrl+right shift+up ctrl+shift+up ctrl+shift+up");
        let f = ql(|q| q.crop.as_ref().unwrap().part);
        assert_eq!((f.l, f.t, f.r, f.b), (30.min(turned.0 as i32 - (f.r - f.l)), 0, f.r, turned.1 as i32 - 21), "{n}");
        // Saved at once, though the picture is still to be read again after its turn.
        let a = l.keys("enter").pop().unwrap();
        assert_eq!(a, After::Save);
        run(a);
        assert!(ql(|q| q.then.is_some() && !q.saves()));
        l.done();
        let new = format!("{n} – výřez.jpg");
        assert_eq!((said(), l.shown()), (format!("Uloženo jako „{new}“. Originál zůstal beze změny."), new.clone()));
        assert!(ql(|q| q.crop.is_none()));
        let got = seen(&l.dir.0.join(&new));
        assert_eq!((got.0 as i32, got.1 as i32), (f.r - f.l, f.b - f.t));
        let far = (0..got.1 as usize).flat_map(|y| (0..got.0 as usize).map(move |x| (x, y))).map(|(x, y)| {
            let from = ((y + f.t as usize) * turned.0 as usize + x + f.l as usize) * 4;
            (0..3).map(|k| got.2[(y * got.0 as usize + x) * 4 + k].abs_diff(turned.2[from + k])).max().unwrap() as u64
        });
        let n_px = (got.0 * got.1) as u64;
        assert!(far.sum::<u64>() / n_px < 12, "{n}");
        assert_ne!(std::fs::read(&p).unwrap(), was, "turned");
        assert_eq!(crate::undo::next(true), Some(format!("oříznutí „{name}“")));
    }
}

/// Every key is the crop's; none closes the window, opens the file or goes on to the next one.
#[test]
fn the_keys_belong_to_the_crop() {
    let mut l = Look::new("ql-keys");
    l.put("a.png", &file(&GUID_ContainerFormatPng, GUID_WICPixelFormat24bppBGR, (60, 40), &[&colours(60, 40)], &[]));
    l.on("a.png");
    assert_eq!(l.keys("c"), [After::Write]);
    assert_eq!(ql(|q| (q.focused(), ring(q))), (Some(Part::Frame), vec![Part::Frame, Part::CropCancel]));
    // All of it is no crop.
    assert_eq!(l.keys("enter space r shift+r c home end ctrl+z ctrl+y left up right down shift+right"), []);
    assert!(ql(|q| q.crop.as_ref().unwrap().whole()) && !turn::busy(&l.dir.0.join("a.png")));
    l.keys("ctrl+shift+left ctrl+shift+up");
    assert_eq!(ql(|q| (q.crop.as_ref().unwrap().value(), ring(q).len())), ("50 × 30 px, od 0, 0".into(), 3));
    assert_eq!(l.keys("tab tab enter"), [After::Save]);
    assert_eq!(l.keys("shift+tab space"), []);
    assert!(ql(|q| q.crop.is_none()) && is_open());
    l.keys("c ctrl+shift+left ctrl+a");
    assert!(ql(|q| q.crop.as_ref().unwrap().whole()));
    assert_eq!(l.keys("esc"), []);
    assert_eq!((l.keys("right"), l.keys("esc")), (vec![After::Step], vec![After::Close]));
}

#[test]
fn what_a_crop_becomes_and_what_is_said() {
    let mut l = Look::new("ql-kinds");
    let crop = |l: &mut Look, name: &str| {
        l.on(name);
        let mut now = l.keys("c ctrl+shift+left enter");
        run(now.pop().unwrap());
        l.done();
        (l.shown(), said())
    };
    let saved = |n: &str| format!("Uloženo jako „{n}“. Originál zůstal beze změny.");
    // Half of it can be seen through.
    let px: Vec<u8> = (0..60 * 40).flat_map(|i| [10, 20, 200, if i % 60 < 30 { 0 } else { 255 }]).collect();
    l.put("a.png", &file(&GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA, (60, 40), &[&px], &[]));
    l.put("a – výřez.png", b"somebody's");
    assert_eq!(crop(&mut l, "a.png"), ("a – výřez (2).png".into(), saved("a – výřez (2).png")));
    assert_eq!(std::fs::read(l.dir.0.join("a – výřez.png")).unwrap(), b"somebody's");
    let got = seen(&l.dir.0.join("a – výřez (2).png"));
    assert_eq!((got.0, got.1, got.2[3], got.2[45 * 4 + 3]), (50, 40, 0, 255));
    // Of several pictures the first.
    let one = |v: u8| vec![v; 60 * 40];
    l.put("b.gif", &file(&GUID_ContainerFormatGif, GUID_WICPixelFormat8bppIndexed, (60, 40), &[&one(1), &one(2)], &[]));
    assert_eq!(crop(&mut l, "b.gif"), ("b – výřez.png".into(), format!("{} U animací a vícestránkových obrázků se uložil jen první obrázek.", saved("b – výřez.png"))));
    // Another program saved its own picture under the name since it was read: it is read again, and
    // the frame goes with a picture of another size.
    l.on("b – výřez.png");
    let p = l.put("c.bmp", &a_bmp());
    l.on("c.bmp");
    l.keys("c ctrl+shift+left");
    std::fs::write(&p, file(&GUID_ContainerFormatBmp, GUID_WICPixelFormat24bppBGR, (80, 40), &[&colours(80, 40)], &[])).unwrap();
    run(l.keys("enter").pop().unwrap());
    assert_eq!(said(), "„c.bmp“ mezitím změnil jiný program.");
    l.done();
    assert_eq!((l.shown(), ql(|q| q.crop.as_ref().map(Crop::value))), ("c.bmp".into(), Some("80 × 40 px, od 0, 0".into())));
    // Where fm may not write the engine puts it.
    l.put("bez práv", b"");
    assert_eq!(crop(&mut l, "c.bmp"), ("c – výřez.png".into(), saved("c – výřez.png")));
}

/// Undo of a crop shows the picture that it was made from.
#[test]
fn a_crop_is_undone_from_here() {
    let mut l = Look::new("ql-undo");
    l.put("a.bmp", &a_bmp());
    l.on("a.bmp");
    run(l.keys("c ctrl+shift+left enter").pop().unwrap());
    l.done();
    l.on("a – výřez.png");
    assert_eq!(l.undo("ctrl+z"), "Vráceno: oříznutí „a.bmp“");
    l.app.reload(None);
    l.follow();
    assert_eq!((l.shown(), l.names()), ("a.bmp".into(), vec!["a.bmp".to_string()]));
    assert_eq!(l.undo("ctrl+y"), "Opakováno: oříznutí „a.bmp“");
    assert_eq!(l.names(), ["a – výřez.png", "a.bmp"]);
}

/// The menu's way in, and who may not.
#[test]
fn the_menu_begins_with_the_frame_and_some_places_have_no_buttons() {
    let mut l = Look::new("ql-menu");
    l.put("a.bmp", &a_bmp());
    l.put("b.txt", b"text");
    l.put("c.ico", b"");
    l.on("a.bmp");
    actions::command(&mut l.app, crate::shell::C_CROP);
    ql(|q| q.settle_picture());
    assert!(ql(|q| q.crop.is_some()));
    // Another selection ends it.
    l.on("b.txt");
    assert!(ql(|q| q.crop.is_none() && !q.edits));
    assert_eq!(l.keys("r c ctrl+z"), []);
    actions::command(&mut l.app, crate::shell::C_CROP);
    assert_eq!(l.app.status_note.take().unwrap().text, "Nejdřív vyberte obrázky.");
    l.app.tab_mut().sel.select_all();
    l.on("a.bmp");
    let has = |l: &Look, i: usize| actions::in_look(&l.app, i);
    let at = |l: &Look, n: &str| l.app.tab().entries.iter().position(|e| e.name == n).unwrap();
    let (a, c) = (at(&l, "a.bmp"), at(&l, "c.ico"));
    assert_eq!((has(&l, a), has(&l, c)), (true, false));
    l.app.tab_mut().entries[a].attrs |= 0x40_0000;
    assert!(!has(&l, a), "only online");
    l.app.tab_mut().entries[a].attrs = 0x20;
    l.app.tab_mut().entries[a].full = Some(l.dir.0.join("a.bmp"));
    l.app.tab_mut().loc = Loc::Home;
    assert!(!has(&l, a), "only shown");
    // A search lists what is in the Bin as ordinary files. (On a drive that is not there.)
    l.app.tab_mut().loc = Loc::Search { text: "a".into(), scope: None };
    for (name, may) in [("a.bmp", true), (r"$Recycle.Bin\S-1-5-21-1\$RAB12CD.bmp", false)] {
        l.app.tab_mut().entries[a].full = Some(crate::fsys::free_drive(0).join(name));
        assert_eq!(has(&l, a), may, "{name}");
    }
}
