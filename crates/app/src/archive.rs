//! "Zabalit do ZIP" and "Rozbalit vše", both by Windows' own means: its progress and questions,
//! passwords, the mark of files from the internet, and no way out of the target folder for names
//! like `..\x` (the shell does not even list those).
use crate::app::{App, Loc};
use crate::pack::{Format, Packed};
use crate::progress::Plan;
use crate::shell::ops::{Fact, Report};
use crate::shellns::{self, ShellId};
use crate::win::{shell_threads, shell_working};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;
use windows::Win32::{
    Foundation::HWND,
    System::{
        Com::{CLSCTX_ALL, CoCreateInstance},
        Ole::{OleInitialize, OleUninitialize},
    },
    UI::{Shell::*, WindowsAndMessaging::*},
};
use windows::core::PCWSTR;

pub(crate) type Outcome<E = String> = Result<Option<PathBuf>, E>;

/// Why nothing was unpacked.
#[derive(Debug)]
pub(crate) enum Bad {
    Said(String),
    /// No folder can be made where the archive is to go: another place may do.
    Here(String),
}

impl From<String> for Bad {
    fn from(s: String) -> Bad {
        Bad::Said(s)
    }
}

/// Runs `work` on a thread that serves OLE, then `done` in this window. What it made is one step
/// for undo. `plan`: what it reads, so that a later deletion of that waits.
fn run<T: AsRef<Path> + Send + 'static, E: Send + 'static>(app: &mut App, what: &str, plan: Plan, work: impl FnOnce(HWND) -> Result<Option<T>, E> + Send + 'static, done: impl FnOnce(&mut App, Result<Option<T>, E>) + Send + 'static) {
    let said = Arc::new(Mutex::new(None));
    let out = said.clone();
    crate::undo::run_here(app, what.into(), plan, move |owner| {
        let ole = unsafe { OleInitialize(None) }.is_ok();
        let r = work(owner);
        if ole {
            unsafe { OleUninitialize() };
        }
        let facts = r.iter().flatten().map(|p| Fact::Created(p.as_ref().to_path_buf())).collect();
        *out.lock().unwrap() = Some(r);
        Report { facts, ..Default::default() }
    }, Box::new(move |app, _| {
        let r = said.lock().unwrap().take();
        if let (Some(app), Some(r)) = (app, r) {
            done(app, r);
        }
    }));
}

/// The name of an archive without its ending: "zálohy.tar.gz" gives "zálohy".
fn stem(p: &Path) -> String {
    let s = p.file_stem().unwrap_or(p.as_os_str()).to_string_lossy().into_owned();
    match s.to_lowercase().strip_suffix(".tar") {
        Some(t) if !t.is_empty() => s[..s.len() - 4].to_string(),
        _ => s,
    }
}

/// Where the archive of `paths` goes: next to them. When they come from several folders (a
/// search, a tag), into the folder on show or the searched one, else next to the first one; the
/// note at the end says where it is.
pub(crate) fn pack_dir(loc: &Loc, paths: &[PathBuf]) -> Option<PathBuf> {
    let first = paths.first()?.parent()?;
    let on_show = match loc {
        Loc::Folder(p) | Loc::Search { scope: Some(p), .. } => p,
        _ => first,
    };
    Some(if paths.iter().all(|p| p.parent() == Some(first)) { first } else { on_show }.to_path_buf())
}

/// Why these cannot go into an archive together: of two items of one name (from a search, a tag)
/// Windows packs the first and leaves the other out without a word.
pub(crate) fn twins(paths: &[PathBuf]) -> Option<String> {
    let mut names: Vec<String> = paths.iter().map(|p| crate::shell::ops::name(p)).collect();
    if paths.iter().any(|p| crate::undo::deleted(p)) {
        // Deleted ones go in under the names they had, which only their disk knows.
        let v = paths.to_vec();
        let had = move || v.iter().map(|p| crate::undo::name_before(p)).collect::<Vec<_>>();
        let Some(had) = crate::bg::within(crate::shell::DRAG_WAIT, had) else { return Some(crate::shell::HUNG.into()) };
        names.iter_mut().zip(had).for_each(|(n, had)| *n = had.map_or_else(|| std::mem::take(n), |h| h.to_string_lossy().into_owned()));
    }
    let mut seen = std::collections::HashSet::new();
    let name = names.into_iter().find(|n| !seen.insert(n.to_lowercase()))?;
    Some(format!("Vybráno je víc položek se jménem „{name}“, v archivu by zůstala jen jedna. Zabalte je zvlášť."))
}

