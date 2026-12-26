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

    /// The window is one that the keys and what is said find by its handle. (From here on this must
    /// not move.)
    fn window(&mut self) {
        crate::win::stand_in(&mut self.app);
        OWNER.set(self.app.hwnd);
        ql(|q| q.owner = OWNER.get());
    }

    /// What the window under Quick Look says.
    fn note(&mut self) -> String {
        self.app.status_note.take().map_or(String::new(), |n| n.text)
    }

    /// The turn that [`turn::begin`] has given out is done, or has failed.
    fn written(&self, p: &Path, quarters: u8) {
        actions::look(self.app.hwnd, Act::Turn(quarters), p.to_path_buf());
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

    /// The same with Quick Look opened once more.
    fn reopen(&mut self, name: &str) {
        close();
        let mut ql = Ql::new(HWND::default(), Gfx::new().unwrap(), test_entry(""), self.app.theme.clone());
        (ql.owner, ql.size) = (self.app.hwnd, (900.0, 600.0));
        OWNER.set(self.app.hwnd);
        QL.with(|q| *q.borrow_mut() = Some(Box::new(ql)));
        self.on(name);
        self.app.status_note = None;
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

/// Another program deleted the file on show, or a cancelled copy took it away.
#[test]
fn a_file_that_is_gone_is_not_shown_any_longer() {
    let mut l = Look::new("ql-gone");
    let (a, _) = (l.put("a.txt", b"obsah"), l.put("b.txt", b"jiny"));
    l.on("a.txt");
    let state = || ql(|q| (q.view.state().to_string(), q.index.0));
    assert_eq!(state(), ("text".into(), 1));
    // Nothing is selected: the file is there all the same.
    l.app.tab_mut().sel.clear();
    l.follow();
    assert_eq!(state(), ("text".into(), 1));
    let aside = l.dir.0.with_extension("aside");
    std::fs::rename(&a, &aside).unwrap();
    l.app.reload(None);
    l.follow();
    let now = state();
    std::fs::rename(&aside, &a).unwrap();
    assert_eq!(now, (crate::preview::GONE.into(), 0));
    // Here it is again, not changed at all.
    l.on("a.txt");
    assert_eq!(state(), ("text".into(), 1));
}

/// The file on show is deleted by another program: the arrow goes to the one after it, and to none twice.
#[test]
fn the_arrow_goes_on_from_a_file_that_is_gone() {
    let mut l = Look::new("ql-next");
    let v = ["a.txt", "b.txt", "c.txt", "d.txt"].map(|n| l.put(n, b"obsah"));
    l.on("b.txt");
    let shown = |l: &mut Look, vk| {
        step(&mut l.app, vk);
        l.follow();
        ql(|q| q.path.clone())
    };
    let aside = l.dir.0.with_extension("aside");
    std::fs::rename(&v[1], &aside).unwrap();
    l.app.reload(None);
    l.follow();
    assert_eq!(shown(&mut l, VK_DOWN), v[2]);
    assert_eq!(shown(&mut l, VK_DOWN), v[3]);
    assert_eq!(shown(&mut l, VK_UP), v[2]);
    std::fs::rename(&aside, &v[1]).unwrap();
    l.app.reload(None);
    l.on("c.txt");
    std::fs::rename(&v[2], &aside).unwrap();
    l.app.reload(None);
    l.follow();
    assert_eq!(shown(&mut l, VK_UP), v[1]);
    std::fs::rename(&aside, &v[2]).unwrap();
    // The last one: there is none after it.
    l.app.reload(None);
    for (vk, to) in [(VK_UP, &v[2]), (VK_DOWN, &v[2])] {
        l.on("d.txt");
        std::fs::rename(&v[3], &aside).unwrap();
        l.app.reload(None);
        l.follow();
        assert_eq!(shown(&mut l, vk), *to);
        std::fs::rename(&aside, &v[3]).unwrap();
        l.app.reload(None);
    }
}

/// Another program deletes a file and writes it anew: nobody has to select it for the preview to follow.
#[test]
fn a_file_that_is_there_again_is_shown_again() {
    let mut l = Look::new("ql-again");
    let a = l.put("a.txt", b"obsah");
    l.put("b.txt", b"jiny");
    l.on("a.txt");
    let listed = |l: &mut Look| {
        l.app.reload(None);
        l.follow();
        ql(|q| (q.view.state().to_string(), q.index.0, q.entry.size))
    };
    let aside = l.dir.0.with_extension("aside");
    // The very same file first, then another one.
    std::fs::rename(&a, &aside).unwrap();
    let gone = (crate::preview::GONE.to_string(), 0, 5);
    assert_eq!(listed(&mut l), gone);
    std::fs::rename(&aside, &a).unwrap();
    assert_eq!(listed(&mut l), ("text".into(), 1, 5));
    std::fs::remove_file(&a).unwrap();
    assert_eq!(listed(&mut l), gone);
    l.put("a.txt", b"obsah znovu");
    assert_eq!(listed(&mut l), ("text".into(), 1, 11));
    assert_eq!(l.app.tab().sel.count(), 0);
}

/// Without a path on a disk nobody can say that it is gone, nor while there is no way to its drive.
#[test]
fn what_cannot_be_asked_about_is_not_called_gone() {
    let mut l = Look::new("ql-silent");
    l.put("b.txt", b"jiny");
    l.app.reload(None);
    let away = fsys::free_drive(0).join("a.txt");
    for (path, shell) in [(PathBuf::from("ahoj.txt"), Some(crate::shellns::ShellId([1, 2].into()))), (away, None)] {
        let entry = Entry { shell, ..test_entry(&path.file_name().unwrap().to_string_lossy()) };
        ql(|q| (q.path, q.entry, q.index, q.view.content) = (path.clone(), entry, (1, 3), Content::Icon));
        l.follow();
        assert_eq!(ql(|q| q.view.state().to_string()), "icon", "{path:?}");
    }
}

/// Its row was listed as it is at the end while the copy still had it open: nothing else would read it again.
#[test]
fn a_file_that_was_being_copied_is_shown_when_the_copy_is_over() {
    use crate::progress::{self, Plan};
    use std::os::windows::fs::OpenOptionsExt;
    let mut l = Look::new("ql-copied");
    let a = l.put("a.txt", b"obsah");
    let plan = Plan { kind: Some(crate::shell::ops::Kind::Copy), sources: vec![r"C:\z\a.txt".into()], target: Some(l.dir.0.clone()), ..Default::default() };
    let op = progress::begin(HWND::default(), "kopírování 1 položky".into(), None, plan);
    op.runs();
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&a).unwrap();
    l.on("a.txt");
    assert_eq!(ql(|q| q.view.state().to_string()), "Soubor se právě kopíruje, náhled bude k dispozici potom.");
    drop(held);
    progress::end(&op);
    crate::preview::tests::deliver();
    assert_eq!(ql(|q| q.view.state().to_string()), "text");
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
    assert!(on_show() == by_hand(&was, 1) && ql(|q| q.view.image().unwrap().was.is_some()));
    // Four presses are no step at all, nor are as many to one side as to the other.
    let bytes = std::fs::read(&p).unwrap();
    for keys in ["r r r r", "r shift+r", "r r shift+r r r r"] {
        l.keys(keys);
        write();
        assert!(!turn::busy(&p) && std::fs::read(&p).unwrap() == bytes, "{keys}");
    }
    // Undone and done again: that one step is all there is.
    assert_eq!(l.undo("ctrl+z"), "Vráceno: otočení „a.jpg“");
    assert_eq!(crate::undo::next(true), None);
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
    assert!(is_open() && ql(|q| !q.opens));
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
        assert!(ql(|q| q.view.image().unwrap().was.is_none()));
        run(a);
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

/// A large picture takes a while to be turned in its file. What the user has asked for meanwhile is done
/// after that, though Quick Look is closed by then or shows another file, and the window says so.
#[test]
fn what_waits_for_a_turn_is_done_wherever_the_user_is() {
    let mut l = Look::new("ql-waits");
    l.window();
    let b = l.put("b.jpg", &jpeg(Some(1), 60, 40));
    for (k, closed) in [true, false].into_iter().enumerate() {
        let leave = |l: &mut Look| if closed { close() } else { l.on("b.jpg") };
        let name = format!("a{k}.jpg");
        let p = l.put(&name, &jpeg(Some(1), 60, 40));
        let was = seen(&p);
        // A crop that was saved.
        l.reopen(&name);
        l.keys("r");
        assert_eq!(turn::begin(), [(p.clone(), 1)]);
        run(l.keys("c").pop().unwrap());
        l.keys("ctrl+shift+left");
        run(l.keys("enter").pop().unwrap());
        let new = l.dir.0.join(format!("a{k} – výřez.jpg"));
        assert!(!new.exists(), "not before");
        leave(&mut l);
        l.written(&p, 1);
        let got = seen(&new);
        assert_eq!((got.0, got.1), (30, 60), "{closed}");
        assert!(l.note().starts_with(&format!("Uloženo jako „a{k} – výřez.jpg“.")), "{closed}");
        assert!(!turn::busy(&p) && seen(&p) == by_hand(&was, 1));
        // A turn that was taken back.
        l.reopen(&name);
        l.keys("r");
        assert_eq!(turn::begin(), [(p.clone(), 1)]);
        run(l.keys("ctrl+z").pop().unwrap());
        leave(&mut l);
        l.written(&p, 1);
        assert!(seen(&p) == by_hand(&was, 1), "{closed}");
        assert_eq!(l.note(), format!("Vráceno: otočení „{name}“"));
    }
    // Without the turn there is no crop either, and that is said too.
    l.reopen("b.jpg");
    l.keys("r");
    turn::begin();
    run(l.keys("c").pop().unwrap());
    l.keys("ctrl+shift+left");
    run(l.keys("enter").pop().unwrap());
    let lock = |on| {
        let mut m = std::fs::metadata(&b).unwrap().permissions();
        m.set_readonly(on);
        std::fs::set_permissions(&b, m).unwrap();
    };
    lock(true);
    close();
    l.written(&b, 1);
    lock(false);
    assert_eq!(l.note(), "„b.jpg“ je jen pro čtení. Výřez se neuložil.");
    assert!(!l.names().contains(&"b – výřez.jpg".to_string()));
}

/// The last window closes too: fm goes on without one until what was asked for is done.
#[test]
fn what_waits_for_a_turn_is_done_without_a_window() {
    let mut l = Look::new("ql-alone");
    let (p, b) = (l.put("a.jpg", &jpeg(Some(1), 60, 40)), l.put("b.bmp", &a_bmp()));
    let was = seen(&p);
    l.on("a.jpg");
    l.keys("r");
    assert_eq!(turn::begin(), [(p.clone(), 1)]);
    run(l.keys("c").pop().unwrap());
    l.keys("ctrl+shift+left");
    run(l.keys("enter").pop().unwrap());
    close();
    assert!(crate::win::windows().is_empty());
    l.written(&p, 1);
    let new = l.dir.0.join("a – výřez.jpg");
    assert!(new.exists(), "{:?}", l.names());
    assert_eq!((seen(&new).0, seen(&new).1), (30, 60));
    // A turn that was taken back, also where only a copy is turned: that one goes.
    for (name, p) in [("a.jpg", &p), ("b.bmp", &b)] {
        let was = seen(p);
        l.reopen(name);
        l.keys("r");
        assert_eq!(turn::begin(), [(p.clone(), 1)]);
        run(l.keys("ctrl+z").pop().unwrap());
        close();
        l.written(p, 1);
        assert!(seen(p) == was, "{name}");
    }
    assert!(seen(&p) == by_hand(&was, 1) && !l.names().contains(&"b – otočené.png".to_string()), "{:?}", l.names());
}

/// Ctrl+Z while the turn is still being written is for that one, and what is pressed after it comes after
/// it, wherever the user is by then.
#[test]
fn an_undo_that_waits_has_its_place_among_the_presses() {
    let mut l = Look::new("ql-undo-waits");
    l.window();
    let (a, c) = (l.put("a.jpg", &jpeg(Some(1), 60, 40)), l.put("c.bmp", &a_bmp()));
    l.put("d.jpg", &jpeg(Some(1), 60, 40));
    let was = seen(&a);
    for closed in [false, true] {
        l.reopen("a.jpg");
        l.keys("r");
        assert_eq!(turn::begin(), [(a.clone(), 1)]);
        run(l.keys("ctrl+z").pop().unwrap());
        assert!(on_show() == was, "it goes back at once");
        l.keys("shift+r");
        assert!(on_show() == by_hand(&was, 3));
        if closed {
            close();
        }
        l.written(&a, 1);
        if !closed {
            write();
            l.done();
            assert!(on_show() == by_hand(&was, 3));
        }
        assert!(seen(&a) == by_hand(&was, 3), "{closed}");
        crate::undo::undo(&mut l.app);
        assert!(seen(&a) == was, "{closed}");
        l.app.reload(None);
    }
    // Ctrl+Y takes the undo back.
    l.reopen("a.jpg");
    l.keys("r");
    turn::begin();
    run(l.keys("ctrl+z").pop().unwrap());
    run(l.keys("ctrl+y").pop().unwrap());
    assert!(on_show() == by_hand(&was, 1));
    l.written(&a, 1);
    l.done();
    assert!(seen(&a) == by_hand(&was, 1));
    crate::undo::undo(&mut l.app);
    // The frame of a crop comes once the picture is as it was, and what it saves is of that one.
    l.reopen("a.jpg");
    l.keys("r");
    turn::begin();
    run(l.keys("ctrl+z").pop().unwrap());
    l.keys("c");
    assert!(ql(|q| { q.settle_picture(); q.crop.is_none() }), "not yet");
    l.written(&a, 1);
    l.done();
    l.keys("ctrl+shift+left");
    run(l.keys("enter").pop().unwrap());
    let new = seen(&l.dir.0.join("a – výřez.jpg"));
    assert_eq!((new.0, new.1), (50, 40));
    assert!(seen(&a) == was);
    // Of what gets a copy the original is on show again, and the next press is for that one.
    let was = seen(&c);
    l.reopen("c.bmp");
    l.keys("r");
    turn::begin();
    run(l.keys("ctrl+z").pop().unwrap());
    l.written(&c, 1);
    l.done();
    l.app.reload(None);
    l.follow();
    assert_eq!((l.names().iter().filter(|n| n.starts_with('c')).count(), l.shown()), (1, "c.bmp".to_string()));
    assert!(on_show() == was);
    l.reopen("c.bmp");
    l.keys("r");
    turn::begin();
    run(l.keys("ctrl+z").pop().unwrap());
    l.keys("shift+r");
    l.on("d.jpg");
    l.written(&c, 1);
    assert_eq!(l.names().iter().filter(|n| n.starts_with('c')).collect::<Vec<_>>(), ["c – otočené.png", "c.bmp"]);
    assert!(seen(&l.dir.0.join("c – otočené.png")) == by_hand(&was, 3));
}

/// Quick Look lies over another window by the time the turn is over, with the same picture.
#[test]
fn a_turn_ends_where_its_picture_is_on_show() {
    let mut l = Look::new("ql-other");
    let a = l.put("a.jpg", &jpeg(Some(1), 60, 40));
    let was = seen(&a);
    let first = l.app.hwnd;
    let h = unseen_window();
    let timer = || unsafe { KillTimer(Some(h), TIMER_TURN) }.is_ok();
    let begin = |l: &mut Look| {
        l.app.hwnd = first;
        l.reopen("a.jpg");
        l.keys("r");
        assert_eq!(turn::begin(), [(a.clone(), 1)]);
        l.app.hwnd = HWND(2 as _);
        l.reopen("a.jpg");
        ql(|q| q.hwnd = h);
    };
    begin(&mut l);
    // „Otevřít“ waits for the turn.
    run(After::Press(Part::Open));
    assert!(ql(|q| q.opens) && !timer());
    actions::look(first, Act::Turn(1), a.clone());
    assert!(ql(|q| q.opens && q.stands == 1 && q.left.is_some()) && timer(), "nothing would open it");
    ql(|q| (q.opens, q.hwnd) = (false, HWND::default()));
    assert!(on_show() == by_hand(&was, 1));
    // One that fails says why where the picture turns back.
    begin(&mut l);
    let lock = |on| {
        let mut m = std::fs::metadata(&a).unwrap().permissions();
        m.set_readonly(on);
        std::fs::set_permissions(&a, m).unwrap();
    };
    lock(true);
    actions::look(first, Act::Turn(1), a.clone());
    lock(false);
    ql(|q| q.hwnd = HWND::default());
    let _ = unsafe { DestroyWindow(h) };
    assert_eq!(said(), "„a.jpg“ je jen pro čtení.");
}

/// The same file in another place, as „Otevřít umístění souboru“ leaves it: what may be done there counts.
#[test]
fn the_buttons_follow_the_place() {
    let mut l = Look::new("ql-place");
    let a = l.put("a.bmp", &a_bmp());
    l.put("b.bmp", &a_bmp());
    l.on("a.bmp");
    let folder = l.app.tab().loc.clone();
    l.app.tab_mut().entries.iter_mut().for_each(|e| e.full = Some(l.dir.0.join(&e.name)));
    let rows = l.app.tab().entries.clone();
    l.reopen("b.bmp");
    l.app.tab_mut().entries = rows.clone();
    l.app.tab_mut().loc = Loc::Home;
    l.app.tab_mut().sel.select_only(0);
    l.follow();
    assert_eq!((l.shown(), ql(|q| q.edits)), ("a.bmp".into(), false));
    // In the same row there, and in another one.
    for swapped in [false, true] {
        l.app.tab_mut().loc = folder.clone();
        if swapped {
            l.app.tab_mut().entries.swap(0, 1);
            l.app.tab_mut().sel.select_only(1);
        }
        l.follow();
        assert!(ql(|q| q.path == a && q.edits), "{swapped}");
        run(l.keys("c").pop().unwrap());
        assert!(ql(|q| q.crop.is_some()));
        l.app.tab_mut().loc = Loc::Home;
        l.follow();
        assert!(ql(|q| !q.edits && q.crop.is_none()), "{swapped}");
    }
}

/// Its drive does not answer, and Quick Look is gone from the picture in the same moment.
#[test]
fn a_turn_that_cannot_begin_is_said_in_the_window() {
    let mut l = Look::new("ql-hung");
    l.window();
    let a = l.put("a.jpg", &jpeg(Some(1), 60, 40));
    l.put("b.jpg", &jpeg(Some(1), 60, 40));
    for closed in [false, true] {
        l.reopen("a.jpg");
        l.keys("r");
        l.app.tab_mut().sel.select_only(1);
        crate::fsys::HANGS.set(usize::MAX);
        if closed { close() } else { follow(&mut l.app) }
        crate::fsys::HANGS.set(0);
        assert_eq!((l.note().as_str(), turn::busy(&a)), (crate::shell::HUNG, false), "{closed}");
    }
}

/// As in the window that Quick Look lies over.
#[test]
fn undo_and_redo_have_the_keys_of_the_window() {
    let mut l = Look::new("ql-redo");
    l.window();
    let p = l.put("a.jpg", &jpeg(Some(1), 60, 40));
    let was = seen(&p);
    l.on("a.jpg");
    let mut press = |vk, ctrl, shift, alt| {
        down(vk, (ctrl, shift, alt), false);
        l.done();
        (0..4).find(|&q| seen(&p) == by_hand(&was, q)).unwrap()
    };
    press(VK_R, false, false, false);
    write();
    assert_eq!(press(VK_Z, true, false, false), 0);
    assert_eq!(press(VK_Z, true, true, false), 1, "Ctrl+Shift+Z");
    assert_eq!([press(VK_Z, true, false, true), press(VK_Y, true, false, true), press(VK_Z, true, true, true)], [1; 3], "AltGr");
    assert_eq!((press(VK_Z, true, false, false), press(VK_Y, true, false, false)), (0, 1));
    // What is not in the file yet is dropped by Ctrl+Z alone.
    press(VK_R, false, false, false);
    assert_eq!(press(VK_Z, true, true, false), 2);
    press(VK_R, false, false, false);
    press(VK_Z, true, false, true);
    assert!(turn::busy(&p));
    assert_eq!((press(VK_Z, true, false, false), turn::busy(&p)), (2, false));
}

/// The next key is there before the window has painted.
#[test]
fn a_key_after_an_arrow_is_for_the_next_file() {
    let mut l = Look::new("ql-arrow");
    l.window();
    let [a, b] = ["a.jpg", "b.jpg"].map(|n| l.put(n, &jpeg(Some(1), 60, 40)));
    let was = seen(&a);
    l.on("a.jpg");
    for vk in [VK_R, VK_RIGHT, VK_R] {
        down(vk, (false, false, false), false);
    }
    assert_eq!((l.shown(), turn::wanted(&b)), ("b.jpg".into(), 1));
    assert!(seen(&a) == by_hand(&was, 1));
}

/// Enter saves a crop, and Esc leaves it: held a little longer they must not go on with the window.
#[test]
fn a_key_that_is_held_acts_once() {
    let mut l = Look::new("ql-held");
    l.window();
    l.put("a.bmp", &a_bmp());
    l.on("a.bmp");
    let press = |vk, again| down(vk, (false, false, false), again);
    press(VK_C, false);
    l.keys("ctrl+shift+left");
    press(VK_RETURN, false);
    assert_eq!(l.shown(), "a – výřez.png");
    for vk in [VK_RETURN, VK_ESCAPE, VK_SPACE] {
        press(vk, true);
        assert!(is_open(), "{vk:?}");
    }
    // An arrow goes on as long as it is held.
    l.on("a – výřez.png");
    press(VK_RIGHT, true);
    assert_eq!(l.shown(), "a.bmp");
    press(VK_ESCAPE, false);
    assert!(!is_open());
}

/// A window that nobody sees: minimised, or gone with the one below it.
fn unseen_window() -> HWND {
    unsafe { CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_OVERLAPPEDWINDOW, 0, 0, 300, 200, None, None, None, None).unwrap() }
}

#[test]
fn what_is_said_waits_until_it_can_be_seen() {
    let _l = Look::new("ql-said");
    let h = unseen_window();
    ql(|q| q.hwnd = h);
    // (Only a timer that is on can be ended.)
    let runs = || unsafe { KillTimer(Some(h), TIMER_SAID) }.is_ok();
    ql(|q| q.say("„a.jpg“ je jen pro čtení.", true));
    assert!(!runs());
    let _ = unsafe { ShowWindow(h, SW_SHOWMINNOACTIVE) };
    ql(Ql::painted);
    assert!(!runs());
    let _ = unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
    // From the first time it is there, not from the last one; and anew for what is said next.
    ql(Ql::painted);
    assert!(runs());
    ql(Ql::painted);
    assert!(!runs());
    ql(|q| q.say("Uloženo.", false));
    ql(Ql::painted);
    assert!(runs());
    ql(|q| q.hwnd = HWND::default());
    let _ = unsafe { DestroyWindow(h) };
}

#[test]
fn the_frame_brings_a_minimised_window_back() {
    let mut l = Look::new("ql-min");
    l.put("a.bmp", &a_bmp());
    l.on("a.bmp");
    let h = unseen_window();
    ql(|q| q.hwnd = h);
    let small = || unsafe { IsIconic(h) }.as_bool();
    let _ = unsafe { ShowWindow(h, SW_SHOWMINNOACTIVE) };
    assert!(small());
    crop(&mut l.app);
    assert!(!small());
    let _ = unsafe { DestroyWindow(h) };
    ql(|q| q.hwnd = HWND::default());
}

/// The copy or the crop on show lies over the row of its original. Who asks for that one gets it.
#[test]
fn the_original_can_be_had_again() {
    let mut l = Look::new("ql-original");
    l.put("a.bmp", &a_bmp());
    l.on("a.bmp");
    let made = |l: &mut Look| {
        run(l.keys("c ctrl+shift+left enter").pop().unwrap());
        l.follow();
        assert!(l.shown().starts_with("a – výřez"), "it stays");
    };
    made(&mut l);
    crop(&mut l.app);
    ql(|q| q.settle_picture());
    assert_eq!((l.shown(), ql(|q| q.crop.as_ref().map(Crop::value))), ("a.bmp".into(), Some("60 × 40 px, od 0, 0".into())));
    // A click on the row, which is selected already.
    l.keys("esc");
    made(&mut l);
    (l.app.w, l.app.h) = (1000.0, 700.0);
    l.app.relayout();
    let r = l.app.item_rect(l.app.tab().sel.first().unwrap());
    l.app.mouse_down(r.x + 60.0, r.cy(), false, false);
    l.follow();
    assert_eq!(l.shown(), "a.bmp");
}

/// Saved, but the turn before it is not in the file yet: Esc takes that back, and the next frame is a
/// new one.
#[test]
fn leaving_the_crop_takes_back_its_saving() {
    let mut l = Look::new("ql-esc");
    let p = l.put("a.jpg", &jpeg(Some(1), 60, 40));
    l.on("a.jpg");
    l.keys("r");
    turn::begin();
    run(l.keys("c").pop().unwrap());
    l.keys("ctrl+shift+left");
    run(l.keys("enter").pop().unwrap());
    assert!(ql(|q| !q.saves()));
    l.keys("esc");
    run(l.keys("c").pop().unwrap());
    l.keys("ctrl+shift+up");
    assert!(ql(|q| q.saves()), "the new frame can be saved");
    l.written(&p, 1);
    l.done();
    assert_eq!((l.names(), ql(|q| q.crop.is_some())), (vec!["a.jpg".to_string()], true));
}

/// The copy that a turn has made is still being read: its frame has no place in the window until then.
#[test]
fn a_frame_without_its_picture_is_left_alone() {
    let mut l = Look::new("ql-none");
    l.put("a.bmp", &a_bmp());
    l.on("a.bmp");
    l.keys("c ctrl+shift+left");
    let g = Gfx::new().unwrap();
    let frame = || ql(|q| super::tests::frame(q, &g));
    let corner = ql(|q| q.crop.as_ref().unwrap().rect(q.on().unwrap()));
    let there = ql(|q| std::mem::replace(&mut q.view.content, Content::Loading));
    let with = frame();
    let part = || ql(|q| q.crop.as_ref().unwrap().part);
    let was = part();
    ql(|q| q.hold(corner.r(), corner.b()));
    assert!(!ql(|q| q.drag(corner.r() - 9.0, corner.b() - 9.0, false)) && part() == was);
    ql(|q| q.let_loose());
    // Nothing of it is painted below the bar (which says how large it is).
    let crop = ql(|q| q.crop.take());
    let row = 900 * 4 * BAR_H as usize;
    assert!(with[row..] == frame()[row..]);
    ql(|q| (q.crop, q.view.content) = (crop, there));
    // A button that went down before the picture was gone holds the same corner after it.
    ql(|q| q.hold(corner.r(), corner.b()));
    let there = ql(|q| std::mem::replace(&mut q.view.content, Content::Loading));
    ql(|q| q.drag(corner.r() - 5.0, corner.b() - 5.0, false));
    assert_eq!(part(), was);
    ql(|q| q.view.content = there);
    ql(|q| q.drag(corner.r() - 5.0, corner.b() - 5.0, false));
    assert_eq!((part().r, part().b), (was.r - 5, was.b - 5));
}

/// It was drawn on a picture that another program has replaced since; the new one is being read.
#[test]
fn a_crop_of_what_is_gone_is_refused() {
    let mut l = Look::new("ql-replaced");
    let p = l.put("a.bmp", &a_bmp());
    l.on("a.bmp");
    l.keys("c ctrl+shift+left");
    let other: Vec<u8> = colours(60, 40).into_iter().rev().collect();
    std::fs::write(&p, file(&GUID_ContainerFormatBmp, GUID_WICPixelFormat24bppBGR, (60, 40), &[&other], &[])).unwrap();
    ql(|q| crate::preview::tests::reads_again(&mut q.view));
    run(l.keys("enter").pop().unwrap());
    // It is here now.
    ql(|q| q.view.anew());
    go_on();
    assert_eq!((said().as_str(), l.names()), ("„a.bmp“ mezitím změnil jiný program.", vec!["a.bmp".to_string()]));
}

/// The buttons are there while a picture is being read, and so are their keys.
#[test]
fn a_press_counts_before_the_picture_is_there() {
    let mut l = Look::new("ql-early");
    let p = l.put("a.jpg", &jpeg(Some(1), 60, 40));
    let was = seen(&p);
    l.on("a.jpg");
    let loading = || ql(|q| std::mem::replace(&mut q.view.content, Content::Loading));
    let there = loading();
    l.keys("r c");
    assert_eq!((turn::wanted(&p), ql(|q| q.crops)), (1, true));
    ql(|q| q.view.content = there);
    assert!(on_show() == by_hand(&was, 1) && ql(|q| q.crop.is_some()));
    l.keys("esc ctrl+z");
    // Nobody has seen what cannot be shown: it is not turned.
    let _ = loading();
    l.keys("r");
    ql(|q| {
        q.view.content = Content::Cannot("Obrázek nelze zobrazit. Může být poškozený.".into());
        q.settle_picture();
    });
    assert!(!turn::busy(&p));
}
