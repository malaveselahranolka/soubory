//! "Zabalit do ZIP" and "Rozbalit vše", both by Windows' own means: its progress and questions,
//! passwords, the mark of files from the internet, and no way out of the target folder for names
//! like `..\x` (the shell does not even list those).
use crate::app::{App, Loc};
use crate::shellns::{self, ShellId};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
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

/// Runs `work` on a thread that serves OLE, then `done` in this window.
fn run<T: Send + 'static>(app: &App, work: impl FnOnce(HWND) -> T + Send + 'static, done: impl FnOnce(&mut App, T) + 'static) {
    let (owner, reply, op) = (app.hwnd.0 as isize, crate::bg::reply(app, done), crate::win::OpGuard::new());
    std::thread::spawn(move || unsafe {
        let _op = op;
        let ole = OleInitialize(None).is_ok();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(HWND(owner as *mut _))));
        if ole {
            OleUninitialize();
        }
        match r {
            Ok(r) => reply.send(r),
            Err(e) => crate::prefs::log(&format!("panic in an archive: {}", crate::win::panic_text(&e))),
        }
    });
}

/// The name of an archive without its ending: "zálohy.tar.gz" gives "zálohy".
fn stem(p: &Path) -> String {
    let s = p.file_stem().unwrap_or(p.as_os_str()).to_string_lossy().into_owned();
    match s.to_lowercase().strip_suffix(".tar") {
        Some(t) if !t.is_empty() => s[..s.len() - 4].to_string(),
        _ => s,
    }
}

/// Packs the selection into a new ZIP next to it; its rename starts when it is done.
pub fn pack(app: &mut App) {
    // The palette offers it everywhere.
    let Some(paths) = shellns::selected_files(app).filter(|_| app.pick.is_none()) else {
        return app.note("Nejdřív vyberte soubory nebo složky.");
    };
    if paths.iter().any(|p| crate::fsys::hung(p)) {
        return app.note(crate::shell::HUNG);
    }
    let Some(dir) = paths.first().and_then(|p| p.parent()).map(Path::to_path_buf) else { return };
    let name = match &paths[..] {
        [p] if app.tab().sel.first().is_some_and(|i| app.tab().entries[i].is_dir) => p.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        [p] => stem(p),
        _ => dir.file_name().map_or_else(|| "Archiv".into(), |n| n.to_string_lossy().into_owned()),
    };
    app.note("Balí se do ZIP…");
    let from = app.tab().loc.clone();
    run(
        app,
        move |owner| pack_into(owner, &dir, &name, &paths),
        move |app, r| {
            app.status_note = None;
            match r {
                Ok(Some(zip)) => {
                    crate::undo::push(crate::undo::Op::Created(vec![zip.clone()]));
                    if app.tab().loc == from && from.folder().is_some() {
                        let name = zip.file_name().map(|n| n.to_string_lossy().into_owned());
                        app.reload(name.as_deref());
                        if app.tab().focused_name() == name {
                            crate::win::begin_rename(app);
                        }
                    } else {
                        app.note(&format!("Vytvořen archiv {}", zip.display()));
                    }
                }
                Ok(None) => {}
                Err(e) => app.note(&e),
            }
            app.invalidate();
        },
    );
}

/// Windows packs one archive at a time in a process and drops a second one without a word:
/// they wait for each other.
pub(crate) static PACKING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The archive, or None when the user stopped it.
fn pack_into(owner: HWND, dir: &Path, name: &str, paths: &[PathBuf]) -> Result<Option<PathBuf>, String> {
    let _turn = PACKING.lock().unwrap_or_else(|e| e.into_inner());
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
        .map_err(|e| format!("Archiv tu nelze vytvořit: {}", crate::app::describe_io(&e)))?;
    let done = (|| {
        let data = crate::shell::data_object(owner, paths)?;
        let target = shellns::drop_target(owner, &ShellId::parse(&zip.to_string_lossy())?)?;
        let before = shell_threads();
        unsafe { shellns::put(&target, &data, false).ok()? };
        // The packing goes on in a thread of the shell's, which holds the process until it ends.
        let packed = || std::fs::metadata(&zip).is_ok_and(|m| m.len() > empty.len() as u64);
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
            if over && std::fs::OpenOptions::new().write(true).open(&zip).is_ok() {
                // Still empty: the user stopped it, or the shell has said what went wrong.
                return Some(packed());
            }
        }
    })();
    if done == Some(true) {
        return Ok(Some(zip));
    }
    if std::fs::metadata(&zip).is_ok_and(|m| m.len() <= empty.len() as u64) {
        let _ = std::fs::remove_file(&zip);
    }
    if done.is_none() { Err("Vybrané položky nelze zabalit.".into()) } else { Ok(None) }
}