/// Packs the selection into a new ZIP (`pack_dir`); its rename starts when it is done.
pub fn pack(app: &mut App) {
    pack_as(app, None);
}

/// `format`: other than ZIP, by fm itself.
pub fn pack_as(app: &mut App, format: Option<Format>) {
    if app.refuses() {
        return;
    }
    // The palette offers it everywhere.
    let Some(paths) = shellns::selected_files(app).filter(|_| app.pick.is_none()) else {
        return app.fail("Nejdřív vyberte soubory nebo složky.");
    };
    if paths.iter().any(|p| crate::fsys::hung(p)) {
        return app.fail(crate::shell::HUNG);
    }
    // (Other formats fm reads by itself, so names Windows would mistake go in as they are.)
    if let Some(why) = twins(&paths).or_else(|| crate::shell::ops::no_use(&paths).filter(|_| format.is_none())) {
        return app.fail(&why);
    }
    let Some(dir) = pack_dir(&app.tab().loc, &paths) else { return };
    let name = match &paths[..] {
        [p] if app.tab().sel.first().is_some_and(|i| app.tab().entries[i].is_dir) => p.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        [p] => stem(p),
        _ => dir.file_name().map_or_else(|| "Archiv".into(), |n| n.to_string_lossy().into_owned()),
    };
    let ext = format.map_or("ZIP".into(), |f| f.ext().to_uppercase());
    app.note(&format!("Balí se do {ext}…"));
    let from = app.tab().loc.clone();
    let plan = Plan { sources: paths.clone(), target: Some(dir.clone()), ..Default::default() };
    run(
        app,
        &format!("zabalení do {ext}"),
        plan,
        move |owner| match format {
            None => pack_into(owner, &dir, &name, &paths).map(|p| p.map(|path| Packed { path, links: 0 })),
            Some(f) => crate::pack::pack(owner, &dir, &name, f, &paths),
        },
        move |app, r| {
            app.pass_note();
            match r {
                Ok(Some(Packed { path: zip, links })) => {
                    let left = if links > 0 { format!("Vynechány jsou odkazy jinam ({links}).") } else { String::new() };
                    if app.tab().loc == from && from.folder().is_some() && !app.busy() {
                        crate::shell::show(app, vec![zip], true);
                        if links > 0 {
                            app.note(&left);
                        }
                    } else {
                        app.note(&format!("Vytvořen archiv {}{}{left}", zip.display(), if links > 0 { ". " } else { "" }));
                    }
                }
                Ok(None) => {}
                Err(e) => app.fail(&e),
            }
            app.invalidate();
        },
    );
}

/// Windows packs one archive at a time in a process and drops a second one without a word:
/// they wait for each other.
static PACKING: Mutex<()> = Mutex::new(());

/// Waits for the other packing; never on the UI thread, which it may need.
pub(crate) fn turn() -> MutexGuard<'static, ()> {
    PACKING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Another packing is under way.
pub fn packing() -> bool {
    matches!(PACKING.try_lock(), Err(std::sync::TryLockError::WouldBlock))
}

