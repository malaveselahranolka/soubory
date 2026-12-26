//! The address field: the path bar at the bottom turned into a text field. What was typed is
//! looked up off the UI thread (a server that is off keeps the lookup waiting for half a minute),
//! and only then the window goes there, a program starts or a message says what is wrong.
use crate::app::{App, Loc};
use crate::commands::{self, Command};
use crate::geom::Rect;
use crate::gfx::Canvas;
use crate::history::{self, Kind};
use crate::target::{self, Target};
use crate::theme::Theme;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

/// Repaints once a lookup has taken long enough to say so.
pub const TIMER: usize = 0xD0A1;
const SLOW: Duration = Duration::from_millis(300);

#[derive(Default)]
pub struct State {
    /// The newest lookup; an older one's answer is dropped.
    generation: u64,
    waiting: Option<(String, Instant, u64)>,
    /// A suggestion is being put into the field: that is not typing.
    pub filling: bool,
}

/// What the keys held with Enter ask for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum How {
    Here,
    /// Alt+Enter.
    NewTab,
    /// Ctrl+Shift+Enter: a program starts as administrator.
    Admin,
}

#[derive(Debug, PartialEq)]
pub enum Found {
    Place(Target),
    File(PathBuf),
    Run(Command),
    Link(String),
}

/// What the field shows for the current place, to be edited.
pub fn text_of(app: &App) -> String {
    let loc = &app.tab().loc;
    match loc {
        Loc::Search { scope: Some(p), .. } => p.to_string_lossy().into_owned(),
        Loc::Computer | Loc::Recents | Loc::Shelf | Loc::Home => loc.title(),
        // The Bin and the like go by their names, an archive's folder by its path.
        Loc::Shell { .. } if !of(loc).contains('\\') || of(loc).starts_with("::") => loc.title(),
        _ => of(loc),
    }
}

/// The address of a place for the clipboard ("" when it has none); the field takes it back.
pub fn of(loc: &Loc) -> String {
    match loc {
        Loc::Folder(p) | Loc::Usage { dir: p, .. } | Loc::Duplicates(p) => p.to_string_lossy().into_owned(),
        Loc::Shell { id, .. } => crate::shellns::parsing_name(id).unwrap_or_default(),
        _ => String::new(),
    }
}

/// Enter in the field.
pub fn enter(app: &mut App, text: &str, how: How) {
    let (typed, text) = (text.to_string(), text.trim().to_string());
    if text.is_empty() {
        return;
    }
    // Whatever the last address was still looking for, this one replaces it.
    app.address.generation += 1;
    app.address.waiting = None;
    if how == How::Here && !matches!(app.tab().loc, Loc::Search { .. }) && text == text_of(app) {
        // Enter on the place itself lists it again.
        app.ask_again();
        app.reload(None);
        return;
    }
    let cwd = app.tab().loc.dir_shown().map(Path::to_path_buf);
    let generation = app.address.generation;
    let (id, from) = (app.tab().id, app.tab().loc.clone());
    app.address.waiting = Some((text.clone(), Instant::now(), id));
    if !app.offscreen {
        unsafe {
            SetTimer(Some(app.hwnd), TIMER, SLOW.as_millis() as u32 + 20, None);
        }
    }
    // In a picker an archive or a shortcut is a file to pick, not a place to go.
    let (dir, picks) = (cwd.clone(), app.pick.is_some());
    crate::bg::run(
        app,
        move || match resolve(&typed, dir.as_deref()) {
            Found::File(p) if !picks => match crate::open::place(&p) {
                Some(loc) => Found::Place(Target::Open { loc, select: None }),
                None => Found::File(p),
            },
            found => found,
        },
        move |app, found| {
            if app.address.generation != generation {
                return;
            }
            app.address.waiting = None;
            app.invalidate();
            match (crate::panes::still(app, id, &from), found) {
                // The user went elsewhere meanwhile.
                (None, _) => {}
                // ... to the other pane: the place still opens where it was asked for.
                (Some(k), Found::Place(Target::Open { loc, select })) if k != app.cur && how == How::Here => {
                    remember(&loc, &text);
                    crate::panes::with_pane(app, k, |app| app.go_select(loc, select));
                }
                // A field with the text would open in the pane in use, whose folder it is not from.
                (Some(k), Found::Place(Target::Missing(m))) if k != app.cur => app.fail(&m),
                (Some(_), found) => arrive(app, found, &text, cwd.as_deref(), how),
            }
        },
    );
}

