//! The slim bar above a place's list with what can be done there as a whole: emptying the Bin,
//! unpacking the open archive, getting into a folder that did not open. It takes the slot of the
//! search scope bar; its buttons are `Hit::Scope`.
use crate::app::{App, Hit, Loc};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::theme::{Mode, Theme};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::*;
use windows::Win32::NetworkManagement::WNet::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, PWSTR, w};

/// FVE_E_LOCKED_VOLUME: BitLocker keeps the drive locked.
pub const LOCKED: i32 = 0x8031_0000u32 as i32;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Restore,
    EmptyBin,
    Unpack,
    Admin,
    SignIn,
    Unlock,
}

thread_local! {
    /// Why folders did not open (their last error), and whether the user was asked to sign in.
    static FAILED: RefCell<Vec<(PathBuf, i32, bool)>> = const { RefCell::new(Vec::new()) };
}

/// The error the shown folder did not open with.
fn error(app: &App) -> Option<(PathBuf, i32)> {
    let t = app.tab();
    let p = t.loc.folder().filter(|_| t.error.is_some())?;
    FAILED.with(|f| f.borrow().iter().find(|x| x.0 == p).map(|x| (x.0.clone(), x.1)))
}

fn acts(app: &App) -> Vec<(Act, &'static str)> {
    if let Some((p, code)) = error(app) {
        if gone(&p) {
            return vec![(Act::SignIn, "Připojit znovu")];
        }
        return match code {
            LOCKED => vec![(Act::Unlock, "Odemknout jednotku…")],
            5 | 86 | 1219 | 1326 | 1327 | 1331 if crate::fsys::is_remote(&p) => vec![(Act::SignIn, "Přihlásit se…")],
            5 if app.pick.is_none() && !crate::win::is_elevated() => vec![(Act::Admin, "Otevřít jako správce")],
            _ => Vec::new(),
        };
    }
    match &app.tab().loc {
        Loc::Shell { id, .. } if app.pick.is_none() && crate::shellns::is_recycle_bin(id) => {
            vec![(Act::Restore, if app.tab().sel.count() > 0 { "Obnovit vybrané" } else { "Obnovit vše" }), (Act::EmptyBin, "Vysypat koš")]
        }
        Loc::Shell { id, .. } if app.pick.is_none() && app.tab().error.is_none() && crate::shellns::archive_of(id).is_some() => vec![(Act::Unpack, "Rozbalit vše")],
        _ => Vec::new(),
    }
}

/// Under a folder that did not open: what the button above does about it.
pub fn hint(app: &App) -> Option<String> {
    let (_, label) = *acts(app).first()?;
    error(app).map(|_| format!("Zkuste tlačítko „{label}“ nahoře."))
}

/// On a network drive Windows remembers but has not connected.
fn gone(p: &Path) -> bool {
    p.ancestors().last().is_some_and(|root| crate::devices::gone(root).is_some())
}

/// What can fill the bar above the list.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Above {
    Search,
    Place,
    Usage,
    Compare,
    Duplicates,
}

/// What fills it now. Layout, painting, clicks and screen readers all ask here (Tab goes by what
/// they laid out and drew); for one more bar the compiler names every place to fill in.
pub fn above(app: &App) -> Option<Above> {
    if matches!(app.tab().loc, Loc::Usage { .. }) {
        Some(Above::Usage)
    } else if matches!(app.tab().loc, Loc::Duplicates(_)) {
        crate::dups::bar(app.tab()).then_some(Above::Duplicates)
    } else if crate::search::on(app.tab()) {
        Some(Above::Search)
    } else if app.tab().compare.is_some() {
        Some(Above::Compare)
    } else {
        (!acts(app).is_empty()).then_some(Above::Place)
    }
}

fn enabled(app: &App, a: Act) -> bool {
    let t = app.tab();
    match a {
        Act::Restore => !t.entries.is_empty(),
        Act::EmptyBin => !crate::sieve::whole(t).is_empty(),
        _ => true,
    }
}

/// The buttons for screen readers: name and whether it can be used.
pub fn labels(app: &App) -> Vec<(&'static str, bool)> {
    acts(app).into_iter().map(|(a, l)| (l, enabled(app, a))).collect()
}

pub fn draw(app: &App, c: &mut Canvas, t: &Theme, bar: Rect) {
    let mut rects = Vec::new();
    let mut x = bar.x + 16.0;
    for (k, (a, label)) in acts(app).into_iter().enumerate() {
        let r = Rect::new(x, bar.cy() - 12.0, c.measure(label, Font::Small) + 24.0, 24.0);
        x = r.r() + 8.0;
        draw_button(app, c, t, Hit::Scope(k), r, label, enabled(app, a));
        rects.push(r);
    }
    *app.scope_rects.borrow_mut() = rects;
    c.hline(bar.x, bar.r(), bar.b() - 0.5, t.edge);
}

