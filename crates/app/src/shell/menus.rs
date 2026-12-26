//! The context menus, the "…" menu and the app's own commands in them.
use super::host::{Filled, Menu, Part, Src};
use super::*;
use crate::shellns::Sel;
use std::rc::Rc;

/// How long a menu waits for the shell's entries before it opens with fm's own alone.
const WAIT_MS: u64 = 180;
/// When it says the shell's entries are not coming.
const SLOW_MS: u32 = 3000;

/// A part of the shell's menu: it takes the place of the row `C_LATE + its index`.
pub(super) struct Slot {
    pub part: Part,
    /// Verbs fm offers itself.
    pub without: &'static [&'static str],
}

/// The menu on screen and the shell's end of it. Behind an Rc, borrowed by nobody for long:
/// adding entries to it already makes Windows ask for their size.
pub(super) struct Shown {
    host: Menu,
    slots: Vec<&'static [&'static str]>,
    verbs: RefCell<Vec<(u32, String)>>,
    /// fm's own submenus: no extension fills those.
    own: Vec<isize>,
    /// The extensions stopped answering.
    silent: std::cell::Cell<bool>,
    /// The place only shows its items (Loc::only_shows).
    shows: bool,
}

fn shown() -> Option<Rc<Shown>> {
    SHOWN.with(|s| s.borrow().clone())
}

thread_local! {
    static SHOWN: RefCell<Option<Rc<Shown>>> = const { RefCell::new(None) };
}

fn info_of(m: HMENU, k: i32, mask: MENU_ITEM_MASK) -> Option<MENUITEMINFOW> {
    let mut info = MENUITEMINFOW { cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32, fMask: mask, ..Default::default() };
    unsafe { GetMenuItemInfoW(m, k as u32, true, &mut info).ok()? };
    Some(info)
}

fn count(m: HMENU) -> i32 {
    unsafe { GetMenuItemCount(Some(m)).max(0) }
}

fn place_of(m: HMENU, id: u32) -> Option<i32> {
    (0..count(m)).find(|&k| info_of(m, k, MIIM_ID).is_some_and(|i| i.wID == id))
}

fn submenus(m: HMENU, out: &mut Vec<isize>) {
    for k in 0..count(m) {
        if let Some(s) = info_of(m, k, MIIM_SUBMENU).map(|i| i.hSubMenu).filter(|s| !s.is_invalid()) {
            out.push(s.0 as isize);
            submenus(s, out);
        }
    }
}

impl Shown {
    /// The shell's entries take their places, in a menu not shown yet or already open.
    fn merge(&self, filled: Vec<Filled>) {
        let m = HMENU(self.host.shown as *mut c_void);
        // Some of the shell's places name no verbs: there the text says what fm has already.
        let mut own: Vec<String> = (0..count(m)).map(|k| text_of(m, k)).collect();
        own.extend(["prozkoumat".into(), "explore".into()]);
        for (k, (mut f, without)) in filled.into_iter().zip(&self.slots).enumerate() {
            let Some(pos) = place_of(m, C_LATE + k as u32) else { continue };
            unsafe {
                let _ = DeleteMenu(m, pos as u32, MF_BYPOSITION);
            }
            f.move_into(m, pos as u32, |verb, text, sub| {
                let verb = verb.to_lowercase();
                !(without.contains(&verb.as_str()) || (verb.is_empty() && if sub { is_view_menu(text) } else { own.contains(&text.to_lowercase()) }))
            });
            self.verbs.borrow_mut().append(&mut f.verbs);
        }
        tidy_separators(m);
    }
}

/// An entry's text, without its key and in lower case.
fn text_of(m: HMENU, k: i32) -> String {
    let mut buf = [0u16; 260];
    let n = unsafe { GetMenuStringW(m, k as u32, Some(&mut buf), MF_BYPOSITION) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n]).split('\t').next().unwrap_or("").replace('&', "").to_lowercase()
}

/// „Odeslat“ of the menu `top` has just been filled as `m`: a ZIP would lie beside the items.
fn send_without_zip(top: HMENU, m: HMENU) {
    let sends = |k| info_of(top, k, MIIM_SUBMENU).is_some_and(|i| i.hSubMenu == m) && ["odeslat", "send to"].contains(&&*text_of(top, k));
    if (0..count(top)).any(sends) {
        for k in (0..count(m)).rev().filter(|&k| text_of(m, k).contains("zip")) {
            let _ = unsafe { DeleteMenu(m, k as u32, MF_BYPOSITION) };
        }
    }
}

/// The view's own submenus in a folder's background menu; they carry no verb.
fn is_view_menu(text: &str) -> bool {
    ["zobrazit", "seřadit podle", "řadit podle", "seskupit podle", "nový", "nové", "view", "sort by", "group by", "new"].contains(&text.to_lowercase().as_str())
}

/// The popup window showing `m` and its rectangle.
pub(super) fn popup_of(m: HMENU) -> Option<(HWND, RECT)> {
    const MN_GETHMENU: u32 = 0x01E1;
    unsafe {
        let mut after = None;
        while let Ok(h) = FindWindowExW(None, after, PCWSTR(32768 as _), None) {
            let mut r = RECT::default();
            // Only this thread's: another program's menu is not asked anything.
            if GetWindowThreadProcessId(h, None) == windows::Win32::System::Threading::GetCurrentThreadId()
                && SendMessageW(h, MN_GETHMENU, None, None).0 == m.0 as isize
                && GetWindowRect(h, &mut r).is_ok()
            {
                return Some((h, r));
            }
            after = Some(h);
        }
        None
    }
}