/// The history keeps no space at the end: such a folder's address would lead to its twin there.
fn remember(loc: &Loc, text: &str) {
    if !loc.folder().is_some_and(|p| p.as_os_str().as_encoded_bytes().ends_with(b" ")) {
        history::add(Kind::Address, text);
    }
}

fn arrive(app: &mut App, found: Found, text: &str, cwd: Option<&Path>, how: How) {
    match &found {
        _ if app.pick.is_some() => {}
        Found::Place(Target::Missing(_)) => {}
        Found::Place(Target::Open { loc, .. }) => remember(loc, text),
        _ => history::add(Kind::Address, text),
    }
    match found {
        Found::Place(Target::Open { loc, select }) => {
            if how == How::NewTab {
                app.new_tab(loc);
                if select.is_some() {
                    app.reload(select.as_deref());
                }
            } else {
                app.go_select(loc, select);
            }
        }
        Found::Place(Target::Missing(m)) => {
            app.fail(&m);
            // The text comes back to be corrected, unless the user is already doing something else.
            crate::win::edit_address_again(app, text);
        }
        // A picker answers another app's dialog: it opens nothing itself.
        Found::File(p) if app.pick.is_some() => {
            if let (Some(dir), Some(name)) = (p.parent(), p.file_name()) {
                app.go_select(Loc::Folder(dir.to_path_buf()), Some(name.to_string_lossy().into_owned()));
            }
        }
        _ if app.pick.is_some() => app.fail("Tady lze zadat jen složku nebo soubor."),
        // Only a command line is put off (target::parse_soon).
        Found::Place(Target::Later(_)) => {}
        Found::Place(Target::Explorer(args)) => crate::win::launch_explorer(&args),
        Found::File(p) => crate::shell::open_path(app.hwnd, &p),
        Found::Run(c) => {
            let home = crate::fsys::known_place(&windows::Win32::UI::Shell::FOLDERID_Profile);
            commands::start(app.hwnd, &c.exe.to_string_lossy(), &c.args, cwd.or(home.as_deref()), how == How::Admin);
        }
        Found::Link(url) => commands::start(app.hwnd, &url, "", None, false),
    }
    app.invalidate();
}

/// "Hledám…" in the status bar of pane `k` while a slow lookup runs.
pub fn waiting(app: &App, k: usize) -> Option<String> {
    let (text, since, _) = app.address.waiting.as_ref().filter(|w| w.2 == app.tabs[k].id)?;
    (since.elapsed() >= SLOW).then(|| {
        let server = text.starts_with(r"\\").then(|| text.trim_start_matches('\\').split('\\').next().unwrap_or_default());
        match server {
            Some(s) => format!("Připojování k „{s}“…"),
            None => "Otevírání…".into(),
        }
    })
}

pub fn tick(app: &mut App) {
    unsafe {
        let _ = KillTimer(Some(app.hwnd), TIMER);
    }
    app.invalidate();
}

/// `p` as the disk writes it. Windows opens it in any letter case, but the title shows it, and what goes by
/// path (the selection after Up, the favourites) would know it under two names.
fn written(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::Normal(n) => {
                let real = crate::compare::real_name(&out.join(n)).filter(|r| n.to_str().is_some_and(|n| n.to_lowercase() == r.to_lowercase()));
                out.push(real.map_or(n.to_os_string(), Into::into));
            }
            std::path::Component::Prefix(x) if matches!(x.kind(), std::path::Prefix::Disk(_)) => out.push(x.as_os_str().to_ascii_uppercase()),
            c => out.push(c),
        }
    }
    out
}

