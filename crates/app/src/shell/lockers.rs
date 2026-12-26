//! Which program has a file open (Restart Manager), and asking such a program to close.
use super::*;
use std::time::Duration;

#[repr(C)]
#[derive(Clone, Copy)]
struct UniqueProcess {
    pid: u32,
    start: FILETIME,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ProcessInfo {
    process: UniqueProcess,
    app: [u16; 256],
    service: [u16; 64],
    kind: u32,
    status: u32,
    session: u32,
    restartable: BOOL,
}

windows_core::link!("rstrtmgr.dll" "system" fn RmStartSession(session: *mut u32, flags: u32, key: *mut u16) -> u32);
windows_core::link!("rstrtmgr.dll" "system" fn RmEndSession(session: u32) -> u32);
windows_core::link!("rstrtmgr.dll" "system" fn RmRegisterResources(session: u32, files: u32, names: *const PCWSTR, apps: u32, procs: *const UniqueProcess, services: u32, snames: *const PCWSTR) -> u32);
windows_core::link!("rstrtmgr.dll" "system" fn RmGetList(session: u32, needed: *mut u32, count: *mut u32, info: *mut ProcessInfo, reasons: *mut u32) -> u32);
windows_core::link!("rstrtmgr.dll" "system" fn RmShutdown(session: u32, flags: u32, status: *const c_void) -> u32);

#[derive(Clone)]
pub struct Locker {
    pub name: String,
    process: UniqueProcess,
    /// A program with a window of its own: it can be asked to close and may still ask to save.
    pub closable: bool,
}

struct Session(u32);
impl Session {
    fn new() -> Option<Session> {
        let mut s = 0;
        let mut key = [0u16; 33];
        (unsafe { RmStartSession(&mut s, 0, key.as_mut_ptr()) } == 0).then_some(Session(s))
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        unsafe { RmEndSession(self.0) };
    }
}

/// The longest the question may take (a server, a folder full of files).
const LIMIT: Duration = Duration::from_secs(5);
/// Files of a folder that are looked at.
const FILES: usize = 500;

/// Programs using `paths` or files inside them; empty when none is known within [`LIMIT`].
pub fn who(paths: &[PathBuf]) -> Vec<Locker> {
    let (tx, rx) = std::sync::mpsc::channel();
    let paths = paths.to_vec();
    std::thread::spawn(move || {
        let _ = tx.send(find(&paths));
    });
    rx.recv_timeout(LIMIT).unwrap_or_default()
}

fn find(paths: &[PathBuf]) -> Vec<Locker> {
    let mut files = Vec::new();
    let mut dirs: Vec<PathBuf> = Vec::new();
    for p in paths {
        if p.is_dir() { dirs.push(p.clone()) } else { files.push(p.clone()) }
    }
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => dirs.push(e.path()),
                Ok(t) if t.is_file() => files.push(e.path()),
                _ => {}
            }
        }
        if files.len() >= FILES {
            break;
        }
    }
    files.truncate(FILES);
    let Some(s) = Session::new() else { return Vec::new() };
    let names: Vec<Vec<u16>> = files.iter().map(|p| fsys::wide_path(p)).collect();
    let list: Vec<PCWSTR> = names.iter().map(|n| PCWSTR(n.as_ptr())).collect();
    unsafe {
        if list.is_empty() || RmRegisterResources(s.0, list.len() as u32, list.as_ptr(), 0, std::ptr::null(), 0, std::ptr::null()) != 0 {
            return Vec::new();
        }
        let (mut needed, mut count, mut reasons) = (0u32, 0u32, 0u32);
        RmGetList(s.0, &mut needed, &mut count, std::ptr::null_mut(), &mut reasons);
        // A few spare places: another program may open the file in between.
        count = needed + 4;
        let mut info: Vec<ProcessInfo> = vec![std::mem::zeroed(); count as usize];
        if RmGetList(s.0, &mut needed, &mut count, info.as_mut_ptr(), &mut reasons) != 0 {
            return Vec::new();
        }
        let me = std::process::id();
        let mine = std::env::current_exe().ok();
        // Also one of the processes that read for the previews.
        let ours = |pid: u32| pid == me || mine.is_some() && image(pid) == mine;
        let info = &info[..count as usize];
        // fm itself is no news beside another one: it may hold the file for the very operation that asks.
        let others = info.iter().any(|i| i.process.pid != me);
        info.iter()
            .filter(|i| !others || i.process.pid != me)
            .map(|i| {
                let ours = ours(i.process.pid);
                Locker {
                    // Windows would call it „fm.exe“.
                    name: if ours { OWN.into() } else { String::from_utf16_lossy(&i.app[..i.app.iter().position(|&c| c == 0).unwrap_or(0)]) },
                    process: i.process,
                    closable: matches!(i.kind, 1 | 2) && !ours,
                }
            })
            .collect()
    }
}

/// The name of fm itself.
const OWN: &str = "Soubory";

/// The program that runs as `pid`.
fn image(pid: u32) -> Option<PathBuf> {
    use windows::Win32::System::Threading::*;
    let (mut b, mut n) = ([0u16; 1024], 1024);
    unsafe {
        let p = windows::core::Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        QueryFullProcessImageNameW(*p, PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n).ok()?;
    }
    Some(String::from_utf16_lossy(&b[..n as usize]).into())
}

/// Asks the programs that may be closed to close, as Windows does before a restart: each can
/// still offer to save, or refuse. Nothing is ended by force.
pub fn close(l: &[Locker]) -> bool {
    let procs: Vec<UniqueProcess> = l.iter().filter(|l| l.closable).map(|l| l.process).collect();
    let Some(s) = Session::new() else { return false };
    unsafe {
        !procs.is_empty()
            && RmRegisterResources(s.0, 0, std::ptr::null(), procs.len() as u32, procs.as_ptr(), 0, std::ptr::null()) == 0
            && RmShutdown(s.0, 0, std::ptr::null()) == 0
    }
}

