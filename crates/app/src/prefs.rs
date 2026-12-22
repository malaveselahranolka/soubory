//! Persistent preferences in `%LOCALAPPDATA%\fm\prefs.txt` (simple key=value lines).
use crate::app::{App, Prefs, View};
use crate::theme::{Clarity, Look, Shade};
use std::path::PathBuf;

/// Fixed at first use: a refreshed environment (win::refresh_env) never moves it mid-run.
pub fn data_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("fm")).clone()
}

/// Appends a line to `%LOCALAPPDATA%\\fm\\fm.log` (kept under 1 MB).
pub fn log(line: &str) {
    use std::io::Write;
    let path = data_dir().join("fm.log");
    let _ = std::fs::create_dir_all(data_dir());
    if std::fs::metadata(&path).map(|m| m.len() > 1 << 20).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let _ = writeln!(f, "{secs} {line}");
    }
}

fn file() -> PathBuf {
    data_dir().join("prefs.txt")
}

/// The file was there but could not be read: nothing is saved in this run, or the user's
/// favourites and searches would be replaced by defaults.
static UNREADABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The preferences file's text; "" when there is none. Edited in ANSI, it still reads.
fn read() -> String {
    for _ in 0..5 {
        match std::fs::read(file()) {
            Ok(b) if b.is_empty() => return String::new(),
            Ok(b) => {
                if let Some(t) = crate::preview::decode_text(&b) {
                    return t;
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return String::new(),
            // A backup or an antivirus has it open: gone in a moment.
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
        }
    }
    if !UNREADABLE.swap(true, std::sync::atomic::Ordering::SeqCst) {
        log("prefs.txt cannot be read; settings are not saved in this run");
    }
    String::new()
}

/// Whether this is a new user's first window. Settings are saved at once, so it is said only once;
/// where they cannot be saved, never.
pub fn first_run(app: &App) -> bool {
    if !matches!(file().try_exists(), Ok(false)) {
        return false;
    }
    save(app);
    file().exists()
}

/// The saved start place (`start=`), read when a window opens without a given one.
pub fn start() -> String {
    read().lines().find_map(|l| l.strip_prefix("start=")).unwrap_or_default().to_string()
}

pub fn load(app: &mut App) {
    let text = read();
    // Notepad and PowerShell write a BOM, which would hide the first key.
    for line in text.trim_start_matches('\u{feff}').lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k {
            "show_hidden" => app.prefs.show_hidden = v == "1",
            "show_protected" => {
                app.prefs.show_protected = v == "1";
                crate::fsys::SHOW_PROTECTED.store(v == "1", std::sync::atomic::Ordering::Relaxed);
            }
            "folders_first" => app.prefs.folders_first = v != "0",
            "show_ext" => app.prefs.show_ext = v != "0",
            "ask_delete" => app.prefs.ask_delete = v == "1",
            "single_click" => app.prefs.single_click = v == "1",
            "open_in_tab" => app.prefs.open_in_tab = v == "1",
            "start" => app.prefs.start = v.to_string(),
            "side_hidden" => app.prefs.side_hidden = v.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect(),
            "look" => app.prefs.style.look = if v == "glass" { Look::Glass } else { Look::Classic },
            "shade" => {
                app.prefs.style.shade = match v {
                    "light" => Shade::Light,
                    "dark" => Shade::Dark,
                    _ => Shade::System,
                }
            }
            "clarity" => {
                app.prefs.style.clarity = match v {
                    "calm" => Clarity::Calm,
                    "clear" => Clarity::Clear,
                    _ => Clarity::Balanced,
                }
            }
            "icon_size" => app.prefs.icon_size = v.parse().unwrap_or(64.0f32).clamp(32.0, 256.0),
            "sidebar_w" => {
                app.sidebar_w = v
                    .parse()
                    .unwrap_or(crate::app::DEFAULT_SIDEBAR)
                    .clamp(crate::layout::SIDEBAR_MIN, crate::layout::SIDEBAR_MAX)
            }
            "sidebar" => app.sidebar_on = v != "0",
            "preview" => app.preview_on = v == "1",
            "view" => {
                let view = match v {
                    "icons" => View::Icons,
                    "columns" => View::Columns,
                    "gallery" => View::Gallery,
                    "tiles" => View::Tiles,
                    _ => View::List,
                };
                for t in &mut app.tabs {
                    t.view = view;
                }
            }
            "group" => {
                let g = crate::groups::GroupKey::from_pref(v);
                for t in &mut app.tabs {
                    t.group = g;
                }
            }
            "window" => {
                let n: Vec<i32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                if let [l, t, r, b, max] = n[..] {
                    if r - l >= 200 && b - t >= 150 {
                        app.prefs.window = Some(([l, t, r, b], max == 1));
                    }
                }
            }
            "search" => {
                let (text, scope) = v.split_once('\t').map_or((v, None), |(t, s)| (t, Some(PathBuf::from(s))));
                let item = (text.to_string(), scope);
                if !item.0.is_empty() && !app.prefs.saved.contains(&item) {
                    app.prefs.saved.push(item);
                }
            }
            "favorite" => {
                let p = PathBuf::from(v);
                if !app.prefs.favorites.contains(&p) {
                    app.prefs.favorites.push(p);
                }
            }
            _ => {}
        }
    }
}

/// Changes the settings: this window and every other one follow at once, then they are saved.
pub fn change(app: &mut App, f: impl FnOnce(&mut Prefs)) {
    let mut new = app.prefs.clone();
    f(&mut new);
    if new == app.prefs {
        return;
    }
    let favorites = new.favorites != app.prefs.favorites;
    adopt(app, new.clone());
    // A picker's changes are its own (save() skips it too).
    if app.pick.is_some() {
        return;
    }
    save(app);
    if favorites {
        crate::jumplist::refresh(new.favorites.clone());
    }
    crate::win::for_each_other_app(app.hwnd, |a| {
        // Its own: the icon size, the window's place, a picker's forced hidden files.
        let forced = a.pick.is_some() && a.prefs.show_hidden;
        let own = Prefs { icon_size: a.prefs.icon_size, window: a.prefs.window, show_hidden: new.show_hidden || forced, ..new.clone() };
        adopt(a, own);
    });
}

/// Puts `new` in force in one window and refreshes what it changes.
fn adopt(app: &mut App, new: Prefs) {
    let old = std::mem::replace(&mut app.prefs, new);
    let p = &app.prefs;
    let sidebar = p.side_hidden != old.side_hidden || p.favorites != old.favorites || p.saved != old.saved;
    crate::fsys::SHOW_PROTECTED.store(p.show_protected, std::sync::atomic::Ordering::Relaxed);
    let list = p.show_hidden != old.show_hidden || p.show_protected != old.show_protected || p.folders_first != old.folders_first;
    if p.style != old.style {
        crate::win::restyle(app);
    }
    if sidebar {
        app.side_rows = crate::sidebar::build(&app.prefs);
        app.relayout();
    }
    if list {
        app.reload(None);
    }
    app.invalidate();
}

/// The window's restored rect and maximized state, as Windows keeps them.
fn placement(app: &App) -> Option<([i32; 4], bool)> {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, SW_SHOWMAXIMIZED, WINDOWPLACEMENT};
    if app.hwnd.is_invalid() {
        return None;
    }
    let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe { GetWindowPlacement(app.hwnd, &mut wp).ok()? };
    let r = wp.rcNormalPosition;
    Some(([r.left, r.top, r.right, r.bottom], wp.showCmd == SW_SHOWMAXIMIZED.0 as u32))
}

