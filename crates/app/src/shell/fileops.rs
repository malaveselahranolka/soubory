//! Copy, move, delete, rename, new and duplicate: what the commands do before and after the
//! shell's copy engine (`ops`) runs, each recorded for undo.
use super::ops::{Item, Kind, Report};
use super::*;
use crate::progress::Plan;
use crate::undo::{After, run, run_plan, run_quick};
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    time::{Duration, Instant},
};

pub fn nothing_after() -> After {
    Box::new(|_, _| {})
}

/// "přesun „a.txt“", "kopírování 3 položek": an operation's name in notes, first case.
pub fn what(verb: &str, paths: &[PathBuf]) -> String {
    match paths {
        [p] => format!("{verb} „{}“", ops::name(p)),
        v => format!("{verb} {} položek", v.len()),
    }
}

/// Copies or moves files into a folder (paste, drop, the other pane, the shelf), as one step for
/// undo. Copies next to the original get a new name, a move to where the item already is does
/// nothing, and items of one name from several folders never replace each other (`distinct`).
/// Deleted ones (`$R…` in the bin) get the names they had.
pub fn transfer(owner: HWND, paths: Vec<PathBuf>, dir: PathBuf, moving: bool, after: After) {
    let verb = if moving { "přesun" } else { "kopírování" };
    let deleted = paths.iter().any(|p| crate::undo::deleted(p));
    let label = if deleted { format!("{verb} z koše") } else { what(verb, &paths) };
    let kind = if moving { Kind::Move } else { Kind::Copy };
    let plan = Plan { kind: Some(kind), sources: paths.clone(), target: Some(dir.clone()), ..Default::default() };
    let after: After = if deleted {
        Box::new(move |mut app, r| {
            after(app.as_deref_mut(), r);
            let Some(app) = app else { return };
            crate::placebar::bin_changed(app);
            let gone: Vec<_> = r.failed.iter().filter(|f| f.to.is_none()).collect();
            if let Some(f) = gone.first() {
                let n = ops::items(gone.len());
                app.fail(&if f.hr == 0 { format!("{n} už v koši není.") } else { format!("{n}: {}.", ops::reason(HRESULT(f.hr))) });
            }
        })
    } else {
        after
    };
    run_plan(owner, label, plan, move |h| {
        let items = distinct(&paths, &dir, moving);
        let gone = paths.iter().filter(|p| crate::undo::deleted(p) && !items.iter().any(|i| i.src == **p));
        let mut ways = fsys::Ways::default();
        let gone: Vec<ops::Failed> = gone.map(|p| ops::Failed { src: p.clone(), hr: ways.blocked(p).map_or(0, |c| HRESULT::from_win32(c).0), ..Default::default() }).collect();
        let mut r = if items.is_empty() { Report::default() } else { crate::undo::from_bin(&items.clone(), || ops::run(h, kind, items)) };
        r.failed.extend(gone);
        r
    }, after);
}

