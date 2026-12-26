//! The comparison in a window without a screen.
use super::*;
use crate::fsys::SortKey as Col;
use crate::compare::tests::Trees;

/// Both folders of `t` open side by side, the left one in use.
pub fn window(t: &Trees) -> App {
    let _ = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
    let mut app = App::new(Loc::Folder(t.root(LEFT)));
    app.offscreen = true;
    (app.w, app.h) = (1120.0, 720.0);
    app.reload(None);
    panes::open(&mut app, Loc::Folder(t.root(RIGHT)));
    assert_eq!((app.tabs.len(), app.cur), (2, 0));
    app
}

/// The rows of a pane with what they say.
pub fn rows(app: &App, k: usize) -> Vec<(String, String)> {
    let t = &app.tabs[k];
    t.entries.iter().map(|e| (e.name.clone(), mark(t, e).text())).collect()
}

fn row(name: &str, mark: &str) -> (String, String) {
    (name.into(), mark.into())
}

/// Before the next painting.
fn paint(app: &mut App) {
    panes::catch_up(app);
    panes::catch_up(app);
}

fn note(app: &mut App) -> Option<String> {
    app.status_note.take().map(|n| n.text)
}

fn two(tag: &str) -> Trees {
    let t = Trees::new(tag);
    t.both("stejny.txt", "x");
    t.both("spolu/uvnitr/hluboko.txt", "x");
    t.file(LEFT, "spolu/navic.txt", "x", 0.0);
    t.file(LEFT, "novy.txt", "nový", 0.0);
    t.file(RIGHT, "novy.txt", "starý", 100.0);
    t.file(RIGHT, "jen vpravo/a.txt", "x", 0.0);
    t.file(LEFT, "a jen vlevo/a.txt", "x", 0.0);
    t
}

#[test]
fn a_comparison_shows_marks_and_leaves_no_trace() {
    let t = two("trace");
    let mut app = window(&t);
    for k in [0, 1] {
        panes::with_pane(&mut app, k, |a| a.set_view(if k == 0 { View::Icons } else { View::List }));
    }
    panes::with_pane(&mut app, 1, |a| a.sort_by(SortKey::Size, false));
    app.tabs[1].cols = vec![(Col::Name, 300.0), (Col::Size, 90.0)];
    let look = |a: &App| [0, 1].map(|k| (a.tabs[k].view, a.tabs[k].sort, a.tabs[k].asc, a.tabs[k].group, a.tabs[k].cols.clone(), a.tabs[k].entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>()));
    let was = look(&app);
    toggle(&mut app);
    assert!(app.compare.is_some() && app.tabs.iter().all(|t| t.view == View::List && t.compare.is_some()));
    assert_eq!(rows(&app, 0), [row("a jen vlevo", "+ jen tady"), row("spolu", "≠ uvnitř 1 rozdíl"), row("novy.txt", "↑ novější"), row("stejny.txt", "stejné")]);
    let right = rows(&app, 1);
    assert!(right.contains(&row("jen vpravo", "+ jen tady")) && right.contains(&row("novy.txt", "↓ starší")) && right.len() == 4, "{right:?}");
    // The mark stands right after the name in both.
    for k in [0, 1] {
        panes::with_pane(&mut app, k, |a| assert_eq!(crate::columns::shown(a)[1].0, Col::Compare));
    }
    // It is always a list, and nothing of it is remembered as the look of the place.
    panes::with_pane(&mut app, 1, |a| a.set_view(View::Icons));
    assert_eq!((app.tabs[1].view, note(&mut app).as_deref()), (View::List, Some(ONLY_LIST)));
    assert_eq!(crate::viewstore::Look::of(&app.tabs[0]).view, View::Icons);
    toggle(&mut app);
    assert_eq!(note(&mut app).as_deref(), Some("Porovnávání skončilo."));
    assert!(app.compare.is_none() && app.tabs.iter().all(|t| t.compare.is_none()));
    assert_eq!(look(&app), was);
    assert!(!crate::columns::shown(&app).iter().any(|c| c.0 == Col::Compare));
}

