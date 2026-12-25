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
    fn item(&self, dir: &Path, name: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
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