/// Where `paths` go in `dir`, and under which names. The first item of a name keeps it, so what is
/// in the folder already stays Windows' question. The next ones get " (2)" and so on before anything
/// starts: a yes to replacing would otherwise cost an item that was moved there a moment ago, the
/// only one there is. Asks the disk (a worker).
fn distinct(paths: &[PathBuf], dir: &Path, moving: bool) -> Vec<Item> {
    let here = |p: &Path| p.parent().is_some_and(|d| ops::same(d, dir));
    // The names deleted ones had. One the bin has no note about keeps the one it has there.
    let own: HashMap<&Path, OsString> = paths.iter().filter_map(|p| Some((&**p, crate::undo::name_before(p)?))).collect();
    let called = |p: &Path| own.get(p).cloned().unwrap_or_else(|| p.file_name().unwrap_or(p.as_os_str()).to_os_string());
    // Two that only read alike are two names (`ops::key`).
    let low = |p: &Path| ops::key(Path::new(&called(p)));
    // Those that are in the folder already keep their names there.
    let mut used: HashSet<String> = paths.iter().filter(|p| here(p)).map(|p| low(p)).collect();
    let mut goes = HashSet::new();
    let mut paths: Vec<&PathBuf> = paths.iter().filter(|p| !(moving && here(p)) && goes.insert(ops::key(p))).collect();
    paths.retain(|p| own.contains_key(&***p) || !crate::undo::deleted(p) || ops::there(p));
    if moving {
        // Inside a folder that goes too: it goes with it.
        paths.retain(|p| !inside(p, &goes));
    }
    let keeps: Vec<bool> = paths.iter().map(|p| used.insert(low(p))).collect();
    let plain = |p: &PathBuf| Item { name: own.get(&**p).cloned(), ..Item::into(p, dir) };
    if keeps.iter().all(|k| *k) {
        return paths.into_iter().map(plain).collect();
    }
    let there = names(dir);
    used.extend(there.iter().cloned());
    let named = |(p, keeps): (&PathBuf, bool)| match keeps {
        true => plain(p),
        false => Item { name: Some(new_name(p, &called(p), if here(p) { " - kopie" } else { "" }, &mut used).into()), ..Item::into(p, dir) },
    };
    let mut items: Vec<Item> = paths.into_iter().zip(keeps).map(named).collect();
    // What Windows has to ask about goes last: "keep both" then picks a name none of the others needs.
    items.sort_by_key(|i| there.contains(&i.name.as_ref().map_or_else(|| low(&i.src), |n| ops::key(Path::new(n)))));
    items
}

/// Whether `p` lies in one of `folders` (`ops::key`), however deep.
fn inside(p: &Path, folders: &HashSet<String>) -> bool {
    p.ancestors().skip(1).any(|a| folders.contains(&ops::key(a)))
}

/// `name`, that of the item `p`, with `more` behind it, free among `taken`, which gets it:
/// "a - kopie.txt", "a (2).txt".
fn new_name(p: &Path, name: &OsStr, more: &str, taken: &mut HashSet<String>) -> String {
    let name = name.to_string_lossy();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && !p.is_dir() => (&name[..i], &name[i + 1..]),
        _ => (&name[..], ""),
    };
    let new = fm_fs::unique_name(|n| taken.contains(&n.to_lowercase()), &format!("{stem}{more}"), ext);
    taken.insert(new.to_lowercase());
    new
}

/// What an operation made or brought back is selected when it was done by then. Later the user is
/// doing something else, and the next key is meant for that.
pub const SOON: Duration = Duration::from_secs(if cfg!(test) { 120 } else { 5 });

/// A pane of the window may show the new items: selects them there, unless they took too long.
pub fn select_made(dir: PathBuf, since: Instant) -> impl FnOnce(Option<&mut App>, &Report) + Send {
    move |app, r| {
        let Some(app) = app else { return };
        if crate::panes::with_folder(app, Some(&dir)).is_some() && !r.made.is_empty() && since.elapsed() < SOON && !app.busy() {
            show(app, r.made.clone(), false);
        }
    }
}

/// Deletes the selection to the Recycle Bin (or permanently with Shift), on a worker thread with
/// the shell's own progress and confirmation UI.
pub fn delete(app: &mut App, permanent: bool) {
    match (&app.tab().loc, permanent) {
        // Only what is ticked goes, through a door of its own that keeps one copy.
        (Loc::Duplicates(_), false) => return crate::dups::discard(app),
        (Loc::Duplicates(_), true) => return app.fail("Odsud jdou soubory jen do koše."),
        // The key takes things off the shelf and never touches the file.
        (Loc::Shelf, false) => return crate::shelf::remove_selection(app),
        (Loc::Shelf, true) => return app.fail("Klávesy Shift+Delete tu nic neodstraňují. Soubor smažete příkazem Přesunout do koše v nabídce."),
        _ => {}
    }
    if app.refuses() || crate::shellns::command(app, "delete") {
        return;
    }
    let paths = app.tab().selected_paths();
    if paths.is_empty()
        || !matches!(
            app.tab().loc,
            Loc::Folder(_) | Loc::Search { .. } | Loc::Recents | Loc::Tag(_) | Loc::Usage { .. }
        )
    {
        return;
    }
    if let Some(q) = crate::usage::hidden_question(app).filter(|_| !permanent) {
        if !crate::win::confirm(app, &q) {
            return;
        }
    } else if !permanent && app.prefs.ask_delete {
        if !sure(app, &paths) {
            return;
        }
    }
    // Keep the cursor near where the deleted items were.
    let next = app.tab().sel.indices().last().map(|&i| i + 1).filter(|&i| i < app.tab().entries.len()).and_then(|i| app.geo().open_item(i, true));
    let next_name = next
        .and_then(|i| app.tab().entries.get(i))
        .map(|e| e.name.clone());
    let after = if matches!(app.tab().loc, Loc::Usage { .. }) && !permanent { crate::usage::after_recycling() } else { nothing_after() };
    discard(app.hwnd, paths, permanent, after);
    if let Some(n) = next_name {
        app.tab_mut().sel.clear();
        if let Some(i) = app.tab().entries.iter().position(|e| e.name == n) {
            app.tab_mut().sel.focus = Some(i);
        }
    }
}

