//! What a command line asks fm to open. fm stands in for Explorer (folder verbs, Win+E, apps
//! that start `explorer.exe /select,…` through the dialogkit watcher), so it reads Explorer's
//! syntax: a path, `/select,<item>`, `/root,<place>`, `::{CLSID}`, `shell:Name`, `file:///`.
use crate::app::Loc;
use crate::fsys::wide;
use crate::shellns::ShellId;
use std::path::{Path, PathBuf};
use windows::Win32::UI::Shell::{Common::ITEMIDLIST, *};
use windows::core::PCWSTR;

#[derive(Debug, PartialEq)]
pub enum Target {
    /// A window on `loc`, with the child named `select` selected.
    Open { loc: Loc, select: Option<String> },
    /// A place only Explorer shows (Control Panel, a library): Explorer gets these arguments.
    Explorer(String),
    /// Whoever knows what this is (a server, a sleeping disk) has not answered yet: a window opens
    /// first and its address field looks on.
    Later(String),
    /// Nothing there: what to tell the user.
    Missing(String),
}

/// The arguments after the program name exactly as Windows passed them. std's argv rules read
/// `\"` as an escaped quote, so the shell's `"C:\"` for a drive would come out as `C:"`.
pub fn raw_tail() -> String {
    let line = unsafe { windows::Win32::System::Environment::GetCommandLineW().to_string() }.unwrap_or_default();
    let rest = match line.strip_prefix('"') {
        Some(r) => r.split_once('"').map_or("", |(_, t)| t),
        None => line.split_once([' ', '\t']).map_or("", |(_, t)| t),
    };
    rest.trim_start().to_string()
}

/// Explorer's splitting: whitespace separates and quotes group (no escapes); after a switch an
/// unquoted comma separates too (`/select,"C:\a b.txt"`, `/e,/root,C:\x`).
fn tokens(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted, mut started) = (Vec::new(), String::new(), false, false);
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            ' ' | '\t' if !quoted => {
                if started {
                    out.push(std::mem::take(&mut cur));
                }
                started = false;
            }
            ',' if !quoted && cur.starts_with('/') => {
                out.push(std::mem::take(&mut cur));
                started = false;
            }
            _ => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(cur);
    }
    out
}

/// Reads a command line tail. `cwd` resolves relative paths (a handed-over line carries the
/// sender's). fm's own `--flags` before the target are skipped, and one after it ends it.
pub fn parse(raw: &str, cwd: &Path) -> Target {
    match item(raw) {
        Ok((item, select)) => resolve(&item, cwd, select, raw),
        Err(t) => t,
    }
}