#[test]
fn what_cannot_be_compared_is_refused() {
    let t = two("refuse");
    let mut app = window(&t);
    let says = |app: &mut App, l: Loc, r: Loc| {
        app.go(l);
        panes::with_pane(app, 1, |a| a.go(r));
        toggle(app);
        assert!(app.compare.is_none() && app.tabs.iter().all(|t| t.compare.is_none()));
        note(app).unwrap()
    };
    let at = |rel: &str| Loc::Folder(t.root(LEFT).join(rel));
    let left = Loc::Folder(t.root(LEFT));
    assert_eq!(says(&mut app, left.clone(), Loc::Computer), "Porovnat jdou jen dvě složky.");
    assert_eq!(says(&mut app, left.clone(), left.clone()), "V obou panelech je stejná složka.");
    assert_eq!(says(&mut app, left.clone(), at("spolu")), "Jedna složka je uvnitř druhé, porovnat nejdou.");
    assert_eq!(says(&mut app, at("spolu"), left), "Jedna složka je uvnitř druhé, porovnat nejdou.");
    panes::close(&mut app, 1);
    toggle(&mut app);
    assert_eq!(note(&mut app).as_deref(), Some("Druhý panel není otevřený. Otevřete ho klávesami Ctrl+Shift+D."));
}

/// The quick actions work in a compared pane, and the marks follow what they did.
#[test]
fn pictures_are_turned_and_converted_in_a_compared_pane() {
    use crate::shell::{C_TO_PDF, C_TO_PNG, C_TURN_RIGHT, run_command};
    let t = Trees::new("pictures");
    let jpg = crate::picture::tests::jpeg(Some(1), 40, 24);
    for side in [LEFT, RIGHT] {
        t.file(side, "a.jpg", "", 0.0);
        std::fs::write(t.root(side).join("a.jpg"), &jpg).unwrap();
        t.touch(side, "a.jpg", 0.0);
    }
    let mut app = window(&t);
    toggle(&mut app);
    let marks = |app: &mut App| {
        crate::undo::refresh(app);
        paint(app);
        [0, 1].map(|k| rows(app, k))
    };
    let same = [vec![row("a.jpg", "stejné")], vec![row("a.jpg", "stejné")]];
    assert_eq!(marks(&mut app), same);
    app.tab_mut().sel.select_only(0);
    run_command(&mut app, C_TURN_RIGHT);
    assert_eq!(marks(&mut app), [vec![row("a.jpg", "↑ novější")], vec![row("a.jpg", "↓ starší")]]);
    crate::undo::undo(&mut app);
    assert_eq!(marks(&mut app), same);
    // Also when the camera's clock is ahead, so that a turn cannot have the time of now.
    let ahead = std::time::SystemTime::now() + Duration::from_secs(86_400);
    [LEFT, RIGHT].iter().for_each(|s| std::fs::File::options().write(true).open(t.root(*s).join("a.jpg")).unwrap().set_modified(ahead).unwrap());
    assert_eq!(marks(&mut app), same);
    app.tab_mut().sel.select_only(0);
    run_command(&mut app, C_TURN_RIGHT);
    assert_eq!(marks(&mut app)[0], [row("a.jpg", "↑ novější")]);
    crate::undo::undo(&mut app);
    assert_eq!(marks(&mut app), same);
    app.tab_mut().sel.select_only(0);
    note(&mut app);
    run_command(&mut app, C_TO_PNG);
    // It is seen right there, so nobody has to be told where it is.
    assert_eq!(note(&mut app), None);
    assert_eq!(marks(&mut app), [vec![row("a.jpg", "stejné"), row("a.png", "+ jen tady")], vec![row("a.jpg", "stejné")]]);
    assert!(app.compare.is_some() && !t.root(RIGHT).join("a.png").exists());
    crate::undo::undo(&mut app);
    assert_eq!(marks(&mut app), same);
    app.tab_mut().sel.select_only(0);
    note(&mut app);
    run_command(&mut app, C_TO_PDF);
    assert_eq!(note(&mut app), None);
    assert_eq!(marks(&mut app), [vec![row("a.jpg", "stejné"), row("a.pdf", "+ jen tady")], vec![row("a.jpg", "stejné")]]);
    crate::undo::undo(&mut app);
    assert_eq!(marks(&mut app), same);
}

fn places(t: &Trees, app: &App) -> [String; 2] {
    [LEFT, RIGHT].map(|s| app.tabs[s].loc.folder().map_or("?".into(), |p| p.strip_prefix(t.root(s)).map_or("jinde".into(), |p| p.to_string_lossy().into_owned())))
}