/// The question before moving to the bin (a setting).
pub fn sure(app: &mut App, paths: &[PathBuf]) -> bool {
    let what = match paths {
        [p] => format!("položku „{}“", ops::name(p)),
        v => format!("vybrané položky ({})", v.len()),
    };
    crate::win::confirm(app, &format!("Přesunout {what} do koše?"))
}

/// Moves `paths` to the Recycle Bin, or deletes them for good.
pub fn discard(owner: HWND, mut paths: Vec<PathBuf>, permanent: bool, after: After) {
    // Inside a folder that goes too: it goes with it. Asked for it alone the engine finds its folder
    // on the way out, and offers to delete the item for good.
    let goes: HashSet<String> = paths.iter().map(|p| ops::key(p)).collect();
    paths.retain(|p| !inside(p, &goes));
    let label = if permanent { what("trvalé odstranění", &paths) } else { what("přesun do koše", &paths) };
    let kind = if permanent { Kind::Delete } else { Kind::Recycle };
    let plan = Plan { kind: Some(kind), sources: paths.clone(), ..Default::default() };
    run_plan(owner, label, plan, move |h| ops::run(h, kind, paths.iter().map(Item::new).collect()), after);
}

// ---- names ---------------------------------------------------------------------------------------

/// Renames within the folder and never over another item; the shell and its windows are told.
/// Not on the UI thread: fm's previews may have to let go of the item first.
pub fn rename_raw(old: &Path, new: &Path) -> std::result::Result<(), HRESULT> {
    let _away = crate::preview::let_go([old]);
    let (wo, wn) = (fsys::wide_path(old), fsys::wide_path(new));
    unsafe {
        MoveFileExW(PCWSTR(wo.as_ptr()), PCWSTR(wn.as_ptr()), MOVE_FILE_FLAGS(0)).map_err(|e| e.code())?;
        let event = if new.is_dir() {
            SHCNE_RENAMEFOLDER
        } else {
            SHCNE_RENAMEITEM
        };
        let (a, b) = (fsys::wide_os(old), fsys::wide_os(new));
        SHChangeNotify(
            event,
            SHCNF_PATHW,
            Some(a.as_ptr() as *const c_void),
            Some(b.as_ptr() as *const c_void),
        );
    }
    Ok(())
}

/// A name in `dir` for what waits there to take the place of `name`, or was put out of its way:
/// „~fm-a.txt“, numbered when it is taken. Asks the disk (a worker).
pub fn aside(dir: &Path, name: &str) -> PathBuf {
    free(dir, &format!("~fm-{name}"), &HashSet::new())
}

/// The first of "a.txt", "a (2).txt" and so on that is neither in `dir` nor among `tried`.
pub fn free(dir: &Path, name: &str, tried: &HashSet<PathBuf>) -> PathBuf {
    let (stem, ext) = name.rfind('.').filter(|&i| i > 0).map_or((name, ""), |i| (&name[..i], &name[i + 1..]));
    let taken = |n: &str| tried.contains(&dir.join(n)) || ops::there(&dir.join(n));
    dir.join(fm_fs::unique_name(taken, stem, ext))
}