/// The archive, or None when the user stopped it.
fn pack_into(owner: HWND, dir: &Path, name: &str, paths: &[PathBuf]) -> Outcome {
    let _turn = turn();
    // The end record alone is an empty ZIP; the shell's folder takes the items in.
    let empty = [&b"PK\x05\x06"[..], &[0; 18]].concat();
    let zip = (1..1000)
        .map(|k| dir.join(if k == 1 { format!("{name}.zip") } else { format!("{name} ({k}).zip") }))
        .find_map(|p| {
            use std::io::Write;
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
                Ok(mut f) => Some(f.write_all(&empty).map(|_| p)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(e)),
            }
        })
        .unwrap_or_else(|| Err(std::io::ErrorKind::AlreadyExists.into()))
        .map_err(|e| format!("Archiv tu nelze vytvořit: {}.", crate::app::io_reason(&e)))?;
    let done = (|| {
        let data = crate::shell::data_object(owner, paths)?;
        let target = shellns::drop_target(owner, &ShellId::parse(&zip.to_string_lossy())?)?;
        let before = shell_working();
        unsafe { shellns::put(&target, &data, false).ok()? };
        // Still empty: the user stopped it, or the shell has said what went wrong.
        Some(settled(&zip, before, || std::fs::metadata(&zip).is_ok_and(|m| m.len() > empty.len() as u64)))
    })();
    if done == Some(true) {
        return Ok(Some(zip));
    }
    if std::fs::metadata(&zip).is_ok_and(|m| m.len() <= empty.len() as u64) {
        let _ = std::fs::remove_file(&zip);
    }
    if done.is_none() { Err("Vybrané položky nelze zabalit.".into()) } else { Ok(None) }
}

/// Waits for the end of a packing into `zip`; whether it `packed` anything. It goes on in a
/// thread of the shell's, which holds the process until it ends.
fn settled(zip: &Path, before: i32, packed: impl Fn() -> bool) -> bool {
    let (started, mut seen, mut written, mut idle) = (Instant::now(), false, 0, 0);
    loop {
        pump(100);
        let runs = shell_threads() > before;
        seen |= runs;
        idle = if runs { 0 } else { idle + 1 };
        written = if packed() { written + 1 } else { 0 };
        // Other threads of the shell's (an open Vlastnosti, another archive) come and go too:
        // a finished archive can be opened, and one still empty is given up only after a
        // while of quiet. Not tried sooner, that would get in the way of the packing.
        let over = written % 20 == 19 || idle > 0 && written > 0 || idle > 20 && (seen || started.elapsed().as_secs() > 30);
        // One that is read-only or gone never opens: long quiet will do.
        if over && (idle > 100 || std::fs::OpenOptions::new().write(true).open(zip).is_ok()) {
            return packed();
        }
    }
}