#[test]
fn both_panes_go_down_up_and_back_together() {
    let t = two("linked");
    let mut app = window(&t);
    toggle(&mut app);
    let go = |app: &mut App, k: usize, rel: &str| {
        let to = Loc::Folder(at(&t.root(k), Path::new(rel)));
        panes::with_pane(app, k, |a| a.go(to));
        paint(app);
        places(&t, app)
    };
    assert_eq!(go(&mut app, 0, "spolu"), ["spolu", "spolu"]);
    assert_eq!(rows(&app, 0), [row("uvnitr", "stejné"), row("navic.txt", "+ jen tady")]);
    // The other one leads as well, and neither sends the first one on.
    assert_eq!(go(&mut app, 1, r"spolu\uvnitr"), [r"spolu\uvnitr", r"spolu\uvnitr"]);
    app.up();
    paint(&mut app);
    assert_eq!(places(&t, &app), ["spolu", "spolu"]);
    app.back();
    paint(&mut app);
    assert_eq!(places(&t, &app), [r"spolu\uvnitr", r"spolu\uvnitr"]);
    for want in ["spolu", ""] {
        app.back();
        paint(&mut app);
        assert_eq!(places(&t, &app), [want, want]);
    }
    // Back took the other one back as well, instead of adding to its history.
    assert_eq!([0, 1].map(|k| app.tabs[k].hist.entries_back().count()), [0, 0]);
    app.forward();
    paint(&mut app);
    assert_eq!(places(&t, &app), ["spolu", "spolu"]);
    app.back();
    paint(&mut app);
    // What only one side has: the other one stays, and everything in there is only here.
    assert_eq!(go(&mut app, 0, "a jen vlevo"), ["a jen vlevo", ""]);
    assert_eq!(rows(&app, 0), [row("a.txt", "+ jen tady")]);
    app.up();
    paint(&mut app);
    assert_eq!(places(&t, &app), ["", ""]);
    assert!(app.compare.is_some() && note(&mut app).is_none());
}

#[test]
fn leaving_the_pair_ends_it() {
    let t = two("leave");
    for how in 0..3 {
        let mut app = window(&t);
        app.set_view(View::Icons);
        toggle(&mut app);
        assert_eq!(app.tab().view, View::List);
        match how {
            0 => app.go(Loc::Folder(t.0.clone())),
            1 => panes::close(&mut app, 1),
            _ => panes::with_pane(&mut app, 1, |a| a.go(Loc::Computer)),
        }
        paint(&mut app);
        assert!(app.compare.is_none() && app.tabs.iter().all(|t| t.compare.is_none()), "{how}");
        assert_eq!(note(&mut app).as_deref(), Some("Porovnávání skončilo."), "{how}");
        if how > 0 {
            assert_eq!(app.tab().view, View::Icons);
        } else {
            // On the way back the folder looks as it did before.
            app.back();
            paint(&mut app);
            assert_eq!((app.tab().view, app.compare.is_none()), (View::Icons, true));
        }
    }
}

#[test]
fn the_header_puts_differences_first() {
    let t = two("sort");
    let mut app = window(&t);
    toggle(&mut app);
    app.set_sort(SortKey::Compare);
    let names = |app: &App| rows(app, 0).into_iter().map(|r| r.0).collect::<Vec<_>>();
    assert_eq!(names(&app), ["a jen vlevo", "novy.txt", "spolu", "stejny.txt"]);
    app.set_sort(SortKey::Compare);
    assert_eq!(names(&app), ["stejny.txt", "spolu", "novy.txt", "a jen vlevo"]);
    toggle(&mut app);
    assert_eq!(app.tab().sort, SortKey::Name);
}

#[test]
fn news_from_the_disk_come_with_the_next_walk() {
    let t = two("fresh");
    let mut app = window(&t);
    toggle(&mut app);
    assert_eq!(text(&app), "Jen tady 2, novější 1");
    // Another program: the list follows its folder, the marks do not.
    t.file(LEFT, "cizi.txt", "x", 0.0);
    app.reload(None);
    paint(&mut app);
    assert_eq!(text(&app), "Jen tady 2, novější 1 · změněno, F5 porovná znovu");
    assert!(rows(&app, 0).contains(&row("cizi.txt", "…")));
    app.ask_again();
    paint(&mut app);
    assert_eq!(text(&app), "Jen tady 3, novější 1");
    assert!(rows(&app, 0).contains(&row("cizi.txt", "+ jen tady")));
    // After an operation of fm's the lists may be older than the walk: they are listed again.
    t.file(LEFT, "dalsi.txt", "x", 0.0);
    crate::search::after_operation(&mut app);
    paint(&mut app);
    assert_eq!(text(&app), "Jen tady 4, novější 1");
    assert!(rows(&app, 0).contains(&row("dalsi.txt", "+ jen tady")));
}

#[test]
fn an_ejected_drive_stops_the_walk() {
    let t = two("eject");
    let mut app = window(&t);
    toggle(&mut app);
    let root = crate::fsys::root_key(&t.0).unwrap();
    leave_drive(&mut app, "Ž:");
    assert!(text(&app).starts_with("Jen tady"));
    leave_drive(&mut app, &root);
    assert_eq!(text(&app), "Zastaveno, F5 porovná znovu");
}