/// Writes a new file and gives back where it is: `name` in `dir`, or the next free name. It lies
/// aside until every byte is on the disk and is then renamed without replacing, so nobody meets
/// half a file and none that is there is lost, not even one that came meanwhile. An error leaves
/// nothing behind. On a worker; without the rights for the folder the engine has to move it there
/// (as in `make_links`).
pub fn put_new(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let (tmp, mut f) = open_aside(dir, name)?;
    let written = f.write_all(bytes).and_then(|_| f.sync_all());
    drop(f);
    let placed = written.and_then(|_| settle(&tmp, dir, name));
    if placed.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    placed
}

/// `put_new` for a file that is written piece by piece: first a new one that lies [`aside`]...
pub fn open_aside(dir: &Path, name: &str) -> std::io::Result<(PathBuf, std::fs::File)> {
    let mut tries = 0;
    loop {
        let p = aside(dir, name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(f) => return Ok((p, f)),
            // Another one took the name in between.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tries < 100 => tries += 1,
            Err(e) => return Err(e),
        }
    }
}

/// ... and once it is whole and closed, its name or the next free one.
pub fn settle(tmp: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let mut tried = HashSet::new();
    loop {
        let new = free(dir, name, &tried);
        match rename_raw(tmp, &new).map_err(|hr| std::io::Error::from_raw_os_error(hr.0 & 0xFFFF)) {
            Ok(()) => return Ok(new),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tried.len() < 100 => {
                tried.insert(new);
            }
            Err(e) => return Err(e),
        }
    }
}

/// Renames on a worker thread. Without the rights for it, or while another program has the item
/// open, the shell's engine takes over: it can ask for an administrator, and `ops` says who
/// holds the file and offers another try.
pub fn rename_now(owner: HWND, old: &Path, new_name: impl AsRef<std::ffi::OsStr>) -> Report {
    let new_name = new_name.as_ref();
    let new = fsys::named(&old.with_file_name(new_name));
    match rename_raw(old, &new) {
        Ok(()) => Report { facts: vec![ops::Fact::Moved(old.to_path_buf(), new.clone())], made: vec![new], ..Default::default() },
        Err(hr) if matches!(hr.0 as u32 & 0xFFFF, 5 | 32 | 33) && !fsys::odd(old) && !fsys::odd(&new) && (ops::same(old, &new) || !ops::there(&new)) => {
            ops::run(owner, Kind::Rename, vec![Item { src: old.to_path_buf(), name: Some(new_name.into()), dir: None }])
        }
        Err(hr) => ops::failed(old.to_path_buf(), Some(new), hr),
    }
}

/// Renames `old`; `then` gets the outcome in the window once the disk has answered. Nothing when
/// the user turned down Windows' own question.
pub fn rename(app: &mut App, old: &Path, new_name: &str, then: impl FnOnce(&mut App, &Path, &str, std::result::Result<(), String>) + Send + 'static) {
    if let Err(e) = fm_fs::validate_name(new_name) {
        return then(app, old, new_name, Err(e.to_string()));
    }
    if old.parent().is_none() {
        app.fail("Kořen disku nelze přejmenovat.");
        return;
    }
    if let Some(why) = crate::progress::no_rename(&[old.to_path_buf()]) {
        return then(app, old, new_name, Err(why));
    }
    let (o, n) = (old.to_path_buf(), new_name.to_string());
    let (o2, n2) = (o.clone(), n.clone());
    run_quick(app, format!("přejmenování na „{n}“"), move |h| rename_now(h, &o, &n), Box::new(move |app, r| {
        let Some(app) = app else { return };
        let r = match r.failed.first() {
            Some(f) if f.hr as u32 & 0xFFFF == 183 => Err(format!("Položka s názvem „{n2}“ už existuje.")),
            Some(f) => Err(format!("Přejmenování se nepodařilo: {}.", ops::reason(HRESULT(f.hr)))),
            None if !r.facts.is_empty() => Ok(()),
            None => return,
        };
        then(app, &o2, &n2, r);
    }));
}

// ---- new items -----------------------------------------------------------------------------------

