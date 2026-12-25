//! Folders that fm renames or moves take along what stands in them, as Explorer's windows do: tabs in
//! every window with both their halves, the places behind Back and Forward, closed tabs, columns, the
//! folder tree and how each folder is shown. Only what fm did itself, its undo and redo (undo.rs,
//! `finish`). A deleted folder takes nothing into the Recycle Bin.
use crate::{
    app::{App, At, Loc, Tab, list_key},
    fsys::Entry,
    sel::Selection,
    shell::ops::{Fact, key},
    tags, views,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

/// From where to where, one after another as it happened: a swap goes a → x, b → a, x → b.
#[derive(Default)]
pub struct Ways {
    ways: Vec<(PathBuf, PathBuf)>,
    /// The ways that begin at a path.
    from: HashMap<String, Vec<usize>>,
}

impl Ways {
    fn of(facts: &[Fact]) -> Ways {
        let mut w = Ways::default();
        let merged = facts.iter().any(|f| matches!(f, Fact::DirGone(_)));
        // Where the items of a folder went that stay beside each other.
        let mut into: HashMap<String, PathBuf> = HashMap::new();
        for f in facts {
            let (a, b) = match f {
                Fact::Moved(a, b) if !tags::binned(b) => (a.clone(), b.clone()),
                // Merged into another one: its items went one by one, and it is gone.
                Fact::DirGone(d) => match into.get(&key(d)) {
                    Some(to) => (d.clone(), to.clone()),
                    None => continue,
                },
                _ => continue,
            };
            if merged
                && a.file_name() == b.file_name()
                && let (Some(d), Some(to)) = (a.parent(), b.parent())
            {
                into.entry(key(d)).or_insert_with(|| to.to_path_buf());
            }
            w.from.entry(key(&a)).or_default().push(w.ways.len());
            w.ways.push((a, b));
        }
        w
    }

    /// Where `p` is now, if that is somewhere else (or written in another case).
    pub fn path(&self, p: &Path) -> Option<PathBuf> {
        let (mut now, mut next) = (p.to_path_buf(), 0);
        loop {
            let way = |d: &Path| self.from.get(&key(d)).and_then(|v| v.iter().copied().find(|&i| i >= next));
            // The first one that took it or a folder above it.
            let Some((i, d)) = now.ancestors().filter_map(|d| Some((way(d)?, d))).min_by_key(|x| x.0) else { break };
            let to = tags::at(&self.ways[i].1, now.strip_prefix(d).unwrap_or(Path::new("")));
            (now, next) = (to, i + 1);
        }
        (now.as_os_str() != p.as_os_str()).then_some(now)
    }

    fn put(&self, p: &mut PathBuf) -> bool {
        let to = self.path(p);
        to.map(|n| *p = n).is_some()
    }

    pub fn loc(&self, l: &mut Loc) -> bool {
        match l {
            Loc::Folder(p) | Loc::Usage { dir: p, .. } | Loc::Duplicates(p) | Loc::Search { scope: Some(p), .. } => self.put(p),
            _ => false,
        }
    }

    /// The new name of an item called `name` in the list of `dir`, or its path where it is known by that.
    /// None as well when it is not in that list any more.
    pub fn item(&self, dir: &Path, name: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
        let to = self.path(&dir.join(name))?;
        if Path::new(name).is_absolute() {
            return Some(to.into_os_string());
        }
        let here = self.path(dir).unwrap_or_else(|| dir.to_path_buf());
        to.file_name().filter(|n| *n != name && to.parent() == Some(&here)).map(|n| n.to_os_string())
    }

    /// Selected rows stay selected when the list comes with their new names.
    pub fn rows(&self, dir: &Path, sel: &Selection, rows: &mut [Entry]) {
        for i in sel.indices() {
            let Some(e) = rows.get_mut(i).filter(|e| e.shell.is_none()) else { continue };
            let Some(n) = self.item(dir, e.id()).map(PathBuf::from) else { continue };
            e.name = n.file_name().unwrap_or(n.as_os_str()).to_string_lossy().into_owned();
            e.full = e.full.take().map(|_| n);
        }
    }

    fn at(&self, dir: &Path, at: &mut At) {
        if let Some((_, name)) = &mut at.item
            && let Some(n) = self.item(dir, name)
        {
            *name = n;
        }
    }
}

/// The folders that lead to `loc`, as many as `chain` had.
pub fn lead(chain: &mut Vec<PathBuf>, loc: &Loc) {
    if let Some(p) = loc.folder() {
        *chain = p.ancestors().skip(1).take(chain.len()).map(Path::to_path_buf).collect();
        chain.reverse();
    }
}

/// An operation of fm's ended. Before what waits for it: that lists the open folder again. `app`: the
/// window that asked, the others are looked up.
pub fn done(mut app: Option<&mut App>, facts: &[Fact]) {
    let ways = Ways::of(facts);
    if ways.ways.is_empty() {
        return;
    }
    crate::viewstore::moved(&ways, app.as_deref().is_none_or(|a| a.pick.is_none()));
    let mut any = crate::tabs::each_closed(|t| tab(t, &ways, false));
    let hwnd = app.as_deref().map_or_else(Default::default, |a| a.hwnd);
    if let Some(app) = &mut app {
        any |= window(app, &ways, true);
    }
    crate::win::for_each_other_app(hwnd, |a| any |= window(a, &ways, false));
    if any {
        crate::session::touch();
    }
}

fn window(app: &mut App, ways: &Ways, asked: bool) -> bool {
    crate::tree::follow(app, ways);
    let cur = app.cur;
    let moved: Vec<bool> = app.tabs.iter_mut().enumerate().map(|(k, t)| tab(t, ways, asked && k == cur)).collect();
    if !moved.contains(&true) {
        return false;
    }
    crate::panes::each_shown(app, |app| {
        // (One that is busy lists again as soon as it is not, `App::flush_deferred`.)
        if moved[app.cur] && !app.busy() {
            app.reload(None);
            views::refresh_columns(app);
        }
    });
    app.invalidate();
    true
}

/// Whether what the tab shows is somewhere else now. `asked`: it waits for the operation and looks
/// after its own rows.
fn tab(t: &mut Tab, ways: &Ways, asked: bool) -> bool {
    for s in t.hist.all() {
        let was = s.loc.clone();
        ways.at(was.folder().unwrap_or(Path::new("")), &mut s.at);
        if ways.loc(&mut s.loc) {
            lead(&mut s.chain, &s.loc);
        }
    }
    if let Some(l) = &mut t.find.from {
        ways.loc(l);
    }
    let (was, dir) = (t.loc.clone(), t.dir());
    if let Some(at) = &mut t.back {
        ways.at(&dir, at);
    }
    if let Some(n) = t.pending_select.as_ref().and_then(|n| ways.item(&dir, n.as_ref())) {
        t.pending_select = Some(n.to_string_lossy().into_owned());
    }
    if !asked {
        ways.rows(&dir, &t.sel, &mut t.entries);
    }
    let moved = ways.loc(&mut t.loc);
    if moved {
        // The same rows, until they are listed where they are now.
        if t.loaded_dir == list_key(&was) {
            t.loaded_dir = list_key(&t.loc);
        }
        (t.req, t.pending_list, t.pending_order, t.again, t.waiting) = (None, None, None, false, false);
        (t.usage, t.stale) = (Default::default(), true);
        lead(&mut t.chain, &t.loc);
    }
    views::follow(t, ways, moved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::View, panes, shell, tabs, undo};

    fn moved(a: &str, b: &str) -> Fact {
        Fact::Moved(a.into(), b.into())
    }

    #[test]
    fn what_moved_is_found_wherever_it_went() {
        let to = |facts: &[Fact], p: &str| Ways::of(facts).path(Path::new(p)).map(|p| p.to_string_lossy().into_owned());
        let one = [moved(r"X:\a\b", r"X:\a\c")];
        assert_eq!(to(&one, r"X:\a\b\in\deep").as_deref(), Some(r"X:\a\c\in\deep"));
        assert_eq!(to(&one, r"x:\A\B").as_deref(), Some(r"X:\a\c"));
        assert_eq!([r"X:\a", r"X:\a\bb", r"X:\a\c", r"X:\b"].map(|p| to(&one, p)), [None, None, None, None]);
        // Only written in another case: nothing goes round for ever.
        assert_eq!(to(&[moved(r"X:\a", r"X:\A")], r"X:\a\in").as_deref(), Some(r"X:\A\in"));
        assert_eq!(to(&[moved(r"X:\a", r"X:\A")], r"X:\A\in"), None);
        // Two that changed names go through a third one.
        let swap = [moved(r"X:\a", r"X:\~"), moved(r"X:\b", r"X:\a"), moved(r"X:\~", r"X:\b")];
        assert_eq!([r"X:\a\1", r"X:\b\1"].map(|p| to(&swap, p).unwrap()), [r"X:\b\1", r"X:\a\1"]);
        // Renamed, then the folder above it moved.
        assert_eq!(to(&[moved(r"X:\a\b", r"X:\a\c"), moved(r"X:\a", r"Y:\a")], r"X:\a\b\in").as_deref(), Some(r"Y:\a\c\in"));
        // Merged into a folder of that name, item by item.
        let merge = [moved(r"X:\a\d\1", r"Y:\a\d\1"), moved(r"X:\a\2", r"Y:\a\2"), Fact::DirGone(r"X:\a\d".into()), Fact::DirGone(r"X:\a".into())];
        assert_eq!([r"X:\a", r"X:\a\d", r"X:\a\d\1\in"].map(|p| to(&merge, p).unwrap()), [r"Y:\a", r"Y:\a\d", r"Y:\a\d\1\in"]);
        // Deleted: nobody goes into the bin with it, and a folder that only became empty went nowhere.
        assert_eq!(to(&[moved(r"X:\a", r"X:\$Recycle.Bin\S-1-5-21-1\$RABCDEF")], r"X:\a\in"), None);
        assert_eq!(to(&[Fact::DirGone(r"X:\a".into())], r"X:\a"), None);
    }

    fn at(app: &App) -> Vec<Loc> {
        app.tabs.iter().map(|t| t.loc.clone()).collect()
    }

    fn rename(app: &mut App, p: &Path, name: &str) {
        shell::rename(app, p, name, |_, _, _, r| assert_eq!(r, Ok(())));
    }

    /// Both panes, a tab behind, another window, a closed tab, Back and Forward: through a rename, its
    /// undo and redo, a new case, a new folder of the old name, and a rename of the folder above.
    #[test]
    fn every_tab_goes_with_the_folder_it_stands_in() {
        let (mut app, d) = panes::tests::real("follow");
        std::fs::create_dir_all(d.join(r"p\x\sub\deep")).unwrap();
        std::fs::write(d.join(r"p\x\sub\f.txt"), "x").unwrap();
        let p = d.join("p");
        let folder = |p: &Path| Loc::Folder(p.to_path_buf());
        // The left pane: \p, then \p\x\sub, then back to \a, so that both are ahead.
        for l in [p.clone(), p.join(r"x\sub")] {
            app.go(Loc::Folder(l));
        }
        app.back();
        app.back();
        panes::beside(&mut app, |app| app.go(Loc::Folder(p.join(r"x\sub"))));
        app.new_tab(Loc::Folder(p.join(r"x\sub\deep")));
        app.new_tab(Loc::Folder(p.join("x")));
        app.close_tab(app.cur);
        app.switch_tab(0);
        let mut other = Box::new(App::new(folder(&p)));
        other.offscreen = true;
        other.reload(None);
        other.tab_mut().sel.select_only(0);
        crate::win::stand_in(&mut other);
        other.tabs.push(Tab::new(folder(&p.join("x")), View::List));

        let all = |app: &mut App, other: &App, p: &Path, name: &str| {
            let x = p.join(name);
            assert_eq!(at(app), [folder(&d.join("a")), folder(&x.join("sub")), folder(&x.join(r"sub\deep"))], "{name}");
            assert_eq!(app.tabs[1].entries.iter().map(|e| &*e.name).collect::<Vec<_>>(), ["deep", "f.txt"], "listed where it is now");
            assert_eq!(app.tabs[1].error, None);
            assert_eq!(app.tabs[0].hist.entries_fwd().map(|s| s.loc.clone()).collect::<Vec<_>>(), [folder(p), folder(&x.join("sub"))]);
            assert_eq!(at(other), [folder(p), folder(&x)]);
            assert_eq!(other.tabs[0].focused_name().as_deref(), Some(name), "the row that is selected there");
            tabs::each_closed(|t| {
                assert_eq!(t.loc, folder(&x));
                false
            });
        };
        all(&mut app, &other, &p, "x");
        rename(&mut app, &p.join("x"), "y");
        all(&mut app, &other, &p, "y");
        undo::undo(&mut app);
        all(&mut app, &other, &p, "x");
        undo::redo(&mut app);
        all(&mut app, &other, &p, "y");
        // A folder that gets the old name is another one.
        std::fs::create_dir(p.join("x")).unwrap();
        rename(&mut app, &p.join("y"), "Y");
        all(&mut app, &other, &p, "Y");
        rename(&mut app, &p.join("x"), "z");
        all(&mut app, &other, &p, "Y");
        // The folder above.
        rename(&mut app, &p, "q");
        all(&mut app, &other, &d.join("q"), "Y");
        // They do lead there.
        app.forward();
        app.forward();
        assert_eq!((&app.tab().loc, app.tab().entries.len(), &app.tab().error), (&folder(&d.join(r"q\Y\sub")), 2, &None));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The columns to the left keep their marks and lead to the open folder under its new name; the look
    /// it was given goes with it.
    #[test]
    fn columns_and_the_look_of_a_folder_follow() {
        let (mut app, d) = panes::tests::real("follow-columns");
        std::fs::create_dir_all(d.join(r"p\x\sub")).unwrap();
        app.tab_mut().view = View::Columns;
        app.go(Loc::Folder(d.clone()));
        for name in ["p", "x"] {
            let i = app.tab().entries.iter().position(|e| e.name == name).unwrap();
            app.tab_mut().sel.select_only(i);
            views::sync_columns(&mut app);
            assert!(views::column_right(&mut app, true));
        }
        let marks = |app: &App| app.tab().cols_left.iter().map(|p| (p.dir.clone(), p.sel.first().map(|i| p.entries[i].name.clone()).unwrap_or_default())).collect::<Vec<_>>();
        assert_eq!(marks(&app), [(d.clone(), "p".into()), (d.join("p"), "x".into())]);
        rename(&mut app, &d.join("p"), "q");
        assert_eq!((marks(&app), &app.tab().loc), (vec![(d.clone(), "q".into()), (d.join("q"), "x".into())], &Loc::Folder(d.join(r"q\x"))));
        undo::undo(&mut app);
        assert_eq!(marks(&app), [(d.clone(), "p".into()), (d.join("p"), "x".into())]);
        // Moved elsewhere: the columns are those that lead there.
        done(Some(&mut app), &[Fact::Moved(d.join("p"), d.join(r"a\p"))]);
        std::fs::rename(d.join("p"), d.join(r"a\p")).unwrap();
        app.reload(None);
        assert_eq!((app.tab().loc.clone(), marks(&app).last().unwrap().0.clone()), (Loc::Folder(d.join(r"a\p\x")), d.join(r"a\p")));

        let look = |p: &Path| crate::viewstore::look(&Loc::Folder(p.to_path_buf())).view;
        app.go(Loc::Folder(d.join("b")));
        app.set_view(View::Tiles);
        assert_eq!((look(&d.join("b")), look(&d.join("c")) == View::Tiles), (View::Tiles, false));
        rename(&mut app, &d.join("b"), "c");
        assert_eq!((look(&d.join("c")), look(&d.join("b")) == View::Tiles), (View::Tiles, false));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