/// Another program deleted one of the two: no drive is to blame, and there is nothing to copy to or from.
#[test]
fn a_folder_that_is_gone_is_said_and_the_buttons_rest() {
    let t = two("gone");
    let mut app = window(&t);
    toggle(&mut app);
    assert!(labels(&app)[0].1);
    let aside = t.0.join("jinde");
    std::fs::rename(t.root(RIGHT), &aside).unwrap();
    // The list of that pane follows by itself, and the comparison with it.
    panes::with_pane(&mut app, 1, |a| a.reload(None));
    paint(&mut app);
    let gone = "Složka vpravo neexistuje nebo byla přesunuta.";
    assert_eq!((text(&app).as_str(), &labels(&app)[0]), (gone, &("Kopírovat doprava".to_string(), false)));
    panes::with_pane(&mut app, 1, |a| assert_eq!((text(a).as_str(), labels(a)[0].1), (gone, false)));
    assert!(rows(&app, 0).iter().all(|r| r.1 == "…"));
    // F5 and a comparison begun anew say the same.
    app.ask_again();
    paint(&mut app);
    assert_eq!(text(&app), gone);
    toggle(&mut app);
    toggle(&mut app);
    paint(&mut app);
    assert_eq!(text(&app), gone);
    // It is back: so is the comparison.
    std::fs::rename(&aside, t.root(RIGHT)).unwrap();
    panes::with_pane(&mut app, 1, |a| a.reload(None));
    paint(&mut app);
    assert_eq!((text(&app).as_str(), &labels(&app)[0]), ("Jen tady 2, novější 1", &("Kopírovat doprava (3)".to_string(), true)));
}

/// The same below the two: the marks follow once, and not again and again while its pane says so.
#[test]
fn a_folder_inside_that_is_gone_is_compared_once_more() {
    let t = two("gone-inside");
    let mut app = window(&t);
    toggle(&mut app);
    app.go(Loc::Folder(t.root(LEFT).join("spolu")));
    paint(&mut app);
    assert_eq!(places(&t, &app), ["spolu", "spolu"]);
    std::fs::remove_dir_all(t.root(RIGHT).join("spolu")).unwrap();
    panes::with_pane(&mut app, 1, |a| a.reload(None));
    assert!(app.tabs[1].error.is_some());
    paint(&mut app);
    assert_eq!(rows(&app, 0), [row("uvnitr", "+ jen tady"), row("navic.txt", "+ jen tady")]);
    let walk = app.compare.as_ref().unwrap().walk.found.clone();
    paint(&mut app);
    assert!(Arc::ptr_eq(&walk, &app.compare.as_ref().unwrap().walk.found));
}