/// A new folder called `stem` (or "stem (2)"…), by an administrator where that is needed.
pub(super) fn make_named_dir(owner: HWND, dir: &Path, stem: &str) -> Report {
    match fm_fs::create_new_dir(dir, stem) {
        Ok(p) => {
            notify_created(&p, true);
            Report { facts: vec![ops::Fact::NewDir(p.clone())], made: vec![p], ..Default::default() }
        }
        Err(e) if e.raw_os_error() == Some(5) => {
            let name = fm_fs::unique_name(|n| ops::there(&dir.join(n)), stem, "");
            ops::run(owner, Kind::NewDir, vec![Item::new(dir.join(name))])
        }
        Err(e) => ops::failed(dir.join(stem), None, HRESULT::from_win32(e.raw_os_error().unwrap_or(0) as u32)),
    }
}

/// Selects what was made and starts renaming it, or says why it could not be made.
pub(super) fn name_it(what: &'static str) -> After {
    Box::new(move |app, r| {
        let Some(app) = app else { return };
        match (r.made.first(), r.failed.first()) {
            (Some(p), _) => {
                let p = p.clone();
                if crate::panes::with_folder(app, p.parent()).is_some() {
                    show(app, vec![p], true);
                }
            }
            (None, Some(f)) => app.fail(&format!("{what} nelze vytvořit: {}.", ops::reason(HRESULT(f.hr)))),
            _ => {}
        }
    })
}

pub fn new_folder(app: &mut App) {
    if crate::shellns::new_folder(app) {
        return;
    }
    let Some(dir) = app.tab().loc.folder().map(Path::to_path_buf) else {
        app.fail("Tady nelze vytvořit složku.");
        return;
    };
    run_quick(app, "vytvoření složky".into(), move |h| make_named_dir(h, &dir, "Nová složka"), name_it("Složku"));
}

/// Something new from the shell's Nový menu: one step for undo, selected and renamed.
pub(super) fn new_item_made(app: &mut App, p: PathBuf, is_dir: bool) {
    let label = what("vytvoření", std::slice::from_ref(&p));
    let fact = if is_dir { ops::Fact::NewDir(p.clone()) } else { ops::Fact::Created(p.clone()) };
    crate::undo::record(label, Report { facts: vec![fact], ..Default::default() });
    if crate::panes::with_folder(app, p.parent()).is_none() {
        return;
    }
    let name = ops::name(&p);
    show(app, vec![p], true);
    if app.pick.is_some() && !app.tab().loading && !app.tab().entries.iter().any(|e| e.name == name) {
        app.note(&format!("„{name}“ je vytvořený, ale zvolený typ souboru ho skrývá."));
    }
}

pub(crate) fn notify_created(p: &Path, dir: bool) {
    notify(p, if dir { SHCNE_MKDIR } else { SHCNE_CREATE });
}

pub fn notify_changed(p: &Path) {
    notify(p, SHCNE_UPDATEITEM);
}

pub fn notify_removed(p: &Path) {
    notify(p, SHCNE_RMDIR);
}

pub(super) fn notify(p: &Path, event: SHCNE_ID) {
    #[cfg(test)]
    TOLD.with_borrow_mut(|t| t.push((p.to_path_buf(), event.0)));
    let w = fsys::wide_os(p);
    unsafe { SHChangeNotify(event, SHCNF_PATHW, Some(w.as_ptr() as *const c_void), None) };
}

