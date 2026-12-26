//! The open windows and tabs, kept in `%LOCALAPPDATA%\fm\session.txt`: they come back after a
//! crash, a restart of Windows or a sign-in, and as the start place „Poslední otevřené karty“.
//!
//! The file follows what is open once this process has taken it over (`LIVE`). A folder another
//! program opens before the user asked for their tabs does not: closing it again would leave them
//! with that one folder.
use crate::app::{App, Loc, Tab, View};
use crate::panes;
use crate::shellns::ShellId;
use crate::viewstore::Look;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetForegroundWindow, SetTimer};

/// On the hub: writes a moment after the last change.
pub const TIMER: usize = 0xD0A3;
/// The `start=` value that opens them.
pub const LAST: &str = "last";

type Place = ([i32; 4], bool);

#[cfg(test)]
thread_local! {
    /// This thread's test has a file of its own.
    static FILE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

thread_local! {
    /// None until somebody had to know; false: the tabs of last time are in the file and wait for the user.
    static LIVE: Cell<Option<bool>> = const { Cell::new(None) };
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
    /// The open card's number.
    cur: usize,
    tabs: Vec<Kept>,
}

#[derive(Debug, Clone, PartialEq)]
struct Kept {
    loc: Loc,
    /// None: a line fm does not understand; the place opens as it was last shown.
    look: Option<Look>,
    by_rank: bool,
    /// The right half of the card before it, and whether that half was used last.
    right: Option<bool>,
    /// In Columns: the folder of the first one, when there are any to the left.
    left: Option<PathBuf>,
}

pub(crate) fn place_text(loc: &Loc) -> String {
    match loc {
        // Measuring a drive is not for signing in, nor is a search for duplicates: the plain folder
        // opens.
        Loc::Folder(p) | Loc::Usage { dir: p, .. } | Loc::Duplicates(p) => format!("folder\t{}", p.display()),
        Loc::Computer => "computer".into(),
        Loc::Recents => "recents".into(),
        Loc::Tag(i) => format!("tag\t{i}"),
        Loc::Search { text, scope } => format!("search\t{}\t{text}", scope.as_ref().map_or(String::new(), |s| s.display().to_string())),
        Loc::Shell { id, name } => format!("shell\t{}\t{name}", id.0.iter().map(|b| format!("{b:02x}")).collect::<String>()),
        Loc::Shelf => "shelf".into(),
        Loc::Home => "home".into(),
    }
}

fn place_of(text: &str) -> Option<Loc> {
    let (kind, rest) = text.split_once('\t').unwrap_or((text, ""));
    Some(match kind {
        "folder" if !rest.is_empty() => Loc::Folder(rest.into()),
        "computer" => Loc::Computer,
        "recents" => Loc::Recents,
        "home" => Loc::Home,
        "shelf" => Loc::Shelf,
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
            // A right half has a name of its own: a fm without panes passes over it.
            let (name, on) = k.right.map_or(("tab", String::new()), |on| ("pane", format!("/{}", on as u8)));
            t.push_str(&format!("{name}={look}/{}{on}\t{}\n", k.by_rank as u8, place_text(&k.loc)));
            if let Some(p) = &k.left {
                // (A fm that does not know it passes over the line.)
                t.push_str(&format!("left={}\n", p.display()));
            }
        }
    }
    t
}

/// What of the file makes sense; a line that does not is left out.
fn read_text(text: &str) -> Session {
    let mut s = Session::default();
    // The line before was a card's left half, so a right one belongs to it.
    let mut left = false;
    for line in text.lines() {
        match line.split_once('=') {
            Some(("open", v)) => s.open = v == "1",
            Some(("window", v)) => {
                let n: Vec<i32> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                let [l, t, r, b, max, cur] = n[..] else { continue };
                let place = (r - l >= 200 && b - t >= 150).then_some(([l, t, r, b], max == 1));
                s.windows.push(Window { place, cur: cur.max(0) as usize, tabs: Vec::new() });
            }
            Some((name @ ("tab" | "pane"), v)) => {
                let half = std::mem::replace(&mut left, false) && name == "pane";
                let (Some(w), Some((how, loc))) = (s.windows.last_mut(), v.split_once('\t')) else { continue };
                let Some(loc) = place_of(loc) else { continue };
                let (how, on) = if name == "pane" { how.rsplit_once('/').unwrap_or((how, "")) } else { (how, "") };
                let (look, rank) = how.rsplit_once('/').unwrap_or((how, ""));
                w.tabs.push(Kept { loc, look: Look::read(look), by_rank: rank != "0", right: half.then_some(on == "1"), left: None });
                left = !half;
            }
            Some(("left", v)) if !v.is_empty() => {
                if let Some(k) = s.windows.last_mut().and_then(|w| w.tabs.last_mut()) {
                    k.left = Some(v.into());
                }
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
    #[cfg(test)]
    if let Some(f) = FILE.with(|f| f.borrow().clone()) {
        return Some(f);
    }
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

fn live() -> bool {
    LIVE.get() == Some(true)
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

/// Folders are somewhere else now (follow.rs), and no window writes the file: the tabs kept in it are led
/// there as if they were open.
pub fn follow(ways: &crate::follow::Ways) {
    let Some(file) = file().filter(|_| !live()) else { return };
    let Some(was) = read(&file) else { return };
    let mut s = read_text(&was);
    let mut any = false;
    for k in s.windows.iter_mut().flat_map(|w| &mut w.tabs) {
        any |= ways.loc(&mut k.loc);
        k.left = k.left.take().map(|p| ways.path(&p).unwrap_or(p));
    }
    if any {
        write(&file, write_text(&s));
    }
}

/// The process ends (`open`: with its windows still open, Windows is shutting down).
pub fn end(open: bool) {
    save(open);
    LIVE.set(None);
}

fn save(open: bool) {
    let Some(file) = file() else { return };
    let mut s = Session { open, windows: Vec::new() };
    let mut wanted = dev();
    crate::win::for_each_app(|a| {
        if a.pick.is_none() {
            wanted |= a.prefs.start == LAST;
            let on = |k: usize| a.tabs[k].right.then(|| a.tabs[k - 1].right_on);
            // Duplicates open as the plain folder, so in its look.
            let look = |t: &Tab| if let Loc::Duplicates(p) = &t.loc { crate::viewstore::look(&Loc::Folder(p.clone())) } else { Look::of(t) };
            let kept = |(k, t): (usize, &Tab)| Kept { loc: t.loc.clone(), look: Some(look(t)), by_rank: t.by_rank, right: on(k), left: first_column(t) };
            s.windows.push(Window { place: crate::prefs::placement(a), cur: panes::slot(&a.tabs, a.cur), tabs: a.tabs.iter().enumerate().map(kept).collect() });
        }
    });
    if s.windows.is_empty() {
        return;
    }
    // Whoever does not start with their last tabs has no kept set to lose.
    if !live() {
        if wanted && !LIVE.get().unwrap_or_else(|| !std::fs::exists(&file).unwrap_or(false)) {
            LIVE.set(Some(false));
            return;
        }
        LIVE.set(Some(true));
    }
    write(&file, write_text(&s));
}

fn write(file: &Path, text: String) {
    // (One that could not be written is tried again.)
    if WRITTEN.with(|w| w.replace(text.clone())) != text || crate::prefs::waiting(file).is_some() {
        crate::prefs::write(file, text);
    }
}

fn read(file: &Path) -> Option<String> {
    crate::prefs::waiting(file).or_else(|| std::fs::read_to_string(file).ok())
}

/// A window without a given place is asked for: the last tabs, when that is the user's choice
/// and they are not open yet.
pub fn start() -> Option<HWND> {
    if live() || !wanted() {
        return None;
    }
    let h = restore(false);
    LIVE.set(Some(true));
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
    if live() {
        return None;
    }
    let s = read_text(&read(&file()?)?);
    if only_open && !s.open {
        return None;
    }
    let mut last = None;
    for w in s.windows {
        let (tabs, cur) = opened(w.tabs, w.cur);
        PLACE.with(|p| p.set(w.place));
        let h = crate::win::open_window(tabs[cur].loc.clone(), None, None);
        PLACE.with(|p| p.set(None));
        let Some(app) = h.and_then(crate::win::app_at) else { continue };
        // Only the shown card is listed; the others when they are switched to.
        (app.tabs, app.cur) = (tabs, cur);
        app.after_tab_switch();
        last = h;
    }
    if let Some(h) = last {
        LIVE.set(Some(true));
        unsafe {
            let _ = SetForegroundWindow(h);
        }
    }
    last
}

/// The folder of the first column to the left; of a tab not shown yet, of the one it will have.
fn first_column(t: &Tab) -> Option<PathBuf> {
    let columns = if t.cols_left.is_empty() { t.chain.clone() } else { crate::views::left_dirs(t) };
    columns.into_iter().next().filter(|_| t.view == View::Columns)
}

/// The tabs of a window, and which of them is open: the half used last of card `cur`.
fn opened(kept: Vec<Kept>, cur: usize) -> (Vec<Tab>, usize) {
    let mut tabs: Vec<Tab> = Vec::new();
    for k in kept {
        let mut t = Tab::new(k.loc, View::List);
        match k.look {
            Some(l) => l.put(&mut t),
            None => crate::viewstore::enter(&mut t, false),
        }
        (t.by_rank, t.stale) = (k.by_rank, true);
        if let (Some(first), Some(p)) = (k.left, t.loc.folder()) {
            t.chain = p.ancestors().skip(1).take_while(|d| d.starts_with(&first)).map(Path::to_path_buf).collect();
            t.chain.reverse();
        }
        crate::search::landed(&mut t);
        if let (Some(on), Some(left)) = (k.right, tabs.last_mut()) {
            (t.right, left.right_on) = (true, on);
        }
        tabs.push(t);
    }
    let cur = panes::nth(&tabs, cur.min(panes::count(&tabs) - 1));
    let cur = panes::landing(&tabs, cur);
    (tabs, cur)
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

    /// The tabs are saved a second after each change, so often in the middle of a copy that keeps the disk busy.
    #[test]
    fn a_slow_disk_holds_nobody_while_the_tabs_are_saved() {
        crate::win::stand_in_hub();
        let f = std::env::temp_dir().join(format!("fm-session-slow-{}.txt", std::process::id()));
        let slow = crate::bg::slow_disk();
        write(&f, "one".into());
        write(&f, "two".into());
        assert!(!f.exists());
        // Whoever reads it meanwhile gets what it will be.
        assert_eq!(crate::prefs::waiting(&f).as_deref(), Some("two"));
        drop(slow);
        assert!(crate::bg::saved(crate::bg::LONG));
        assert_eq!((std::fs::read_to_string(&f).unwrap().as_str(), crate::prefs::waiting(&f)), ("two", None));
        std::fs::remove_file(&f).unwrap();
    }

    /// Each change of a tab asks whether to save. While the tabs of last time are kept for the user, that is
    /// known without the disk.
    #[test]
    fn kept_tabs_are_left_alone_without_asking_the_disk_again() {
        let f = std::env::temp_dir().join(format!("fm-session-kept-{}.txt", std::process::id()));
        FILE.with(|x| *x.borrow_mut() = Some(f.clone()));
        std::fs::write(&f, "open=0\n").unwrap();
        let mut app = App::new(Loc::Computer);
        app.prefs.start = LAST.into();
        crate::win::stand_in(&mut app);
        save(true);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "open=0\n");
        std::fs::remove_file(&f).unwrap();
        save(true);
        assert!(!f.exists());
        // The user no longer wants them.
        app.prefs.start = "home".into();
        save(true);
        assert!(f.exists());
        std::fs::remove_file(&f).unwrap();
    }

    /// A line of a place to come is left out like any other unknown one, whoever wrote it.
    #[test]
    fn places_to_come_are_not_opened() {
        assert_eq!(["duplicates\tX:\\a", "shelf", "home"].map(place_of), [None, Some(Loc::Shelf), Some(Loc::Home)]);
    }

    /// The last window was closed while fm still moved the folder it stood in: next time the tab opens where
    /// the folder is then.
    #[test]
    fn a_folder_moved_after_the_last_window_closed_is_found_again() {
        use crate::shell::ops::Fact;
        let f = std::env::temp_dir().join(format!("fm-session-{}.txt", std::process::id()));
        FILE.with(|x| *x.borrow_mut() = Some(f.clone()));
        let at = |p: &str| {
            let loc = |n: &str| Loc::Folder(format!(r"{p}\{n}").into());
            let search = Loc::Search { text: "x".into(), scope: Some(p.into()) };
            let tabs = vec![Kept { left: Some(p.into()), ..kept(loc("in")) }, kept(search), kept(Loc::Folder(r"X:\jiná".into()))];
            write_text(&Session { open: false, windows: vec![Window { place: None, cur: 1, tabs }] })
        };
        std::fs::write(&f, at(r"X:\projekt")).unwrap();
        crate::follow::done(None, &crate::shell::ops::Report::of(&[Fact::Moved(r"X:\projekt".into(), r"Y:\projekt".into())]));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), at(r"Y:\projekt"));
        // As long as there are windows it is written from them.
        LIVE.set(Some(true));
        crate::follow::done(None, &crate::shell::ops::Report::of(&[Fact::Moved(r"Y:\projekt".into(), r"Z:\projekt".into())]));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), at(r"Y:\projekt"));
        std::fs::remove_file(&f).unwrap();
    }

    fn kept(loc: Loc) -> Kept {
        let look = Look { view: View::Tiles, icon: 96.0, sort: SortKey::Location, asc: false, group: GroupKey::Kind, group_asc: Some(true), cols: vec![(SortKey::Name, 0.0), (SortKey::Size, 90.0)] };
        Kept { loc, look: Some(look), by_rank: false, right: None, left: None }
    }

    /// Both halves of every card come back, the open card and its half in use too; a fm without
    /// panes skips the right halves and opens the same card.
    #[test]
    fn a_divided_card_keeps_both_halves() {
        let dir = |n: &str| kept(Loc::Folder(format!(r"X:\{n}").into()));
        let right = |n: &str, on: bool| Kept { right: Some(on), ..dir(n) };
        let tabs = vec![dir("a"), right("b", false), dir("c"), dir("d"), right("e", true)];
        let s = Session { open: true, windows: vec![Window { place: Some(([0, 0, 900, 700], false)), cur: 2, tabs }] };
        let text = write_text(&s);
        assert_eq!(read_text(&text), s);
        let names = |t: &[Tab]| t.iter().map(|t| t.loc.title()).collect::<Vec<_>>();
        let (tabs, cur) = opened(s.windows[0].tabs.clone(), 2);
        assert_eq!((names(&tabs), cur), (["a", "b", "c", "d", "e"].map(String::from).to_vec(), 4));
        assert_eq!(tabs.iter().map(|t| (t.right, t.right_on)).collect::<Vec<_>>(), [(false, false), (true, false), (false, false), (false, true), (true, false)]);
        assert_eq!(opened(s.windows[0].tabs.clone(), 0).1, 0);
        // What a fm without panes makes of it: its left halves alone, in the lines it knows.
        let old: String = text.lines().filter(|l| !l.starts_with("pane=")).map(|l| format!("{l}\n")).collect();
        let left = Session { open: true, windows: vec![Window { place: Some(([0, 0, 900, 700], false)), cur: 2, tabs: vec![dir("a"), dir("c"), dir("d")] }] };
        assert_eq!(old, write_text(&left));
        assert_eq!(opened(read_text(&old).windows.remove(0).tabs, 2).1, 2);
        // A right half whose left one makes no sense is a tab of its own, and no card moves up.
        let s = read_text("window=0,0,900,900,0,1\ntab=/1\ttag\t99\npane=/1/1\tcomputer\npane=/1/1\trecents\ntab=/1\trecents");
        let (tabs, cur) = opened(s.windows[0].tabs.clone(), 1);
        assert_eq!((tabs.len(), panes::count(&tabs), cur), (3, 2, 2));
    }

    /// The columns to the left of the open folder come back, those that were there and no others.
    #[test]
    fn the_columns_come_back() {
        let d = std::env::temp_dir().join(format!("fm-session-columns-{}", std::process::id()));
        std::fs::create_dir_all(d.join(r"a\b\c")).unwrap();
        let mut app = App::new(Loc::Folder(d.clone()));
        app.offscreen = true;
        app.tab_mut().view = View::Columns;
        app.reload(None);
        for _ in 0..2 {
            app.tab_mut().sel.select_only(0);
            crate::views::sync_columns(&mut app);
            assert!(crate::views::column_right(&mut app, true));
        }
        let columns = |t: &Tab| crate::views::left_dirs(t);
        let was = vec![d.clone(), d.join("a")];
        assert_eq!((columns(app.tab()), app.tab().loc.clone()), (was.clone(), Loc::Folder(d.join(r"a\b"))));
        // Written and read twice: the second time the card was not shown in between.
        let mut left = first_column(app.tab());
        for _ in 0..2 {
            let mut k = kept(app.tab().loc.clone());
            (k.look.as_mut().unwrap().view, k.left) = (View::Columns, left);
            let s = Session { open: true, windows: vec![Window { place: None, cur: 0, tabs: vec![k, kept(Loc::Computer)] }] };
            let text = write_text(&s);
            assert_eq!(read_text(&text), s);
            // A fm that does not know the line passes over it.
            assert_eq!(text.lines().filter(|l| l.starts_with("tab=")).count(), 2);
            (app.tabs, app.cur) = opened(s.windows.into_iter().next().unwrap().tabs, 0);
            left = first_column(app.tab());
        }
        app.after_tab_switch();
        assert_eq!((columns(app.tab()), app.tab().cols_left[1].sel.first().map(|i| app.tab().cols_left[1].entries[i].name.clone())), (was, Some("b".to_string())));
        // Not of a folder it does not lead to, and only in Columns.
        let one = |left: &str| opened(vec![Kept { left: Some(left.into()), ..kept(Loc::Folder(r"X:\a\b".into())) }], 0).0.remove(0);
        assert_eq!([r"X:\", r"X:\a", r"X:\b", r"X:\a\b"].map(|p| one(p).chain.len()), [2, 1, 0, 0]);
        assert_eq!(first_column(&one(r"X:\")), None);
        std::fs::remove_dir_all(&d).unwrap();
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
