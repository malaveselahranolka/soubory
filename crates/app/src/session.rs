//! The open windows and tabs, kept in `%LOCALAPPDATA%\fm\session.txt`: they come back after a
//! crash, a restart of Windows or a sign-in, and as the start place „Poslední otevřené karty“.
//!
//! The file follows what is open once this process has taken it over (`LIVE`). A folder another
//! program opens before the user asked for their tabs does not: closing it again would leave them
//! with that one folder.
use crate::app::{App, Loc, Tab, View};
use crate::shellns::ShellId;
use crate::viewstore::Look;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetForegroundWindow, SetTimer};

/// On the hub: writes a moment after the last change.
pub const TIMER: usize = 0xD0A3;
/// The `start=` value that opens them.
pub const LAST: &str = "last";

type Place = ([i32; 4], bool);

thread_local! {
    static LIVE: Cell<bool> = const { Cell::new(false) };
    static WRITTEN: RefCell<String> = const { RefCell::new(String::new()) };
    /// Where the window being restored goes.
    static PLACE: Cell<Option<Place>> = const { Cell::new(None) };
}

#[derive(Debug, Default, PartialEq)]
struct Session {
    /// They were open when the process ended, not closed by the user.
    open: bool,
    windows: Vec<Window>,
}

#[derive(Debug, PartialEq)]
struct Window {
    place: Option<Place>,
    cur: usize,
    tabs: Vec<Kept>,
}

#[derive(Debug, Clone, PartialEq)]
struct Kept {
    loc: Loc,
    /// None: a line fm does not understand; the place opens as it was last shown.
    look: Option<Look>,
    by_rank: bool,
}

pub(crate) fn place_text(loc: &Loc) -> String {
    match loc {
        // Measuring a drive is not for signing in: the plain folder opens.
        Loc::Folder(p) | Loc::Usage { dir: p, .. } => format!("folder\t{}", p.display()),
        Loc::Computer => "computer".into(),
        Loc::Recents => "recents".into(),
        Loc::Tag(i) => format!("tag\t{i}"),
        Loc::Search { text, scope } => format!("search\t{}\t{text}", scope.as_ref().map_or(String::new(), |s| s.display().to_string())),
        Loc::Shell { id, name } => format!("shell\t{}\t{name}", id.0.iter().map(|b| format!("{b:02x}")).collect::<String>()),
    }
}

fn place_of(text: &str) -> Option<Loc> {
    let (kind, rest) = text.split_once('\t').unwrap_or((text, ""));
    Some(match kind {
        "folder" if !rest.is_empty() => Loc::Folder(rest.into()),
        "computer" => Loc::Computer,
        "recents" => Loc::Recents,
        "tag" => Loc::Tag(rest.parse().ok().filter(|&i| i < crate::theme::TAGS.len())?),
        "search" => {
            let (scope, text) = rest.split_once('\t')?;
            Loc::Search { text: text.into(), scope: (!scope.is_empty()).then(|| PathBuf::from(scope)) }
        }
        "shell" => {
            let (hex, name) = rest.split_once('\t')?;
            let id: Vec<u8> = (0..hex.len()).step_by(2).map(|k| hex.get(k..k + 2).and_then(|b| u8::from_str_radix(b, 16).ok())).collect::<Option<_>>()?;
            whole_id(&id).then(|| Loc::Shell { id: ShellId(id.into()), name: name.into() })?
        }
        _ => return None,
    })
}

/// A chain of length-prefixed items ended by an empty one, with nothing after: Windows walks it
/// without knowing where the bytes end.
fn whole_id(id: &[u8]) -> bool {
    let mut at = 0;
    while let Some(&[a, b]) = id.get(at..at + 2) {
        let n = u16::from_le_bytes([a, b]) as usize;
        if n == 0 {
            return at + 2 == id.len();
        }
        if n < 2 {
            return false;
        }
        at += n;
    }
    false
}

fn write_text(s: &Session) -> String {
    let mut t = format!("open={}\n", s.open as u8);
    for w in &s.windows {
        let ([l, tp, r, b], max) = w.place.unwrap_or_default();
        t.push_str(&format!("window={l},{tp},{r},{b},{},{}\n", max as u8, w.cur));
        for k in &w.tabs {
            let look = k.look.as_ref().map(Look::write).unwrap_or_default();
            t.push_str(&format!("tab={look}/{}\t{}\n", k.by_rank as u8, place_text(&k.loc)));
        }
    }
    t
}