/// A button of the bar above the list, or of the shelf's.
pub fn draw_button(app: &App, c: &mut Canvas, t: &Theme, h: Hit, r: Rect, label: &str, on: bool) {
    let hot = on && app.hover == h;
    if t.glass.is_some() {
        crate::paint::glass_button(c, t, r, hot, app.pressed == h);
    } else if hot {
        c.round(r, 6.0, if t.mode == Mode::HighContrast { t.accent } else { t.hover });
    }
    if t.glass.is_none() {
        c.round_stroke(r, 6.0, t.edge, 0.0);
    }
    // High contrast has one colour for text and the system's own for what is off.
    let ink = match (on, t.mode == Mode::HighContrast) {
        (true, true) if app.hover == h => t.on_accent,
        (true, _) => t.ink,
        (false, true) => t.ink4,
        (false, false) => t.ink3,
    };
    c.text(label, r, Font::Small, ink, Align::Center);
}

pub fn click(app: &mut App, k: usize) {
    let Some(&(a, _)) = acts(app).get(k) else { return };
    if !enabled(app, a) {
        return;
    }
    match a {
        Act::Restore => restore(app),
        Act::EmptyBin => empty_bin(app),
        Act::Unpack => unpack(app, crate::archive::unpack),
        Act::Admin => {
            if let Some((p, _)) = error(app) {
                open_elevated(app, &p);
            }
        }
        Act::SignIn => {
            if let Some((p, _)) = error(app) {
                sign_in(app, &p, true);
            }
        }
        Act::Unlock => {
            if let Some((p, _)) = error(app) {
                crate::shell::drive_verb(app, p.ancestors().last().unwrap_or(&p), "unlock-bde");
            }
        }
    }
}

/// Unpacks the archive on show, `how` beside itself or elsewhere.
pub fn unpack(app: &mut App, how: fn(&mut App, std::path::PathBuf)) {
    if let Loc::Shell { id, .. } = &app.tab().loc
        && let Some(zip) = crate::shellns::archive_of(id)
    {
        how(app, zip);
    }
}

// ---- the Bin ------------------------------------------------------------------------------------

/// The selected deleted items go back where they were; without a selection all of them.
pub fn restore(app: &mut App) {
    let t = app.tab();
    let some = t.sel.indices();
    let all = some.is_empty();
    let idx = if all { (0..t.entries.len()).collect() } else { some };
    let ids: Vec<_> = idx.iter().filter_map(|&i| t.entries[i].shell.clone()).collect();
    if ids.is_empty() || (all && ids.len() > 1 && !crate::win::confirm(app, &format!("Obnovit z koše {}?", crate::shell::items_text(ids.len())))) {
        return;
    }
    crate::shellns::invoke(app, ids, "undelete");
}

/// Emptying takes what a filter of the shown Bin hides as well, of which Windows says nothing.
fn hidden(t: &crate::app::Tab) -> Option<String> {
    // (On the way back to it the filter is there before the list.)
    let n = crate::sieve::whole(t).len().saturating_sub(t.entries.len());
    let bin = matches!(&t.loc, Loc::Shell { id, .. } if crate::shellns::is_recycle_bin(id));
    (bin && n > 0).then(|| format!("Filtrem skryto: {}. Opravdu vysypat celý koš?", crate::shell::items_text(n)))
}

/// Windows asks before it deletes for good.
pub fn empty_bin(app: &mut App) {
    // A picker chooses files, it does not tidy up.
    if app.pick.is_some() || hidden(app.tab()).is_some_and(|q| !crate::win::confirm(app, &q)) {
        return;
    }
    let owner = app.hwnd.0 as isize;
    let op = crate::win::OpGuard::new();
    crate::bg::run(
        app,
        move || unsafe {
            let _op = op;
            let mut q = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
            if SHQueryRecycleBinW(PCWSTR::null(), &mut q).is_ok() && q.i64NumItems == 0 {
                return false;
            }
            let _ = SHEmptyRecycleBinW(Some(HWND(owner as *mut _)), PCWSTR::null(), 0);
            true
        },
        |app, any| {
            if !any {
                app.note("Koš je prázdný.");
            } else {
                bin_changed(app);
            }
        },
    );
}