/// The folder may be a link to the drive.
#[test]
fn a_walk_behind_a_link_stops_with_its_drive() {
    let t = two("eject-link");
    let mut app = window(&t);
    toggle(&mut app);
    let (_d, link) = crate::links::tests::elsewhere("compare");
    app.compare.as_mut().unwrap().roots[LEFT] = link.join("a");
    for (root, over) in [(r"M:\", false), (r"N:\", true)] {
        leave_drive(&mut app, root);
        assert_eq!((app.compare.as_ref().unwrap().walk.token.is_cancelled(), text(&app) == "Zastaveno, F5 porovná znovu"), (over, over), "{root}");
    }
    // Pulled out without a word.
    toggle(&mut app);
    toggle(&mut app);
    app.compare.as_mut().unwrap().roots[LEFT] = link.join("a");
    crate::win::follow_drives_in(&mut app, crate::fsys::gone);
    assert!(app.compare.as_ref().unwrap().walk.token.is_cancelled());
}

#[test]
fn differences_are_selected() {
    let t = two("pick");
    let mut app = window(&t);
    toggle(&mut app);
    pick(&mut app);
    let names: Vec<_> = app.tab().selected_paths().iter().map(|p| crate::shell::ops::name(p)).collect();
    assert_eq!(names, ["a jen vlevo", "spolu", "novy.txt"]);
}

#[test]
fn the_summary_says_what_was_found() {
    let c = |only, newer, other, unsure, all, hidden| Counts { only, newer, other, unsure, all, hidden, protected: 0 };
    for (c, hidden, want) in [
        (c(0, 0, 0, 0, 0, 0), false, "Složky jsou stejné"),
        (c(12, 3, 1, 0, 20, 0), false, "Jen tady 12, novější 3, jiné 1"),
        (c(0, 0, 0, 0, 4, 0), false, "Nic navíc ani novějšího"),
        (c(0, 0, 0, 2, 0, 0), false, "Žádný rozdíl, neporovnáno 2"),
        (c(1240, 0, 0, 1, 1240, 2), false, "Jen tady 1 240, neporovnáno 1, 2 rozdíly ve skrytých"),
        (c(1, 0, 0, 0, 1, 1), true, "Jen tady 1"),
        (c(0, 0, 0, 0, 1, 1), false, "Nic navíc ani novějšího, 1 rozdíl ve skrytých"),
    ] {
        assert_eq!(summary(&c, hidden).replace('\u{a0}', " "), want);
    }
}

#[test]
fn the_bar_is_in_the_pane_and_its_menu_always_there() {
    let t = two("bar");
    let mut app = window(&t);
    assert_eq!(crate::placebar::above(&app), None);
    let without = app.lay.body.y;
    toggle(&mut app);
    assert_eq!(crate::placebar::above(&app), Some(crate::placebar::Above::Compare));
    assert!(app.lay.body.y > without && app.lay.body.y == panes::lay(&app, 1).body.y);
    assert!(labels(&app).last().unwrap().1);
    toggle(&mut app);
    assert_eq!(app.lay.body.y, without);
}

#[test]
fn the_bar_drops_the_text_first_and_then_shortens_its_button() {
    let bar = |w: f32| Rect::new(300.0, 40.0, w, 36.0);
    let what = |w: f32, scale: f32, on: bool| {
        // „Kopírovat doprava (1 240)“, „Doprava (1 240)“, „Jen tady 1 240, novější 3, jiné 1“ and a shorter one.
        let l = lay(bar(w), [150.0 * scale, 88.0 * scale], &[180.0 * scale, 90.0 * scale], on);
        // Everything is in the bar, nothing over anything else, and a name is cut only at the very end.
        assert!(l.button.x >= 308.0 && l.button.r() < l.more.x && l.more.r() + 8.0 <= 300.0 + w, "{w} {scale} {l:?}");
        assert!(l.button.w >= [150.0, 88.0][l.short as usize] * scale + 4.0, "{w} {scale} {l:?}");
        if let Some((k, r)) = l.text {
            assert!(r.x >= l.more.r() + 8.0 && r.r() <= 300.0 + w && r.w > [180.0, 90.0][k] * scale, "{w} {scale} {l:?}");
        }
        (l.short, l.text.map(|t| t.0))
    };
    for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.25] {
        for w in (260..=900).step_by(5) {
            what(w as f32, scale, true);
            what(w as f32, scale, false);
        }
    }
    assert_eq!([500.0, 400.0, 300.0, 260.0].map(|w| what(w, 1.0, true)), [(false, Some(0)), (false, Some(1)), (false, None), (false, None)]);
    // One that does nothing now makes room for the reason.
    assert_eq!([500.0, 400.0, 300.0].map(|w| what(w, 1.0, false)), [(false, Some(0)), (false, Some(1)), (true, Some(1))]);
    assert_eq!(what(260.0, 2.25, true), (true, None));
}

#[test]
fn the_question_says_all_that_will_happen() {
    let d = |kind, size, online| Diff { rel: "x".into(), kind, dir: false, size, online, cloud: false, hidden: Hidden::No };
    let q = |missing: usize, newer: usize, online: usize, side: usize| {
        let mut v = vec![d(Kind::Only(side), 100, 0); missing];
        v.extend(vec![d(Kind::Newer(side), 100, 0); newer]);
        v[0].online = online;
        let (a, b) = question(side, &v);
        // (The decimal point is Windows' setting.)
        (a.replace('\u{a0}', " ").replace('.', ","), b)
    };
    assert_eq!(q(12, 3, 3, LEFT), ("Kopírovat doprava 12 chybějících a 3 novější položky (1,46 kB)?".into(), "Starší verze se přesunou do koše. 3 soubory se nejdřív stáhnou z cloudu.".into()));
    assert_eq!(q(1, 1, 0, RIGHT), ("Kopírovat doleva 1 chybějící a 1 novější položku (200 bajtů)?".into(), "Starší verze se přesune do koše.".into()));
    assert_eq!(q(2, 0, 1, LEFT), ("Kopírovat doprava 2 chybějící položky (200 bajtů)?".into(), "1 soubor se nejdřív stáhne z cloudu.".into()));
    assert_eq!(q(0, 5, 12, LEFT).0, "Kopírovat doprava 5 novějších položek (500 bajtů)?");
    let folder = Diff { dir: true, cloud: true, ..d(Kind::Only(LEFT), 0, 0) };
    assert_eq!(question(LEFT, &[folder]).1, "Některé složky jsou jen v cloudu: také se nejdřív stáhnou a v uvedené velikosti nejsou.");
}