/// What of the file makes sense; a line that does not is left out.
fn read_text(text: &str) -> Session {
    let mut s = Session::default();
    for line in text.lines() {
        match line.split_once('=') {
            Some(("open", v)) => s.open = v == "1",
            Some(("window", v)) => {
                let n: Vec<i32> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                let [l, t, r, b, max, cur] = n[..] else { continue };
                let place = (r - l >= 200 && b - t >= 150).then_some(([l, t, r, b], max == 1));
                s.windows.push(Window { place, cur: cur.max(0) as usize, tabs: Vec::new() });
            }
            Some(("tab", v)) => {
                let (Some(w), Some((how, loc))) = (s.windows.last_mut(), v.split_once('\t')) else { continue };
                let Some(loc) = place_of(loc) else { continue };
                let (look, rank) = how.rsplit_once('/').unwrap_or((how, ""));
                w.tabs.push(Kept { loc, look: Look::read(look), by_rank: rank != "0" });
            }
            _ => {}
        }
    }
    s.windows.retain(|w| !w.tabs.is_empty());
    s
}

/// `--dev-session <file>`: a test run with a session of its own, started with „Poslední otevřené
/// karty“ on. Any other test run has none.
fn file() -> Option<PathBuf> {
    let dev = std::env::args().skip_while(|a| a != "--dev-session").nth(1);
    match dev {
        Some(f) => Some(f.into()),
        None if cfg!(test) || crate::win::dev_run() => None,
        None => Some(crate::prefs::data_dir().join("session.txt")),
    }
}

pub fn dev() -> bool {
    std::env::args().any(|a| a == "--dev-session")
}

/// The user starts with their last tabs.
fn wanted() -> bool {
    dev() || crate::prefs::start() == LAST
}

/// Something about the windows or tabs changed.
pub fn touch() {
    if crate::win::hub().is_invalid() || file().is_none() {
        return;
    }
    unsafe {
        SetTimer(Some(crate::win::hub()), TIMER, 1000, None);
    }
}

pub fn tick() {
    unsafe {
        let _ = KillTimer(Some(crate::win::hub()), TIMER);
    }
    save(true);
}

/// The last window is about to close: what it shows is what comes back next time.
pub fn closing(app: &App) {
    let mut others = 0;
    crate::win::for_each_other_app(app.hwnd, |a| others += a.pick.is_none() as u32);
    if app.pick.is_none() && others == 0 {
        end(false);
    } else {
        touch();
    }
}

/// The process ends (`open`: with its windows still open, Windows is shutting down).
pub fn end(open: bool) {
    save(open);
    LIVE.with(|l| l.set(false));
}

fn save(open: bool) {
    let Some(file) = file() else { return };
    let mut s = Session { open, windows: Vec::new() };
    crate::win::for_each_app(|a| {
        if a.pick.is_none() {
            let kept = |t: &Tab| Kept { loc: t.loc.clone(), look: Some(Look::of(t)), by_rank: t.by_rank };
            s.windows.push(Window { place: crate::prefs::placement(a), cur: a.cur, tabs: a.tabs.iter().map(kept).collect() });
        }
    });
    if s.windows.is_empty() {
        return;
    }
    // Whoever does not start with their last tabs has no kept set to lose.
    if !LIVE.with(|l| l.get()) {
        if wanted() && std::fs::exists(&file).unwrap_or(false) {
            return;
        }
        LIVE.with(|l| l.set(true));
    }
    let text = write_text(&s);
    if WRITTEN.with(|w| w.replace(text.clone())) == text {
        return;
    }
    if let Some(d) = file.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = file.with_extension("tmp");
    if std::fs::write(&tmp, text).is_err() || std::fs::rename(&tmp, &file).is_err() {
        WRITTEN.with(|w| w.borrow_mut().clear());
    }
}

/// A window without a given place is asked for: the last tabs, when that is the user's choice
/// and they are not open yet.
pub fn start() -> Option<HWND> {
    if LIVE.with(|l| l.get()) || !wanted() {
        return None;
    }
    let h = restore(false);
    LIVE.with(|l| l.set(true));
    h
}