/// Lists the bin again where it is on show; its watch does not tell of what fm does there.
pub fn bin_changed(app: &mut App) {
    crate::panes::each_shown(app, |app| {
        if matches!(&app.tab().loc, Loc::Shell { id, .. } if crate::shellns::is_recycle_bin(id)) {
            app.reload(None);
        }
    });
}

// ---- folders that did not open --------------------------------------------------------------------

/// A folder's listing failed with `e`: remembers why, and lets Windows ask for the name and
/// password of a server, once.
pub fn failed(app: &mut App, e: &std::io::Error) {
    let Some(p) = app.tab().loc.folder().map(Path::to_path_buf) else { return };
    let code = e.raw_os_error().unwrap_or(0);
    let asked = FAILED.with(|f| {
        let mut f = f.borrow_mut();
        let asked = f.iter().position(|x| x.0 == p).is_some_and(|k| f.remove(k).2);
        // Only those shown matter.
        if f.len() > 50 {
            f.remove(0);
        }
        f.push((p.clone(), code, true));
        asked
    });
    if !asked && !app.offscreen && (gone(&p) || matches!(code, 5 | 86 | 1326 | 1327 | 1331) && crate::fsys::is_remote(&p)) {
        sign_in(app, &p, false);
    }
}

/// `\\server\share` of a path, or the drive a share is connected as.
pub fn share(p: &Path) -> Option<String> {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\") {
        let mut it = rest.split('\\').filter(|x| !x.is_empty());
        let server = it.next()?;
        return Some(it.next().map_or_else(|| format!(r"\\{server}\IPC$"), |share| format!(r"\\{server}\{share}")));
    }
    let local = crate::fsys::wide(s.get(..2)?);
    let mut buf = [0u16; 520];
    let mut n = buf.len() as u32;
    unsafe { WNetGetConnectionW(PCWSTR(local.as_ptr()), Some(PWSTR(buf.as_mut_ptr())), &mut n) }.is_ok().then(|| String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]))
}

/// Connects to the server of `p`; Windows' own dialog asks for the name and password when the
/// current ones do not do (`ask`: always). The folder is listed again afterwards.
fn sign_in(app: &mut App, p: &Path, ask: bool) {
    let root = p.ancestors().last().unwrap_or(p);
    let gone = crate::devices::gone(root);
    // A remembered drive gets its letter back.
    let mut drive = gone.as_ref().map(|_| crate::fsys::wide(root.to_string_lossy().trim_end_matches('\\')));
    let ask = ask && gone.is_none();
    let Some(share) = gone.or_else(|| share(p)) else { return };
    let (owner, here, again) = (app.hwnd.0 as isize, app.tab().loc.clone(), drive.is_some());
    crate::bg::run(
        app,
        move || unsafe {
            let mut remote = crate::fsys::wide(&share);
            let local = drive.as_mut().map_or(PWSTR::null(), |d| PWSTR(d.as_mut_ptr()));
            let nr = NETRESOURCEW { dwType: RESOURCETYPE_DISK, lpLocalName: local, lpRemoteName: PWSTR(remote.as_mut_ptr()), ..Default::default() };
            let flags = CONNECT_INTERACTIVE | if ask { CONNECT_PROMPT } else { NET_CONNECT_FLAGS(0) };
            WNetAddConnection3W(Some(HWND(owner as *mut _)), &nr, None, None, flags).0
        },
        move |app, code| match code {
            // The sidebar has it as a connected drive again.
            0 if again => crate::win::check_drives(),
            0 => {
                crate::panes::showing(app, &here, |app| app.reload(None));
            }
            // The user closed the dialog.
            1223 => {}
            1219 => app.fail("K tomuto serveru už jste připojeni pod jiným jménem. Nejdřív to připojení odpojte."),
            _ if ask || again => app.fail(&format!("Připojení se nepodařilo: {}.", crate::app::io_reason(&std::io::Error::from_raw_os_error(code as i32)))),
            _ => {}
        },
    );
}