#[test]
fn the_button_copies_and_the_marks_follow_after_it() {
    let _one = crate::compare::copy::tests::ONE.lock().unwrap_or_else(|e| e.into_inner());
    let t = two("button");
    let mut app = Box::new(window(&t));
    crate::win::stand_in(&mut app);
    assert!(labels(&app).len() == 1);
    toggle(&mut app);
    assert_eq!(labels(&app), [("Kopírovat doprava (3)".to_string(), true), (MORE.to_string(), true)]);
    panes::with_pane(&mut app, 1, |a| assert_eq!(labels(a)[0], ("Kopírovat doleva (1)".to_string(), true)));
    // A no (nobody is there to say yes) changes nothing.
    click(&mut app, 0);
    assert_eq!(labels(&app)[0].0, "Kopírovat doprava (3)");
    let plan = app.compare.as_ref().unwrap().walk.found().plan(LEFT);
    copy(&mut app, LEFT, plan);
    assert_eq!(note(&mut app).as_deref(), Some("Zkopírovány 3 položky."));
    assert_eq!(labels(&app)[0], ("Kopírovat doprava".to_string(), false));
    paint(&mut app);
    assert_eq!(text(&app), "Nic navíc ani novějšího");
    assert!(rows(&app, 0).iter().all(|r| r.1 == "stejné"), "{:?}", rows(&app, 0));
    let right = rows(&app, 1);
    assert_eq!(right.iter().filter(|r| r.1 == "stejné").count(), 4, "{right:?}");
    crate::undo::undo(&mut app);
    paint(&mut app);
    assert_eq!(labels(&app)[0], ("Kopírovat doprava (3)".to_string(), true));
    assert!(rows(&app, 1).contains(&row("novy.txt", "↓ starší")));
    crate::undo::empty_bin_of(&crate::shell::long_form(&t.0));
}

#[test]
fn contents_are_compared_when_asked_for() {
    let t = Trees::new("askcontent");
    t.file(LEFT, "a.txt", "ab", 0.0);
    t.file(RIGHT, "a.txt", "ac", 0.0);
    t.file(LEFT, "b.txt", "x", 0.0);
    t.file(RIGHT, "b.txt", "x", 90.0);
    let mut app = window(&t);
    toggle(&mut app);
    assert_eq!((rows(&app, 0), text(&app).as_str()), (vec![row("a.txt", "stejné"), row("b.txt", "↑ novější")], "Novější 1"));
    read(&mut app);
    assert_eq!((rows(&app, 0), text(&app).as_str()), (vec![row("a.txt", "≠ jiný obsah"), row("b.txt", "stejné")], "Jiné 1"));
    assert_eq!(labels(&app)[0], ("Kopírovat doprava".to_string(), false));
    // F5 compares times again and does not forget what was read.
    app.ask_again();
    assert_eq!(text(&app), "Jiné 1");
    assert_eq!([amount(2_254_857_830, 9_019_431_321), amount(0, 5 << 10)].map(|s| s.replace('.', ",")), ["2,1 z 8,4 GB", "0,0 z 5,0 kB"]);
}

/// Shift+F2 speaks of the panes in view, not of a comparison in another tab.
#[test]
fn another_tab_compares_its_own_panes() {
    let (t, u) = (two("tab1"), two("tab2"));
    let mut app = window(&t);
    toggle(&mut app);
    let first = app.tabs[0].id;
    app.new_tab(Loc::Folder(u.root(LEFT)));
    app.reload(None);
    paint(&mut app);
    assert!(app.compare.is_some() && app.tab().compare.is_none());
    note(&mut app);
    // With one pane there is nothing to compare, and the other tab's comparison goes on.
    toggle(&mut app);
    assert_eq!((note(&mut app).as_deref(), app.compare.as_ref().unwrap().tabs[0]), (Some(panes::NO_OTHER), first));
    panes::open(&mut app, Loc::Folder(u.root(RIGHT)));
    toggle(&mut app);
    paint(&mut app);
    assert_eq!((app.tab().compare.is_some(), app.tabs.iter().filter(|t| t.compare.is_some()).count()), (true, 2));
    assert!(app.tabs.iter().any(|t| t.id == first && t.compare.is_none()));
    toggle(&mut app);
    assert_eq!((note(&mut app).as_deref(), app.compare.is_none()), (Some(ENDED), true));
}