/// The same question from the command palette, about the selection.
pub fn ask_selected(app: &mut App) {
    let t = app.tab();
    let mut paths = if matches!(t.loc, crate::app::Loc::Computer) { Vec::new() } else { t.selected_paths() };
    // No drives, which „Domů“ has too.
    paths.retain(|p| p.is_absolute() && p.parent().is_some());
    if paths.is_empty() {
        return app.fail("Nejdřív vyberte soubor nebo složku.");
    }
    ask(app, paths);
}

/// The menu's question: which programs have these items open, and an offer to close them.
pub fn ask(app: &mut App, paths: Vec<PathBuf>) {
    app.note("Hledám programy…");
    let what = match &paths[..] {
        [p] => format!("Položku „{}“", super::ops::name(p)),
        v => format!("Vybrané položky ({})", v.len()),
    };
    crate::bg::run(app, move || who(&paths), move |app, l| {
        if l.is_empty() {
            app.note("Nenašel se žádný program, který by to používal.");
            return;
        }
        app.pass_note();
        app.invalidate();
        // The whole of it is that one word, and it is in the plural.
        let own = list(&l) == OWN;
        let many = many(&l) || own;
        let button = [(100, end_it(&l))];
        let close_it: &[(i32, &str)] = if l.iter().any(|l| l.closable) { &button } else { &[] };
        let text = match (close_it.is_empty(), many) {
            _ if own => "Uvolní se, jakmile skončí právě běžící operace nebo náhled.",
            (true, false) => "Ukončit ho odsud nejde.",
            (true, true) => "Ukončit je odsud nejde.",
            (false, false) => "Neuloženou práci v něm si nejdřív uložte.",
            (false, true) => "Neuloženou práci v nich si nejdřív uložte.",
        };
        if super::ops::task_dialog(app.hwnd, &format!("{what} {} {}.", if many { "používají" } else { "používá" }, list(&l)), text, close_it, windows::Win32::UI::Controls::TD_INFORMATION_ICON) == 100 {
            let said = if many { ("Programy jsou ukončené.", "Některý program se ukončit nenechal.") } else { ("Program je ukončený.", "Program se ukončit nenechal.") };
            crate::bg::run(app, move || close(&l), move |app, ok| if ok { app.note(said.0) } else { app.fail(said.1) });
        }
    });
}

/// The programs by name, each once (a browser runs as many processes).
fn names<'a>(l: impl Iterator<Item = &'a Locker>) -> Vec<&'a str> {
    let mut names: Vec<&str> = Vec::new();
    for x in l {
        if !x.name.is_empty() && !names.contains(&x.name.as_str()) {
            names.push(&x.name);
        }
    }
    names
}

fn many(l: &[Locker]) -> bool {
    names(l.iter()).len() > 1
}

/// The button that closes those that can be closed.
pub fn end_it(l: &[Locker]) -> &'static str {
    if names(l.iter().filter(|l| l.closable)).len() > 1 { "Ukončit tyto programy" } else { "Ukončit ten program" }
}

/// "používají ji Word a Excel", about an item; "" when nobody is known.
pub fn using_it(l: &[Locker]) -> String {
    match list(l) {
        s if s.is_empty() => s,
        s if s == OWN => format!("právě s ní pracují {OWN}"),
        s => format!("{} ji {s}", if many(l) { "používají" } else { "používá" }),
    }
}

/// "Microsoft Word a Excel", for the texts about a file in use.
pub fn list(l: &[Locker]) -> String {
    let names = names(l.iter());
    match &names[..] {
        [] => String::new(),
        [a] => a.to_string(),
        [a @ .., b] => format!("{} a {b}", a.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_program_or_more() {
        let l = |names: &[&str], closable: usize| -> Vec<Locker> {
            names.iter().enumerate().map(|(k, n)| Locker { name: n.to_string(), process: UniqueProcess { pid: k as u32, start: FILETIME::default() }, closable: k < closable }).collect()
        };
        assert_eq!((using_it(&l(&["Word", "Word"], 2)).as_str(), end_it(&l(&["Word", "Word"], 2))), ("používá ji Word", "Ukončit ten program"));
        assert_eq!((using_it(&l(&["Word", "Excel"], 2)).as_str(), end_it(&l(&["Word", "Excel"], 2))), ("používají ji Word a Excel", "Ukončit tyto programy"));
        // Only one of the two can be closed.
        assert_eq!(end_it(&l(&["Word", "Služba"], 1)), "Ukončit ten program");
        assert_eq!(using_it(&[]), "");
    }

    #[test]
    fn names_the_program_that_has_a_file_open() {
        let d = std::env::temp_dir().join(format!("fm-lock-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("a.txt");
        std::fs::write(&f, "x").unwrap();
        // `find`, not `who`: with the processor full Windows takes longer than the user would wait.
        assert!(find(&[f.clone()]).is_empty());
        let held = std::fs::File::open(&f).unwrap();
        for p in [&f, &d] {
            let l = find(std::slice::from_ref(p));
            assert_eq!(l.len(), 1);
            assert!(!l[0].closable); // this very process
            // No other program, and not the name of its file.
            assert_eq!((using_it(&l).as_str(), list(&l).as_str()), ("právě s ní pracují Soubory", "Soubory"));
        }
        drop(held);
        let _ = std::fs::remove_dir_all(&d);
    }
}
