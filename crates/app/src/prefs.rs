//! Persistent preferences in `%LOCALAPPDATA%\fm\prefs.txt` (simple key=value lines).
use crate::app::{App, Prefs};
use crate::theme::{Clarity, Look, Shade};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Fixed at first use: a refreshed environment (win::refresh_env) never moves it mid-run.
pub fn data_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("fm")).clone()
}

/// Appends a line to `%LOCALAPPDATA%\\fm\\fm.log` (kept under 1 MB).
pub fn log(line: &str) {
    use std::io::Write;
    // Tests leave the user's log alone.
    let dir = if cfg!(test) { std::env::temp_dir().join("fm-test-log") } else { data_dir() };
    let path = dir.join("fm.log");
    let _ = std::fs::create_dir_all(dir);
    if std::fs::metadata(&path).map(|m| m.len() > 1 << 20).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        // In one write: lines of two threads never mix.
        let _ = f.write_all(format!("{secs} {line}\n").as_bytes());
    }
}

/// Files of fm's own on their way to the disk, with their newest text.
static WAITS: Mutex<BTreeMap<PathBuf, String>> = Mutex::new(BTreeMap::new());

/// Saves a small file of fm's own, aside and then swapped in, off the UI thread (`bg::save`). What cannot
/// be written now is tried again with the next one.
pub fn write(file: &Path, text: String) {
    WAITS.lock().unwrap().insert(file.to_path_buf(), text);
    crate::bg::save(|| {
        let all = WAITS.lock().unwrap().clone();
        for (file, text) in all {
            let _ = std::fs::create_dir_all(file.parent().unwrap_or(Path::new("")));
            let tmp = file.with_extension("tmp");
            if std::fs::write(&tmp, &text).is_ok() && std::fs::rename(&tmp, &file).is_ok() {
                let mut waits = WAITS.lock().unwrap();
                if waits.get(&file) == Some(&text) {
                    waits.remove(&file);
                }
            }
        }
    });
}

/// The text of a file that [`write`] has not saved yet: whoever reads the file takes this instead.
pub fn waiting(file: &Path) -> Option<String> {
    WAITS.lock().unwrap().get(file).cloned()
}

fn file() -> PathBuf {
    data_dir().join("prefs.txt")
}