#[cfg(test)]
thread_local! {
    /// What the shell and its windows were told by `notify`.
    pub(super) static TOLD: std::cell::RefCell<Vec<(PathBuf, u32)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub fn make_dir(p: &Path) -> std::io::Result<()> {
    std::fs::create_dir(p)?;
    notify_created(p, true);
    Ok(())
}

/// Finder's "New Folder with Selection": creates a folder and moves the selection into it. Its
/// name is asked for once everything is inside.
pub fn new_folder_with_selection(app: &mut App) {
    if app.refuses() {
        return;
    }
    let Some(dir) = app.tab().loc.folder().map(Path::to_path_buf) else {
        app.fail("Tady nelze vytvořit složku.");
        return;
    };
    let paths = app.tab().selected_paths();
    if paths.is_empty() {
        return;
    }
    run_quick(app, "seskupení do nové složky".into(), move |h| {
        let mut r = make_named_dir(h, &dir, "Nová složka s položkami");
        let Some(new) = r.made.first().cloned() else { return r };
        let moved = ops::run(h, Kind::Move, paths.iter().map(|p| Item::into(p, &new)).collect());
        if moved.facts.is_empty() && ops::remove_empty(&new).is_ok() {
            // Cancelled, or nothing could be moved: no empty folder stays behind.
            notify_removed(&new);
            return Report::default();
        }
        r.facts.extend(moved.facts);
        r
    }, name_it("Složku"));
}

/// Finder's Duplicate (Ctrl+D): "name - kopie.ext" next to the original, via the shell copy engine; in
/// search results next to each, wherever it lies.
pub fn duplicate(app: &mut App) {
    if app.refuses() {
        return;
    }
    let paths = app.tab().selected_paths();
    if paths.is_empty() {
        return;
    }
    let Some(dir) = app.tab().loc.folder().map(Path::to_path_buf) else {
        return if matches!(app.tab().loc, Loc::Search { .. }) { duplicate_each(app, paths) } else { app.fail("Tady nelze duplikovat.") };
    };
    transfer(app.hwnd, paths, dir.clone(), false, Box::new(select_made(dir, Instant::now())));
}

fn duplicate_each(app: &mut App, paths: Vec<PathBuf>) {
    let (plan, since, was) = (Plan { kind: Some(Kind::Copy), sources: paths.clone(), ..Default::default() }, Instant::now(), crate::search::chosen(app.tab()));
    crate::undo::run_here(app, what("kopírování", &paths), plan, move |h| {
        let mut by: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
        for p in paths {
            let Some(dir) = p.parent().map(Path::to_path_buf) else { continue };
            match by.iter_mut().find(|b| b.0 == dir) {
                Some(b) => b.1.push(p),
                None => by.push((dir, vec![p])),
            }
        }
        ops::run(h, Kind::Copy, by.iter().flat_map(|(dir, v)| distinct(v, dir, false)).collect())
    }, Box::new(move |app, r| {
        let Some(app) = app.filter(|_| !r.made.is_empty()) else { return };
        app.note(if r.made.len() == 1 { "Duplikát leží vedle originálu." } else { "Duplikáty leží vedle originálů." });
        crate::search::expect(app, r.made.clone(), since, was);
    }));
}

/// Shortcuts to `paths` in `dir`. They are written aside first and moved in by the engine, which
/// can ask for an administrator and never overwrites one of the same name.
pub fn make_links(owner: HWND, paths: Vec<PathBuf>, dir: PathBuf, after: After) {
    run(owner, what("vytvoření zástupce", &paths), move |h| {
        let aside = std::env::temp_dir().join(format!("fm-zastupce-{}-{}", std::process::id(), unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }));
        let mut r = Report::default();
        let mut taken = names(&dir);
        let mut items = Vec::new();
        if let Err(e) = std::fs::create_dir_all(&aside) {
            r.failed.push(ops::Failed { src: paths[0].clone(), to: None, hr: HRESULT::from_win32(e.raw_os_error().unwrap_or(0) as u32).0 });
        } else {
            for p in &paths {
                let stem = ops::name(p).trim_end_matches('\\').replace(':', "");
                let name = fm_fs::unique_name(|n| taken.contains(&n.to_lowercase()), &format!("{stem} – zástupce"), "lnk");
                taken.insert(name.to_lowercase());
                match write_link(p, &aside.join(&name)) {
                    Ok(()) => items.push(Item::into(aside.join(name), &dir)),
                    Err(e) => r.failed.push(ops::Failed { src: p.clone(), to: None, hr: e.code().0 }),
                }
            }
        }
        if !items.is_empty() {
            let m = ops::run(h, Kind::Move, items);
            r.made = m.made;
            r.facts = m.facts.into_iter().map(|f| if let ops::Fact::Moved(_, to) = f { ops::Fact::Created(to) } else { f }).collect();
        }
        let _ = std::fs::remove_dir_all(&aside);
        ops::find_out(&mut r.failed);
        r
    }, Box::new(move |app, r| match (app, r.failed.first()) {
        (Some(app), Some(f)) => {
            app.fail(&format!("Zástupce položky „{}“ nejde vytvořit: {}.", ops::name(&f.src), ops::reason(HRESULT(f.hr))));
            after(Some(app), r);
        }
        (app, _) => after(app, r),
    }));
}