/// Signing in: the last tabs, if they were open when Windows shut down.
pub fn at_logon() -> Option<HWND> {
    if wanted() { restore(true) } else { None }
}

/// Windows starts fm again after a crash or a restart (`register`).
pub fn resume() -> Option<HWND> {
    restore(true)
}

fn restore(only_open: bool) -> Option<HWND> {
    if LIVE.with(|l| l.get()) {
        return None;
    }
    let s = read_text(&std::fs::read_to_string(file()?).ok()?);
    if only_open && !s.open {
        return None;
    }
    let mut last = None;
    for w in s.windows {
        let cur = w.cur.min(w.tabs.len() - 1);
        PLACE.with(|p| p.set(w.place));
        let h = crate::win::open_window(w.tabs[cur].loc.clone(), None, None);
        PLACE.with(|p| p.set(None));
        let Some(app) = h.and_then(crate::win::app_at) else { continue };
        // Only the shown tab is listed; the others when they are switched to.
        app.tabs = w
            .tabs
            .into_iter()
            .map(|k| {
                let mut t = Tab::new(k.loc, View::List);
                match k.look {
                    Some(l) => l.put(&mut t),
                    None => crate::viewstore::enter(&mut t, false),
                }
                (t.by_rank, t.stale) = (k.by_rank, true);
                crate::search::landed(&mut t);
                t
            })
            .collect();
        app.cur = cur;
        app.after_tab_switch();
        last = h;
    }
    if let Some(h) = last {
        LIVE.with(|l| l.set(true));
        unsafe {
            let _ = SetForegroundWindow(h);
        }
    }
    last
}

/// open_window: where the window being restored was.
pub fn place() -> Option<Place> {
    PLACE.with(|p| p.get())
}

/// Windows starts fm again after a crash, or after a restart it did itself (when the user has
/// that on in Windows' settings).
pub fn register() {
    unsafe {
        let _ = windows::Win32::System::Recovery::RegisterApplicationRestart(windows::core::w!("--restore"), Default::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsys::SortKey;
    use crate::groups::GroupKey;

    fn kept(loc: Loc) -> Kept {
        let look = Look { view: View::Tiles, icon: 96.0, sort: SortKey::Location, asc: false, group: GroupKey::Kind, group_asc: Some(true), cols: vec![(SortKey::Name, 0.0), (SortKey::Size, 90.0)] };
        Kept { loc, look: Some(look), by_rank: false }
    }

    #[test]
    fn a_session_reads_back_as_written() {
        let id = ShellId([4, 0, 7, 9, 0, 0][..].into());
        let s = Session {
            open: true,
            windows: vec![
                Window {
                    place: Some(([-1200, 40, -80, 760], true)),
                    cur: 2,
                    tabs: vec![
                        kept(Loc::Folder(r"D:\Fotky = léto, 2026".into())),
                        kept(Loc::Search { text: "druh:obrázek a=b".into(), scope: Some(r"\\server\sdílené".into()) }),
                        kept(Loc::Search { text: "x".into(), scope: None }),
                        kept(Loc::Shell { id, name: "Koš".into() }),
                    ],
                },
                Window { place: None, cur: 0, tabs: vec![kept(Loc::Computer), kept(Loc::Recents), kept(Loc::Tag(3))] },
            ],
        };
        assert_eq!(read_text(&write_text(&s)), s);
    }

    #[test]
    fn nonsense_is_left_out() {
        let s = read_text("tab=/1\tcomputer\nwindow=1,2\nwindow=0,0,10,10,0,9\ntab=what,ever,1\tfolder\tC:\\\ntab=/1\ttag\t99\ntab=/1\tshell\t0400\tx\ntab=list\nwindow=0,0,900,900,0,0\n?");
        assert_eq!(s.windows.len(), 1);
        assert_eq!(s.windows[0].place, None);
        assert_eq!(s.windows[0].tabs.iter().map(|t| (&t.loc, &t.look)).collect::<Vec<_>>(), [(&Loc::Folder(r"C:\".into()), &None)]);
        assert!(!whole_id(&[4, 0, 7, 9]) && !whole_id(&[1, 0, 0, 0]) && !whole_id(&[4, 0, 7, 9, 0, 0, 0]) && !whole_id(&[]));
        assert!(whole_id(&[0, 0]) && whole_id(&[4, 0, 7, 9, 0, 0]));
    }
}