/// A list narrowed by typing is not a folder that has changed.
#[test]
fn a_narrowed_list_is_no_change() {
    let t = two("narrow");
    let mut app = window(&t);
    toggle(&mut app);
    let all = app.tab().entries.clone();
    let tab = app.tab_mut();
    (tab.find.filter, tab.find.all) = ("novy".into(), all);
    tab.entries.retain(|e| e.name == "novy.txt");
    tab.loaded_at = Some(Instant::now());
    paint(&mut app);
    assert_eq!((text(&app).as_str(), app.tabs[0].compare.as_ref().unwrap().changed.1), ("Jen tady 2, novější 1", false));
}

#[test]
fn too_many_differences_are_not_copied() {
    let t = two("much");
    for n in 0..=MOST {
        t.file(LEFT, &format!("spolu/{n}"), "", 0.0);
    }
    let mut app = window(&t);
    toggle(&mut app);
    assert_eq!(text(&app), "Rozdílů je příliš mnoho. Porovnejte jednotlivé podsložky.");
    for k in [0, 1] {
        panes::with_pane(&mut app, k, |a| assert!(!labels(a)[0].1 && labels(a)[1].1));
    }
    click(&mut app, 0);
    assert!(note(&mut app).is_none());
}

#[test]
fn the_palette_offers_what_can_be_done() {
    let t = two("palette");
    let mut app = window(&t);
    let offered = |app: &mut App| {
        crate::palette::open(app);
        let names = ["porovn", "rozdíly"].map(|q| {
            crate::palette::filter(app, q);
            crate::palette::rows(app).into_iter().map(|r| r.0).collect::<Vec<_>>()
        });
        crate::palette::close(app);
        names.concat()
    };
    assert_eq!(offered(&mut app), ["Porovnat panely"]);
    toggle(&mut app);
    assert_eq!(offered(&mut app), ["Porovnat obsah", "Ukončit porovnání", "Vybrat rozdíly"]);
}

/// A compared card dragged into a window that compares something else: it is out of its pair, and its
/// button must not copy between the folders of the other one.
#[test]
fn a_card_from_another_window_is_out_of_its_pair() {
    let (t, u) = (two("card1"), two("card2"));
    u.file(LEFT, "dalsi.txt", "x", 0.0);
    let (mut from, mut app) = (window(&t), window(&u));
    toggle(&mut from);
    toggle(&mut app);
    from.new_tab(Loc::Folder(t.0.clone()));
    let card = panes::remove(&mut from, 0);
    from.after_tab_switch();
    paint(&mut from);
    assert!(from.compare.is_none() && from.tabs.len() == 1);
    let ids: Vec<u64> = card.iter().map(|t| t.id).collect();
    let at = panes::insert(&mut app, 2, card);
    app.cur = at;
    // Also before anything is painted.
    assert!(button(&app).is_none_or(|b| !b.1), "{:?}", labels(&app));
    app.after_tab_switch();
    paint(&mut app);
    assert!(app.tabs.iter().all(|t| t.compare.is_none() == ids.contains(&t.id)));
    assert_eq!(rows(&app, at).iter().filter(|r| r.1 != "…").count(), 0);
    assert!(app.compare.is_some() && crate::placebar::above(&app).is_none());
    // The pair of the window goes on as it was.
    app.cur = 0;
    app.after_tab_switch();
    paint(&mut app);
    assert_eq!(labels(&app)[0], ("Kopírovat doprava (4)".to_string(), true));
}

/// A tab in Columns stays in them wherever it goes, so it is in them again after the comparison.
#[test]
fn columns_come_back_after_a_walk_through_folders() {
    let t = two("columns");
    let mut app = window(&t);
    app.set_view(View::Columns);
    toggle(&mut app);
    assert_eq!(app.tab().view, View::List);
    app.go(Loc::Folder(t.root(LEFT).join("spolu")));
    paint(&mut app);
    toggle(&mut app);
    assert_eq!((app.tabs[0].view, places(&t, &app)), (View::Columns, ["spolu".to_string(), "spolu".to_string()]));
    assert_ne!(app.tabs[1].view, View::Columns);
}

/// A slow server answers when the user looks at another tab already.
#[test]
fn the_other_pane_catches_up_when_its_tab_is_seen_again() {
    let t = two("catchup");
    let mut app = window(&t);
    toggle(&mut app);
    paint(&mut app);
    let id = app.tabs[1].id;
    app.go(Loc::Folder(t.root(LEFT).join("spolu")));
    // It was asked for, and only now comes the answer.
    app.compare.as_mut().unwrap().at = ["spolu".into(), "".into()];
    app.new_tab(Loc::Folder(t.0.clone()));
    led(&mut app, RIGHT, id, "".into(), "spolu".into(), Some(t.root(RIGHT).join("spolu")));
    paint(&mut app);
    app.cur = 0;
    app.after_tab_switch();
    paint(&mut app);
    assert_eq!(places(&t, &app), ["spolu", "spolu"]);
}

