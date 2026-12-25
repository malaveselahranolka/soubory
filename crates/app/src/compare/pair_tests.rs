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
    let mut says = |app: &mut App, l: Loc, r: Loc| {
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
    let c = |only, newer, other, unsure, all, hidden| Counts { only, newer, other, unsure, all, hidden };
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