/// [`parse`] that does not wait for a disk or server that is slow to answer: the folder opens as
/// it was named, and its listing (which has its own guard) shows "Načítání…" and then an error.
/// What only the shell can look up is [`Target::Later`].
pub fn parse_soon(raw: &str, cwd: &Path) -> Target {
    let Some((s, select)) = item(raw).ok().filter(|i| !i.0.trim().is_empty()) else { return parse(raw, cwd) };
    let x = crate::win::expand_env(&s);
    let path = if x.get(..5).is_some_and(|h| h.eq_ignore_ascii_case("file:")) { from_url(&x) } else { Some(PathBuf::from(&x)) }.filter(|p| p.is_absolute());
    // The shell's own places wait for no server, only for the shell to start.
    let limit = if path.is_some() || is_server(&x) { 400 } else { 2000 };
    let late = match path {
        // An archive is not a folder to list: it shows in its own.
        Some(p) => open_path(p.components().collect(), select || crate::open::archive_type(&p)),
        None => Target::Later(s),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let (raw, cwd) = (raw.to_string(), cwd.to_path_buf());
    std::thread::spawn(move || unsafe {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let _ = tx.send(parse(&raw, &cwd));
        if com {
            CoUninitialize();
        }
    });
    rx.recv_timeout(std::time::Duration::from_millis(limit)).unwrap_or(late)
}

/// The place a command line names and whether it is to be selected in its folder; Err: Explorer's.
fn item(raw: &str) -> Result<(String, bool), Target> {
    let mut it = tokens(raw).into_iter().skip_while(|t| t.starts_with("--")).take_while(|t| !t.starts_with("--"));
    let (mut select, mut plain) = (None, Vec::new());
    while let Some(t) = it.next() {
        match t.to_ascii_lowercase().as_str() {
            "/select" => select = it.next(),
            "/root" => plain = it.next().into_iter().collect(),
            "/e" | "/n" | "/separate" | "/" | "" => {}
            s if s.starts_with('/') => return Err(Target::Explorer(raw.to_string())),
            _ => plain.push(t.trim_start_matches(',').to_string()),
        }
    }
    Ok(match select {
        Some(item) => (item, true),
        None => (plain.join(" "), false),
    })
}

/// Where a window opens when nothing says where: the user's choice (Nastavení → Obecné), else home.
fn default_loc() -> Loc {
    start_loc(&crate::prefs::start())
}

/// The start places offered by name; any other `start` is a folder's path.
/// "home" (and nothing) means the user's own folder, from before there was „Domů“: that is "overview".
pub const STARTS: [(&str, &str); 8] = [
    ("home", "Domovská složka"),
    ("overview", "Domů (složky, jednotky a nedávné)"),
    ("computer", "Tento počítač"),
    ("recents", "Nedávné"),
    ("desktop", "Plocha"),
    ("documents", "Dokumenty"),
    ("downloads", "Stažené soubory"),
    (crate::session::LAST, "Poslední otevřené karty"),
];

pub fn start_loc(start: &str) -> Loc {
    // Not checked here: a folder on a drive that is away shows its error, not a frozen start.
    let known = |id| crate::fsys::known_place(id).map(Loc::Folder);
    let home = || known(&FOLDERID_Profile).unwrap_or(Loc::Computer);
    match start {
        "overview" => Loc::Home,
        "computer" => Loc::Computer,
        "recents" => Loc::Recents,
        "desktop" => known(&FOLDERID_Desktop).unwrap_or_else(home),
        "documents" => known(&FOLDERID_Documents).unwrap_or_else(home),
        "downloads" => known(&FOLDERID_Downloads).unwrap_or_else(home),
        // The last tabs are open already (session.rs): one more window starts at home.
        "" | "home" | crate::session::LAST => home(),
        p => Loc::Folder(PathBuf::from(p)),
    }
}

/// `s` as a place to open; `select`: open its parent with it selected (`/select,`).
fn resolve(s: &str, cwd: &Path, select: bool, raw: &str) -> Target {
    let (whole, s) = (s.trim_start(), s.trim());
    if s.is_empty() {
        return Target::Open { loc: default_loc(), select: None };
    }
    // The name as given first: a folder can really be called `%APPDATA%`, or end in a space.
    let spaced = whole.ends_with(' ').then(|| existing(whole, cwd)).flatten();
    if let Some(p) = spaced.or_else(|| existing(s, cwd)) {
        return found(p, select);
    }
    let x = crate::win::expand_env(s);
    if x != s {
        if let Some(p) = existing(&x, cwd) {
            return found(p, select);
        }
    }
    let t = shell_place(&x, select, raw);
    // A /select item gone since the caller saw it (a download renamed when it finished): its
    // folder still opens.
    if select && matches!(t, Target::Missing(_)) {
        let dir = Path::new(&x).parent().filter(|p| !p.as_os_str().is_empty()).and_then(|p| existing(&p.to_string_lossy(), cwd));
        if let Some(dir) = dir.filter(|p| p.is_dir()) {
            return Target::Open { loc: Loc::Folder(dir), select: None };
        }
    }
    t
}

/// Something on a disk: a folder opens, a file shows selected in its own.
fn found(p: PathBuf, select: bool) -> Target {
    let file = p.is_file();
    // An archive is a folder too: this is how Explorer opens one from the desktop or a browser.
    if file && !select && crate::open::archive_type(&p) && let Some(loc) = crate::open::as_folder(&p) {
        return Target::Open { loc, select: None };
    }
    open_path(p, select || file)
}

/// `s` as an existing file-system path (relative to `cwd`, a `file:` URL, a bare drive), by its real
/// name: whatever goes by path (tags, the shelf, what an operation reports) knows no short ones.
pub fn existing(s: &str, cwd: &Path) -> Option<PathBuf> {
    // `\\server` alone: std sees no prefix and would put it on the cwd's drive (the shell's).
    let b = s.as_bytes();
    if b.len() > 2 && matches!(b[0], b'\\' | b'/') && matches!(b[1], b'\\' | b'/') && !matches!(Path::new(s).components().next(), Some(std::path::Component::Prefix(_))) {
        return None;
    }
    let p = if s.get(..5).is_some_and(|h| h.eq_ignore_ascii_case("file:")) {
        from_url(s)?
    } else if s.len() == 2 && s.ends_with(':') {
        // A bare drive is its root (not the current folder on that drive).
        PathBuf::from(format!("{s}\\"))
    } else {
        cwd.join(s)
    };
    // A name that Windows reads as another one: `absolute` would lead to its twin.
    if let Some(p) = to_odd(&p).filter(|p| p.is_dir() || p.is_file()) {
        return Some(crate::shell::long_form(&p));
    }
    // `..` resolved; `C:/x\` and `C:\x\` are the folder `C:\x`; a root keeps its backslash.
    let p: PathBuf = std::path::absolute(&p).unwrap_or(p).components().collect();
    (p.is_dir() || p.is_file()).then(|| crate::fsys::named(&crate::shell::long_form(&p)))
}

/// `p` word for word, when it is an odd one ([`crate::fsys::odd`]). (`..` is resolved by the join.)
fn to_odd(p: &Path) -> Option<PathBuf> {
    let p: PathBuf = p.components().collect();
    let root = p.ancestors().last().filter(|_| p.is_absolute())?;
    Some(crate::fsys::exact(root).join(p.strip_prefix(root).ok()?)).filter(|p| crate::fsys::odd(p))
}

/// A file-system item: the folder itself, or its parent with it selected.
pub fn open_path(p: PathBuf, select: bool) -> Target {
    match (select, crate::fsys::parent(&p), p.file_name()) {
        (true, Some(parent), Some(name)) => Target::Open {
            loc: Loc::Folder(parent),
            select: Some(name.to_string_lossy().into_owned()),
        },
        // A drive root to select: Explorer shows it in This PC.
        (true, _, _) => Target::Open { loc: Loc::Computer, select: None },
        (false, ..) => Target::Open { loc: Loc::Folder(p), select: None },
    }
}

fn from_url(s: &str) -> Option<PathBuf> {
    let w = wide(s);
    let mut buf = vec![0u16; 2048];
    let mut n = buf.len() as u32;
    unsafe { PathCreateFromUrlW(PCWSTR(w.as_ptr()), windows::core::PWSTR(buf.as_mut_ptr()), &mut n, 0).ok()? };
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..n as usize])))
}