fn at_root(t: &Trees, rel: &str) -> PathBuf {
    at(&t.root(RIGHT), Path::new(rel))
}

#[test]
fn the_other_pane_shows_the_name_its_disk_has() {
    let t = Trees::new("names");
    t.file(LEFT, r"Faktury\Leden\a.txt", "x", 0.0);
    t.file(RIGHT, r"FAKTURY\leden\a.txt", "x", 0.0);
    let mut app = window(&t);
    toggle(&mut app);
    paint(&mut app);
    app.go(Loc::Folder(t.root(LEFT).join(r"Faktury\Leden")));
    paint(&mut app);
    // On the way up the folder it came from is selected.
    for (at, from) in [("FAKTURY", r"FAKTURY\leden"), ("", "FAKTURY")] {
        assert_eq!(app.tabs[1].loc, Loc::Folder(t.root(RIGHT).join(from)));
        app.up();
        paint(&mut app);
        assert_eq!((&app.tabs[1].loc, app.tabs[1].selected_paths()), (&Loc::Folder(at_root(&t, at)), vec![t.root(RIGHT).join(from)]));
    }
}

/// What a copy has only half done is no difference: a comparison of the same folders waits for its end.
#[test]
fn a_comparison_begun_during_a_copy_waits_for_its_end() {
    let (t, u) = (two("during"), two("elsewhere"));
    let (mut app, mut other) = (window(&t), window(&u));
    let copy = copy::Running::new(&[t.root(LEFT).join("spolu"), t.0.join("jinam")]);
    t.file(RIGHT, "~fm-novy.txt", "zpola hotov", 0.0);
    toggle(&mut app);
    toggle(&mut other);
    assert_eq!((text(&app).as_str(), &labels(&app)[0]), ("Porovná se po skončení kopírování", &("Kopírovat doprava".to_string(), false)));
    assert_eq!(rows(&app, 0).iter().filter(|r| r.1 != "…").count(), 0);
    // F5 waits too. Other folders have nothing to wait for.
    app.ask_again();
    assert!(!labels(&app)[0].1 && labels(&other)[0].1);
    std::fs::remove_file(t.root(RIGHT).join("~fm-novy.txt")).unwrap();
    drop(copy);
    again(&mut app);
    assert_eq!((text(&app).as_str(), labels(&app)[0].1), ("Jen tady 2, novější 1", true));
}

/// One of the compared folders is renamed, and back: the comparison goes along with all it has found.
#[test]
fn a_comparison_goes_with_a_renamed_folder() {
    let t = two("renamed");
    let mut app = window(&t);
    toggle(&mut app);
    let was = [rows(&app, 0), rows(&app, 1)];
    let now = t.root(LEFT).with_file_name("jinak");
    crate::shell::rename(&mut app, &t.root(LEFT), "jinak", |_, _, _, r| assert_eq!(r, Ok(())));
    paint(&mut app);
    assert_eq!((note(&mut app), &app.tabs[0].loc), (None, &Loc::Folder(now.clone())));
    assert!(app.compare.as_ref().is_some_and(|p| p.roots[LEFT] == now && p.walk.roots[LEFT] == now));
    assert_eq!([rows(&app, 0), rows(&app, 1)], was);
    app.go(Loc::Folder(now.join("spolu")));
    paint(&mut app);
    assert_eq!(app.tabs[1].loc, Loc::Folder(t.root(RIGHT).join("spolu")));
    // While their contents are read: they are read where they are now.
    let p = app.compare.as_mut().unwrap();
    p.next = Some(p.walk.anew(true));
    let old = p.next.as_ref().unwrap().token.clone();
    crate::undo::undo(&mut app);
    assert!(old.is_cancelled());
    let p = app.compare.as_ref().unwrap();
    assert!(p.roots[LEFT] == t.root(LEFT) && p.walk.roots[LEFT] == t.root(LEFT) && p.next.is_none());
    // Merged into another folder it is that one, and the comparison is over.
    crate::follow::done(Some(&mut app), &crate::shell::ops::Report::of(&[
        crate::shell::ops::Fact::Moved(t.root(LEFT).join("novy.txt"), t.0.join("cil").join("novy.txt")),
        crate::shell::ops::Fact::DirGone(t.root(LEFT)),
    ]));
    note(&mut app);
    paint(&mut app);
    assert_eq!(note(&mut app).as_deref(), Some("Porovnávání skončilo."));
}