fn stamp(zip: &Path) -> Option<(u64, std::time::SystemTime)> {
    let m = std::fs::metadata(zip).ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// Gives items to a place of the shell's (`put`: its drop target took them) and stays until it
/// has them: the shell copies and packs in threads of its own that still ask this one for the
/// items. `zip`: the archive the place is in. On a worker.
pub(crate) fn hand_over(zip: Option<&Path>, put: impl FnOnce() -> bool) -> bool {
    let _turn = zip.map(|_| turn());
    let (before, old) = (shell_working(), zip.and_then(stamp));
    if !put() {
        return false;
    }
    match zip {
        Some(z) => settled(z, before, || stamp(z).is_some_and(|s| Some(s) != old)),
        None => {
            let mut idle = 0;
            while idle < 3 {
                pump(100);
                idle = if shell_threads() > before { 0 } else { idle + 1 };
            }
            true
        }
    }
}

/// A drop of `files` onto `zip` is done by the UI thread: until the packing ends, others wait their
/// turn, and a deletion of the files waits too. `done` runs then, on another thread. `before`,
/// `old`: from ahead of the drop.
pub(crate) fn dropped(owner: HWND, files: Vec<PathBuf>, zip: PathBuf, (before, old): Before, done: impl FnOnce() + Send + 'static) {
    let plan = Plan { sources: files, target: zip.parent().map(Path::to_path_buf), ..Default::default() };
    crate::undo::run_plan(owner, "přetažení".into(), plan, move |_| {
        let _turn = turn();
        settled(&zip, before, || stamp(&zip).is_some_and(|s| Some(s) != old));
        done();
        Report { unsure: true, ..Default::default() }
    }, crate::shell::nothing_after());
}

type Before = (i32, Option<(u64, std::time::SystemTime)>);

pub(crate) fn before(zip: &Path) -> Before {
    (shell_working(), stamp(zip))
}

fn pump(ms: u32) {
    unsafe {
        let mut m = MSG::default();
        let until = Instant::now() + std::time::Duration::from_millis(ms as u64);
        while Instant::now() < until {
            MsgWaitForMultipleObjects(None, false, ms / 3, QS_ALLINPUT);
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }
}

/// Unpacks `zip` into a new folder next to it, named after it; the folder is shown then.
pub fn unpack(app: &mut App, zip: PathBuf) {
    if let Some(dir) = zip.parent().map(Path::to_path_buf) {
        unpack_in(app, zip, dir);
    }
}

/// "Rozbalit do…": the new folder is made in one the user chooses.
pub fn unpack_to(app: &mut App, zip: PathBuf) {
    if let Some(dir) = choose_folder(app, &format!("Kam rozbalit „{}“", crate::shell::ops::name(&zip)), zip.parent()) {
        unpack_in(app, zip, dir);
    }
}

/// Windows' dialog for a folder on a disk or a server; opens at `at`.
fn choose_folder(app: &App, title: &str, at: Option<&Path>) -> Option<PathBuf> {
    // No dialog of Windows' own opens in tests and scripts.
    #[cfg(debug_assertions)]
    if app.offscreen || std::env::var_os("FM_FAKE_FOLDER").is_some() {
        return std::env::var_os("FM_FAKE_FOLDER").map(PathBuf::from);
    }
    let shown = || -> windows::core::Result<PathBuf> {
        unsafe {
            let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL)?;
            d.SetOptions(d.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)?;
            d.SetTitle(&windows::core::HSTRING::from(title))?;
            d.SetOkButtonLabel(windows::core::w!("Rozbalit"))?;
            if let Some(at) = at.filter(|p| !crate::fsys::hung(p)) {
                let w = crate::fsys::wide(&at.to_string_lossy());
                if let Ok(i) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None) {
                    let _ = d.SetFolder(&i);
                }
            }
            d.Show(Some(app.hwnd))?;
            let s = d.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let p = PathBuf::from(s.to_string().unwrap_or_default());
            windows::Win32::System::Com::CoTaskMemFree(Some(s.0 as *const _));
            Ok(p)
        }
    };
    shown().ok().filter(|p| p.is_absolute())
}

fn unpack_in(app: &mut App, zip: PathBuf, dir: PathBuf) {
    if let Some(why) = crate::shell::ops::no_use(&[zip.clone(), dir.clone()]) {
        return app.fail(&why);
    }
    let from = app.tab().loc.clone();
    app.note("Rozbaluje se…");
    let plan = Plan { sources: vec![zip.clone()], target: Some(dir.clone()), kind: None, ..Default::default() };
    let again = zip.clone();
    run(
        app,
        "rozbalení archivu",
        plan,
        move |owner| unpack_into(owner, &zip, &dir, true),
        move |app, r| {
            app.pass_note();
            match r {
                Ok(Some(out)) => {
                    if app.tab().loc == from && !app.busy() {
                        if out.parent() == from.folder() {
                            crate::shell::show(app, vec![out], false);
                        } else {
                            // From inside the archive: into what came out of it.
                            app.go(Loc::Folder(out));
                        }
                    } else {
                        app.note(&format!("Rozbaleno do {}", out.display()));
                    }
                }
                Ok(None) => {}
                Err(Bad::Said(e)) => app.fail(&e),
                Err(Bad::Here(e)) => {
                    if !app.offscreen && crate::win::confirm(app, &format!("{e}\n\nChcete vybrat jinou složku?")) {
                        return unpack_to(app, again);
                    }
                    app.fail(&e);
                }
            }
            app.invalidate();
        },
    );
}