/// Reads the typed text as Explorer does: a place first, then a program, so a folder called
/// `cmd` still opens. Waits for disks and servers.
pub fn resolve(text: &str, cwd: Option<&Path>) -> Found {
    // As typed: a name may end in a space (from Linux, an archive).
    let whole = text.trim_start();
    let whole = whole.strip_prefix('"').and_then(|t| t.trim_end().strip_suffix('"')).unwrap_or(whole);
    let text = text.trim();
    let raw = unquoted(text);
    if is_link(raw) {
        return Found::Link(raw.to_string());
    }
    // A drive that keeps its readers waiting would keep this one too: nothing is looked for in a
    // folder there.
    let silent = cwd.is_some_and(crate::fsys::hung);
    let cwd = cwd.filter(|_| !silent);
    let missing = || {
        let why = if silent && is_relative(raw) { "se nenašla, jednotka neodpovídá" } else { "neexistuje" };
        Found::Place(Target::Missing(format!("Cesta „{raw}“ {why}.")))
    };
    // No browser opens these any more; Windows still shows such a server as a folder.
    if is_ftp(raw) {
        return match target::shell_place(raw, false, "") {
            Target::Missing(_) => Found::Place(Target::Missing(format!("Server „{raw}“ není dostupný."))),
            t => Found::Place(t),
        };
    }
    let expanded = crate::win::expand_env(&home(raw));
    // The name as given first: a folder can really be called `%APPDATA%`.
    for s in [whole, raw, expanded.as_str()].into_iter().skip(!whole.ends_with(' ') as usize) {
        if cwd.is_none() && is_relative(s) {
            continue;
        }
        // The folder there opens as it was typed and says what is wrong.
        let named = std::path::absolute(cwd.unwrap_or(Path::new("")).join(s)).unwrap_or_default();
        if crate::fsys::hung(&named) {
            return Found::Place(target::open_path(named.components().collect(), false));
        }
        let p = target::existing(s, cwd.unwrap_or(Path::new("")));
        // Not asked again below: a server that is off has just kept us waiting.
        let Some(p) = p else {
            if share(s) {
                return Found::Place(Target::Missing(format!("Umístění „{raw}“ neexistuje nebo není dostupné.")));
            }
            continue;
        };
        let p = written(&p);
        if p.is_dir() {
            return Found::Place(Target::Open { loc: Loc::Folder(p), select: None });
        }
        // A program in the shown folder never starts by its bare name; it is only selected.
        if !s.contains(['\\', '/']) && commands::is_program(s.trim_end()) {
            return Found::Place(target::open_path(p, true));
        }
        return Found::File(p);
    }
    if let Some(loc) = named(raw) {
        return Found::Place(Target::Open { loc, select: None });
    }
    let expanded = alias(raw).map_or(expanded, str::to_string);
    let shell = |s: &str| s.get(..6).is_some_and(|h| h.eq_ignore_ascii_case("shell:")) || s.starts_with("::");
    if shell(&expanded) {
        return match target::shell_place(&expanded, false, "") {
            Target::Missing(_) => missing(),
            t => Found::Place(t),
        };
    }
    if expanded.starts_with(r"\\") {
        return match target::shell_place(&expanded, false, "") {
            Target::Missing(_) => Found::Place(Target::Missing(format!("Server „{raw}“ není dostupný."))),
            t => Found::Place(t),
        };
    }
    if let Some(c) = commands::find(if raw == text { &expanded } else { text }, cwd) {
        return Found::Run(c);
    }
    // Names only the shell knows.
    match target::shell_place(&expanded, false, "") {
        Target::Missing(_) => missing(),
        t => Found::Place(t),
    }
}

/// `"C:\a b"` without its quotes; a quoted program with arguments keeps them.
fn unquoted(s: &str) -> &str {
    match s.strip_prefix('"') {
        Some(r) => match r.split_once('"') {
            Some((inner, rest)) if rest.trim().is_empty() => inner.trim(),
            None => r.trim(),
            _ => s,
        },
        None => s,
    }
}