pub(super) fn write_link(target: &Path, lnk: &Path) -> Result<()> {
    unsafe {
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let id = pidl(target).ok_or_else(|| not_found(target))?;
        sl.SetIDList(id.0)?;
        if let Some(d) = target.parent().filter(|_| !target.is_dir()) {
            let w = wide(&d.to_string_lossy());
            let _ = sl.SetWorkingDirectory(PCWSTR(w.as_ptr()));
        }
        let w = wide(&lnk.to_string_lossy());
        sl.cast::<IPersistFile>()?.Save(PCWSTR(w.as_ptr()), true)
    }
}

// ---- showing what was made -----------------------------------------------------------------------

/// Items to select as soon as the pane (its tab's number) lists them, and whether to rename the one.
struct Shown {
    hwnd: isize,
    tab: u64,
    paths: Vec<PathBuf>,
    rename: bool,
    since: Instant,
}

thread_local! {
    static SHOWN: RefCell<Vec<Shown>> = const { RefCell::new(Vec::new()) };
}

/// Lists the pane with the folder of `paths` again, or the one in use, and selects them in it, now
/// or when a slow folder has answered. Only the pane in use gets the field for a name: the other
/// one's would take the keyboard away.
pub fn show(app: &mut App, paths: Vec<PathBuf>, rename: bool) {
    let hwnd = app.hwnd.0 as isize;
    let k = crate::panes::with_folder(app, paths.first().and_then(|p| p.parent())).unwrap_or(app.cur);
    let (tab, rename) = (app.tabs[k].id, rename && k == app.cur);
    SHOWN.with(|s| {
        let mut s = s.borrow_mut();
        s.retain(|x| x.hwnd != hwnd);
        s.push(Shown { hwnd, tab, paths, rename, since: Instant::now() });
    });
    crate::panes::with_pane(app, k, |app| app.reload(None));
}

/// The end of every listing: only the item that was asked for is ever selected and renamed,
/// never whatever was selected before.
pub fn listed(app: &mut App) {
    let (hwnd, tab) = (app.hwnd.0 as isize, app.tab().id);
    // The other pane's listing leaves it alone; of a tab no longer on screen nothing is awaited.
    let other = crate::panes::shown(app).map(|k| app.tabs[k].id).find(|id| *id != tab);
    let Some(want) = SHOWN.with(|s| {
        let mut s = s.borrow_mut();
        s.iter().position(|x| x.hwnd == hwnd && Some(x.tab) != other).map(|i| s.remove(i))
    }) else {
        return;
    };
    let dir = app.tab().loc.folder().map(Path::to_path_buf);
    let set: HashSet<String> = want.paths.iter().filter(|p| fsys::parent(p) == dir).map(|p| ops::name(p).to_lowercase()).collect();
    if set.is_empty() {
        return;
    }
    crate::sieve::show(app, &set);
    let hits: Vec<usize> = (0..app.tab().entries.len()).filter(|&i| set.contains(&app.tab().entries[i].name.to_lowercase())).collect();
    if hits.is_empty() {
        // A listing from just before it was made: the next one has it.
        if want.since.elapsed().as_secs() < 10 {
            SHOWN.with(|s| s.borrow_mut().push(want));
        }
        return;
    }
    let first = hits[0];
    app.tab_mut().sel.set_many(hits, &[]);
    let sel = &mut app.tab_mut().sel;
    (sel.focus, sel.anchor) = (Some(first), Some(first));
    app.reveal_focus();
    // The user may have gone to the other pane meanwhile, or opened a sheet, which has the keyboard.
    if want.rename && !app.guest && !app.sheet_open() {
        crate::win::begin_rename(app);
    }
}

#[cfg(test)]
#[path = "fileops_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "picture_tests.rs"]
mod picture_tests;
#[cfg(test)]
#[path = "merge_tests.rs"]
mod merge_tests;
#[cfg(test)]
#[path = "pack_tests.rs"]
mod pack_tests;
#[cfg(test)]
#[path = "shelf_tests.rs"]
mod shelf_tests;