/// How many threads of the shell's hold this process, plus one.
fn shell_threads() -> i32 {
    static COUNT: AtomicI32 = AtomicI32::new(0);
    static SET: std::sync::Once = std::sync::Once::new();
    SET.call_once(|| unsafe {
        let mut r = None;
        if SHCreateThreadRef(COUNT.as_ptr(), &mut r).is_ok() {
            SHSetInstanceExplorer(r.as_ref());
            std::mem::forget(r);
        }
    });
    COUNT.load(Ordering::SeqCst)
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
    let from = app.tab().loc.clone();
    app.note("Rozbaluje se…");
    run(
        app,
        move |owner| unpack_beside(owner, &zip, true),
        move |app, r| {
            app.status_note = None;
            match r {
                Ok(Some(out)) => {
                    crate::undo::push(crate::undo::Op::Created(vec![out.clone()]));
                    if app.tab().loc == from {
                        if out.parent() == from.folder() {
                            app.reload(out.file_name().map(|n| n.to_string_lossy()).as_deref());
                        } else {
                            // From inside the archive: into what came out of it.
                            app.go(Loc::Folder(out));
                        }
                    } else {
                        app.note(&format!("Rozbaleno do {}", out.display()));
                    }
                }
                Ok(None) => {}
                Err(e) => app.note(&e),
            }
            app.invalidate();
        },
    );
}

/// The new folder, or None when the user stopped it before anything came out.
fn unpack_beside(owner: HWND, zip: &Path, ui: bool) -> Result<Option<PathBuf>, String> {
    const BAD: &str = "Archiv nelze otevřít. Může být poškozený.";
    let id = ShellId::parse(&zip.to_string_lossy()).filter(shellns::is_folder).ok_or(BAD)?;
    let items: Vec<ShellId> = shellns::list(owner, &id, true)?.into_iter().filter_map(|e| e.shell).collect();
    if items.is_empty() {
        return Err("V archivu nejsou žádné soubory.".into());
    }
    let dir = zip.parent().ok_or(BAD)?;
    let out = fm_fs::create_new_dir(dir, &stem(zip)).map_err(|e| format!("Sem nelze rozbalovat: {}", crate::app::describe_io(&e)))?;
    let run = || -> windows::core::Result<()> {
        unsafe {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            op.SetOwnerWindow(owner)?;
            op.SetOperationFlags(FOF_NOCONFIRMMKDIR | if ui { FILEOPERATION_FLAGS(0) } else { FOF_SILENT | FOF_NOERRORUI })?;
            let raw: Vec<_> = items.iter().map(ShellId::as_ptr).collect();
            let all = SHCreateShellItemArrayFromIDLists(&raw)?;
            let w = crate::fsys::wide(&out.to_string_lossy());
            let to: IShellItem = SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None)?;
            op.CopyItems(&all, &to)?;
            op.PerformOperations()
        }
    };
    let r = run();
    // Only when it stayed empty (stopped, a wrong password): what did come out is kept.
    if std::fs::remove_dir(&out).is_ok() {
        return match r {
            Err(e) if ui => {
                crate::prefs::log(&format!("unpacking failed: {e}"));
                Ok(None)
            }
            Err(e) => Err(e.message()),
            Ok(()) => Ok(None),
        };
    }
    crate::shell::notify_created(&out, true);
    Ok(Some(out))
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
                let out = unpack_beside(none, &zip, false).unwrap().unwrap();
                assert_ne!(out, d.join("balík"));
                assert_eq!(std::fs::read(out.join(r"Příliš žluťoučký\uvnitř\kůň.txt")).unwrap(), b"ahoj");
                assert_eq!(std::fs::read_dir(d.join("balík")).unwrap().count(), 0);
                let both: Vec<_> = ["jedna", "dvě"].map(|n| (d.clone(), n)).into_iter().map(|(d, n)| std::thread::spawn(move || {
                    let _ = OleInitialize(None);
                    pack_into(HWND::default(), &d, n, &[d.join("Příliš žluťoučký")]).unwrap().is_some()
                })).collect();
                assert!(both.into_iter().all(|t| t.join().unwrap()), "two at once");
                let r = unpack_beside(none, &d.join(r"venku\zlý.zip"), false);
                assert!(r.is_err());
                assert!(!d.join(r"venku\ven.txt").exists() && !d.join("ven.txt").exists());
            }
        })
        .join()
        .unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }
}