/// Web addresses go to the browser, `ms-settings:` to Windows.
fn is_link(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    ["http://", "https://", "ms-settings:"].iter().any(|h| l.starts_with(h) && l.len() > h.len()) || (l.starts_with("www.") && !l.contains([' ', '\\']) && l.len() > 6)
}

fn is_ftp(s: &str) -> bool {
    s.len() > 6 && s.get(..6).is_some_and(|h| h.eq_ignore_ascii_case("ftp://"))
}

fn home(s: &str) -> String {
    match s.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['\\', '/']) => {
            let home = crate::fsys::known_folder(&windows::Win32::UI::Shell::FOLDERID_Profile).unwrap_or_default();
            format!("{}{rest}", home.display())
        }
        _ => s.to_string(),
    }
}

/// Means something only inside a folder.
fn is_relative(s: &str) -> bool {
    !(s.get(1..2) == Some(":") || s.starts_with(r"\\") || s.starts_with("//") || s.get(..5).is_some_and(|h| h.eq_ignore_ascii_case("file:")))
}

/// A path on a server's share (not the server alone, which only the shell can list).
fn share(s: &str) -> bool {
    s.strip_prefix(r"\\").is_some_and(|r| r.split('\\').filter(|p| !p.is_empty()).count() > 1)
}

/// Explorer's names of places, in Czech and in English, as the shell takes them. The sidebar may
/// have these rows hidden or call them otherwise.
fn alias(s: &str) -> Option<&'static str> {
    Some(match fm_fs::fold(s).as_str() {
        "home" => "shell:Profile",
        "desktop" => "shell:Desktop",
        "documents" => "shell:Personal",
        "downloads" => "shell:Downloads",
        "obrazky" | "pictures" => "shell:My Pictures",
        "hudba" | "music" => "shell:My Music",
        "videa" | "videos" => "shell:My Video",
        "knihovny" | "libraries" => "shell:Libraries",
        "this pc" => "shell:MyComputerFolder",
        "network" => "shell:NetworkPlacesFolder",
        "recycle bin" => "shell:RecycleBinFolder",
        "ovladaci panely" | "control panel" => "shell:ControlPanelFolder",
        _ => return None,
    })
}

/// The places fm shows under their own names.
fn named(s: &str) -> Option<Loc> {
    let s = fm_fs::fold(s);
    if s == "domu" {
        return Some(Loc::Home);
    }
    if s == "kos" {
        return crate::shellns::recycle_bin();
    }
    if s == "sit" {
        return crate::shellns::network();
    }
    target::STARTS.iter().find(|(key, name)| fm_fs::fold(name) == s && *key != crate::session::LAST).map(|(key, _)| target::start_loc(key)).or_else(|| {
        // The rest of the sidebar: OneDrive, the drives, a phone.
        crate::sidebar::build(&Default::default()).into_iter().find_map(|r| match r {
            crate::sidebar::Row::Item { label, loc, .. } if fm_fs::fold(&label) == s => Some(loc),
            _ => None,
        })
    })
}

// ---- the field on the path bar ----------------------------------------------------------------

/// The field's frame over the path bar; a lookup under way keeps its place beside it.
pub fn field_rect(app: &App) -> Rect {
    let s = crate::paint::bar_slots(app).edit;
    let taken = match waiting(app, app.cur) {
        Some(m) => app.gfx().map_or(0.0, |g| g.measure(&m, crate::gfx::Font::Caption)).min(260.0) + 20.0,
        None => 0.0,
    };
    Rect::new(s.x + 8.0, s.y + 2.0, (s.w - 16.0 - taken).max(80.0), s.h - 4.0)
}

