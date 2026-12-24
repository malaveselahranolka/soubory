//! Tests of what meets in one window: two panes, running operations, what takes up space.
use crate::app::{App, Focus, Hit, Loc};
use crate::panes::{self, tests::real};
use crate::progress::{self, Do, view};
use crate::shell::nothing_after;
use std::path::{Path, PathBuf};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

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

/// One strip for the window, in its bottom right corner, with either pane in use.
#[test]
fn the_strip_belongs_to_the_window() {
    // Text is measured with the real fonts.
    let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
    let (mut app, d) = beside_an_overview("strip");
    progress::fake("run:42");
    progress::fake("pause");
    let at = view::strip_rect(&app).unwrap();
    assert!(at.x > app.lay.divider.unwrap().r() && at.r() <= app.lay.card.r());
    for k in 0..2 {
        assert_eq!((app.cur, view::strip_rect(&app), app.hit(at.cx(), at.cy())), (k, Some(at), Hit::Progress));
        // A click on it leaves the pane in use alone.
        app.mouse_move(at.cx(), at.cy());
        assert_eq!(app.hover, Hit::Progress);
        app.mouse_down(at.cx(), at.cy(), false, false);
        app.mouse_up(at.cx(), at.cy(), false, false);
        let p = view::panel_rect(&app).unwrap();
        assert!(app.progress_open && app.cur == k && p.b() <= at.y, "{p:?}");
        for h in view::controls(&app).into_iter().filter(|h| *h != Hit::Progress) {
            let r = crate::focus::rect(&app, h).unwrap();
            assert_eq!(app.hit(r.cx(), r.cy()), h);
        }
        assert_eq!(app.hit(p.x + 3.0, p.y + 3.0), Hit::ProgressCard);
        app.mouse_down(p.x + 3.0, p.y + 3.0, false, false);
        app.mouse_up(p.x + 3.0, p.y + 3.0, false, false);
        assert!(app.progress_open && app.cur == k, "it lets nothing through");
        // Esc: the panel first, then what it always did.
        app.tab_mut().sel.select_all();
        app.key(VK_ESCAPE, false, false, false);
        assert_eq!((app.progress_open, app.cur, app.tab().sel.count()), (false, k, app.tab().entries.len()));
        app.key(VK_ESCAPE, false, false, false);
        assert_eq!(app.tab().sel.count(), 0);
        panes::activate(&mut app);
    }
    std::fs::remove_dir_all(&d).unwrap();
}

/// Tab: the list in use, the other one, then the parts as they are listed in ARCHITECTURE.md.
#[test]
fn one_ring_goes_through_everything() {
    let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
    let (mut app, d) = beside_an_overview("ring");
    app.new_tab(Loc::Computer);
    app.switch_tab(0);
    progress::fake("run:42");
    // The buttons above the overview get their places when they are painted.
    panes::activate(&mut app);
    app.scope_rects.replace(vec![app.lay.scope.unwrap(); 3]);
    panes::activate(&mut app);
    for k in 0..2 {
        view::toggle(&mut app);
        app.focus = Focus::Content;
        let mut seen = Vec::new();
        for _ in 0..30 {
            crate::focus::next(&mut app, false);
            seen.push(match app.focus {
                Focus::Content => ["left", "right"][app.cur],
                Focus::Search => "search",
                Focus::Bar(Hit::Crumb(_)) => "path",
                Focus::Bar(Hit::Progress) => "strip",
                Focus::Bar(Hit::ProgressBtn(_, Do::Pause)) => "panel",
                Focus::Bar(Hit::SideRow(_)) => "sidebar",
                Focus::Bar(Hit::SidebarBtn) => "toolbar",
                Focus::Bar(Hit::Tab(_)) => "tabs",
                Focus::Bar(Hit::Scope(_)) => "bar",
                Focus::Bar(Hit::Header(_)) => "headers",
                Focus::Bar(Hit::PaneResize) => "line",
                h => panic!("{h:?}"),
            });
            if app.cur == k && app.focus == Focus::Content {
                break;
            }
        }
        // The parts are those of the pane Tab came to last.
        let mut want = vec![["right", "left"][k], "path", "strip", "panel", "sidebar", "toolbar", "search", "tabs", "bar", "headers", "line", ["left", "right"][k]];
        if k == 1 {
            want.retain(|p| *p != "bar");
        }
        assert_eq!(seen, want);
        view::toggle(&mut app);
        panes::activate(&mut app);
    }
    std::fs::remove_dir_all(&d).unwrap();
}

/// What was cancelled and how it comes back is said, not what happens to the space.
#[test]
fn a_cancelled_delete_is_not_followed_by_the_note_about_the_bin() {
    let mut app = App::new(Loc::Computer);
    app.offscreen = true;
    app.note("Zrušeno");
    let r = crate::shell::ops::Report { facts: vec![crate::shell::ops::Fact::Recycled(r"C:\x".into(), r"C:\$R".into())], cancelled: true, ..Default::default() };
    crate::usage::after_recycling()(Some(&mut app), &r);
    assert_eq!(app.status_note.as_ref().unwrap().text, "Zrušeno");
}

#[test]
fn a_drive_an_operation_uses_stays_in_both_panes() {
    let (mut app, d) = beside_an_overview("in-use");
    let op = progress::begin(app.hwnd, "kopírování „a“".into(), None, progress::Plan { sources: vec![r"Q:\a".into()], target: Some(d.clone()), ..Default::default() });
    crate::removal::eject(&mut app, Path::new(r"Q:\"));
    let says = app.status_note.as_ref().map(|n| n.text.clone()).unwrap_or_default();
    assert!(says.starts_with("Na této jednotce ještě probíhá"), "{says}");
    assert_eq!((&app.tabs[0].loc, &app.tabs[1].loc), (&Loc::Folder(d.join("a")), &over(&d)));
    progress::end(&op);
    std::fs::remove_dir_all(&d).unwrap();
}

/// A drive goes away with a folder in one pane, an overview in the other and one more card on it.
#[test]
fn a_drive_that_goes_takes_both_panes_and_hidden_cards_with_it() {
    let (mut app, d) = beside_an_overview("eject");
    app.new_tab(Loc::Folder(d.join("b")));
    app.new_tab(Loc::Folder(std::env::temp_dir()));
    app.switch_tab(0);
    panes::activate(&mut app);
    crate::win::follow_drives_in(&mut app, |p| p.starts_with(&d));
    let shown: Vec<bool> = app.tabs.iter().map(|t| t.loc == Loc::Computer).collect();
    assert_eq!((app.cur, shown, panes::both(&app)), (1, vec![true, true, true, false], true));
    assert!(app.tabs[1].entries.iter().all(|e| e.name != "a"));
    // Back is where it was: there once the drive is again.
    app.back();
    assert_eq!(app.tab().loc, over(&d));
    std::fs::remove_dir_all(&d).unwrap();
}