/// `::{CLSID}`, `shell:Name`, `\\server`: what the shell's own parser finds there. `raw`: what
/// Explorer gets for a place only it shows ("": the name the shell reads the place back by).
pub fn shell_place(s: &str, select: bool, raw: &str) -> Target {
    let Some(id) = parse_name(s) else {
        return Target::Missing(format!("Umístění „{s}“ neexistuje."));
    };
    if let Some(p) = fs_path(&id) {
        return found(p, select);
    }
    let named = crate::shellns::parsing_name(&id).filter(|_| raw.is_empty()).map(|n| format!("\"{n}\""));
    let raw = named.as_deref().unwrap_or(raw);
    if select {
        return Target::Explorer(raw.to_string());
    }
    if ShellId::known(&FOLDERID_ComputerFolder).as_ref() == Some(&id) {
        return Target::Open { loc: Loc::Computer, select: None };
    }
    // The Recycle Bin, Network, Libraries, phones: fm browses these itself. Settings pages in the
    // guise of folders stay with Windows.
    let is_settings = [&FOLDERID_ControlPanelFolder, &FOLDERID_PrintersFolder, &FOLDERID_ConnectionsFolder]
        .into_iter()
        .filter_map(ShellId::known)
        .chain(["::{21EC2020-3AEA-1069-A2DD-08002B30309D}", "::{26EE0668-A00A-44D7-9371-BEB064C98683}"].into_iter().filter_map(ShellId::parse))
        .any(|s| s == id || unsafe { ILIsParent(s.as_ptr(), id.as_ptr(), false).as_bool() });
    if !is_settings && crate::shellns::is_folder(&id) {
        return Target::Open { loc: Loc::Shell { name: id.name(), id }, select: None };
    }
    Target::Explorer(raw.to_string())
}