/// The new folder, or None when the user stopped it before anything came out.
pub(crate) fn unpack_into(owner: HWND, zip: &Path, dir: &Path, ui: bool) -> Outcome<Bad> {
    const BAD: &str = "Archiv nelze otevřít. Může být poškozený.";
    let id = ShellId::parse(&zip.to_string_lossy()).filter(shellns::is_folder).ok_or_else(|| BAD.to_string())?;
    let items: Vec<ShellId> = shellns::list(owner, &id, true)?.into_iter().filter_map(|e| e.shell).collect();
    if items.is_empty() {
        return Err("V archivu nejsou žádné soubory.".to_string().into());
    }
    let out = fm_fs::create_new_dir(dir, &stem(zip)).map_err(|e| Bad::Here(format!("Do složky „{}“ nelze rozbalovat: {}.", crate::shell::ops::name(dir), crate::app::io_reason(&e))))?;
    // Whether all of it came out.
    let run = || -> windows::core::Result<bool> {
        unsafe {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            op.SetOwnerWindow(owner)?;
            op.SetOperationFlags(FOF_NOCONFIRMMKDIR | if ui { FILEOPERATION_FLAGS(0) } else { FOF_SILENT | FOF_NOERRORUI })?;
            let raw: Vec<_> = items.iter().map(ShellId::as_ptr).collect();
            let all = SHCreateShellItemArrayFromIDLists(&raw)?;
            let w = crate::fsys::wide(&out.to_string_lossy());
            let to: IShellItem = SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None)?;
            op.CopyItems(&all, &to)?;
            op.PerformOperations()?;
            Ok(!op.GetAnyOperationsAborted()?.as_bool())
        }
    };
    let r = run();
    // Only when no file came out (stopped, a wrong password, a damaged archive): what did come out is kept.
    if !matches!(r, Ok(true)) && bare(&out) {
        sweep(&out);
    }
    if !out.exists() || std::fs::remove_dir(&out).is_ok() {
        return match r {
            Err(e) if ui => {
                crate::prefs::log(&format!("unpacking failed: {e}"));
                Ok(None)
            }
            Err(e) => Err(e.message().into()),
            Ok(_) => Ok(None),
        };
    }
    crate::shell::notify_created(&out, true);
    Ok(Some(out))
}

/// Nothing in it but folders of which the same is true.
fn bare(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut l| l.all(|e| e.is_ok_and(|e| e.file_type().is_ok_and(|t| t.is_dir()) && bare(&e.path()))))
}