pub fn edit_rect(app: &App) -> Rect {
    let f = field_rect(app);
    // Clear of the capsule's round end in glass.
    let pad = if app.theme.glass.is_some() { 13.0 } else { 9.0 };
    Rect::new(f.x + pad, f.cy() - 9.0, f.w - 2.0 * pad, 18.0)
}

/// Draws the path bar while its text is being edited. False when it is not.
pub fn paint(app: &App, c: &mut Canvas, t: &Theme) -> bool {
    if !crate::win::path_editing(app) {
        return false;
    }
    let f = field_rect(app);
    let r = t.round(6.0, f.h);
    c.round(f, r, crate::win::address_ground(t));
    c.round_stroke(f, r, t.focus, 1.5);
    if let Some(m) = waiting(app, app.cur) {
        let s = crate::paint::bar_slots(app).edit;
        c.text(&m, Rect::new(s.r() - 272.0, s.y, 260.0, s.h), crate::gfx::Font::Caption, t.ink3, crate::gfx::Align::End);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn com() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
    }

    fn place(loc: Loc) -> Found {
        Found::Place(Target::Open { loc, select: None })
    }

    #[test]
    fn reads_typed_text_as_explorer_does() {
        com();
        let d = std::env::temp_dir().join(format!("fm-addr-{}", std::process::id()));
        std::fs::create_dir_all(d.join("cmd")).unwrap();
        std::fs::create_dir_all(d.join("a b")).unwrap();
        for f in ["notepad.exe", "text.txt"] {
            std::fs::write(d.join(f), b"").unwrap();
        }
        let here = Some(d.as_path());
        let folder = |p: PathBuf| place(Loc::Folder(p));

        assert_eq!(resolve("a b", here), folder(d.join("a b")));
        assert_eq!(resolve(&format!("  \"{}\" ", d.join("a b").display()), None), folder(d.join("a b")));
        assert_eq!(resolve("..", here), folder(d.parent().unwrap().to_path_buf()));
        assert_eq!(resolve("%SystemRoot%", None), folder(written(Path::new(&std::env::var("SystemRoot").unwrap()))));
        assert_eq!(resolve("~", None), folder(crate::fsys::known_folder(&windows::Win32::UI::Shell::FOLDERID_Profile).unwrap()));
        assert_eq!(resolve(&format!("file:///{}", d.display().to_string().replace('\\', "/")), None), folder(d.clone()));
        // A folder called like a program wins; a file opens; a program lying here is only shown.
        assert_eq!(resolve("cmd", here), folder(d.join("cmd")));
        assert_eq!(resolve("text.txt", here), Found::File(d.join("text.txt")));
        // A folder here goes before a place of that name.
        std::fs::create_dir_all(d.join("Music")).unwrap();
        assert_eq!(resolve("music", here), place(Loc::Folder(d.join("Music"))), "by its name on the disk");
        assert_eq!(resolve("notepad.exe", here), Found::Place(Target::Open { loc: Loc::Folder(d.clone()), select: Some("notepad.exe".into()) }));
        // Programs from anywhere, with arguments; never the one lying here.
        assert!(matches!(resolve("cmd /k dir", None), Found::Run(c) if c.args == "/k dir" && c.exe.ends_with("cmd.exe")));
        assert!(matches!(resolve("notepad text.txt", here), Found::Run(c) if c.args == "text.txt" && !c.exe.starts_with(&d)));
        assert!(matches!(resolve("powershell", here), Found::Run(_)));
        // Routed to the shell, not to a browser; not looked up here, that could ask a server.
        assert!(is_ftp("FTP://server/a") && !is_ftp("ftp://") && !is_link("ftp://server/a"));
        for u in ["https://example.com/a?b", "www.example.com", "ms-settings:display"] {
            assert_eq!(resolve(u, here), Found::Link(u.into()));
        }
        std::fs::remove_dir_all(&d).unwrap();
        // Nothing relative without a folder, and nothing there.
        assert!(matches!(resolve("nic takového 77", None), Found::Place(Target::Missing(m)) if m == "Cesta „nic takového 77“ neexistuje."));
        assert!(matches!(resolve(r"C:\nic\takového 77", None), Found::Place(Target::Missing(_))));
    }

    #[test]
    fn knows_shell_places_and_names() {
        com();
        assert_eq!(resolve("tento počítač", None), place(Loc::Computer));
        assert_eq!(resolve("Nedávné", None), place(Loc::Recents));
        assert_eq!(resolve("Domů", None), place(Loc::Home));
        assert!(matches!(resolve("koš", None), Found::Place(Target::Open { loc: Loc::Shell { id, .. }, .. }) if crate::shellns::is_recycle_bin(&id)));
        assert!(matches!(resolve("shell:Downloads", None), Found::Place(Target::Open { loc: Loc::Folder(_), .. })));
        assert!(matches!(resolve("::{645FF040-5081-101B-9F08-00AA002F954E}", None), Found::Place(Target::Open { loc: Loc::Shell { .. }, .. })));
        // Control Panel is Explorer's, under the name the shell reads it back by.
        assert!(matches!(resolve("::{26EE0668-A00A-44D7-9371-BEB064C98683}", None), Found::Place(Target::Explorer(a)) if a.contains("26EE0668")));
        let folder = |id| place(Loc::Folder(crate::fsys::known_folder(id).unwrap()));
        use windows::Win32::UI::Shell::*;
        for (names, id) in [(["Hudba", "music"], &FOLDERID_Music), (["obrázky", "Pictures"], &FOLDERID_Pictures), (["Videa", "Videos"], &FOLDERID_Videos), (["Dokumenty", "Documents"], &FOLDERID_Documents), (["Plocha", "Desktop"], &FOLDERID_Desktop), (["Home", "Domovská složka"], &FOLDERID_Profile)] {
            for n in names {
                assert_eq!(resolve(n, None), folder(id), "{n}");
            }
        }
        assert_eq!(resolve("This PC", None), place(Loc::Computer));
        assert!(matches!(resolve("Knihovny", None), Found::Place(Target::Open { loc: Loc::Shell { .. }, .. })));
        for n in ["Ovládací panely", "Control Panel"] {
            assert!(matches!(resolve(n, None), Found::Place(Target::Explorer(_))), "{n}");
        }
        // Any row of the sidebar by its name: the system drive ("Místní disk (C:)").
        let c = crate::fsys::volumes().into_iter().find(|v| v.root == Path::new(r"C:\")).unwrap();
        assert_eq!(resolve(&c.label, None), place(Loc::Folder(c.root)));
        assert!(share(r"\\s\a") && !share(r"\\s") && !share(r"\\s\") && !share(r"C:\a"));
        assert!(is_relative("a b") && is_relative(r"\Windows") && !is_relative("C:") && !is_relative(r"\\s"));
    }

    /// A typed file in the folder already shown is selected there (it used to do nothing), and
    /// the answer to a lookup the user walked away from is dropped.
    #[test]
    fn lands_only_where_it_was_asked() {
        let d = std::env::temp_dir().join(format!("fm-addr2-{}", std::process::id()));
        std::fs::create_dir_all(d.join("sub")).unwrap();
        for f in ["a.exe", "b.exe"] {
            std::fs::write(d.join(f), b"").unwrap();
        }
        let mut app = App::new(Loc::Folder(d.clone()));
        app.offscreen = true;
        app.reload(None);
        enter(&mut app, "b.exe", How::Here);
        assert_eq!(app.tab().focused_name().as_deref(), Some("b.exe"));
        assert!(!app.tab().hist.can_back());
        enter(&mut app, "sub", How::NewTab);
        assert_eq!((app.tabs.len(), app.tab().loc.clone()), (2, Loc::Folder(d.join("sub"))));
        enter(&mut app, "..", How::Here);
        assert_eq!(app.tab().loc, Loc::Folder(d.clone()));
        enter(&mut app, "neni", How::Here);
        assert_eq!(app.status_note.as_ref().unwrap().text, "Cesta „neni“ neexistuje.");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