/// A second fm with administrator rights on this folder; its permissions stay as they are.
fn open_elevated(app: &App, p: &Path) {
    let (owner, p) = (app.hwnd.0 as isize, p.to_path_buf());
    let Ok(exe) = std::env::current_exe() else { return };
    std::thread::spawn(move || unsafe {
        // On its own: otherwise it would hand the folder over to the fm that runs without the
        // rights. A closing backslash would escape the quote after it.
        let dir = p.to_string_lossy().into_owned();
        let args = crate::fsys::wide(&format!("\"{}{}\" --new-instance", dir, if dir.ends_with('\\') { "\\" } else { "" }));
        let exe = crate::fsys::wide(&exe.to_string_lossy());
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC,
            hwnd: HWND(owner as *mut _),
            lpVerb: w!("runas"),
            lpFile: PCWSTR(exe.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = ShellExecuteExW(&mut sei);
    });
}

/// Drives came or went: a locked or disconnected one may be open now.
pub fn drives_changed(app: &mut App) {
    crate::panes::each_shown(app, |app| {
        if error(app).is_some_and(|e| e.0.as_os_str().to_string_lossy().get(1..2) == Some(":")) {
            app.reload(None);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_share_of_a_path() {
        assert_eq!(share(Path::new(r"\\nas\data\filmy\1")).as_deref(), Some(r"\\nas\data"));
        assert_eq!(share(Path::new(r"\\nas")).as_deref(), Some(r"\\nas\IPC$"));
        assert_eq!(share(Path::new(r"C:\Users")), None);
    }

    #[test]
    fn one_bar_at_a_time_above_the_list() {
        let mut app = App::new(Loc::Folder(PathBuf::from(r"X:\a")));
        app.offscreen = true;
        let laid = |app: &mut App| {
            app.relayout();
            (above(app), app.lay.scope.is_some())
        };
        assert_eq!(laid(&mut app), (None, false));
        app.tab_mut().error = Some("x".into());
        failed(&mut app, &std::io::Error::from_raw_os_error(LOCKED));
        assert_eq!(laid(&mut app), (Some(Above::Place), true));
        // Narrowed by a search, or a search of its own: that comes first.
        app.tab_mut().find.filter = "a".into();
        assert_eq!(laid(&mut app), (Some(Above::Search), true));
        app.tab_mut().find.filter.clear();
        app.tab_mut().loc = Loc::Search { text: "a".into(), scope: None };
        assert_eq!(laid(&mut app), (Some(Above::Search), true));
    }

    /// (Nothing is listed or emptied here: the rows are made up.)
    #[test]
    fn the_bin_is_emptied_whole_whatever_a_filter_shows() {
        let id = crate::shellns::ShellId::known(&FOLDERID_RecycleBinFolder).unwrap();
        let mut app = App::new(Loc::Folder(r"Q:\a".into()));
        app.offscreen = true;
        let can = |app: &App| [Act::Restore, Act::EmptyBin].map(|a| enabled(app, a));
        let t = app.tab_mut();
        (t.loc, t.entries) = (Loc::Shell { id, name: "Koš".into() }, Vec::new());
        assert_eq!((can(&app), hidden(app.tab())), ([false, false], None));
        app.tab_mut().entries = ["a.txt", "b.txt", "c.log"].map(crate::app::tests::test_entry).to_vec();
        app.tab_mut().sel = crate::sel::Selection::new(3);
        assert_eq!((can(&app), hidden(app.tab())), ([true, true], None));
        let tick = |app: &mut App, v: &str| crate::sieve::set(app, crate::fsys::SortKey::Ext, vec![v.into()]);
        tick(&mut app, "log");
        assert_eq!((can(&app), hidden(app.tab()).as_deref()), ([true, true], Some("Filtrem skryto: 2 položky. Opravdu vysypat celý koš?")));
        tick(&mut app, "nic");
        assert_eq!(can(&app), [false, true]);
        app.tab_mut().loc = Loc::Folder(r"Q:\a".into());
        assert_eq!(hidden(app.tab()), None, "of another place it says nothing");
    }

    #[test]
    fn what_a_folder_that_did_not_open_offers() {
        let mut app = App::new(Loc::Folder(PathBuf::from(r"\\nas\data")));
        app.offscreen = true;
        app.tab_mut().error = Some("x".into());
        let mut with = |code: i32, p: &str| {
            app.tab_mut().loc = Loc::Folder(p.into());
            failed(&mut app, &std::io::Error::from_raw_os_error(code));
            // The text under the error names the button, when there is one.
            assert_eq!(hint(&app), acts(&app).first().map(|a| format!("Zkuste tlačítko „{}“ nahoře.", a.1)));
            acts(&app).first().map(|a| a.0)
        };
        assert_eq!(with(5, r"\\nas\data"), Some(Act::SignIn));
        assert_eq!(with(1326, r"\\nas\data"), Some(Act::SignIn));
        assert_eq!(with(53, r"\\nas\data"), None);
        assert_eq!(with(LOCKED, r"X:\"), Some(Act::Unlock));
        assert_eq!(with(3, r"X:\"), None);
    }
}