/// Takes such a folder away, and never a file.
fn sweep(dir: &Path) {
    std::fs::read_dir(dir).into_iter().flatten().flatten().for_each(|e| sweep(&e.path()));
    let _ = std::fs::remove_dir(dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems() {
        assert_eq!(stem(Path::new(r"C:\a\zálohy.tar.gz")), "zálohy");
        assert_eq!(stem(Path::new("fotky.zip")), "fotky");
        assert_eq!(stem(Path::new("verze 1.2.zip")), "verze 1.2");
        assert_eq!(stem(Path::new(".tar.gz")), ".tar");
    }

    #[test]
    fn an_archive_of_items_from_several_folders_goes_where_the_user_is() {
        let v = |v: &[&str]| v.iter().map(PathBuf::from).collect::<Vec<_>>();
        let dir = |loc: Loc, paths: &[&str]| pack_dir(&loc, &v(paths)).unwrap();
        let find = |scope: Option<&str>| Loc::Search { text: "x".into(), scope: scope.map(Into::into) };
        let (one, two) = (&[r"C:\a\in\1", r"C:\a\in\2"], &[r"C:\a\in\1", r"C:\a\jinde\2"]);
        assert_eq!(dir(find(Some(r"C:\a")), one), Path::new(r"C:\a\in"));
        assert_eq!(dir(find(Some(r"C:\a")), two), Path::new(r"C:\a"));
        assert_eq!(dir(find(None), two), Path::new(r"C:\a\in"));
        assert_eq!(dir(Loc::Tag(0), two), Path::new(r"C:\a\in"));
    }

    /// Windows would leave the second one out and call it done.
    #[test]
    fn two_items_of_one_name_are_not_packed_together() {
        let v = |v: &[&str]| v.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(twins(&v(&[r"C:\a\s.txt", r"C:\a\s", r"C:\b\s.md"])), None);
        assert!(twins(&v(&[r"C:\a\x", r"C:\a\Čára.txt", r"C:\b\ČÁRA.TXT"])).unwrap().contains("„ČÁRA.TXT“"));
    }

    /// Packed, unpacked beside an existing folder of the same name; nothing gets out of the
    /// target through a name with `..` in it.
    #[test]
    fn packs_and_unpacks() {
        let d = std::env::temp_dir().join(format!("fm-arch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(r"Příliš žluťoučký\uvnitř")).unwrap();
        std::fs::write(d.join(r"Příliš žluťoučký\uvnitř\kůň.txt"), "ahoj").unwrap();
        std::fs::create_dir_all(d.join("venku")).unwrap();
        // One entry "../ven.txt" of 3 stored bytes.
        let (n, crc) = (b"../ven.txt", 0x7D5A_2C5Fu32);
        let mut z = b"PK\x03\x04\x0a\0\0\0\0\0\0\0\x21\0".to_vec();
        z.extend([&crc.to_le_bytes()[..], &3u32.to_le_bytes(), &3u32.to_le_bytes(), &10u16.to_le_bytes(), &[0, 0], n, b"zlo"].concat());
        let at = z.len() as u32;
        z.extend(b"PK\x01\x02\x14\0\x0a\0\0\0\0\0\0\0\x21\0");
        z.extend([&crc.to_le_bytes()[..], &3u32.to_le_bytes(), &3u32.to_le_bytes(), &10u16.to_le_bytes(), &[0; 12], &[0; 4], n].concat());
        let size = z.len() as u32 - at;
        z.extend([b"PK\x05\x06\0\0\0\0\x01\0\x01\0", &size.to_le_bytes()[..], &at.to_le_bytes(), &[0, 0]].concat());
        std::fs::write(d.join(r"venku\zlý.zip"), z).unwrap();
        std::thread::spawn({
            let d = d.clone();
            move || unsafe {
                let _ = OleInitialize(None);
                let none = HWND::default();
                let zip = pack_into(none, &d, "balík", &[d.join("Příliš žluťoučký")]).unwrap().unwrap();
                assert_eq!(zip, d.join("balík.zip"));
                let second = pack_into(none, &d, "balík", &[d.join("Příliš žluťoučký")]).unwrap().unwrap();
                assert_eq!(second, d.join("balík (2).zip"), "never over an existing one");
                std::fs::create_dir(d.join("balík")).unwrap();
                let out = unpack_into(none, &zip, &d, false).unwrap().unwrap();
                assert_ne!(out, d.join("balík"));
                assert_eq!(std::fs::read(out.join(r"Příliš žluťoučký\uvnitř\kůň.txt")).unwrap(), b"ahoj");
                assert_eq!(std::fs::read_dir(d.join("balík")).unwrap().count(), 0);
                let both: Vec<_> = ["jedna", "dvě"].map(|n| (d.clone(), n)).into_iter().map(|(d, n)| std::thread::spawn(move || {
                    let _ = OleInitialize(None);
                    pack_into(HWND::default(), &d, n, &[d.join("Příliš žluťoučký")]).unwrap().is_some()
                })).collect();
                assert!(both.into_iter().all(|t| t.join().unwrap()), "two at once");
                let mut hurt = std::fs::read(&zip).unwrap();
                let at = hurt.windows(4).rposition(|w| w == b"PK\x03\x04").unwrap();
                hurt[at..at + 4].fill(0);
                std::fs::write(d.join(r"venku\vadný.zip"), hurt).unwrap();
                let r = unpack_into(none, &d.join(r"venku\vadný.zip"), &d, false);
                assert!(matches!(r, Ok(None)) && !d.join("vadný").exists(), "{r:?}");
                let r = unpack_into(none, &d.join(r"venku\zlý.zip"), &d, false);
                assert!(matches!(r, Err(Bad::Said(_))));
                assert!(!d.join(r"venku\ven.txt").exists() && !d.join("ven.txt").exists());
            }
        })
        .join()
        .unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }
}