fn parse_name(s: &str) -> Option<ShellId> {
    // Debug builds: FM_FAKE_SERVER=5000, every server is off and says so after so many ms.
    if cfg!(debug_assertions)
        && is_server(s)
        && let Some(ms) = std::env::var("FM_FAKE_SERVER").ok().and_then(|v| v.parse().ok())
    {
        std::thread::sleep(std::time::Duration::from_millis(ms));
        return None;
    }
    let w = wide(s);
    let mut p: *mut ITEMIDLIST = std::ptr::null_mut();
    unsafe {
        SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut p, 0, None).ok()?;
        if p.is_null() {
            return None;
        }
        let id = ShellId::from_raw(p);
        ILFree(Some(p));
        Some(id)
    }
}

/// `\\server`: a name only a server on the network can answer for.
fn is_server(s: &str) -> bool {
    s.starts_with(r"\\")
}

fn fs_path(id: &ShellId) -> Option<PathBuf> {
    crate::shellns::fs_path(id).filter(|p| p.is_dir() || p.is_file())
}

/// Explorer's arguments for what `loc` shows (fm's "Otevřít v Průzkumníkovi").
pub fn explorer_args(loc: &Loc, focused: Option<&Path>) -> String {
    let quote = |p: &Path| format!("\"{}\"", p.display());
    match loc {
        Loc::Folder(p) | Loc::Usage { dir: p, .. } | Loc::Duplicates(p) => quote(p),
        Loc::Search { scope: Some(p), .. } => quote(p),
        Loc::Computer => "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".into(),
        Loc::Shell { id, .. } => crate::shellns::parsing_name(id).map(|n| format!("\"{n}\"")).unwrap_or_default(),
        // Recents, tags, the shelf, a search everywhere: the focused item in its folder.
        _ => focused.map(|p| format!("/select,{}", quote(p))).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(p: &str, select: Option<&str>) -> Target {
        Target::Open { loc: Loc::Folder(PathBuf::from(p)), select: select.map(Into::into) }
    }

    #[test]
    fn tokenizes_like_explorer() {
        assert_eq!(tokens(r#""C:\""#), [r"C:\"]);
        assert_eq!(tokens(r#"/select,"C:\a b\c,d.txt""#), ["/select", r"C:\a b\c,d.txt"]);
        assert_eq!(tokens(r"/e,/root,C:\x"), ["/e", "/root", r"C:\x"]);
        assert_eq!(tokens(r#"/select "C:\x y""#), ["/select", r"C:\x y"]);
        assert_eq!(tokens(r#""" a"#), ["", "a"]);
        assert_eq!(tokens(r"C:\a,b  --dev-x 1"), [r"C:\a,b", "--dev-x", "1"]);
    }

    #[test]
    fn parses_paths_and_switches() {
        let d = std::env::temp_dir().join(format!("fm-target-{}", std::process::id()));
        let sub = d.join("a b");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("f,1.txt"), b"x").unwrap();
        let (ds, ss) = (d.to_string_lossy().into_owned(), sub.to_string_lossy().into_owned());
        let cwd = Path::new(r"C:\");

        // A drive the way the shell's "%1" passes it: `"C:\"` must stay the root.
        assert_eq!(parse(r#""C:\""#, cwd), open(r"C:\", None));
        assert_eq!(parse("C:", Path::new(r"C:\Windows")), open(r"C:\", None));
        assert_eq!(parse(&format!(r#""{ss}\""#), cwd), open(&ss, None));
        assert_eq!(parse(&format!(r#""{ss}""#), cwd), open(&ss, None));
        // A file opens its folder with it selected; /select does that for a folder too.
        assert_eq!(parse(&format!(r#""{ss}\f,1.txt""#), cwd), open(&ss, Some("f,1.txt")));
        assert_eq!(parse(&format!(r#"/select,"{ss}\f,1.txt""#), cwd), open(&ss, Some("f,1.txt")));
        assert_eq!(parse(&format!(r#"/e, /select "{ss}""#), cwd), open(&ds, Some("a b")));
        assert_eq!(parse(&format!(r#"/root,"{ss}""#), cwd), open(&ss, None));
        // Unquoted with a space, relative to the sender's folder, forward slashes.
        assert_eq!(parse(&format!("{ds}\\a b"), cwd), open(&ss, None));
        assert_eq!(parse(r#""a b""#, &d), open(&ss, None));
        assert_eq!(parse(&ss.replace('\\', "/"), cwd), open(&ss, None));
        // fm's own flags around the target (tests, --background).
        assert_eq!(parse(&format!(r#""{ss}" --new-instance --dev-view list"#), cwd), open(&ss, None));
        assert_eq!(parse(&format!(r#"--background "{ss}""#), cwd), open(&ss, None));
        // file:/// URLs.
        let url = format!("file:///{}", ss.replace('\\', "/").replace(' ', "%20"));
        assert_eq!(parse(&url, cwd), open(&ss, None));
        // A /select item that is gone: its folder.
        assert_eq!(parse(&format!(r#"/select,"{ss}\gone.txt""#), cwd), open(&ss, None));
        // Nothing there.
        assert!(matches!(parse(&format!(r#""{ds}\nic""#), cwd), Target::Missing(_)));
        // `..`, and names that only look like variables.
        assert_eq!(parse("..", &sub), open(&ds, None));
        let pct = d.join("%OS%");
        std::fs::create_dir_all(&pct).unwrap();
        assert_eq!(parse(&format!(r#""{}""#, pct.display()), cwd), open(&pct.to_string_lossy(), None));
        // A server alone is never a folder on the current drive.
        assert_eq!(existing(r"\\Windows", cwd), None);
        assert_eq!(existing(r"//Windows", cwd), None);
        // Unknown switches go to Explorer as they are.
        assert_eq!(parse("/idlist,:1:2", cwd), Target::Explorer("/idlist,:1:2".into()));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// `FM_FAKE_SERVER`: no server is asked, it only takes as long.
    #[test]
    fn a_silent_server_does_not_hold_the_window() {
        unsafe { std::env::set_var("FM_FAKE_SERVER", "5000") };
        let t = std::time::Instant::now();
        assert_eq!(parse_soon(r"\\nikde", Path::new(r"C:\")), Target::Later(r"\\nikde".into()));
        assert!(t.elapsed() < std::time::Duration::from_secs(3), "{:?}", t.elapsed());
        assert_eq!(parse_soon(r"C:\", Path::new(r"C:\")), open(r"C:\", None));
    }

    #[test]
    fn an_archive_opens_and_is_selected_only_when_asked() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        let d = std::env::temp_dir().join(format!("fm-target-zip-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        // An empty archive: the end record alone.
        std::fs::write(d.join("a.zip"), [&b"PK\x05\x06"[..], &[0; 18]].concat()).unwrap();
        let zip = d.join("a.zip").display().to_string();
        let t = parse(&format!("\"{zip}\""), Path::new(r"C:\"));
        assert!(matches!(&t, Target::Open { loc: Loc::Shell { name, .. }, select: None } if name == "a.zip"), "{t:?}");
        assert_eq!(parse(&format!("/select,\"{zip}\""), Path::new(r"C:\")), open(&d.to_string_lossy(), Some("a.zip")));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn parses_shell_places() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        let cwd = Path::new(r"C:\");
        assert_eq!(parse("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", cwd), Target::Open { loc: Loc::Computer, select: None });
        assert_eq!(parse("shell:MyComputerFolder", cwd), Target::Open { loc: Loc::Computer, select: None });
        let bin = parse("::{645FF040-5081-101B-9F08-00AA002F954E}", cwd);
        assert!(matches!(&bin, Target::Open { loc: Loc::Shell { id, .. }, .. } if crate::shellns::is_recycle_bin(id)), "{bin:?}");
        let net = parse("shell:NetworkPlacesFolder", cwd);
        assert!(matches!(&net, Target::Open { loc: Loc::Shell { id, .. }, .. } if crate::shellns::is_network(id)), "{net:?}");
        let windows = crate::fsys::known_folder(&FOLDERID_Windows).unwrap();
        let w = parse("shell:Windows", cwd);
        assert!(matches!(&w, Target::Open { loc: Loc::Folder(p), select: None } if p.to_string_lossy().eq_ignore_ascii_case(&windows.to_string_lossy())), "{w:?}");
        let lib = parse("shell:Libraries", cwd);
        assert!(matches!(&lib, Target::Open { loc: Loc::Shell { .. }, .. }), "{lib:?}");
        // Control Panel stays Explorer's.
        let cp = "::{26EE0668-A00A-44D7-9371-BEB064C98683}";
        assert_eq!(parse(cp, cwd), Target::Explorer(cp.into()));
        assert!(matches!(parse("shell:NoSuchPlace", cwd), Target::Missing(_)));
        assert!(matches!(parse("/select,shell:NoSuchPlace", cwd), Target::Missing(_)));
    }
}