/// Entries added to an open menu let it grow downwards: back onto the screen with it.
fn keep_on_screen(m: HMENU) {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
    let Some((h, r)) = popup_of(m) else { return };
    unsafe {
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() && r.bottom > mi.rcMonitor.bottom {
            let y = (mi.rcMonitor.bottom - (r.bottom - r.top)).max(mi.rcMonitor.top);
            let _ = SetWindowPos(h, None, r.left, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

/// Late entries of the open menu.
fn arrived(session: u32) {
    if let Some(s) = shown().filter(|s| s.host.id() == session)
        && let Some(f) = s.host.take(0)
    {
        s.merge(f);
        keep_on_screen(HMENU(s.host.shown as *mut c_void));
    }
}

unsafe extern "system" fn slow(_: HWND, _: u32, timer: usize, _: u32) {
    unsafe {
        let _ = KillTimer(None, timer);
    }
    let Some(s) = shown() else { return };
    let m = HMENU(s.host.shown as *mut c_void);
    if let Some(k) = place_of(m, C_LATE) {
        let w = wide("Nabídka rozšíření neodpovídá");
        let info = MENUITEMINFOW { cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32, fMask: MIIM_STRING, dwTypeData: PWSTR(w.as_ptr() as *mut u16), ..Default::default() };
        unsafe {
            let _ = SetMenuItemInfoW(m, k as u32, true, &info);
        }
    }
}

/// The canonical verb of the open menu's shell entry `id`.
#[cfg(debug_assertions)]
pub(super) fn shown_verb(id: u32) -> String {
    shown().map(|s| s.verb(id)).unwrap_or_default()
}

/// Hands the messages of an open menu to the extensions (icons, submenus filled when they open).
pub fn menu_message(_hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if !matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        return None;
    }
    let s = shown()?;
    let own = msg == WM_INITMENUPOPUP && (wparam.0 as isize == s.host.shown || s.own.contains(&(wparam.0 as isize)));
    let mut answer = None;
    if !own && !s.silent.get() {
        answer = s.host.message(msg, wparam, lparam);
        s.silent.set(answer.is_none());
    }
    if msg == WM_MENUCHAR {
        return answer.filter(|a| a.0 != 0);
    }
    if msg == WM_INITMENUPOPUP && !own {
        let m = HMENU(wparam.0 as *mut c_void);
        if s.shows {
            send_without_zip(HMENU(s.host.shown as *mut c_void), m);
        }
        if count(m) == 0 {
            append(m, 0, if s.silent.get() { "Nabídka rozšíření neodpovídá" } else { "Žádné položky" }, false, false);
        }
    }
    Some(LRESULT((msg != WM_INITMENUPOPUP) as isize))
}

/// Shows `m` with the shell's parts in it. The chosen command, and the shell's end to run it.
pub(super) fn track_shell(app: &mut App, m: HMENU, pt: POINT, align: TRACK_POPUP_MENU_FLAGS, slots: Vec<Slot>) -> (u32, Option<Rc<Shown>>) {
    let mut own = Vec::new();
    submenus(m, &mut own);
    let without = slots.iter().map(|s| s.without).collect();
    let n = slots.len();
    let id = Rc::new(std::cell::Cell::new(0));
    let host = if n == 0 {
        None
    } else {
        let id = id.clone();
        super::host::build(slots.into_iter().map(|s| s.part).collect(), crate::bg::reply(app, move |_, ()| arrived(id.get())))
    };
    let Some(mut host) = host else {
        for k in 0..n as u32 {
            if let Some(pos) = place_of(m, C_LATE + k) {
                unsafe {
                    let _ = DeleteMenu(m, pos as u32, MF_BYPOSITION);
                }
            }
        }
        tidy_separators(m);
        let cmd = track_aligned(app, m, pt, align);
        unsafe {
            let _ = DestroyMenu(m);
        }
        return (cmd, None);
    };
    id.set(host.id());
    host.shown = m.0 as isize;
    let s = Rc::new(Shown { host, slots: without, verbs: RefCell::default(), own, silent: false.into(), shows: app.tab().loc.only_shows() });
    let late = match s.host.take(WAIT_MS) {
        Some(f) => {
            s.merge(f);
            false
        }
        None => true,
    };
    SHOWN.with(|c| *c.borrow_mut() = Some(s.clone()));
    let timer = if late { unsafe { SetTimer(None, 0, SLOW_MS, Some(slow)) } } else { 0 };
    let cmd = track_aligned(app, m, pt, align);
    SHOWN.with(|c| c.borrow_mut().take());
    unsafe {
        if timer != 0 {
            let _ = KillTimer(None, timer);
        }
    }
    (cmd, Some(s))
}

impl Shown {
    fn verb(&self, id: u32) -> String {
        self.verbs.borrow().iter().find(|v| v.0 == id).map(|v| v.1.to_lowercase()).unwrap_or_default()
    }
}

/// A command the shell runs itself; a shell place (which may not report changes) lists again
/// when it is done.
pub(super) fn run_shell(app: &mut App, s: &Shown, id: u32, dir: Option<PathBuf>, pt: POINT) {
    let place = app.tab().loc.clone();
    let again = matches!(place, Loc::Shell { .. } | Loc::Computer).then(|| {
        crate::bg::reply(app, move |app, ()| {
            crate::panes::showing(app, &place, |app| app.reload(None));
        })
    });
    left_to_windows(&s.verb(id));
    s.host.invoke(id, app.hwnd, dir, Some(pt), move || {
        if let Some(r) = again {
            r.send(());
        }
    });
}

/// Verbs of a menu for items that fm offers itself, or does its own way: the first two only for
/// what has a path. Whatever is selected where items are only shown has this list too.
pub(super) const OWN_ITEM: &[&str] = &[
    "properties", "copyaspath", "open", "explore", "opennewwindow", "opennewtab", "opennewprocess", "cut", "copy", "delete", "rename",
    "pintohome", "unpinfromhome", "pintohomefile", "unpinfromhomefile", "extract", "windows.modernshare",
    // Windows' own that change the file or put one beside it: left out only where the items are
    // only shown (CHANGES), and turning where fm turns pictures itself.
    "rotate90", "rotate270", "link",
];
/// In "Tento počítač" and in a shell place (a phone, a ZIP) the shell says what its items can do.
/// The first is fm's own only for what has a path ("Vlastnosti" of a drive).
const OWN_SHELL: &[&str] = &["properties", "open", "explore", "opennewwindow", "opennewtab", "opennewprocess", "pintohome", "unpinfromhome", "pintohomefile", "unpinfromhomefile", "undelete"];

/// What the menu of the selection does not take from Windows. `turns`: fm offers turning itself.
pub(super) fn own_verbs(files: bool, shows: bool, paths: bool, turns: bool) -> &'static [&'static str] {
    let theirs = if shows { 0 } else if turns { 1 } else { 3 };
    if files || shows { &OWN_ITEM[2 * !paths as usize..OWN_ITEM.len() - theirs] } else { &OWN_SHELL[!paths as usize..] }
}

/// A folder's background.
const OWN_FOLDER: &[&str] = &[
    "paste", "refresh", "properties", "view", "arrange", "groupby", "new", "opennewwindow", "opennewtab", "pintohome", "unpinfromhome",
    // Terminal's "Otevřít v Terminálu".
    "{9f156763-7844-4dc4-b2b1-901f640f5155}",
];

/// The rows of the item menu that change the items or make files beside them: not offered where
/// they are only shown (Loc::only_shows). Whoever adds such a row adds it here.
const CHANGES: [u32; 7] = [C_CUT, C_PANE_MOVE, C_RENAME, C_DELETE, C_UNPACK, C_UNPACK_TO, C_PACK];

/// Right-click on items: fm's own entries at once, then what the shell and its extensions add.
pub fn item_menu(app: &mut App, pt: POINT) {
    if let (1, Some(loc)) = (app.tab().sel.count(), app.tab().sel.first().filter(|&i| app.tab().bin_row(i)).and_then(|i| app.tab().usage_of(i))) {
        return place_menu(app, loc, false, Some(0), pt);
    }
    if let Some(k) = crate::home::side_row(app) {
        return sidebar_menu(app, k, pt);
    }
    if matches!(app.tab().loc, Loc::Duplicates(_)) {
        return crate::dups::item_menu(app, pt);
    }
    let Some(sel) = crate::shellns::selection(app) else { return };
    let shift = unsafe { GetKeyState(0x10) } < 0;
    let t = app.tab();
    let idx = t.sel.indices();
    let n = idx.len();
    let dirs = idx.iter().all(|&i| t.entries[i].is_dir);
    let first = idx[0];
    let bin = matches!(&t.loc, Loc::Shell { id, .. } if crate::shellns::is_recycle_bin(id));
    let shelf = t.loc == Loc::Shelf;
    let paths = match &sel {
        Sel::Paths(p) => p.clone(),
        Sel::Ids(_) => Vec::new(),
    };
    // Files and folders on a disk; drives in "Tento počítač" cannot be copied, moved or deleted.
    let files = crate::shellns::selected_files(app).is_some();
    // Nothing to ask the shell about.
    if n == 1 && !files && paths.first().is_some_and(|p| crate::devices::gone(p).is_some()) {
        return place_menu(app, Loc::Folder(paths[0].clone()), false, Some(0), pt);
    }
    let folder = t.loc.folder().map(Path::to_path_buf);
    // A picker changes no lists of the user's (tags, favorites, saved searches): a `--pick`
    // child runs in the host's file view, and the resident's picker saves no prefs.
    let own = app.pick.is_none();
    let acts = crate::actions::rows(app);
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        if bin {
            append(m, C_RESTORE, "Obnovit", false, true);
        } else {
            append(m, C_OPEN, "Otevřít\tEnter", false, true);
            let _ = SetMenuDefaultItem(m, C_OPEN, 0);
            if n == 1 && dirs && own {
                append(m, C_NEW_TAB, "Otevřít v nové kartě", false, true);
                append(m, C_OPEN_BESIDE, "Otevřít v druhém panelu", false, true);
                append(m, C_OPEN_WINDOW, "Otevřít v novém okně", false, true);
            }
            if files && folder.is_none() && n == 1 {
                append(m, C_REVEAL, "Otevřít umístění souboru", false, true);
            }
            if matches!(t.loc, Loc::Recents) {
                append(m, C_FORGET, "Odebrat z nedávných", false, own);
            }
        }
        if !paths.is_empty() {
            append(m, C_QUICKLOOK, "Rychlý náhled\tMezerník", false, true);
        }
        sep(m);
        if files {
            append(m, C_CUT, "Vyjmout\tCtrl+X", false, true);
            append(m, C_COPY, "Kopírovat\tCtrl+C", false, true);
        }
        if own && crate::panes::other(app).is_some() {
            let can = crate::panes::across(app, false).is_ok();
            append(m, C_PANE_COPY, "Kopírovat do druhého panelu\tCtrl+Shift+K", false, can);
            append(m, C_PANE_MOVE, "Přesunout do druhého panelu\tCtrl+Shift+M", false, can);
        }
        if own && dirs && n == 2 && paths.len() == 2 {
            append(m, C_COMPARE_FOLDERS, "Porovnat složky", false, true);
        }
        if !shelf && crate::shelf::takes_selection(app) {
            append(m, C_SHELVE, "Odložit na poličku\tCtrl+Shift+O", false, true);
        }
        if !paths.is_empty() {
            append(m, C_COPY_PATH, "Kopírovat cestu\tCtrl+Shift+C", false, true);
        }
        if files && (folder.is_some() || matches!(t.loc, Loc::Search { .. })) {
            append(m, C_DUPLICATE, "Duplikovat\tCtrl+D", false, true);
        }
        if !acts.is_empty() {
            let sub = submenu(m, "Rychlé akce");
            for a in &acts {
                match a {
                    Some((id, name)) => append(sub, *id, name, false, true),
                    None => sep(sub),
                }
            }
        }
        if files && folder.is_some() && n > 1 {
            append(m, C_NEW_FOLDER_WITH, &format!("Nová složka s výběrem ({})", items_text(n)), false, true);
        }
        if files {
            append(m, C_WHO_USES, "Který program tuto položku používá…", false, true);
        }
        sep(m);
        if files {
            append(m, C_RENAME, "Přejmenovat\tF2", false, true);
            if shelf {
                append(m, C_UNSHELVE, "Odebrat z poličky\tDelete", false, true);
            }
            // On the shelf the key is not for files.
            append(m, C_DELETE, if shelf { "Přesunout do koše" } else if shift { "Trvale odstranit\tShift+Delete" } else { "Přesunout do koše\tDelete" }, false, true);
        }
        sep(m);
        if files {
            let tags = submenu(m, "Štítky");
            let current = crate::tags::mask_of_all(&paths);
            for (i, (_, name)) in crate::theme::TAGS.iter().enumerate() {
                append(tags, C_TAG0 + i as u32, name, current & (1 << i) != 0, own);
            }
            sep(tags);
            append(tags, C_TAG_CLEAR, "Odebrat štítky", false, own && current != 0);
        }
        if !paths.is_empty() && n == 1 && dirs {
            let fav = app.prefs.favorites.contains(&paths[0]);
            append(m, C_FAVORITE, if fav { "Odebrat z oblíbených" } else { "Přidat do oblíbených" }, false, own);
            if app.tab().entries[first].attrs & crate::overlay::LINK == 0 && crate::usage::offered(app, &paths[0]) {
                append(m, C_USAGE, "Co zabírá místo", false, true);
            }
            if app.tab().entries[first].attrs & crate::overlay::LINK == 0 && crate::dups::offered(app, &paths[0]) {
                append(m, C_DUPS, "Najít duplicity", false, true);
            }
        }
        let zips = own && files && !dirs && n == 1 && crate::open::archive_type(&paths[0]);
        if own && files {
            sep(m);
            // Another program opens archives by default: fm can still look inside.
            if zips && !crate::open::is_archive(&paths[0]) {
                append(m, C_BROWSE, "Procházet jako složku", false, true);
            }
            if zips {
                append(m, C_UNPACK, "Rozbalit vše", false, true);
                append(m, C_UNPACK_TO, "Rozbalit do…", false, true);
            }
            append(m, C_PACK, "Zabalit do ZIP", false, true);
            if crate::pack::can() && !t.loc.only_shows() {
                let sub = submenu(m, "Zabalit do jiného formátu");
                append(sub, C_PACK_7Z, "7Z (menší soubor)", false, true);
                append(sub, C_PACK_TAR, "TAR (bez komprese)", false, true);
            }
            if crate::share::can(app) {
                append(m, C_SHARE, "Sdílet…", false, true);
            }
        }
        sep(m);
        let hung = paths.iter().any(|p| fsys::hung(p));
        append(m, C_LATE, if hung { "Jednotka neodpovídá" } else { "Další položky se načítají…" }, false, false);
        if !paths.is_empty() {
            sep(m);
            append(m, C_PROPS, "Vlastnosti\tAlt+Enter", false, !hung);
        }
        let shows = t.loc.only_shows();
        if shows {
            for id in CHANGES {
                let _ = DeleteMenu(m, id, MF_BYCOMMAND);
            }
        }
        tidy_separators(m);
        let flags = CMF_NORMAL | CMF_CANRENAME | CMF_ITEMMENU | if shift { CMF_EXTENDEDVERBS } else { 0 };
        let without = own_verbs(files, shows, !paths.is_empty(), acts.iter().flatten().any(|a| a.0 == C_TURN_RIGHT));
        let slots = if hung {
            Vec::new()
        } else {
            vec![Slot { part: Part { src: sel.into(), first: SHELL_FIRST, last: SHELL_LAST, flags }, without }]
        };
        let (cmd, shown) = if hung { (track_plain(app, m, pt), None) } else { track_shell(app, m, pt, TPM_TOPALIGN, slots) };
        match cmd {
            0 => {}
            C_OPEN => app.open_selection(),
            C_NEW_TAB => app.open(first, true),
            C_OPEN_BESIDE => {
                if let Some(loc) = crate::shellns::loc_of(app, first) {
                    crate::panes::open(app, loc);
                }
            }
            C_OPEN_WINDOW => open_in_window(app, first),
            C_REVEAL => reveal(app),
            C_FORGET => forget_recent(app),
            C_RESTORE => crate::placebar::restore(app),
            C_BROWSE => crate::open::browse(app, paths[0].clone()),
            C_UNPACK => crate::archive::unpack(app, paths[0].clone()),
            C_UNPACK_TO => crate::archive::unpack_to(app, paths[0].clone()),
            C_PACK => crate::archive::pack(app),
            C_PACK_7Z => crate::archive::pack_as(app, Some(crate::pack::Format::SevenZip)),
            C_PACK_TAR => crate::archive::pack_as(app, Some(crate::pack::Format::Tar)),
            C_TURN_RIGHT..=C_TO_PNG | C_CROP | C_MERGE | C_TO_PDF => crate::actions::command(app, cmd),
            C_SHARE => crate::share::share(app),
            C_QUICKLOOK => crate::quicklook::toggle(app),
            C_CUT => verb_on_selection(app, "cut"),
            C_COPY => verb_on_selection(app, "copy"),
            C_RENAME => crate::win::begin_rename(app),
            C_DELETE if shelf => crate::shelf::recycle_selection(app),
            C_DELETE => delete(app, shift),
            C_SHELVE => crate::shelf::add_selection(app),
            C_UNSHELVE => crate::shelf::remove_selection(app),
            C_PROPS => properties(app),
            C_COPY_PATH => copy_path(app),
            C_DUPLICATE => duplicate(app),
            C_PANE_COPY | C_PANE_MOVE => crate::panes::send(app, cmd == C_PANE_MOVE),
            C_COMPARE_FOLDERS => {
                if let Ok(two) = <[PathBuf; 2]>::try_from(paths) {
                    crate::compare::two(app, two);
                }
            }
            C_WHO_USES => lockers::ask(app, paths),
            C_NEW_FOLDER_WITH => new_folder_with_selection(app),
            C_FAVORITE => toggle_favorite(app, &paths[0]),
            C_USAGE => crate::usage::open(app, paths[0].clone()),
            C_DUPS => crate::dups::open(app, paths[0].clone()),
            c if (c == C_TAG_CLEAR || (C_TAG0..C_TAG0 + 7).contains(&c)) && crate::search::declines_part(app) => {}
            C_TAG_CLEAR => {
                crate::tags::clear(&paths);
                tags_changed(app);
            }
            c if (C_TAG0..C_TAG0 + 7).contains(&c) => {
                crate::tags::toggle(&paths, (c - C_TAG0) as usize);
                tags_changed(app);
            }
            c if (SHELL_FIRST..=SHELL_LAST).contains(&c) => {
                let Some(s) = shown else { return };
                match s.verb(c).as_str() {
                    "rename" => crate::win::begin_rename(app),
                    "delete" if shelf => crate::shelf::recycle_selection(app),
                    "delete" => delete(app, shift),
                    v @ ("copy" | "cut") => verb_on_selection(app, if v == "cut" { "cut" } else { "copy" }),
                    // The shell's own would hold the drive.
                    "eject" if !paths.is_empty() => crate::removal::eject(app, &paths[0]),
                    v if !paths.is_empty() && own_verb(app, v, &paths) => {}
                    _ if crate::search::declines_part(app) => {}
                    _ => {
                        // A single folder is its own working folder: a verb may take it from there.
                        let dir = if paths.len() == 1 && dirs { Some(paths[0].clone()) } else { paths.first().and_then(|p| p.parent()).map(Path::to_path_buf) };
                        run_shell(app, &s, c, dir, pt);
                    }
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn items_text(n: usize) -> String {
    match n {
        1 => "1 položka".into(),
        2..=4 => format!("{n} položky"),
        _ => format!("{n} položek"),
    }
}

/// A menu of fm's own entries alone; it is gone afterwards.
fn track_plain(app: &App, m: HMENU, pt: POINT) -> u32 {
    let cmd = track(app, m, pt);
    unsafe {
        let _ = DestroyMenu(m);
    }
    cmd
}

/// Everything the shelf's bar can do, over its bottom right button or where it was right-clicked.
pub fn shelf_menu(app: &mut App, pt: POINT) {
    use crate::shelfbar::{Part, click, enabled, label};
    const ROWS: [(u32, Part); 4] = [(C_SHELF_COPY, Part::Copy), (C_SHELF_MOVE, Part::Move), (C_SHELF_SHOW, Part::Body), (C_SHELF_EMPTY, Part::Clear)];
    let Ok(m) = (unsafe { CreatePopupMenu() }) else { return };
    for (id, p) in ROWS {
        if p == Part::Body {
            sep(m);
        }
        let keys = if p == Part::Copy { "\tCtrl+Shift+V" } else { "" };
        append(m, id, &format!("{}{keys}", label(p)), false, enabled(app, p));
    }
    let cmd = track_aligned(app, m, pt, TPM_BOTTOMALIGN);
    unsafe {
        let _ = DestroyMenu(m);
    }
    if let Some(&(_, p)) = ROWS.iter().find(|r| r.0 == cmd) {
        click(app, p);
    }
}

/// "Otevřít v novém okně" for entry `i`.
pub fn open_in_window(app: &mut App, i: usize) {
    if let Some(loc) = crate::shellns::loc_of(app, i) {
        crate::win::open_window(loc, Some(app.hwnd), None);
    }
}

/// "Otevřít umístění souboru": the folder of the focused result, with it selected.
pub fn reveal(app: &mut App) {
    let t = app.tab();
    let Some(i) = t.sel.focus.filter(|&f| t.sel.is(f)).or_else(|| t.sel.first()) else { return };
    let Some(p) = t.entries.get(i).and_then(|e| e.full.clone()).filter(|_| t.loc.folder().is_none()) else { return };
    if let (Some(parent), Some(name)) = (p.parent(), p.file_name()) {
        app.go_select(Loc::Folder(parent.to_path_buf()), Some(name.to_string_lossy().into_owned()));
    }
}

/// Right-click on empty space: New, Paste, view options, then the folder's shell extensions.
pub fn background_menu(app: &mut App, pt: POINT) {
    let loc = app.tab().loc.clone();
    let (dir, src) = match &loc {
        Loc::Folder(p) => (Some(p.clone()), Src::Folder(p.clone())),
        Loc::Shell { id, .. } => (None, Src::FolderId(id.clone())),
        _ => {
            more_menu_at(app, pt);
            return;
        }
    };
    let hung = dir.as_ref().is_some_and(|d| fsys::hung(d));
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        crate::viewmenu::view_items(app, m);
        sep(m);
        append(m, C_REFRESH, "Aktualizovat\tF5", false, true);
        append(m, C_PASTE, paste_label(), false, can_paste());
        for (id, back, name, key) in [(C_UNDO, true, "Vrátit zpět", "Ctrl+Z"), (C_REDO, false, "Znovu", "Ctrl+Y")] {
            if let Some(what) = crate::undo::next(back) {
                append(m, id, &format!("{name}: {}\t{key}", what.replace('&', "&&")), false, true);
            }
        }
        sep(m);
        if dir.is_some() {
            append(m, C_NEW_FOLDER, "Nová složka\tCtrl+Shift+N", false, true);
            append(m, C_LATE + 1, "Nový", false, false);
            sep(m);
            append(m, C_TERMINAL, "Otevřít v Terminálu", false, true);
        }
        crate::viewmenu::selection_items(app, m);
        sep(m);
        if let Loc::Shell { id, .. } = &loc {
            if crate::shellns::is_recycle_bin(id) {
                append(m, C_RESTORE, "Obnovit vše…", false, !app.tab().entries.is_empty());
                append(m, C_EMPTY_BIN, "Vysypat koš…", false, app.pick.is_none());
            } else if app.pick.is_none() && crate::shellns::archive_of(id).is_some() {
                append(m, C_UNPACK, "Rozbalit vše", false, true);
                append(m, C_UNPACK_TO, "Rozbalit do…", false, true);
            }
        }
        sep(m);
        append(m, C_LATE, if hung { "Jednotka neodpovídá" } else { "Další položky se načítají…" }, false, false);
        if dir.is_some() {
            sep(m);
            append(m, C_PROPS, "Vlastnosti\tAlt+Enter", false, true);
        }
        let without = if dir.is_some() { OWN_FOLDER } else { &["paste", "refresh", "open", "empty", "extract"] };
        let mut slots = vec![Slot { part: Part { src, first: SHELL_FIRST, last: SHELL_LAST, flags: CMF_NORMAL | CMF_NODEFAULT }, without }];
        if let Some(d) = &dir {
            slots.push(new_slot(d));
        }
        if hung {
            slots.clear();
            let _ = DeleteMenu(m, C_LATE + 1, MF_BYCOMMAND);
        }
        let (cmd, shown) = track_shell(app, m, pt, TPM_TOPALIGN, slots);
        match cmd {
            0 => {}
            c if (NEW_FIRST..=NEW_LAST).contains(&c) => run_new_item(app, shown.as_deref(), c),
            c if (SHELL_FIRST..=SHELL_LAST).contains(&c) => {
                if let Some(s) = shown {
                    run_shell(app, &s, c, dir, pt);
                }
            }
            c => own_command(app, c),
        }
    }
}

fn new_slot(dir: &Path) -> Slot {
    Slot { part: Part { src: Src::New(dir.to_path_buf()), first: NEW_FIRST, last: NEW_LAST, flags: CMF_NORMAL }, without: &[] }
}

/// A command of the shell's New submenu: the created item is selected and renamed, like Explorer.
fn run_new_item(app: &mut App, s: Option<&Shown>, cmd: u32) {
    let (Some(s), Some(dir)) = (s, app.tab().loc.folder().map(Path::to_path_buf)) else { return };
    let made = crate::bg::reply(app, |app, made: Option<(PathBuf, bool)>| {
        if let Some((p, is_dir)) = made {
            new_item_made(app, p, is_dir);
        }
    });
    let before = std::sync::Arc::new(std::sync::Mutex::new(HashSet::new()));
    let (b, d) = (before.clone(), dir.clone());
    s.host.invoke_between(
        cmd,
        app.hwnd,
        Some(dir.clone()),
        None,
        move || *b.lock().unwrap() = names(&d),
        move || {
            made.send(created_since(&dir, &before.lock().unwrap()).map(|n| {
                let p = dir.join(n);
                let is_dir = p.is_dir();
                (p, is_dir)
            }))
        },
    );
}

/// The New items alone: a picker's Nový button (opening upwards from its top) and ⋯.
pub fn new_items_menu(app: &mut App, pt: POINT, align: TRACK_POPUP_MENU_FLAGS) {
    let Some(dir) = app.tab().loc.folder().map(Path::to_path_buf) else { return };
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        append(m, C_NEW_FOLDER, "Nová složka\tCtrl+Shift+N", false, true);
        append(m, C_LATE, "Další položky se načítají…", false, false);
        let (cmd, shown) = track_shell(app, m, pt, align, vec![new_slot(&dir)]);
        match cmd {
            C_NEW_FOLDER => new_folder(app),
            c if (NEW_FIRST..=NEW_LAST).contains(&c) => run_new_item(app, shown.as_deref(), c),
            _ => {}
        }
    }
}

/// No leading, trailing or doubled separators. By item type: GetMenuState puts a submenu's item
/// count where its separator flag would be.
pub(super) fn tidy_separators(m: HMENU) {
    let is_sep = |k: i32| info_of(m, k, MIIM_FTYPE).is_some_and(|i| i.fType.0 & MFT_SEPARATOR.0 != 0);
    unsafe {
        let mut prev_sep = true;
        let mut k = 0;
        while k < GetMenuItemCount(Some(m)) {
            let sep = is_sep(k);
            if sep && prev_sep {
                let _ = DeleteMenu(m, k as u32, MF_BYPOSITION);
                continue;
            }
            prev_sep = sep;
            k += 1;
        }
        let n = GetMenuItemCount(Some(m));
        if n > 0 && is_sep(n - 1) {
            let _ = DeleteMenu(m, (n - 1) as u32, MF_BYPOSITION);
        }
    }
}

/// Explorer's address-bar chevron: the subfolders of crumb `k` (drives for "Tento počítač"),
/// the one on the current path checked. Opens upward from the path bar.
pub fn crumb_menu(app: &mut App, k: usize) {
    let Some(loc) = crate::paint::crumb_path(app, k) else { return };
    let hidden = app.prefs.show_hidden;
    let work: Box<dyn FnOnce() -> Vec<(String, Loc)> + Send> = match loc.clone() {
        Loc::Computer => {
            let drives = fsys::volumes().into_iter().map(|v| (v.label, app.tab().loc.alike(v.root)));
            let items = drives.chain(crate::devices::found().into_iter().map(|f| (f.name, f.loc))).collect();
            return show_crumb_menu(app, k, items);
        }
        Loc::Folder(p) if fsys::hung(&p) => return app.fail(HUNG),
        Loc::Usage { dir, .. } if fsys::hung(&dir) => return app.fail(HUNG),
        Loc::Folder(p) => Box::new(move || subfolders(&p, hidden)),
        here @ Loc::Usage { .. } => Box::new(move || {
            let of = |l: Loc| if let Loc::Folder(p) = l { here.alike(p) } else { l };
            subfolders(here.dir_shown().unwrap_or(Path::new("")), hidden).into_iter().map(|(n, l)| (n, of(l))).collect()
        }),
        Loc::Shell { id, .. } => Box::new(move || crate::shellns::subfolders(&id, hidden)),
        _ => return,
    };
    crate::bg::run(
        app,
        move || {
            let mut items = work();
            items.sort_by(|a, b| fsys::name_cmp(&a.0, &b.0));
            // shortcut: a native menu stays usable up to about a thousand items; Explorer scrolls further.
            items.truncate(1000);
            items
        },
        move |app, items| {
            if app.active && crate::paint::crumb_path(app, k) == Some(loc) {
                show_crumb_menu(app, k, items);
            }
        },
    );
}

/// The folders at the beginning of the path that have no room on the bar, the nearest one lowest.
pub fn hidden_crumbs_menu(app: &mut App) {
    let items = crate::paint::hidden_crumbs(app).into_iter().map(|(l, n)| (n, l)).collect();
    if let Some(r) = crate::paint::path_more(app) {
        show_places(app, (r.x, r.y), None, items);
    }
}

fn show_crumb_menu(app: &mut App, k: usize, items: Vec<(String, Loc)>) {
    if let Some(at) = crate::paint::chevron_anchor(app, k) {
        show_places(app, at, crate::paint::crumb_path(app, k + 1), items);
    }
}

fn show_places(app: &mut App, (x, y): (f32, f32), here: Option<Loc>, items: Vec<(String, Loc)>) {
    let pt = crate::win::to_screen(app, x, y);
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        if items.is_empty() {
            append(m, 0, "Žádné podsložky", false, false);
        }
        for (i, (name, l)) in items.iter().enumerate() {
            append(m, i as u32 + 1, &name.replace('&', "&&"), here.as_ref() == Some(l), true);
        }
        let _ = SetForegroundWindow(app.hwnd);
        let r = TrackPopupMenuEx(m, (TPM_RETURNCMD | TPM_BOTTOMALIGN | TPM_LEFTALIGN).0, pt.x, pt.y, app.hwnd, None);
        let _ = PostMessageW(Some(app.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m);
        if let Some((_, l)) = (r.0 as usize).checked_sub(1).and_then(|i| items.get(i)) {
            app.go(l.clone());
        }
    }
}

/// Subfolders by name, without opening any of them (no OneDrive hydration).
pub(super) fn subfolders(dir: &Path, hidden: bool) -> Vec<(String, Loc)> {
    use std::os::windows::fs::MetadataExt;
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    // DirEntry::metadata comes from the directory listing itself; no item is opened.
    rd.flatten()
        .filter(|e| {
            e.metadata().is_ok_and(|m| {
                let a = m.file_attributes();
                a & FILE_ATTRIBUTE_DIRECTORY.0 != 0 && !crate::fsys::left_out(a, hidden)
            })
        })
        .map(|e| (e.file_name().to_string_lossy().into_owned(), Loc::Folder(crate::fsys::named(&e.path()))))
        .collect()
}

pub fn more_menu(app: &mut App) {
    let r = app.lay.more;
    let pt = crate::win::to_screen(app, r.x, r.b() + 4.0);
    more_menu_at(app, pt);
}

/// Whether the selection can be cut, copied, renamed and deleted here.
fn edits(app: &App) -> [bool; 4] {
    let t = app.tab();
    let n = t.sel.indices().iter().filter(|&&i| !t.bin_row(i)).count();
    if n == 0 {
        return [false; 4];
    }
    if matches!(t.loc, Loc::Shell { .. }) {
        let [cut, copy, rename, delete] = crate::shellns::allows(app);
        return [cut, copy, rename && n == 1, delete];
    }
    if crate::shellns::selected_files(app).is_some() {
        let ours = !t.loc.only_shows();
        return [ours, true, ours, ours];
    }
    // The label of a drive, the name of a phone. Nobody is asked: F2 says when it cannot be.
    let named = n == 1 && t.loc == Loc::Computer && t.sel.first().is_some_and(|i| t.entries[i].shell.is_some() || t.entries[i].full.as_deref().is_some_and(crate::shellns::near));
    [false, false, named, false]
}

pub(super) fn more_menu_at(app: &mut App, pt: POINT) {
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let in_folder = app.tab().loc.folder().is_some();
        append(
            m,
            C_NEW_FOLDER,
            "Nová složka\tCtrl+Shift+N",
            false,
            in_folder,
        );
        append(m, crate::viewmenu::C_NEW_ITEM, "Nový soubor…", false, in_folder);
        append(m, C_NEW_TAB, "Nová karta\tCtrl+T", false, true);
        append(m, C_NEW_WINDOW, "Nové okno\tCtrl+N", false, app.pick.is_none());
        sep(m);
        let [cut, copy, rename, delete] = edits(app);
        append(m, C_CUT, "Vyjmout\tCtrl+X", false, cut);
        append(m, C_COPY, "Kopírovat\tCtrl+C", false, copy);
        append(m, C_PASTE, paste_label(), false, takes_paste(app) && can_paste());
        append(m, C_RENAME, "Přejmenovat\tF2", false, rename);
        let t = app.tab();
        // What is in the Bin, an archive or a phone goes for good, after Windows' own question.
        let gone = matches!(&t.loc, Loc::Shell { id, .. } if crate::shellns::is_recycle_bin(id) || t.sel.indices().iter().any(|&i| t.entries[i].full.is_none()));
        // On the shelf the key is not for files.
        append(m, C_DELETE, if t.loc == Loc::Shelf { "Přesunout do koše" } else if gone { "Trvale odstranit…\tDelete" } else { "Přesunout do koše\tDelete" }, false, delete);
        sep(m);
        crate::viewmenu::view_items(app, m);
        crate::viewmenu::selection_items(app, m);
        append(
            m,
            C_HIDDEN,
            "Zobrazit skryté soubory\tCtrl+Shift+.",
            app.prefs.show_hidden,
            true,
        );
        append(
            m,
            C_PREVIEW,
            "Náhledový panel\tAlt+P",
            app.preview_on,
            true,
        );
        append(
            m,
            C_SIDEBAR,
            "Postranní panel\tCtrl+Shift+S",
            app.sidebar_on,
            true,
        );
        if app.pick.is_none() {
            append(m, C_SPLIT, "Dva panely\tCtrl+Shift+D", crate::panes::other(app).is_some(), true);
            append(m, C_COMPARE, "Porovnat panely\tShift+F2", app.tab().compare.is_some(), true);
        }
        append(m, C_FULL, "Celá obrazovka\tF11", app.full.is_some(), app.pick.is_none());
        if crate::progress::any() {
            append(m, C_PROGRESS, "Průběh operací", app.progress_open, true);
        }
        sep(m);
        if let Loc::Search { text, scope } = &app.tab().loc {
            let saved = app.prefs.saved.iter().any(|(t, s)| t == text.trim() && s == scope);
            append(m, C_SAVE_SEARCH, "Uložit hledání", saved, app.pick.is_none() && !text.trim().is_empty() && !saved);
        }
        if let Some(b) = crate::search::elsewhere::folded(app) {
            append(m, C_ELSEWHERE, b, false, true);
        }
        if let Some(b) = crate::usage::folded(app) {
            append(m, C_USAGE_BUTTON, b, false, true);
        }
        if app.tab().loc.dir_shown().is_some_and(|p| crate::usage::offered(app, p)) {
            append(m, C_USAGE, "Co zabírá místo", matches!(app.tab().loc, Loc::Usage { .. }), true);
        }
        if let Some((on, b)) = crate::dups::folded(app) {
            append(m, if on { C_DUPS_MARK } else { C_DUPS_UNMARK }, &b, false, true);
        }
        if app.tab().loc.dir_shown().is_some_and(|p| crate::dups::offered(app, p)) {
            append(m, C_DUPS, "Najít duplicity", matches!(app.tab().loc, Loc::Duplicates(_)), true);
        }
        append(m, C_REFRESH, "Aktualizovat\tF5", false, true);
        append(m, crate::viewmenu::C_UP, "Nahoru\tAlt+↑", false, app.can_up());
        append(m, C_GOTO, "Přejít na složku…\tCtrl+L", false, true);
        append(m, C_TERMINAL, "Otevřít v Terminálu", false, in_folder);
        append(m, C_EXPLORER, "Otevřít v Průzkumníkovi", false, true);
        let folder = app.tab().loc.dir_shown().is_some();
        append(m, C_PROPS, if folder { "Vlastnosti složky" } else { "Vlastnosti" }, false, folder || matches!(app.tab().loc, Loc::Shell { .. } | Loc::Computer));
        sep(m);
        if matches!(&app.tab().loc, Loc::Shell { id, .. } if crate::shellns::is_recycle_bin(id)) {
            append(m, C_RESTORE, if app.tab().sel.count() > 0 { "Obnovit vybrané" } else { "Obnovit vše…" }, false, !app.tab().entries.is_empty());
        }
        append(m, C_EMPTY_BIN, "Vysypat koš…", false, app.pick.is_none());
        sep(m);
        append(m, C_MAP_DRIVE, "Připojit síťovou jednotku…", false, true);
        append(m, C_UNMAP_DRIVE, "Odpojit síťovou jednotku…", false, true);
        append(m, C_ADD_PLACE, "Přidat síťové umístění…", false, true);
        sep(m);
        append(m, C_SETTINGS, "Nastavení\tCtrl+,", false, app.pick.is_none());
        let cmd = track(app, m, pt);
        let _ = DestroyMenu(m);
        if cmd == crate::viewmenu::C_NEW_ITEM {
            return new_items_menu(app, pt, TPM_LEFTALIGN);
        }
        own_command(app, cmd);
    }
}

/// Commands the palette runs by the same IDs as the More menu.
pub(crate) mod cmd {
    pub(crate) use crate::shell::{
        C_GOTO as GOTO, C_HIDDEN as HIDDEN, C_MAP_DRIVE as MAP_DRIVE, C_NEW_FOLDER as NEW_FOLDER, C_NEW_TAB as NEW_TAB,
        C_NEW_WINDOW as NEW_WINDOW, C_PREVIEW as PREVIEW, C_PROPS as PROPS, C_REFRESH as REFRESH, C_SAVE_SEARCH as SAVE_SEARCH,
        C_SELECT_ALL as SELECT_ALL, C_SIDEBAR as SIDEBAR, C_SORT0 as SORT0, C_TERMINAL as TERMINAL, C_UNMAP_DRIVE as UNMAP_DRIVE,
        C_VIEW0 as VIEW0, C_GROUP0 as GROUP0, C_EMPTY_BIN as EMPTY_BIN, C_REVEAL as REVEAL, C_PACK as PACK, C_SPLIT as SPLIT,
        C_PANE_COPY as PANE_COPY, C_PANE_MOVE as PANE_MOVE, C_COMPARE as COMPARE, C_COMPARE_PICK as COMPARE_PICK, C_COMPARE_CONTENT as COMPARE_CONTENT,
    };
}

pub fn run_command(app: &mut App, cmd: u32) {
    own_command(app, cmd);
}

/// Explorer's „Přidat síťové umístění“: Windows' wizard in a process of its own. The place it makes
/// is a shortcut in a folder that devices.rs watches, so it shows up in Tento počítač by itself.
pub fn add_network_place(app: &App) {
    // As in `open_path`: a test run starts no program on the user's desktop.
    if cfg!(test) || cfg!(debug_assertions) && std::env::var_os("FM_FAKE_OPEN").is_some() {
        return crate::prefs::log("wizard: network place");
    }
    let sys = std::path::Path::new(&std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into())).join("System32");
    crate::commands::start(app.hwnd, &sys.join("rundll32.exe").to_string_lossy(), "shwebsvc.dll,AddNetPlaceRunDll", Some(&sys), false);
}

pub(super) fn own_command(app: &mut App, cmd: u32) {
    match cmd {
        C_NEW_FOLDER => new_folder(app),
        C_EMPTY_BIN => crate::placebar::empty_bin(app),
        C_RESTORE => crate::placebar::restore(app),
        C_PROGRESS => crate::progress::view::toggle(app),
        C_REVEAL => reveal(app),
        C_PACK => crate::archive::pack(app),
        C_TURN_RIGHT..=C_TO_PNG | C_CROP | C_MERGE | C_TO_PDF => crate::actions::command(app, cmd),
        C_UNPACK => crate::placebar::unpack(app, crate::archive::unpack),
        C_UNPACK_TO => crate::placebar::unpack(app, crate::archive::unpack_to),
        C_NEW_TAB => {
            let loc = app.tab().loc.clone();
            app.new_tab(loc);
        }
        C_NEW_WINDOW => crate::win::new_window(app),
        C_PASTE => paste(app),
        C_CUT => verb_on_selection(app, "cut"),
        C_COPY => verb_on_selection(app, "copy"),
        C_RENAME => crate::win::begin_rename(app),
        C_DELETE if app.tab().loc == Loc::Shelf => crate::shelf::recycle_selection(app),
        C_DELETE => delete(app, false),
        C_TERMINAL => open_terminal(app),
        C_EXPLORER => crate::win::open_in_explorer(app),
        C_USAGE => crate::usage::toggle(app),
        C_ELSEWHERE => crate::search::elsewhere::press(app),
        C_USAGE_BUTTON => crate::usage::press_button(app),
        C_DUPS => crate::dups::toggle(app),
        C_DUPS_MARK => crate::dups::mark(app, true),
        C_DUPS_UNMARK => crate::dups::mark(app, false),
        C_PROPS => places::place_properties(app, &app.tab().loc),
        C_HIDDEN => app.toggle_hidden(),
        C_FOLDERS_FIRST => {
            crate::prefs::change(app, |p| p.folders_first = !p.folders_first);
        }
        C_PREVIEW => {
            app.preview_on = !app.preview_on;
            app.relayout();
            app.invalidate();
        }
        C_SIDEBAR => app.toggle_sidebar(),
        C_SPLIT => crate::panes::toggle(app),
        C_PANE_COPY | C_PANE_MOVE => crate::panes::send(app, cmd == C_PANE_MOVE),
        C_COMPARE => crate::compare::toggle(app),
        C_COMPARE_PICK => crate::compare::pick(app),
        C_COMPARE_CONTENT => crate::compare::read(app),
        C_FULL => crate::win::toggle_full(app),
        C_UNDO => crate::undo::undo(app),
        C_REDO => crate::undo::redo(app),
        C_GOTO => crate::win::go_to_folder(app),
        C_SETTINGS => crate::settings::open(app),
        C_SAVE_SEARCH => save_search(app),
        // Windows' own dialogs; the drive watcher updates every sidebar when a drive appears.
        C_MAP_DRIVE => unsafe {
            let _ = windows::Win32::NetworkManagement::WNet::WNetConnectionDialog(app.hwnd, windows::Win32::NetworkManagement::WNet::RESOURCETYPE_DISK.0);
        },
        C_UNMAP_DRIVE => unsafe {
            let _ = windows::Win32::NetworkManagement::WNet::WNetDisconnectDialog(Some(app.hwnd), windows::Win32::NetworkManagement::WNet::RESOURCETYPE_DISK.0);
        },
        C_ADD_PLACE => add_network_place(app),
        C_REFRESH => {
            // As the key F5.
            app.ask_again();
            crate::sidebar::rebuild(app);
            app.reload(None);
            app.invalidate();
        }
        C_SELECT_ALL => {
            app.tab_mut().sel.select_all();
            app.deselect_folded();
            app.invalidate();
        }
        c => crate::viewmenu::command(app, c),
    }
}

pub fn toggle_favorite(app: &mut App, p: &Path) {
    if app.pick.is_some() {
        return;
    }
    crate::prefs::change(app, |prefs| match prefs.favorites.iter().position(|f| f == p) {
        Some(k) => {
            prefs.favorites.remove(k);
        }
        None => prefs.favorites.push(p.to_path_buf()),
    });
}

/// "Uložit hledání": the current search becomes a sidebar item in every window.
pub fn save_search(app: &mut App) {
    if app.pick.is_some() {
        return;
    }
    let Loc::Search { text, scope } = app.tab().loc.clone() else { return };
    let item = (text.replace(['\t', '\r', '\n'], " ").trim().to_string(), scope);
    if item.0.is_empty() || app.prefs.saved.contains(&item) {
        return;
    }
    crate::prefs::change(app, |p| p.saved.push(item));
    app.note("Hledání je uložené v postranním panelu.");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_that_only_shows_sends_into_no_zip() {
        unsafe {
            let m = CreatePopupMenu().unwrap();
            let (send, other) = (submenu(m, "&Odeslat"), submenu(m, "7-Zip"));
            for s in [send, other] {
                ["Dokumenty", "Komprimovaná složka (metoda ZIP)", "Příjemce pošty"].iter().enumerate().for_each(|(i, t)| append(s, 10 + i as u32, t, false, true));
                send_without_zip(m, s);
            }
            assert_eq!([send, other].map(|s| (0..count(s)).map(|k| info_of(s, k, MIIM_ID).unwrap().wID).collect::<Vec<_>>()), [vec![10, 12], vec![10, 11, 12]]);
            let _ = DestroyMenu(m);
        }
    }

    #[test]
    fn a_submenu_of_eight_is_no_separator() {
        unsafe {
            let m = CreatePopupMenu().unwrap();
            sep(m);
            append(m, 1, "a", false, true);
            sep(m);
            sep(m);
            let s = submenu(m, "Štítky");
            for i in 0..9 {
                append(s, 10 + i, "x", false, true);
            }
            sep(m);
            tidy_separators(m);
            assert_eq!(count(m), 3, "a, one separator, the submenu");
            let _ = DestroyMenu(m);
        }
    }
}