/// The file was there but could not be read: nothing is saved in this run, or the user's
/// favourites and searches would be replaced by defaults.
static UNREADABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The preferences file's text; "" when there is none. Edited in ANSI, it still reads.
fn read() -> String {
    if let Some(t) = waiting(&file()) {
        return t;
    }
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

/// Whether the user's settings are what a window has.
pub fn known() -> bool {
    !UNREADABLE.load(std::sync::atomic::Ordering::SeqCst)
}

/// Whether this is a new user's first window. Settings are saved at once, so it is said only once;
/// where they cannot be saved, never.
pub fn first_run(app: &App) -> bool {
    if !matches!(file().try_exists(), Ok(false)) {
        return false;
    }
    save(app);
    crate::bg::saved(crate::bg::LONG);
    file().exists()
}

/// The saved start place (`start=`), read when a window opens without a given one.
pub fn start() -> String {
    read().lines().find_map(|l| l.strip_prefix("start=")).unwrap_or_default().to_string()
}

pub fn load(app: &mut App) {
    parse(app, &read());
    crate::fsys::SHOW_PROTECTED.store(app.prefs.show_protected, std::sync::atomic::Ordering::Relaxed);
    crate::player::set_loudness(app.prefs.volume, app.prefs.muted);
}

pub fn parse(app: &mut App, text: &str) {
    // Notepad and PowerShell write a BOM, which would hide the first key.
    for line in text.trim_start_matches('\u{feff}').lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k {
            "show_hidden" => app.prefs.show_hidden = v == "1",
            "show_protected" => app.prefs.show_protected = v == "1",
            "folders_first" => app.prefs.folders_first = v != "0",
            "show_ext" => app.prefs.show_ext = v != "0",
            "ask_delete" => app.prefs.ask_delete = v == "1",
            "single_click" => app.prefs.single_click = v == "1",
            "rows" => app.prefs.rows = v.parse().ok().filter(|k| *k < 3).unwrap_or(1),
            "open_in_tab" => app.prefs.open_in_tab = v == "1",
            "up_btn" => app.prefs.up_btn = v == "1",
            "split" => app.prefs.split = v.parse().ok().filter(|s: &f32| (0.0..=1.0).contains(s)).unwrap_or(0.5),
            "search_here" => app.prefs.search_here = v == "1",
            "volume" => app.prefs.volume = v.parse().ok().filter(|v: &f32| (0.0..=100.0).contains(v)).unwrap_or(100.0),
            "muted" => app.prefs.muted = v == "1",
            "boxes" => app.prefs.boxes = v == "1",
            "side_follow" => app.prefs.side_follow = v == "1",
            "path_title" => app.prefs.path_title = v == "1",
            "icons_only" => app.prefs.icons_only = v == "1",
            "ntfs_colors" => app.prefs.ntfs_colors = v == "1",
            "start" => app.prefs.start = v.to_string(),
            "side_hidden" => app.prefs.side_hidden = v.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect(),
            "side_tree" => app.prefs.side_tree = v == "1",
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
            "sidebar_w" => {
                app.sidebar_w = v
                    .parse()
                    .unwrap_or(crate::app::DEFAULT_SIDEBAR)
                    .clamp(crate::layout::SIDEBAR_MIN, crate::layout::SIDEBAR_MAX)
            }
            "sidebar" => app.side_pref = v != "0",
            "preview" => app.preview_on = v == "1",
            "view" | "group" | "icon_size" => crate::viewstore::legacy(k, v),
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
                let p = crate::fsys::named(std::path::Path::new(v));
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
        crate::quickaccess::refresh(new.favorites.clone());
    }
    crate::win::for_each_other_app(app.hwnd, |a| {
        // Its own: the window's place, a picker's forced hidden files.
        let forced = a.pick.is_some() && a.prefs.show_hidden;
        let own = Prefs { window: a.prefs.window, show_hidden: new.show_hidden || forced, ..new.clone() };
        adopt(a, own);
    });
}

/// Folders are somewhere else now (follow.rs): the user's places and saved searches lead there. `app`: the
/// window that asked. Without a window they are changed in the file.
pub fn follow(app: Option<&mut App>, ways: &crate::follow::Ways) {
    let lead = |p: &mut Prefs| {
        let mut seen = std::collections::HashSet::new();
        let moves: Vec<_> = p.favorites.iter_mut().filter_map(|f| ways.to(f).map(|(to, merged)| (std::mem::replace(f, to.clone()), to, merged))).collect();
        crate::quickaccess::moved(moves);
        p.favorites.retain(|f| seen.insert(crate::shell::ops::key(f)));
        p.saved.iter_mut().filter_map(|s| s.1.as_mut()).for_each(|f| *f = ways.path(f).unwrap_or(std::mem::take(f)));
    };
    let mut its = app.filter(|a| a.pick.is_none());
    let open = || crate::win::windows().into_iter().filter_map(crate::win::app_at).find(|a| a.pick.is_none());
    if let Some(app) = its.take().or_else(open) {
        change(app, lead);
    } else if !cfg!(test) && !crate::win::dev_run() {
        let mut app = App::new(crate::app::Loc::Computer);
        load(&mut app);
        change(&mut app, lead);
    }
}

/// Puts `new` in force in one window and refreshes what it changes.
fn adopt(app: &mut App, new: Prefs) {
    let old = std::mem::replace(&mut app.prefs, new);
    let p = &app.prefs;
    let sidebar = p.side_hidden != old.side_hidden || p.side_tree != old.side_tree || p.side_follow != old.side_follow || p.favorites != old.favorites || p.saved != old.saved || p.start != old.start;
    let rows = p.rows != old.rows;
    let title = p.path_title != old.path_title;
    let bar = p.up_btn != old.up_btn || p.split != old.split;
    crate::fsys::SHOW_PROTECTED.store(p.show_protected, std::sync::atomic::Ordering::Relaxed);
    let list = p.show_hidden != old.show_hidden || p.show_protected != old.show_protected || p.folders_first != old.folders_first;
    if p.style != old.style {
        crate::win::restyle(app);
    }
    if sidebar {
        crate::sidebar::rebuild(app);
        app.relayout();
    }
    if bar {
        app.relayout();
    }
    if title {
        crate::win::set_title(app);
    }
    if rows {
        // The same rows stay on the screen.
        app.relayout();
        for t in app.tabs.iter_mut().filter(|t| matches!(t.view, crate::app::View::List | crate::app::View::Columns)) {
            t.scroll *= crate::layout::ROWS[app.prefs.rows as usize] / crate::layout::ROWS[old.rows as usize];
        }
        crate::panes::each_shown(app, |app| app.clamp_scroll());
    }
    if list {
        crate::panes::each_shown(app, |app| {
            app.reload(None);
            crate::views::refresh_columns(app);
        });
        crate::tree::refresh(app);
    }
    app.invalidate();
}

/// The window's restored rect and maximized state, as Windows keeps them.
pub fn placement(app: &App) -> Option<([i32; 4], bool)> {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, SW_SHOWMAXIMIZED, WINDOWPLACEMENT};
    if app.hwnd.is_invalid() {
        return None;
    }
    if app.full.is_some() {
        return crate::win::full_placement(app);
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
    crate::viewstore::flush(app.hwnd);
    // A picker's size, place, forced hidden files and file type are not the user's defaults.
    // Nor is what a test (also a unit test, which has no window) or a run without the user's file shows.
    if app.pick.is_some() || app.offscreen || crate::win::dev_run() || !known() {
        return;
    }
    write(&file(), text(app));
}

fn text(app: &App) -> String {
    let mut s = format!(
        "show_hidden={}\nfolders_first={}\nsidebar_w={}\nsidebar={}\npreview={}\n{}",
        app.prefs.show_hidden as u8,
        app.prefs.folders_first as u8,
        app.sidebar_w,
        app.side_pref as u8,
        app.preview_on as u8,
        crate::viewstore::legacy_lines()
    );
    let p = &app.prefs;
    s.push_str(&format!(
        "show_protected={}\nshow_ext={}\nask_delete={}\nsingle_click={}\nrows={}\nopen_in_tab={}\nsearch_here={}\nup_btn={}\nside_tree={}\nlook={}\nshade={}\nclarity={}\n",
        p.show_protected as u8,
        p.show_ext as u8,
        p.ask_delete as u8,
        p.single_click as u8,
        p.rows,
        p.open_in_tab as u8,
        p.search_here as u8,
        p.up_btn as u8,
        p.side_tree as u8,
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
    if p.split != 0.5 {
        s.push_str(&format!("split={}\n", p.split));
    }
    if p.volume != 100.0 || p.muted {
        s.push_str(&format!("volume={}\nmuted={}\n", p.volume, p.muted as u8));
    }
    for (key, on) in [("boxes", p.boxes), ("side_follow", p.side_follow), ("path_title", p.path_title), ("icons_only", p.icons_only), ("ntfs_colors", p.ntfs_colors)] {
        if on {
            s.push_str(&format!("{key}=1\n"));
        }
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
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Loc;

    #[test]
    fn what_is_saved_is_loaded() {
        // No field may be left out here, nor in the file.
        let prefs = Prefs {
            show_hidden: true,
            show_protected: true,
            folders_first: false,
            show_ext: false,
            ask_delete: true,
            single_click: true,
            rows: 2,
            open_in_tab: true,
            search_here: true,
            up_btn: true,
            split: 0.375,
            start: "overview".into(),
            side_hidden: vec!["tags".into(), "bin".into()],
            side_tree: true,
            favorites: vec![r"C:\a b".into(), r"\\srv\share".into()],
            saved: vec![("druh:pdf".into(), None), ("léto = 1".into(), Some(r"D:\x".into()))],
            style: crate::theme::Style { look: Look::Glass, shade: Shade::Dark, clarity: Clarity::Clear },
            window: Some(([-5, 6, 700, 800], true)),
            volume: 35.0,
            muted: true,
            boxes: true,
            side_follow: true,
            path_title: true,
            icons_only: true,
            ntfs_colors: true,
        };
        let mut a = App::new(Loc::Computer);
        a.prefs = prefs.clone();
        (a.sidebar_w, a.side_pref, a.preview_on) = (222.0, false, true);
        let mut b = App::new(Loc::Computer);
        parse(&mut b, &text(&a));
        assert!(b.prefs == prefs);
        // One kept by an older fm: things are dropped and made in it by this path.
        parse(&mut b, "favorite=C:\\x\\D.\n");
        assert_eq!(b.prefs.favorites.pop(), Some(PathBuf::from(r"\\?\C:\x\D.")));
        assert_eq!((b.sidebar_w, b.side_pref, b.preview_on), (222.0, false, true));
        // One switch at a time: two that swapped their places in the file would pass above.
        let switches: [fn(&mut Prefs) -> &mut bool; 16] = [
            |p| &mut p.show_hidden, |p| &mut p.show_protected, |p| &mut p.folders_first, |p| &mut p.show_ext,
            |p| &mut p.ask_delete, |p| &mut p.single_click, |p| &mut p.open_in_tab, |p| &mut p.search_here,
            |p| &mut p.up_btn, |p| &mut p.side_tree, |p| &mut p.muted, |p| &mut p.boxes, |p| &mut p.side_follow, |p| &mut p.path_title, |p| &mut p.icons_only, |p| &mut p.ntfs_colors,
        ];
        for f in switches {
            a.prefs = Prefs::default();
            let on = f(&mut a.prefs);
            *on = !*on;
            b.prefs = Prefs::default();
            parse(&mut b, &text(&a));
            assert!(a.prefs == b.prefs);
        }
    }
}