/// Puts the window where it was last closed, unless that place is on no monitor any more.
pub fn restore_window(app: &App) -> bool {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect};
    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SetWindowPlacement, WINDOWPLACEMENT};
    let Some(([l, t, r, b], _)) = app.prefs.window else { return false };
    let rc = RECT { left: l, top: t, right: r, bottom: b };
    unsafe {
        if MonitorFromRect(&rc, MONITOR_DEFAULTTONULL).is_invalid() {
            return false;
        }
        let wp = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            showCmd: SW_HIDE.0 as u32,
            rcNormalPosition: rc,
            ..Default::default()
        };
        SetWindowPlacement(app.hwnd, &wp).is_ok()
    }
}

pub fn save(app: &App) {
    // A picker's size, place, forced hidden files and file type are not the user's defaults.
    // Nor is what a test run or a run without the user's file shows.
    if app.pick.is_some() || crate::win::dev_run() || UNREADABLE.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let view = match app.tab().view {
        View::Icons => "icons",
        View::List => "list",
        View::Columns => "columns",
        View::Gallery => "gallery",
        View::Tiles => "tiles",
    };
    let mut s = format!(
        "show_hidden={}\nfolders_first={}\nicon_size={}\nsidebar_w={}\nsidebar={}\npreview={}\nview={view}\ngroup={}\n",
        app.prefs.show_hidden as u8,
        app.prefs.folders_first as u8,
        app.prefs.icon_size,
        app.sidebar_w,
        app.sidebar_on as u8,
        app.preview_on as u8,
        app.tab().group.pref()
    );
    let p = &app.prefs;
    s.push_str(&format!(
        "show_protected={}\nshow_ext={}\nask_delete={}\nsingle_click={}\nopen_in_tab={}\nlook={}\nshade={}\nclarity={}\n",
        p.show_protected as u8,
        p.show_ext as u8,
        p.ask_delete as u8,
        p.single_click as u8,
        p.open_in_tab as u8,
        if p.style.look == Look::Glass { "glass" } else { "classic" },
        match p.style.shade {
            Shade::System => "system",
            Shade::Light => "light",
            Shade::Dark => "dark",
        },
        match p.style.clarity {
            Clarity::Calm => "calm",
            Clarity::Balanced => "balanced",
            Clarity::Clear => "clear",
        },
    ));
    if !p.start.is_empty() {
        s.push_str(&format!("start={}\n", p.start));
    }
    if !p.side_hidden.is_empty() {
        s.push_str(&format!("side_hidden={}\n", p.side_hidden.join(",")));
    }
    if let Some(([l, t, r, b], max)) = placement(app).or(app.prefs.window) {
        s.push_str(&format!("window={l},{t},{r},{b},{}\n", max as u8));
    }
    for f in &app.prefs.favorites {
        s.push_str(&format!("favorite={}\n", f.display()));
    }
    for (text, scope) in &app.prefs.saved {
        match scope {
            Some(f) => s.push_str(&format!("search={text}\t{}\n", f.display())),
            None => s.push_str(&format!("search={text}\n")),
        }
    }
    let path = file();
    let _ = std::fs::create_dir_all(data_dir());
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, s).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}
