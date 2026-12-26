//! Drops onto the window, and drags with the right button. Files dropped onto a folder go through
//! fm's own operations, so they can be undone, and what the drop will do is worked out from the
//! paths alone: hovering never asks a disk, which may be a dead network drive. Everything without
//! a path (files from a mail or an archive, a link from a browser) and drops onto a program or an
//! archive are done by the shell's own drop target. Folders spring open the way Finder's do.
//! Dropping onto a tag in the sidebar tags the items, onto Koš it recycles them.
use crate::app::{App, Hit, Loc, View};
use crate::geom::Rect;
use crate::panes;
use crate::shell::ops;
use crate::shellns::ShellId;
use crate::sidebar::Row;
use std::{
    cell::RefCell,
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HGLOBAL, HWND, LPARAM, POINT, POINTL, S_OK, WPARAM},
    Graphics::Gdi::ScreenToClient,
    System::{
        Com::*,
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
        Ole::*,
        SystemServices::{MK_CONTROL, MK_LBUTTON, MK_RBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS},
    },
    UI::{
        Input::KeyboardAndMouse::{GetKeyState, VK_DOWN, VK_MENU, VK_RETURN},
        Shell::*,
        WindowsAndMessaging::*,
    },
};
use windows_core::{Interface, PCWSTR, Ref, Result, implement};

pub const TIMER: usize = 0xD0;
/// Hover time before a folder opens under the dragged items (Finder's default is about this).
const SPRING: Duration = Duration::from_millis(750);

#[derive(Clone, PartialEq, Debug)]
enum Want {
    None,
    /// Into this folder.
    Path(PathBuf),
    /// Onto this item (a program, a .zip): what happens is up to it.
    Item(PathBuf),
    Bin,
    /// Into a place without a path (a phone): its own drop target does it.
    Shell(ShellId),
    Tag(usize),
    /// Folders among the favourites, before this one.
    Pin(usize),
    Shelf,
}

struct Cur {
    /// The tab whose pane it is in.
    pane: u64,
    hit: Hit,
    want: Want,
    inner: Option<IDropTarget>,
    since: Instant,
    sprung: bool,
}

#[derive(Default)]
struct State {
    data: Option<IDataObject>,
    what: What,
    /// The tooltip next to the pointer, last set.
    tip: (i32, String),
    cur: Option<Cur>,
    helper: Option<IDropTargetHelper>,
    /// Last cursor position (client DIPs), key state and allowed effects, for the spring timer.
    at: (f32, f32),
    keys: u32,
    allowed: u32,
    /// The dragged folders, once somebody asked (a disk is).
    dirs: Option<Vec<PathBuf>>,
    /// The window over which files are that the shelf would take.
    shelf: Option<isize>,
}

/// Files that could go on the shelf are being dragged over this window.
pub fn offers_shelf(app: &App) -> bool {
    ST.with(|s| s.borrow().shelf == Some(app.hwnd.0 as isize))
}

/// Its own things do nothing there. The others stay where they are, which „link“ says.
fn for_shelf(what: &What, allowed: u32) -> u32 {
    if what.renamed || crate::shelf::dragging() || !crate::shelf::takes(&what.files) { 0 } else { allowed & LINK }
}

/// What is being dragged.
#[derive(Clone, Default)]
struct What {
    files: Rc<Vec<PathBuf>>,
    /// Something without paths that the shell can turn into files.
    other: bool,
    /// The files are to get other names than they have. fm knows those of deleted ones (`$R…` in the
    /// bin), for all others only Windows' own target gives them.
    renamed: bool,
    /// The one effect the source asks for, when it asks for one.
    wish: Option<u32>,
}

impl What {
    fn of(d: &IDataObject) -> What {
        // The shell's own objects say S_FALSE, no error, to what they do not have.
        let has = |f: PCWSTR| unsafe { d.QueryGetData(&any(crate::shell::effect_format(f))) } == S_OK;
        let files = hdrop_paths(d);
        let other = files.is_empty() && (unsafe { d.QueryGetData(&HDROP_FORMAT) }.is_ok() || [CFSTR_SHELLIDLIST, CFSTR_FILEDESCRIPTORW, CFSTR_FILEDESCRIPTORA, CFSTR_INETURLW].into_iter().any(has));
        let wish = crate::shell::effect_of(d, CFSTR_PREFERREDDROPEFFECT).map(|e| e.0).filter(|e| [COPY, MOVE, LINK].contains(e));
        What { files: Rc::new(files), other, renamed: has(CFSTR_FILENAMEMAPW), wish }
    }

    /// `possible`, for these: a shortcut to a deleted file leads nowhere.
    fn possible(&self, dir: &Path, allowed: u32) -> u32 {
        possible(&self.files, dir, if self.renamed { allowed & !LINK } else { allowed })
    }

    /// Whether this is one of them.
    fn itself(&self, p: &Path) -> bool {
        self.files.iter().any(|f| ops::same(f, p))
    }
}

const COPY: u32 = DROPEFFECT_COPY.0;
const MOVE: u32 = DROPEFFECT_MOVE.0;
const LINK: u32 = DROPEFFECT_LINK.0;

fn any(mut f: FORMATETC) -> FORMATETC {
    f.tymed = u32::MAX;
    f
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
    /// Sources that wait for the end of our work on their files.
    static WAITING: RefCell<Vec<(u64, IDataObjectAsyncCapability)>> = const { RefCell::new(Vec::new()) };
    /// A window of this process took the last drop (and recorded what it did).
    pub static TOOK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static RIGHT: RefCell<Right> = const { RefCell::new(Right::Up) };
}

/// Which of copy, move and link make sense for these files in `dir`. Only the paths are looked
/// at. (A move to where everything already is, or into itself, is no option.)
fn possible(files: &[PathBuf], dir: &Path, allowed: u32) -> u32 {
    let here = files.iter().all(|f| f.parent().is_some_and(|p| ops::same(p, dir)));
    let root = files.iter().any(|f| f.parent().is_none());
    let mut e = allowed & (COPY | MOVE | LINK);
    if into_itself(files, dir) {
        e &= LINK;
    }
    if here || root {
        e &= !MOVE;
    }
    e
}

/// `dir` is one of these or lies in one.
fn into_itself(files: &[PathBuf], dir: &Path) -> bool {
    let d = ops::key(dir);
    files.iter().any(|f| {
        let f = ops::key(f);
        d.strip_prefix(&f).is_some_and(|r| r.is_empty() || r.starts_with('\\') || f.ends_with('\\'))
    })
}

/// What the drop will do, by Explorer's rules: Ctrl copies, Shift moves, Alt or Ctrl+Shift makes
/// a shortcut, otherwise a move within one drive and a copy to another one.
fn effect_for(what: &What, dir: &Path, keys: u32, alt: bool, allowed: u32) -> u32 {
    if what.files.is_empty() {
        let e = if what.other { allowed } else { 0 };
        return [COPY, MOVE, LINK].into_iter().find(|w| e & w != 0).unwrap_or(0);
    }
    let can = what.possible(dir, allowed);
    let (ctrl, shift) = (keys & MK_CONTROL.0 != 0, keys & MK_SHIFT.0 != 0);
    if alt || ctrl && shift {
        return can & LINK;
    }
    if ctrl {
        return can & COPY;
    }
    if shift {
        return can & MOVE;
    }
    if keys & MK_RBUTTON.0 != 0 {
        // The menu asks, so anything possible is reason enough to take the drop.
        return [COPY, MOVE, LINK].into_iter().find(|w| can & w != 0).unwrap_or(0);
    }
    let same = what.files.first().and_then(|f| crate::fsys::root_key(f)) == crate::fsys::root_key(dir);
    let want = what.wish.unwrap_or(if same { MOVE } else { COPY });
    if want == MOVE && what.files.iter().all(|f| f.parent().is_some_and(|p| ops::same(p, dir))) {
        return 0; // Dropped where it already is.
    }
    if what.itself(dir) || into_itself(&what.files, dir) && what.files.iter().all(|f| f.parent().is_some()) {
        return 0; // Let go on its own row. A shortcut in there is made only for its keys.
    }
    [want, COPY, MOVE, LINK].into_iter().find(|w| can & w != 0).unwrap_or(0)
}

fn alt_down() -> bool {
    unsafe { GetKeyState(VK_MENU.0 as i32) < 0 }
}

pub fn register(hwnd: HWND) {
    let t: IDropTarget = Target { hwnd: hwnd.0 as isize }.into();
    unsafe {
        if let Err(e) = RegisterDragDrop(hwnd, &t) {
            crate::prefs::log(&format!("RegisterDragDrop failed: {e}"));
        }
    }
}

pub fn revoke(hwnd: HWND) {
    unsafe {
        let _ = RevokeDragDrop(hwnd);
    }
}

#[implement(IDropTarget)]
struct Target {
    hwnd: isize,
}

impl Target {
    fn app(&self) -> Option<&'static mut App> {
        unsafe { crate::win::app_of(HWND(self.hwnd as *mut std::ffi::c_void)).as_mut() }
    }
}

fn client(app: &App, pt: &POINTL) -> (f32, f32) {
    let mut p = POINT { x: pt.x, y: pt.y };
    unsafe {
        let _ = ScreenToClient(app.hwnd, &mut p);
    }
    (p.x as f32 / app.scale, p.y as f32 / app.scale)
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> { crate::health::guard(|| {
        // OLE calls these from the message loop, outside wndproc: they count as one level of
        // nested() so a close during the shell's menu or dialogs waits until they return.
        let _busy = crate::win::Busy::new();
        let Some(app) = self.app() else { return Ok(()) };
        let data = data.cloned();
        let helper: Option<IDropTargetHelper> =
            unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok() };
        let allowed = unsafe { effect.as_ref().map(|e| e.0).unwrap_or(0) };
        let what = data.as_ref().map(What::of).unwrap_or_default();
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.data = data.clone();
            s.shelf = (for_shelf(&what, allowed) != 0).then_some(self.hwnd);
            s.what = what;
            s.tip = Default::default();
            s.helper = helper.clone();
            s.cur = None;
            s.dirs = None;
            s.allowed = allowed;
        });
        panes::each_shown(app, |a| a.hover = Hit::None);
        app.invalidate();
        unsafe {
            let _ = SetTimer(Some(app.hwnd), TIMER, 100, None);
        }
        let e = over(app, keys.0, pt, allowed);
        unsafe {
            if let Some(out) = effect.as_mut() {
                *out = DROPEFFECT(e);
            }
            if let (Some(h), Some(d)) = (&helper, &data) {
                let _ = h.DragEnter(app.hwnd, d, &POINT { x: pt.x, y: pt.y }, DROPEFFECT(e));
            }
        }
        Ok(())
    }) }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> { crate::health::guard(|| {
        let _busy = crate::win::Busy::new();
        let Some(app) = self.app() else { return Ok(()) };
        let allowed = unsafe { effect.as_ref().map(|e| e.0).unwrap_or(0) };
        let e = over(app, keys.0, pt, allowed);
        unsafe {
            if let Some(out) = effect.as_mut() {
                *out = DROPEFFECT(e);
            }
            if let Some(h) = ST.with(|s| s.borrow().helper.clone()) {
                let _ = h.DragOver(&POINT { x: pt.x, y: pt.y }, DROPEFFECT(e));
            }
        }
        Ok(())
    }) }

    fn DragLeave(&self) -> Result<()> { crate::health::guard(|| {
        let _busy = crate::win::Busy::new();
        tip(None, None, 0, &Want::None);
        let (cur, helper) = ST.with(|s| {
            let mut s = s.borrow_mut();
            s.data = None;
            s.what = What::default();
            (s.cur.take(), s.helper.take())
        });
        unsafe {
            if let Some(t) = cur.and_then(|c| c.inner) {
                let _ = t.DragLeave();
            }
            if let Some(h) = helper {
                let _ = h.DragLeave();
            }
        }
        if let Some(app) = self.app() {
            end(app);
        }
        Ok(())
    }) }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> { crate::health::guard(|| {
        let _busy = crate::win::Busy::new();
        TOOK.set(true);
        let Some(app) = self.app() else { return Ok(()) };
        let allowed = unsafe { effect.as_ref().map(|e| e.0).unwrap_or(0) };
        // The button is already up; which one it was is known from the last move. (The shell's
        // targets open their menu for anything but the left one.)
        let keys = keys.0 | ST.with(|s| s.borrow().keys) & (MK_LBUTTON.0 | MK_RBUTTON.0);
        let data = data.cloned();
        if let Some(d) = &data {
            // Some programs (archivers) have the files ready only now.
            let what = What::of(d);
            ST.with(|s| s.borrow_mut().what = what);
        }
        // Make sure the target matches the drop point, then take everything out of the state:
        // menus, dialogs and the shell's own Drop pump messages.
        let effect_now = over(app, keys, pt, allowed);
        let (cur, helper, what) = ST.with(|s| {
            let mut s = s.borrow_mut();
            s.data = None;
            s.tip = Default::default();
            (s.cur.take(), s.helper.take(), std::mem::take(&mut s.what))
        });
        end(app);
        // The picture under the pointer goes away first: a menu or a question may follow.
        if let (Some(h), Some(d)) = (helper, &data) {
            let _ = unsafe { h.Drop(d, &POINT { x: pt.x, y: pt.y }, DROPEFFECT(effect_now)) };
        }
        let mut result = 0;
        if let (Some(cur), Some(d)) = (cur, &data) {
            if effect_now != 0 {
                result = drop_here(app, cur, d, &what, keys, pt, effect_now, allowed);
            } else if let Some(t) = cur.inner {
                let _ = unsafe { t.DragLeave() };
            }
        }
        unsafe {
            if let Some(out) = effect.as_mut() {
                *out = DROPEFFECT(result);
            }
        }
        if let Some(app) = self.app() {
            app.invalidate();
        }
        Ok(())
    }) }
}

/// Does the drop and returns what the source is told. A move is reported as done (the shell's
/// "optimized move"), or the source would delete the files itself.
#[allow(clippy::too_many_arguments)]
fn drop_here(app: &mut App, mut cur: Cur, d: &IDataObject, what: &What, keys: u32, pt: &POINTL, mut effect: u32, allowed: u32) -> u32 {
    let files = what.files.to_vec();
    // A shortcut is what it points to: Windows would let two files of one name replace each other
    // in the folder or archive behind it.
    if let Want::Item(p) = &cur.want
        && ext(p) == "lnk"
        && !files.is_empty()
    {
        let to = linked(p.clone(), folder_there);
        if !matches!(to, Ok(Want::Item(_)))
            && let Some(t) = cur.inner.take()
        {
            let _ = unsafe { t.DragLeave() };
        }
        let to = match to {
            Ok(to) => to,
            Err(e) => {
                app.fail(&crate::app::describe_io(&std::io::Error::from_raw_os_error(e as i32)));
                return 0;
            }
        };
        if matches!(to, Want::None) {
            app.fail("Složka, na kterou zástupce vede, tu už není.");
            return 0;
        }
        if let Want::Path(dir) = &to {
            effect = effect_for(what, dir, keys, alt_down(), allowed);
            if effect == 0 {
                return 0;
            }
        }
        cur.want = to;
    }
    match (&cur.want, cur.inner) {
        (Want::Tag(i), _) => {
            let name = crate::theme::TAGS[*i].1;
            crate::shell::tagged(app, crate::tags::add(&files, *i), Some(format!("Štítek {name}: {}", ops::items(files.len()))));
            LINK & allowed
        }
        (Want::Pin(at), _) => {
            let dirs = ST.with(|s| s.borrow_mut().dirs.take()).unwrap_or_default();
            crate::sidebar::pin(app, *at, &dirs);
            effect
        }
        (Want::Shelf, _) => {
            let n = files.len();
            crate::shelf::add(app, files, n);
            LINK
        }
        (Want::Bin, _) => {
            if app.prefs.ask_delete && !crate::shell::sure(app, &files) {
                return 0;
            }
            let owner = app.hwnd;
            handed_over(d, MOVE, |after| crate::shell::discard(owner, files, false, after))
        }
        (Want::Path(dir), _) if !files.is_empty() => {
            let mut e = effect;
            if keys & MK_RBUTTON.0 != 0 {
                let can = choices(what.possible(dir, allowed));
                let labels: Vec<_> = can.iter().map(|c| (c.1.to_string(), false)).collect();
                match crate::shell::pick_menu(app, &labels, POINT { x: pt.x, y: pt.y }).map(|k| can[k].0) {
                    Some(picked) if picked != 0 => e = picked,
                    _ => return 0,
                }
            }
            if what.renamed && !files.iter().all(|p| crate::undo::deleted(p)) {
                return by_windows(app.hwnd, d, &files, dir, e);
            }
            let (owner, dir) = (app.hwnd, dir.clone());
            let select = crate::shell::select_made(dir.clone(), Instant::now());
            let shelf = crate::shelf::dropped(&files, e == MOVE);
            handed_over(d, e, |after| {
                let after: crate::undo::After = Box::new(move |mut app, r| {
                    after(None, r);
                    if let Some(f) = shelf {
                        f(app.as_deref_mut(), r);
                    }
                    select(app, r);
                });
                match e {
                    LINK => crate::shell::make_links(owner, files, dir, after),
                    _ => crate::shell::transfer(owner, files, dir, e == MOVE, after),
                }
            })
        }
        (want, inner) => {
            let place = match want {
                Want::Path(p) => crate::shell::folder_target(app.hwnd, p),
                _ => inner,
            };
            let Some(t) = place else { return 0 };
            let zip = match want {
                Want::Item(p) if crate::open::archive_type(p) => Some(p.clone()),
                Want::Shell(id) => crate::shellns::archive_of(id),
                _ => None,
            };
            // Windows would drop the second one without a word.
            let busy = || crate::archive::packing().then(|| "Jiný archiv se ještě balí. Zkuste to za chvíli.".to_string());
            if let Some(why) = zip.as_ref().and_then(|_| busy().or_else(|| crate::archive::twins(&files))) {
                let _ = unsafe { t.DragLeave() };
                app.fail(&why);
                return 0;
            }
            let zip = zip.map(|z| (crate::archive::before(&z), z));
            let mut e = DROPEFFECT(allowed);
            let ok = unsafe {
                if matches!(want, Want::Path(_)) {
                    let _ = t.DragEnter(d, MODIFIERKEYS_FLAGS(keys), *pt, &mut e);
                    e = DROPEFFECT(allowed);
                }
                t.Drop(d, MODIFIERKEYS_FLAGS(keys), *pt, &mut e).is_ok()
            };
            if !ok {
                return 0;
            }
            // A program only opens what it was given; the others changed something.
            let opens = matches!(want, Want::Item(p) if ["exe", "bat", "cmd"].contains(&ext(p).as_str()));
            if let (Some((before, z)), true) = (zip, e.0 != 0) {
                let shown = crate::shellns::relist(app);
                crate::archive::dropped(app.hwnd, files, z, before, move || shown.send(None));
            } else if !opens && (e.0 != 0 || crate::shell::moved_away(d)) {
                crate::undo::barrier("přetažení");
            }
            e.0
        }
    }
}

/// Where a drop on the shortcut `p` goes: into a folder (`Want::None` when it is not there any
/// more), or onto a file (the shortcut itself where it names none). Err: its drive cannot be reached
/// and why (an error of Windows), nothing is started there. `there`: as `folder_there`.
fn linked(p: PathBuf, there: impl Fn(&Path) -> std::result::Result<bool, u32> + Send + 'static) -> std::result::Result<Want, u32> {
    use crate::{bg::within, fsys::hung, shell::DRAG_WAIT};
    const SILENT: u32 = 1460;
    let (lnk, start) = (p.clone(), Instant::now());
    let to = within(DRAG_WAIT, move || crate::shell::link_folder(&lnk).ok_or_else(|| crate::shell::link_target(&lnk))).ok_or(SILENT)?;
    let known = to.clone().unwrap_or_else(|file| file.unwrap_or(p.clone()));
    if hung(&known) {
        return Err(SILENT);
    }
    let Ok(dir) = to else { return Ok(Want::Item(known)) };
    let now = within(DRAG_WAIT.saturating_sub(start.elapsed()), move || match there(&dir) {
        Ok(true) => Ok(Want::Path(dir)),
        // (A stick may have another letter now.)
        no @ (Ok(_) | Err(15)) => crate::shell::link_moved(&p).filter(|d| d.is_dir()).map_or(no.map(|_| Want::None), |d| Ok(Want::Path(d))),
        Err(e) => Err(e),
    });
    // A disk that is still waking up: the operation waits for it, as with any other folder.
    now.unwrap_or_else(|| if hung(&known) { Err(SILENT) } else { Ok(Want::Path(known)) })
}

/// Whether there is a folder at `dir`: only what the disk itself says about it counts as a no. Err:
/// there is no way to the disk, and why.
pub fn folder_there(dir: &Path) -> std::result::Result<bool, u32> {
    match std::fs::metadata(dir) {
        Ok(m) => Ok(m.is_dir()),
        Err(e) => crate::fsys::Ways::default().blocked(dir).map_or(Ok(!matches!(e.raw_os_error(), Some(2 | 3))), Err),
    }
}

/// Files that only Windows can give their names, into `dir`.
fn by_windows(owner: HWND, d: &IDataObject, files: &[PathBuf], dir: &Path, e: u32) -> u32 {
    let Some(t) = crate::shell::folder_target(owner, dir) else { return 0 };
    if crate::undo::out_of_bin(files, Some(dir), || unsafe { crate::shellns::put(&t, d, e == MOVE) }).is_err() {
        return 0;
    }
    if crate::shell::effect_of(d, CFSTR_LOGICALPERFORMEDDROPEFFECT).is_some_and(|e| e.0 != 0) {
        crate::undo::barrier("přetažení");
    }
    // A move is complete.
    if e == MOVE { 0 } else { e }
}

/// The right button's menu, by what is possible.
fn choices(can: u32) -> Vec<(u32, &'static str)> {
    [(COPY, "Kopírovat sem"), (MOVE, "Přesunout sem"), (LINK, "Vytvořit zástupce"), (0, "Zrušit")].into_iter().filter(|c| c.0 == 0 || can & c.0 != 0).collect()
}

/// Starts an operation on files that belong to the drag's source. The source learns the result
/// when the work ends; one that cannot wait for that (an archiver removes its temporary files as
/// soon as the drop returns) is held until then.
fn handed_over(d: &IDataObject, e: u32, start: impl FnOnce(crate::undo::After)) -> u32 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    crate::shelf::dropped_here();
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    // What the source may still do: nothing after a move, that one is complete.
    let told = if e == MOVE { 0 } else { e };
    let waits = d.cast::<IDataObjectAsyncCapability>().ok().filter(|a| unsafe { a.GetAsyncMode().is_ok_and(|y| y.as_bool()) && a.StartOperation(None).is_ok() });
    crate::shell::set_effect(d, CFSTR_PERFORMEDDROPEFFECT, DROPEFFECT(told));
    crate::shell::set_effect(d, CFSTR_LOGICALPERFORMEDDROPEFFECT, DROPEFFECT(e));
    let own = crate::win::windows().iter().any(|h| unsafe { crate::win::app_of(*h).as_ref() }.is_some_and(|a| matches!(a.drag, crate::app::Drag::Out)));
    let hold = waits.is_none() && !own;
    if let Some(a) = waits {
        WAITING.with(|w| w.borrow_mut().push((id, a)));
    }
    let over = Arc::new(AtomicBool::new(false));
    let flag = over.clone();
    crate::progress::held(hold, || start(Box::new(move |_, r| {
        flag.store(true, Ordering::Relaxed);
        let a = WAITING.with(|w| {
            let mut w = w.borrow_mut();
            w.iter().position(|x| x.0 == id).map(|i| w.remove(i).1)
        });
        if let Some(a) = a {
            let hr = if r.facts.is_empty() { windows::Win32::Foundation::E_ABORT } else { windows::Win32::Foundation::S_OK };
            let _ = unsafe { a.EndOperation(hr, None, told) };
        }
    })));
    while hold && !over.load(Ordering::Relaxed) {
        pump(50);
    }
    told
}

/// Lets the window live for up to `ms` while something is waited for.
fn pump(ms: u32) {
    unsafe {
        MsgWaitForMultipleObjects(None, false, ms, QS_ALLINPUT);
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT {
                PostQuitMessage(msg.wParam.0 as i32);
                return;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn end(app: &mut App) {
    unsafe {
        let _ = KillTimer(Some(app.hwnd), TIMER);
    }
    panes::each_shown(app, |a| a.drop_hl = None);
    ST.with(|s| s.borrow_mut().shelf = None);
    app.invalidate();
}

/// The text next to the pointer ("Přesunout do Faktury"), as Explorer's own targets set it. An
/// effect of 0 leaves the plain "no" sign.
fn tip(app: Option<&App>, data: Option<&IDataObject>, e: u32, want: &Want) {
    // The sidebar's own name for the place ("Dokumenty"), or simply the folder's.
    let place = |p: &Path| {
        let named = app.and_then(|a| {
            a.side_rows.iter().find_map(|r| match r {
                Row::Item { loc: Loc::Folder(d), label, .. } if d == p => Some(label.clone()),
                _ => None,
            })
        });
        named.unwrap_or_else(|| ops::name(p))
    };
    let (kind, text, arg) = match (want, e) {
        (_, 0) => (DROPIMAGE_INVALID, "", String::new()),
        (Want::Tag(i), _) => (DROPIMAGE_LABEL, "Přidat štítek %1", crate::theme::TAGS[*i].1.to_string()),
        (Want::Pin(_), _) => (DROPIMAGE_LINK, "Přidat do oblíbených", String::new()),
        (Want::Shelf, _) => (DROPIMAGE_LINK, crate::shelf::PUT, String::new()),
        (Want::Bin, _) => (DROPIMAGE_MOVE, "Přesunout do koše", String::new()),
        (Want::Path(p), COPY) => (DROPIMAGE_COPY, "Kopírovat do %1", place(p)),
        (Want::Path(p), MOVE) => (DROPIMAGE_MOVE, "Přesunout do %1", place(p)),
        (Want::Path(p), _) => (DROPIMAGE_LINK, "Vytvořit zástupce v %1", place(p)),
        _ => return,
    };
    let now = (kind.0, format!("{text}{arg}"));
    let data = data.cloned().or_else(|| ST.with(|s| s.borrow().data.clone()));
    let (Some(d), true) = (data, ST.with(|s| std::mem::replace(&mut s.borrow_mut().tip, now.clone()) != now)) else { return };
    let mut t = DROPDESCRIPTION { r#type: kind, ..Default::default() };
    let mut m = [0u16; 260];
    for (o, c) in m.iter_mut().zip(text.encode_utf16()) {
        *o = c;
    }
    t.szMessage = m;
    m = [0u16; 260];
    // "%" starts a placeholder here too.
    for (o, c) in m[..259].iter_mut().zip(arg.replace('%', "%%").encode_utf16()) {
        *o = c;
    }
    t.szInsert = m;
    crate::shell::set_data(&d, CFSTR_DROPDESCRIPTION, &t);
}

/// Resolves the target under the cursor, switches inner targets when it changed, and returns the
/// effect to show.
fn over(app: &mut App, keys: u32, pt: &POINTL, allowed: u32) -> u32 {
    let (x, y) = client(app, pt);
    let (pane, (hit, want, hl)) = panes::with_pane(app, panes::at(app, x, y), |a| {
        autoscroll(a, x, y);
        (a.tab().id, resolve(a, x, y))
    });
    let data = ST.with(|s| {
        let mut s = s.borrow_mut();
        s.at = (x, y);
        s.keys = keys;
        s.allowed = allowed;
        s.data.clone()
    });
    let same = ST.with(|s| s.borrow().cur.as_ref().is_some_and(|c| c.pane == pane && c.hit == hit && c.want == want));
    let what = ST.with(|s| s.borrow().what.clone());
    let mut effect = DROPEFFECT(allowed);
    if same {
        let inner = ST.with(|s| s.borrow().cur.as_ref().and_then(|c| c.inner.clone()));
        if let Some(t) = inner {
            unsafe {
                if t.DragOver(MODIFIERKEYS_FLAGS(keys), *pt, &mut effect).is_err() {
                    effect = DROPEFFECT_NONE;
                }
            }
        }
    } else {
        let old = ST.with(|s| s.borrow_mut().cur.take());
        if let Some(t) = old.and_then(|c| c.inner) {
            unsafe {
                let _ = t.DragLeave();
            }
        }
        let target = match &want {
            Want::Item(p) => crate::shell::drop_target(app.hwnd, p),
            Want::Shell(id) => crate::shellns::drop_target(app.hwnd, id),
            _ => None,
        };
        let inner = target.zip(data.as_ref()).and_then(|(t, d)| unsafe { t.DragEnter(d, MODIFIERKEYS_FLAGS(keys), *pt, &mut effect).ok().map(|_| t) });
        ST.with(|s| {
            s.borrow_mut().cur = Some(Cur {
                pane,
                hit,
                want: want.clone(),
                inner,
                since: Instant::now(),
                sprung: false,
            })
        });
    }
    let e = match &want {
        Want::None => 0,
        // Deleted files: a favourite or a tag would hold on to their path in the bin.
        Want::Tag(_) | Want::Pin(_) if what.renamed => 0,
        Want::Tag(_) if what.files.is_empty() => 0,
        Want::Tag(_) | Want::Pin(_) if allowed & LINK != 0 => LINK,
        Want::Tag(_) | Want::Pin(_) => allowed & COPY,
        Want::Shelf => for_shelf(&what, allowed),
        Want::Bin if what.renamed || what.files.is_empty() || what.files.iter().any(|f| f.parent().is_none()) => 0,
        Want::Bin => allowed & MOVE,
        Want::Path(p) if crate::fsys::busy(p) => 0,
        Want::Path(p) => effect_for(&what, p, keys, alt_down(), allowed),
        // A shortcut would go where it leads to, a program would start with itself.
        Want::Item(p) if what.itself(p) => 0,
        Want::Item(_) | Want::Shell(_) => {
            if ST.with(|s| s.borrow().cur.as_ref().is_some_and(|c| c.inner.is_some())) {
                effect.0
            } else {
                0
            }
        }
    };
    if !matches!(want, Want::Item(_) | Want::Shell(_)) {
        tip(Some(app), data.as_ref(), e, &want);
    }
    panes::each_shown(app, |a| {
        let hl = hl.filter(|_| e != 0 && a.tab().id == pane);
        if a.drop_hl != hl {
            a.drop_hl = hl;
            a.invalidate();
        }
    });
    e
}

/// Spring-loaded folders: called from the window's timer while a drag hovers over us.
pub fn tick(app: &mut App) {
    // The sidebar or the list may have changed under the pointer: only what is there now opens.
    let at = ST.with(|s| s.borrow().at);
    let (pane, (hit, want, _)) = panes::with_pane(app, panes::at(app, at.0, at.1), |a| (a.tab().id, resolve(a, at.0, at.1)));
    let Some(k) = panes::shown(app).find(|&k| app.tabs[k].id == pane) else { return };
    let springs = panes::with_pane(app, k, |a| springs(a, hit));
    let due = ST.with(|s| {
        let mut s = s.borrow_mut();
        let Some(c) = s.cur.as_mut() else { return None };
        if c.pane != pane || c.hit != hit || c.want != want {
            return Some(false);
        }
        if c.sprung || c.since.elapsed() < SPRING || !springs || matches!(&want, Want::Path(p) if crate::fsys::busy(p)) {
            return None;
        }
        c.sprung = true;
        Some(true)
    });
    let Some(open) = due else { return };
    if !open {
        again(app);
        return;
    }
    panes::with_pane(app, k, |a| spring(a, hit));
    app.invalidate();
    again(app);
}

/// Goes into what was held long enough, in the pane where it is.
fn spring(app: &mut App, hit: Hit) {
    match hit {
        Hit::Row(i) if app.tab().view == View::Columns => {
            app.tab_mut().sel.select_only(i);
            crate::views::sync_columns(app);
        }
        Hit::Row(i) => {
            if let Some(l) = crate::shellns::loc_of(app, i) {
                app.go(l);
            }
        }
        Hit::ColRow(k, r) => crate::views::column_click(app, k, Some(r)),
        Hit::SideRow(k) => {
            if let Some(Row::Item { loc, .. }) = app.side_rows.get(k) {
                let loc = loc.clone();
                app.go(loc);
            }
        }
        Hit::Tab(k) => app.switch_tab(k),
        Hit::Crumb(k) => {
            if let Some(l) = crate::paint::crumb_path(app, k) {
                app.go(l);
            }
        }
        _ => {}
    }
}

/// Resolves the last place again, so that the highlight and the target follow new contents.
fn again(app: &mut App) {
    let (at, keys, allowed) = ST.with(|s| {
        let s = s.borrow();
        (s.at, s.keys, s.allowed)
    });
    let pt = POINTL {
        x: (at.0 * app.scale) as i32,
        y: (at.1 * app.scale) as i32,
    };
    let mut p = POINT { x: pt.x, y: pt.y };
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(app.hwnd, &mut p);
    }
    over(app, keys, &POINTL { x: p.x, y: p.y }, allowed);
}

fn springs(app: &App, hit: Hit) -> bool {
    match hit {
        Hit::Row(i) => app.tab().entries.get(i).is_some_and(|e| e.is_dir),
        Hit::ColRow(..) => true, // resolve() only keeps folder rows as ColRow targets
        Hit::SideRow(k) => matches!(app.side_rows.get(k), Some(Row::Item { loc: Loc::Folder(_), .. })),
        Hit::Tab(k) => k != crate::panes::start(&app.tabs, app.cur),
        Hit::Crumb(_) => true,
        _ => false,
    }
}

fn autoscroll(app: &mut App, x: f32, y: f32) {
    if app.sidebar_on && app.lay.sidebar.contains(x, y) {
        return crate::tree::drag_scroll(app, y);
    }
    let b = app.lay.body;
    if !b.contains(x, y) || app.tab().view == View::Columns {
        return;
    }
    const EDGE: f32 = 24.0;
    let (at, from, to) = if app.tab().view.sideways() { (x, b.x, b.r()) } else { (y, b.y, b.b()) };
    let d = if at < from + EDGE {
        -(from + EDGE - at) * 0.5
    } else if at > to - EDGE {
        (at - (to - EDGE)) * 0.5
    } else {
        0.0
    };
    if d != 0.0 {
        let before = app.tab().scroll;
        app.tab_mut().scroll += d;
        app.clamp_scroll();
        if app.tab().scroll != before {
            app.invalidate();
        }
    }
}

fn ext(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Items that take drops themselves (Explorer: drop onto an app opens the files with it).
fn takes_drops(p: &Path) -> bool {
    matches!(ext(p).as_str(), "exe" | "zip" | "bat" | "cmd" | "lnk") && !crate::fsys::busy(p)
}

/// What is under (x, y): the hit, what a drop there does, and what to highlight (`true` = the
/// whole folder view rather than one item).
fn resolve(app: &App, x: f32, y: f32) -> (Hit, Want, Option<(Rect, bool)>) {
    // Where a drop onto `loc` goes. „Polička“ takes files; duplicates and „Domů“ never do.
    let into = |loc: &Loc| match loc {
        Loc::Folder(p) => Want::Path(p.clone()),
        Loc::Shell { id, .. } if crate::shellns::is_recycle_bin(id) => Want::Bin,
        Loc::Shell { id, .. } => Want::Shell(id.clone()),
        Loc::Shelf => Want::Shelf,
        _ => Want::None,
    };
    // A sheet over the window has the mouse.
    if app.sheet_open() {
        return (Hit::None, Want::None, None);
    }
    let here = || match into(&app.tab().loc) {
        Want::None => (Hit::None, Want::None, None),
        w => (Hit::Empty, w, Some((app.lay.body, true))),
    };
    let column = |k: usize| match crate::views::pane(app, k).map(|p| into(&p.loc())) {
        None | Some(Want::None) => (Hit::None, Want::None, None),
        Some(w) => (Hit::ColEmpty(k), w, Some((crate::views::col_rect(app, k), true))),
    };
    if let Some((at, line)) = crate::sidebar::pin_slot(app, x, y)
        && !ST.with(|s| {
            let mut s = s.borrow_mut();
            let files = s.what.files.clone();
            s.dirs.get_or_insert_with(|| dragged_dirs(&files)).is_empty()
        })
    {
        return (Hit::None, Want::Pin(at), Some((line, false)));
    }
    if crate::sidebar::moving() {
        return (Hit::None, Want::None, None);
    }
    if let Some(r) = crate::shelfbar::chip(app).filter(|r| r.contains(x, y)) {
        return (Hit::Shelf(crate::shelfbar::Part::Body), Want::Shelf, Some((r, false)));
    }
    let h = app.hit(x, y);
    match h {
        Hit::Row(i) => {
            let t = app.tab();
            let Some(e) = t.entries.get(i) else { return here() };
            // Deleted items have paths too, of the Bin's own files: nothing goes into those.
            if into(&t.loc) == Want::Bin {
                return here();
            }
            if t.bin_row(i) {
                return (h, Want::Bin, Some((app.item_rect(i), false)));
            }
            if let (Some(id), None) = (&e.shell, &e.full) {
                return if e.is_dir { (h, Want::Shell(id.clone()), Some((app.item_rect(i), false))) } else { here() };
            }
            let p = t.path_of(i);
            // A place that only shows its files gives nothing to them either (an archive would change).
            if e.is_dir || takes_drops(&p) && !t.loc.only_shows() {
                (h, if e.is_dir { Want::Path(p) } else { Want::Item(p) }, Some((app.item_rect(i), false)))
            } else {
                here()
            }
        }
        Hit::ColRow(k, r) => {
            let Some(pane) = crate::views::pane(app, k) else { return here() };
            match pane.entries.get(r).filter(|e| e.is_dir).map(|e| e.path_in(&pane.dir)) {
                Some(p) if p.is_absolute() && into(&pane.loc()) != Want::Bin => (h, Want::Path(p), Some((crate::views::col_row_rect(app, k, r), false))),
                _ => column(k),
            }
        }
        Hit::ColEmpty(k) => column(k),
        Hit::SideRow(k) => {
            let r = crate::paint::side_row_rect(app, k);
            match app.side_rows.get(k) {
                Some(Row::Item { loc: loc @ (Loc::Folder(_) | Loc::Shell { .. }), .. }) => (h, into(loc), Some((r, false))),
                Some(Row::Tag(i)) => (h, Want::Tag(*i), Some((r, false))),
                _ => (Hit::None, Want::None, None),
            }
        }
        Hit::Tab(k) | Hit::TabClose(k) => match app.tabs.get(crate::panes::landing(&app.tabs, k)).map_or(Want::None, |t| into(&t.loc)) {
            Want::None => (Hit::Tab(k), Want::None, None),
            w => (Hit::Tab(k), w, crate::paint::tab_rect(app, k).map(|r| (r, false))),
        },
        Hit::Crumb(k) => match crate::paint::crumb_path(app, k) {
            Some(l @ (Loc::Folder(_) | Loc::Shell { .. })) => (h, into(&l), crate::paint::crumb_rect(app, k).map(|r| (r, false))),
            _ => (Hit::None, Want::None, None),
        },
        Hit::Progress | Hit::ProgressBtn(..) | Hit::ProgressCard => (Hit::None, Want::None, None),
        Hit::Shelf(_) => (Hit::Shelf(crate::shelfbar::Part::Body), Want::Shelf, app.lay.shelf.map(|r| (r.inset(4.0, 4.0), false))),
        Hit::Empty | Hit::Header(_) | Hit::HeaderMenu(_) => here(),
        _ if app.lay.body.contains(x, y) => here(),
        _ => (Hit::None, Want::None, None),
    }
}

const HDROP_FORMAT: FORMATETC = FORMATETC {
    cfFormat: CF_HDROP.0,
    ptd: std::ptr::null_mut(),
    dwAspect: DVASPECT_CONTENT.0,
    lindex: -1,
    tymed: TYMED_HGLOBAL.0 as u32,
};

/// The folders among what is dragged; none when it is a lot or their disk takes its time.
fn dragged_dirs(files: &[PathBuf]) -> Vec<PathBuf> {
    let mut v = files.to_vec();
    if v.len() > 20 || v.iter().any(|p| crate::fsys::busy(p)) {
        return Vec::new();
    }
    // Tests share the machine with builds; their folders are always there.
    crate::bg::within(if cfg!(test) { Duration::from_secs(60) } else { Duration::from_millis(300) }, move || {
        v.retain(|p| p.is_dir());
        v
    })
    .unwrap_or_default()
}
/// File paths in a data object (CF_HDROP); empty for virtual items such as a browser's image.
pub fn hdrop_paths(d: &IDataObject) -> Vec<PathBuf> {
    unsafe {
        let Ok(mut m) = d.GetData(&HDROP_FORMAT) else { return Vec::new() };
        let out = drop_files(HDROP(m.u.hGlobal.0));
        ReleaseStgMedium(&mut m);
        out
    }
}

/// DragQueryFileW counts from the start for every item, which takes seconds for thousands of
/// them: the list is read directly.
pub fn drop_files(h: HDROP) -> Vec<PathBuf> {
    unsafe {
        let mem = HGLOBAL(h.0);
        let size = GlobalSize(mem);
        let p = GlobalLock(mem) as *const u8;
        if p.is_null() {
            return Vec::new();
        }
        let bytes = std::slice::from_raw_parts(p, size);
        let mut out = Vec::new();
        if size >= std::mem::size_of::<DROPFILES>() {
            let head = (p as *const DROPFILES).read_unaligned();
            let rest = bytes.get(head.pFiles as usize..).unwrap_or_default();
            if head.fWide.as_bool() {
                let text: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                out = text.split(|&c| c == 0).take_while(|n| !n.is_empty()).map(|n| PathBuf::from(OsString::from_wide(n))).collect();
            } else {
                // Only very old programs.
                let n = DragQueryFileW(h, u32::MAX, None);
                for i in 0..n {
                    let mut buf = vec![0u16; DragQueryFileW(h, i, None) as usize + 1];
                    let len = DragQueryFileW(h, i, Some(&mut buf)) as usize;
                    out.push(OsString::from_wide(&buf[..len]).into());
                }
            }
        }
        let _ = GlobalUnlock(mem);
        out.iter().map(|p| crate::shell::long_form(p)).collect()
    }
}

// ---- dragging with the right button ----------------------------------------------------------------

enum Right {
    Up,
    /// Pressed on this item: a drag starts past 4 px, otherwise the menu opens on release.
    Down((f32, f32), PathBuf),
    /// It was a drag: a release that still arrives (Esc ended it) opens no menu.
    Dragged,
}

/// The right button went down.
pub fn right_down(app: &App, x: f32, y: f32) {
    let now = match app.hit(x, y) {
        Hit::Row(i) if !app.sheet_open() && !crate::win::renaming(app) => Right::Down((x, y), app.tab().path_of(i)),
        _ => Right::Up,
    };
    RIGHT.with(|r| *r.borrow_mut() = now);
}

/// The pointer moved; `held`: with the right button down. True when that was a drag.
pub fn right_move(app: &mut App, x: f32, y: f32, held: bool) -> bool {
    let path = RIGHT.with(|r| {
        let mut r = r.borrow_mut();
        match &*r {
            Right::Down(at, p) if held => ((x - at.0).powi(2) + (y - at.1).powi(2) > 16.0).then(|| p.clone()),
            Right::Down(..) => {
                *r = Right::Up;
                None
            }
            _ => None,
        }
    });
    let Some(path) = path else { return false };
    RIGHT.with(|r| *r.borrow_mut() = Right::Dragged);
    let t = app.tab();
    let Some(i) = (0..t.entries.len()).find(|&i| t.path_of(i) == path) else { return false };
    crate::shell::drag_out(app, i);
    app.flush_deferred();
    true
}

/// The right button went up: false when that ends a drag, so no menu opens.
pub fn right_up() -> bool {
    RIGHT.with(|r| !matches!(std::mem::replace(&mut *r.borrow_mut(), Right::Up), Right::Dragged))
}

/// `--dev-drop SRC WHERE HOLD_MS drop|leave [--dev-out FILE]`: drives this drop target the way
/// OLE would (DragEnter, DragOver every 50 ms, Drop or DragLeave) without synthesizing input.
/// WHERE is `row:N`, `beside:N` (the other pane, `-` its empty part), `tag:N`, `fav:N`, `side:LABEL`, `bin`, `shelf` (its bar, or the place for the first file) or `empty`; SRC may name more files, split by `|`, or be `clipboard`,
/// `shelf` (a drag of its bar) or `zip:ARCHIVE` (what is inside it); `menu:N` instead of `drop` drops with the right button and picks the Nth choice.
/// `--dev-mods N` holds MK_ keys, `--dev-allow N` is what the source allows (all). Results go to FILE.
pub fn dev(app: &mut App, args: &[String]) -> String {
    let val = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let Some(i) = args.iter().position(|a| a == "--dev-drop") else { return String::new() };
    let (Some(src), Some(at), Some(hold), Some(mode)) =
        (args.get(i + 1), args.get(i + 2), args.get(i + 3), args.get(i + 4))
    else {
        return String::new();
    };
    let out = val("--dev-out");
    let mut log = String::new();
    let hold: u64 = hold.parse().unwrap_or(0);
    let p = if let Some(n) = at.strip_prefix("row:").and_then(|n| n.parse::<usize>().ok()) {
        let r = app.item_rect(n);
        (r.x + 12.0, r.cy())
    } else if let Some(n) = at.strip_prefix("beside:") {
        // Row N of the other pane, or its empty part.
        let n = n.parse::<usize>().ok();
        panes::beside(app, |a| n.map_or((a.lay.body.cx(), a.lay.body.b() - 8.0), |n| (a.item_rect(n).x + 12.0, a.item_rect(n).cy()))).unwrap_or_default()
    } else if ["tag:", "side:", "bin"].iter().any(|k| at.starts_with(k)) {
        let row = |r: &Row| match r {
            Row::Tag(t) => at.strip_prefix("tag:").is_some_and(|n| n.parse() == Ok(*t)),
            Row::Item { label, loc, .. } => at.strip_prefix("side:").is_some_and(|n| label.contains(n)) || at == "bin" && matches!(loc, Loc::Shell { id, .. } if crate::shellns::is_recycle_bin(id)),
            _ => false,
        };
        // (Never on another one: that may be a folder of the user's.)
        let Some(k) = app.side_rows.iter().position(row) else { return format!("no row {at}\n") };
        let r = crate::paint::side_row_rect(app, k);
        (r.cx(), r.cy())
    } else if let Some(n) = at.strip_prefix("fav:").and_then(|n| n.parse::<usize>().ok()) {
        // The edge above the N-th favourite, or below the last place.
        let r = crate::sidebar::pin_edge(app, n);
        (r.cx(), r.y)
    } else if at == "shelf" {
        app.lay.shelf.map_or((app.lay.status.r() - crate::paint::close_w(app) - 40.0, app.lay.status.cy()), |r| (r.x + 60.0, r.cy()))
    } else {
        let b = app.lay.body;
        (b.cx(), b.b() - 8.0)
    };
    let mut sp = POINT { x: (p.0 * app.scale) as i32, y: (p.1 * app.scale) as i32 };
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(app.hwnd, &mut sp);
    }
    let pt = POINTL { x: sp.x, y: sp.y };
    let inside = |zip: &str| {
        let ids: Vec<ShellId> = crate::shellns::list(app.hwnd, &ShellId::parse(zip)?, false).ok()?.into_iter().filter_map(|e| e.shell).collect();
        crate::shellns::ui_object(app.hwnd, &ids)
    };
    let data = if src == "clipboard" { unsafe { OleGetClipboard() }.ok() } else if let Some(z) = src.strip_prefix("zip:") { inside(z) } else if src == "shelf" { crate::shell::data_object(app.hwnd, &crate::shelf::paths()) } else { crate::shell::data_object(app.hwnd, &src.split('|').map(PathBuf::from).collect::<Vec<_>>()) };
    let Some(data) = data else {
        log += "no data object\n";
        if let Some(o) = out { let _ = std::fs::write(o, &log); }
        return log;
    };
    let t: IDropTarget = Target { hwnd: app.hwnd.0 as isize }.into();
    let menu = mode.strip_prefix("menu:").and_then(|n| n.parse::<usize>().ok());
    let mods = val("--dev-mods").and_then(|m| m.parse::<u32>().ok()).unwrap_or(0);
    let held = MODIFIERKEYS_FLAGS(mods | if menu.is_some() { MK_RBUTTON.0 } else { 1 });
    let all = val("--dev-allow").and_then(|n| n.parse().ok()).map_or(DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK, DROPEFFECT);
    crate::shelf::drag_begins(src == "shelf");
    let mut moved = false;
    unsafe {
        let mut e = all;
        let t0 = Instant::now();
        let _ = t.DragEnter(&data, held, pt, &mut e);
        log += &format!("enter effect={} hl={:?} in {} ms\n", e.0, app.drop_hl.map(|h| h.1), t0.elapsed().as_millis());
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(hold) {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(50));
            let mut e = all;
            let _ = t.DragOver(held, pt, &mut e);
        }
        log += &format!("loc after hold={:?}\n", app.tab().loc);
        if mode == "drop" || menu.is_some() {
            if let Some(n) = menu {
                for k in std::iter::repeat_n(VK_DOWN, n).chain([VK_RETURN]) {
                    let _ = PostMessageW(Some(app.hwnd), WM_KEYDOWN, WPARAM(k.0 as usize), LPARAM(0));
                }
            }
            let mut e = all;
            let r = t.Drop(&data, MODIFIERKEYS_FLAGS(mods), pt, &mut e);
            log += &format!("drop {:?} effect={}\n", r.is_ok(), e.0);
            moved = e.contains(DROPEFFECT_MOVE);
        } else {
            let _ = t.DragLeave();
            log += "leave\n";
        }
    }
    crate::shelf::drag_ends(&data, moved || crate::shell::moved_away(&data));
    log += &format!("hl after={:?}\n", app.drop_hl);
    if at.starts_with("tag:") {
        let sp = [PathBuf::from(src)];
        log += &format!("tag mask={}\n", crate::tags::mask(&sp[0]));
        crate::tags::clear(&sp); // dev runs must not leave tags behind
    }
    if let Some(o) = out {
        let _ = std::fs::write(o, &log);
    }
    log
}

#[cfg(test)]
mod tests {
    use super::*;

    fn what(files: &[&str]) -> What {
        What { files: Rc::new(files.iter().map(PathBuf::from).collect()), ..Default::default() }
    }

    #[test]
    fn effects_follow_explorer_without_asking_the_disk() {
        let all = COPY | MOVE | LINK;
        let (ctrl, shift, right) = (MK_CONTROL.0, MK_SHIFT.0, MK_RBUTTON.0);
        let f = what(&[r"Q:\a\x.txt"]);
        let e = |w: &What, dir: &str, keys, allowed| effect_for(w, Path::new(dir), keys, false, allowed);
        assert_eq!(e(&f, r"q:\b", 0, all), MOVE);
        assert_eq!(e(&f, r"R:\b", 0, all), COPY);
        assert_eq!(e(&f, r"Q:\b", ctrl, all), COPY);
        assert_eq!(e(&f, r"R:\b", shift, all), MOVE);
        assert_eq!(e(&f, r"Q:\b", ctrl | shift, all), LINK);
        assert_eq!(effect_for(&f, Path::new(r"Q:\b"), 0, true, all), LINK);
        // Where it already is: only a copy or a shortcut makes sense.
        assert_eq!(e(&f, r"Q:\A", 0, all), 0);
        assert_eq!(e(&f, r"Q:\a", ctrl, all), COPY);
        assert_eq!(e(&f, r"Q:\a", right, all), COPY);
        // A source that only lets its files be copied (an archiver).
        assert_eq!(e(&f, r"Q:\b", 0, COPY), COPY);
        assert_eq!(e(&f, r"Q:\b", shift, COPY), 0);
        // A folder into itself or below; a name that only starts the same is another folder.
        let d = what(&[r"Q:\a\dir"]);
        for keys in [0, ctrl, shift] {
            assert_eq!(e(&d, r"Q:\a\Dir", keys, COPY | MOVE), 0);
            assert_eq!(e(&d, r"Q:\a\dir\in", keys, COPY | MOVE), 0);
        }
        assert_eq!(e(&d, r"Q:\a\dir 2", 0, all), MOVE);
        // Not even where a shortcut is possible: that needs its keys, or the menu.
        let with = what(&[r"Q:\a\x.txt", r"Q:\a\dir"]);
        assert_eq!([&d, &with].map(|w| [0, ctrl, shift, ctrl | shift, right].map(|k| e(w, r"Q:\a\dir", k, all))), [[0, 0, 0, LINK, LINK]; 2]);
        // A whole drive is never moved, nor copied into itself.
        assert_eq!(e(&what(&[r"Q:\"]), r"R:\b", shift, all), 0);
        assert_eq!(e(&what(&[r"Q:\"]), r"Q:\b", 0, all), LINK);
        assert_eq!(e(&what(&[r"Q:\"]), r"Q:\", 0, all), 0);
        let mail = What { other: true, ..Default::default() };
        assert_eq!(e(&mail, r"Q:\b", 0, all), COPY);
        assert_eq!(e(&What::default(), r"Q:\b", 0, all), 0);
    }

    #[test]
    fn a_data_object_says_what_is_dragged_and_takes_the_tooltip() {
        let _ = unsafe { OleInitialize(None) };
        let d = crate::shell::data_object(HWND::default(), &[std::env::temp_dir()]).unwrap();
        let w = What::of(&d);
        assert_eq!((w.files.len(), w.other, w.wish), (1, false, None));
        assert!(crate::shell::set_data(&d, CFSTR_DROPDESCRIPTION, &DROPDESCRIPTION::default()));
    }

    /// The other pane takes a drop as its own: lit and sprung open there, while the work stays here.
    #[test]
    fn a_drop_goes_to_the_pane_under_the_pointer() {
        let (mut app, d) = panes::tests::real("drop");
        let (a, b) = (d.join("a"), d.join("b"));
        std::fs::create_dir(b.join("in")).unwrap();
        panes::beside(&mut app, |a| a.reload(None));
        app.drag = crate::app::Drag::Out;
        ST.with(|s| *s.borrow_mut() = State { what: What { files: Rc::new(vec![a.join("a0.txt")]), ..Default::default() }, ..Default::default() });
        let all = COPY | MOVE | LINK;
        let pt = |x: f32, y: f32| POINTL { x: x as i32, y: y as i32 };
        let low = |r: Rect| pt(r.cx(), r.b() - 8.0);
        let lit = |app: &mut App| (app.drop_hl, panes::beside(app, |a| a.drop_hl).unwrap());
        let want = || ST.with(|s| s.borrow().cur.as_ref().unwrap().want.clone());
        let (body, row) = panes::beside(&mut app, |a| (a.lay.body, a.item_rect(a.tab().entries.iter().position(|e| e.is_dir).unwrap()))).unwrap();
        assert_eq!((over(&mut app, 0, &low(body), all), want()), (MOVE, Want::Path(b.clone())));
        assert_eq!(lit(&mut app), (None, Some((body, true))));
        assert_eq!(over(&mut app, MK_CONTROL.0, &low(body), all), COPY);
        // In its own pane the file is where it is.
        let own = low(app.lay.body);
        assert_eq!((over(&mut app, 0, &own, all), want()), (0, Want::Path(a.clone())));
        assert_eq!(lit(&mut app), (None, None));
        assert_eq!(over(&mut app, MK_CONTROL.0, &own, all), COPY);
        assert_eq!(lit(&mut app), (Some((app.lay.body, true)), None));
        // A folder held for a while opens in its pane, and the drop goes there then.
        let at = pt(row.x + 12.0, row.cy());
        assert_eq!((over(&mut app, 0, &at, all), want()), (MOVE, Want::Path(b.join("in"))));
        assert_eq!(lit(&mut app), (None, Some((row, false))));
        ST.with(|s| s.borrow_mut().cur.as_mut().unwrap().since = Instant::now() - SPRING);
        tick(&mut app);
        assert_eq!((&app.tabs[0].loc, &app.tabs[1].loc, app.cur), (&Loc::Folder(a), &Loc::Folder(b.join("in")), 0));
        assert_eq!((want(), lit(&mut app)), (Want::Path(b.join("in")), (None, Some((body, true)))));
        end(&mut app);
        assert_eq!(lit(&mut app), (None, None));
        ST.with(|s| *s.borrow_mut() = State::default());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Onto the shelf's bar, whichever pane it lies under: files are only noted there.
    #[test]
    fn the_bar_of_the_shelf_takes_files_as_a_link() {
        let (mut app, d) = panes::tests::real("drop-shelf");
        let (first, more) = (d.join("a").join("a0.txt"), d.join("b").join("b0.txt"));
        crate::shelf::add(&mut app, vec![first.clone()], 1);
        let bar = app.lay.shelf.unwrap();
        let mut at = |x: f32, files: &[&Path], other: bool, keys: u32, allowed: u32| {
            ST.with(|s| *s.borrow_mut() = State { what: What { files: Rc::new(files.iter().map(|p| p.to_path_buf()).collect()), other, ..Default::default() }, ..Default::default() });
            let e = over(&mut app, keys, &POINTL { x: x as i32, y: bar.cy() as i32 }, allowed);
            let want = ST.with(|s| s.borrow().cur.as_ref().unwrap().want.clone());
            assert_eq!(want, Want::Shelf);
            let lit = [app.drop_hl, panes::beside(&mut app, |a| a.drop_hl).unwrap()].into_iter().flatten().count();
            assert_eq!(lit, (e != 0) as usize);
            e
        };
        let all = COPY | MOVE | LINK;
        for x in [bar.x + 5.0, bar.r() - 5.0] {
            for keys in [0, MK_CONTROL.0, MK_SHIFT.0, MK_RBUTTON.0] {
                assert_eq!(at(x, &[&more], false, keys, all), LINK);
            }
            // Its source would have to let go of the file, or there is none: the no-drop sign.
            assert_eq!(at(x, &[&more], false, 0, COPY | MOVE), 0);
            assert_eq!(at(x, &[], true, 0, all), 0);
            assert_eq!(at(x, &[Path::new(r"Q:")], false, 0, all), 0);
            crate::shelf::drag_begins(true);
            assert_eq!(at(x, &[&first], false, 0, all), 0, "its own");
            crate::shelf::drag_begins(false);
        }
        // The drop itself, by the right button too: no menu, nothing is copied.
        let _ = unsafe { OleInitialize(None) };
        let data = crate::shell::data_object(HWND::default(), &[first.clone(), more.clone()]).unwrap();
        let cur = Cur { pane: 0, hit: Hit::Empty, want: Want::Shelf, inner: None, since: Instant::now(), sprung: false };
        assert_eq!(drop_here(&mut app, cur, &data, &What::of(&data), MK_RBUTTON.0, &POINTL::default(), LINK, all), LINK);
        assert_eq!((crate::shelf::paths(), first.exists(), more.exists()), (vec![crate::shell::long_form(&first), crate::shell::long_form(&more)], true, true));
        ST.with(|s| *s.borrow_mut() = State::default());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// While the shelf is empty there is a place for the first file where the count is, only as long
    /// as something it takes is over the window; the rest of the bottom bar stays.
    #[test]
    fn the_first_file_is_dropped_in_place_of_the_count() {
        let _ = unsafe { OleInitialize(None) };
        let (mut app, d) = panes::tests::real("drop-chip");
        let file = d.join("a").join("a0.txt");
        let data = crate::shell::data_object(HWND::default(), &[file.clone()]).unwrap();
        let chip = |app: &App| crate::shelfbar::chip(app);
        let bar = |app: &App| {
            let b = crate::paint::bar_slots(app);
            (b.path_end, b.count, b.slider, b.close, crate::paint::crumb_layout(app).iter().map(|c| c.0).collect::<Vec<_>>())
        };
        let all = COPY | MOVE | LINK;
        let offer = |allowed: u32| ST.with(|s| *s.borrow_mut() = State { shelf: (for_shelf(&What::of(&data), allowed) != 0).then_some(0), what: What::of(&data), ..Default::default() });
        for w in [900.0, 1120.0, 2400.0] {
            app.w = w;
            app.relayout();
            let was = bar(&app);
            offer(COPY | MOVE);
            assert_eq!(chip(&app), None, "{w}");
            offer(all);
            let (r, s) = (chip(&app), app.lay.status);
            // Over the path never: a short count and a long path leave no room.
            assert!(r.is_some() || w < 2400.0, "{w}");
            assert!(r.is_none_or(|r| r.x > was.4.last().unwrap().r() && r.r() <= was.1.r() && r.y >= s.y && r.b() <= s.b()), "{w}: {r:?}");
            assert_eq!(panes::beside(&mut app, |a| chip(a)), Some(None), "{w}: only in the pane in use");
            assert_eq!(bar(&app), was, "{w}");
        }
        let r = chip(&app).unwrap();
        assert_eq!((over(&mut app, MK_CONTROL.0, &POINTL { x: r.cx() as i32, y: r.cy() as i32 }, all), app.drop_hl), (LINK, Some((r, false))));
        let cur = ST.with(|s| s.borrow_mut().cur.take()).unwrap();
        end(&mut app);
        assert_eq!(chip(&app), None);
        // An operation's progress goes before it, in the bar where that is: the right one.
        crate::progress::fake("run:42");
        offer(all);
        assert!(chip(&app).is_some());
        panes::activate(&mut app);
        assert_eq!(chip(&app), None);
        assert_eq!(drop_here(&mut app, cur, &data, &What::of(&data), 0, &POINTL::default(), LINK, all), LINK);
        assert_eq!((crate::shelf::count(), app.lay.shelf.is_some(), file.exists()), (1, true, true));
        ST.with(|s| *s.borrow_mut() = State::default());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The shelf's things dragged into a folder of fm's own: what was moved leaves the shelf and is
    /// back with the undo, what was copied stays. A drag from elsewhere only moves the item along.
    #[test]
    fn a_drag_from_the_shelf_takes_off_what_was_moved() {
        let o = Own::new("shelf");
        let to = o.0.join("cil");
        let mut app = offscreen();
        let all = [o.file(r"a\1.txt"), o.file(r"a\2.txt")];
        crate::shelf::add(&mut app, all.to_vec(), 2);
        let mut go = |shelf: bool, e: u32| {
            let d = crate::shell::data_object(HWND::default(), &crate::shelf::paths()).unwrap();
            crate::shelf::drag_begins(shelf);
            dropped(&mut app, &d, &to, e);
            crate::shelf::drag_ends(&d, crate::shell::moved_away(&d));
            let after = crate::shelf::paths();
            crate::undo::undo(&mut app);
            assert_eq!(crate::shelf::paths(), all);
            assert!(!crate::shelf::running() && !crate::shelf::dragging());
            after
        };
        assert_eq!(go(true, COPY), all);
        assert_eq!(go(true, LINK), all);
        assert_eq!(go(true, MOVE), [] as [PathBuf; 0]);
        assert_eq!(go(false, MOVE), [to.join("1.txt"), to.join("2.txt")]);
    }

    /// „Domů“ as it lists itself: a folder and a drive take what is dropped on them, by the usual
    /// rules. A file, a header and empty space take nothing.
    #[test]
    fn the_home_page_takes_drops_on_its_folders_only() {
        let dir = std::env::temp_dir().join(format!("fm-drop-home-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("in")).unwrap();
        std::fs::write(dir.join("a.zip"), "x").unwrap();
        let mut app = crate::home::tests::page(&[dir.join("in")], &[dir.join("a.zip")]);
        let dragged = dir.join("x.txt");
        for view in [View::Tiles, View::List, View::Icons, View::Names] {
            app.set_view(view);
            app.relayout();
            let at = |app: &mut App, r: Rect, keys: u32| {
                ST.with(|s| *s.borrow_mut() = State { what: What { files: Rc::new(vec![dragged.clone()]), ..Default::default() }, ..Default::default() });
                let e = over(app, keys, &POINTL { x: r.cx() as i32, y: r.cy() as i32 }, COPY | MOVE | LINK);
                (ST.with(|s| s.borrow().cur.as_ref().unwrap().want.clone()), e, app.drop_hl.is_some())
            };
            let rows = [0, 1, 2].map(|i| app.item_rect(i));
            let (folder, drive) = (Want::Path(dir.join("in")), Want::Path(PathBuf::from(r"Q:\")));
            assert_eq!(at(&mut app, rows[0], 0), (folder.clone(), MOVE, true), "the same disk: moved, as in the sidebar");
            assert_eq!(at(&mut app, rows[0], MK_CONTROL.0), (folder, COPY, true));
            assert_eq!(at(&mut app, rows[1], 0), (drive, COPY, true), "another disk: copied");
            assert_eq!(at(&mut app, rows[2], 0), (Want::None, 0, false), "a file");
            for g in 0..3 {
                let r = app.group_header_rect(g);
                assert_eq!(at(&mut app, r, 0), (Want::None, 0, false), "header {g}");
            }
            let below = Rect::new(rows[2].x, rows[2].b() + 40.0, 10.0, 10.0);
            assert_eq!(at(&mut app, below, 0), (Want::None, 0, false));
        }
        ST.with(|s| *s.borrow_mut() = State::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Where a drop on a row goes, by the place and by what the row is.
    #[test]
    fn rows_of_shell_places_take_drops_by_their_kind() {
        let dir = std::env::temp_dir().join(format!("fm-drop-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("in")).unwrap();
        let mut app = App::new(Loc::Folder(dir.clone()));
        app.offscreen = true;
        app.reload(None);
        app.tab_mut().view = View::List;
        app.relayout();
        let on_row = |app: &App| {
            let r = app.item_rect(0);
            resolve(app, r.x + 12.0, r.cy()).1
        };
        assert_eq!(on_row(&app), Want::Path(dir.join("in")));
        let id = ShellId::parse(&dir.to_string_lossy()).unwrap();
        // A share or a library's folder has a path, a phone's folder has none.
        app.tab_mut().loc = Loc::Shell { id: id.clone(), name: "x".into() };
        app.tab_mut().entries[0].shell = Some(id.clone());
        app.tab_mut().entries[0].full = Some(dir.join("in"));
        assert_eq!(on_row(&app), Want::Path(dir.join("in")));
        app.tab_mut().entries[0].full = None;
        assert_eq!(on_row(&app), Want::Shell(id));
        // A deleted folder has the path of the Bin's own copy: nothing is ever put in there.
        app.tab_mut().entries[0].full = Some(dir.join("in"));
        app.tab_mut().loc = crate::shellns::recycle_bin().unwrap();
        assert_eq!(on_row(&app), Want::Bin);
        // The lists of files lying elsewhere take nothing themselves, their folders do. An archive
        // is changed by what is dropped on it: not where files are only shown.
        app.tab_mut().entries[0].shell = None;
        for loc in [Loc::Duplicates(dir.clone()), Loc::Home, Loc::Shelf] {
            app.tab_mut().loc = loc.clone();
            for (name, is_dir) in [("in", true), ("a.zip", false), ("a.txt", false)] {
                let p = dir.join(name);
                (app.tab_mut().entries[0].is_dir, app.tab_mut().entries[0].full) = (is_dir, Some(p.clone()));
                let want = if is_dir { Want::Path(p) } else if loc != Loc::Shelf { Want::None } else if name == "a.zip" { Want::Item(p) } else { Want::Shelf };
                assert_eq!(on_row(&app), want, "{loc:?} {name}");
            }
        }
        // Beside an open folder, as a column to the left: the same.
        for (loc, empty) in [(Loc::Home, Want::None), (Loc::Shelf, Want::Shelf), (crate::shellns::recycle_bin().unwrap(), Want::Bin), (Loc::Folder(dir.clone()), Want::Path(dir.clone()))] {
            app.tab_mut().loc = loc.clone();
            app.tab_mut().view = View::Columns;
            // (What the real Bin holds is not for this test.)
            app.tab_mut().entries.truncate(1);
            (app.tab_mut().entries[0].is_dir, app.tab_mut().entries[0].full) = (true, Some(dir.join("in")));
            app.tab_mut().sel.select_only(0);
            app.relayout();
            crate::views::sync_columns(&mut app);
            assert!(crate::views::column_right(&mut app, false));
            let r = crate::views::col_row_rect(&app, 0, 0);
            let row = if empty == Want::Bin { Want::Bin } else { Want::Path(dir.join("in")) };
            assert_eq!([r.cy(), r.b() + 60.0].map(|y| resolve(&app, r.x + 12.0, y).1), [row, empty], "{loc:?}");
            crate::views::column_left(&mut app);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_right_button_offers_what_is_possible() {
        let names = |f: &str, dir: &str, allowed| choices(possible(&[PathBuf::from(f)], Path::new(dir), allowed)).iter().map(|c| c.1).collect::<Vec<_>>();
        let all = COPY | MOVE | LINK;
        assert_eq!(names(r"Q:\a\x", r"Q:\b", all), ["Kopírovat sem", "Přesunout sem", "Vytvořit zástupce", "Zrušit"]);
        assert_eq!(names(r"Q:\a\x", r"Q:\a", all), ["Kopírovat sem", "Vytvořit zástupce", "Zrušit"]);
        assert_eq!(names(r"Q:\a\x", r"Q:\b", COPY), ["Kopírovat sem", "Zrušit"]);
    }

    /// A folder and what fm itself must not leave in the user's bin.
    struct Own(PathBuf);
    impl Own {
        fn new(tag: &str) -> Own {
            let _ = unsafe { OleInitialize(None) };
            let d = std::env::temp_dir().join(format!("fm-drop-{tag}-{}", std::process::id()));
            std::fs::create_dir_all(d.join("cil")).unwrap();
            Own(crate::shell::long_form(&d))
        }
        fn file(&self, name: &str) -> PathBuf {
            let p = self.0.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, name).unwrap();
            p
        }
        /// A shortcut to `to`. One test at a time: they are made in a folder named after the moment.
        fn link(&self, to: &Path) {
            static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
            crate::shell::make_links(HWND::default(), vec![to.to_path_buf()], self.0.clone(), crate::shell::nothing_after());
        }
        /// Recycled: its file in the bin and what a drag of it carries.
        fn deleted(&self, name: &str) -> (PathBuf, ShellId, IDataObject) {
            self.file(name);
            self.deleted_dir(name)
        }
        fn deleted_dir(&self, name: &str) -> (PathBuf, ShellId, IDataObject) {
            let f = self.0.join(name.replace('/', "\\"));
            crate::shell::discard(HWND::default(), vec![f.clone()], false, crate::shell::nothing_after());
            let Some(Loc::Shell { id: bin, .. }) = crate::shellns::recycle_bin() else { panic!() };
            let mine = |e: &crate::fsys::Entry| e.origin.as_ref().is_some_and(|o| crate::shell::long_form(Path::new(o)) == f.parent().unwrap()) && ops::name(&f).starts_with(&e.name);
            let e = crate::shellns::list(HWND::default(), &bin, true).unwrap().into_iter().find(mine).unwrap();
            let id = e.shell.unwrap();
            (e.full.unwrap(), id.clone(), crate::shellns::ui_object(HWND::default(), &[id]).unwrap())
        }
    }
    impl Drop for Own {
        fn drop(&mut self) {
            crate::undo::empty_bin_of(&self.0);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The drop itself, with effect `e`, into the folder `to`.
    fn dropped(app: &mut App, d: &IDataObject, to: &Path, e: u32) -> u32 {
        let cur = Cur { pane: 0, hit: Hit::Empty, want: Want::Path(to.to_path_buf()), inner: None, since: Instant::now(), sprung: false };
        drop_here(app, cur, d, &What::of(d), 0, &POINTL::default(), e, COPY | MOVE | LINK)
    }

    fn offscreen() -> App {
        let mut app = App::new(Loc::Computer);
        app.offscreen = true;
        app
    }

    /// Files dropped on a tag in the second of two windows while the disk is busy: what is said there before
    /// they are saved, then in the first window and in the second, and whether as a failure.
    fn tagged_on_a_busy_disk(name: &str) -> (Option<String>, Option<String>, Option<(bool, String)>) {
        use windows::Win32::UI::WindowsAndMessaging::*;
        crate::win::stand_in_hub();
        let o = Own::new(name);
        let (mut first, mut second) = (App::new(Loc::Computer), App::new(Loc::Computer));
        crate::win::stand_in(&mut first);
        crate::win::stand_in(&mut second);
        let f = o.file(name);
        let d = crate::shell::data_object(HWND::default(), &[f.clone()]).unwrap();
        let cur = Cur { pane: 0, hit: Hit::Empty, want: Want::Tag(2), inner: None, since: Instant::now(), sprung: false };
        let slow = crate::bg::slow_disk();
        drop_here(&mut second, cur, &d, &What::of(&d), 0, &POINTL::default(), LINK, LINK);
        let early = second.status_note.take().map(|n| n.text.clone());
        drop(slow);
        crate::bg::saved(crate::bg::LONG);
        crate::win::known(crate::fsys::KNOWN_TAGS);
        let since = Instant::now();
        while second.status_note.is_none() && since.elapsed() < Duration::from_secs(if early.is_some() { 0 } else { 60 }) {
            let mut m = MSG::default();
            if unsafe { PeekMessageW(&mut m, None, crate::bg::WM_APP_BG, crate::bg::WM_APP_BG, PM_REMOVE) }.as_bool() {
                crate::bg::arrived(m.wParam, m.lParam);
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        crate::tags::clear(&[f]);
        crate::bg::saved(crate::bg::LONG);
        (early, first.status_note.take().map(|n| n.text.clone()), second.status_note.take().map(|n| (n.bad, n.text.clone())))
    }

    #[test]
    fn a_tag_that_is_not_saved_is_told_where_it_was_given() {
        let (early, first, second) = tagged_on_a_busy_disk(crate::tags::UNSAVEABLE);
        assert_eq!((early, first, second.map(|n| n.0)), (None, None, Some(true)));
    }

    #[test]
    fn a_tag_is_told_once_it_is_saved() {
        assert_eq!(tagged_on_a_busy_disk("ulozi-se.txt"), (None, None, Some((false, "Štítek Žlutá: 1 položka".into()))));
    }

    /// An earlier one could not be, and nobody asked.
    #[test]
    fn a_tag_that_is_saved_is_not_told_to_have_failed() {
        crate::tags::add(&[crate::tags::UNSAVEABLE.into()], 1);
        let mut app = offscreen();
        crate::shell::toggle_tag(&mut app, 2);
        assert_eq!(app.status_note.take().map(|n| n.text.clone()), None);
    }

    #[test]
    fn a_drop_on_a_tag_is_told_by_its_name() {
        let o = Own::new("tag");
        let f = o.0.join("a.txt");
        std::fs::write(&f, "x").unwrap();
        let mut app = offscreen();
        let d = crate::shell::data_object(HWND::default(), &[f]).unwrap();
        let cur = Cur { pane: 0, hit: Hit::Empty, want: Want::Tag(2), inner: None, since: Instant::now(), sprung: false };
        drop_here(&mut app, cur, &d, &What::of(&d), 0, &POINTL::default(), LINK, COPY | MOVE | LINK);
        assert_eq!(app.status_note.take().unwrap().text, "Štítek Žlutá: 1 položka");
    }

    /// Deleted from two folders under one name: both arrive, and undo puts both back into the bin.
    #[test]
    fn deleted_files_of_one_name_never_replace_each_other() {
        let o = Own::new("twins");
        let to = o.0.join("cil");
        let mut app = offscreen();
        let (a, b) = (o.deleted("jedna/smlouva.txt"), o.deleted("dva/smlouva.txt"));
        let d = crate::shellns::ui_object(HWND::default(), &[a.1, b.1]).unwrap();
        let there = || {
            let mut v: Vec<_> = std::fs::read_dir(&to).unwrap().flatten().map(|e| (ops::name(&e.path()), std::fs::read_to_string(e.path()).unwrap())).collect();
            v.sort();
            v
        };
        let both = ["smlouva (2).txt", "smlouva.txt"].iter().zip(["dva/smlouva.txt", "jedna/smlouva.txt"]).map(|(n, t)| (n.to_string(), t.to_string())).collect::<Vec<_>>();
        assert!(crate::archive::twins(&[a.0.clone(), b.0.clone()]).unwrap().contains("„smlouva.txt“"));
        assert_eq!(dropped(&mut app, &d, &to, MOVE), 0);
        assert_eq!((there(), a.0.exists(), b.0.exists()), (both.clone(), false, false));
        // They are new items here: undo throws them away again, and redo brings them back.
        for _ in 0..2 {
            crate::undo::undo(&mut app);
            assert_eq!((there(), app.status_note.take().unwrap().text), (vec![], "Vráceno: přesun z koše".into()));
            crate::undo::redo(&mut app);
            assert_eq!(there(), both);
        }
    }

    /// The drop on the file `p`, over which the pointer was.
    fn dropped_on(app: &mut App, d: &IDataObject, p: &Path, keys: u32) -> u32 {
        let (all, mut e) = (COPY | MOVE | LINK, DROPEFFECT(COPY | MOVE | LINK));
        let inner = crate::shell::drop_target(HWND::default(), p).filter(|t| unsafe { t.DragEnter(d, MODIFIERKEYS_FLAGS(keys), POINTL::default(), &mut e) }.is_ok());
        let cur = Cur { pane: 0, hit: Hit::Empty, want: Want::Item(p.to_path_buf()), inner, since: Instant::now(), sprung: false };
        drop_here(app, cur, d, &What::of(d), keys, &POINTL::default(), e.0, all)
    }

    /// A press that slips a little lets go on the row it began on.
    #[test]
    fn nothing_takes_itself() {
        let o = Own::new("self");
        std::fs::create_dir(o.0.join("kam")).unwrap();
        o.link(&o.0.join("kam"));
        std::fs::write(o.0.join("c.zip"), [b"PK\x05\x06".as_slice(), &[0; 18]].concat()).unwrap();
        let (txt, _) = (o.file("a.txt"), o.file("b.bat"));
        let mut app = App::new(Loc::Folder(o.0.clone()));
        app.offscreen = true;
        (app.w, app.h) = (1100.0, 700.0);
        app.reload(None);
        app.relayout();
        let mut seen = 0;
        for i in 0..app.tab().entries.len() {
            let p = app.tab().path_of(i);
            let r = app.item_rect(i);
            let mut at = |files: &[PathBuf]| {
                let d = crate::shell::data_object(HWND::default(), files).unwrap();
                ST.with(|s| *s.borrow_mut() = State { what: What::of(&d), data: Some(d), ..Default::default() });
                let e = over(&mut app, MK_LBUTTON.0, &POINTL { x: r.x as i32 + 12, y: r.cy() as i32 }, COPY | MOVE | LINK);
                (e, matches!(ST.with(|s| s.borrow().cur.as_ref().unwrap().want.clone()), Want::Item(_)))
            };
            if !takes_drops(&p) {
                continue;
            }
            seen += 1;
            assert_eq!([at(&[p.clone()]), at(&[txt.clone(), p.clone()])], [(0, true); 2], "{p:?}");
            assert!(matches!(at(&[txt.clone()]), (1.., true)), "{p:?}");
        }
        assert_eq!(seen, 3);
        ST.with(|s| *s.borrow_mut() = State::default());
    }

    /// A shortcut to a folder takes files as the folder itself does.
    #[test]
    fn a_shortcut_to_a_folder_is_that_folder() {
        let o = Own::new("lnk");
        let to = o.0.join("cil");
        o.link(&to);
        let lnk = o.0.join("cil – zástupce.lnk");
        let mut app = offscreen();
        let (a, b) = (o.file("one/a.txt"), o.file("two/a.txt"));
        let there = || {
            let mut v: Vec<_> = std::fs::read_dir(&to).unwrap().flatten().map(|e| (ops::name(&e.path()), std::fs::read_to_string(e.path()).unwrap())).collect();
            v.sort();
            v
        };
        let both = [("a (2).txt", "two/a.txt"), ("a.txt", "one/a.txt")].map(|(n, t)| (n.to_string(), t.to_string()));
        let d = crate::shell::data_object(HWND::default(), &[a.clone(), b.clone()]).unwrap();
        assert_eq!(dropped_on(&mut app, &d, &lnk, MK_SHIFT.0), 0, "a move is complete");
        assert_eq!((&there()[..], a.exists(), b.exists()), (&both[..], false, false));
        crate::undo::undo(&mut app);
        assert_eq!((there().len(), a.exists(), b.exists()), (0, true, true));
        assert_eq!(dropped_on(&mut app, &d, &lnk, MK_CONTROL.0), COPY);
        assert_eq!((&there()[..], a.exists(), b.exists()), (&both[..], true, true));
        // Into itself: nothing.
        let d = crate::shell::data_object(HWND::default(), &[to.clone()]).unwrap();
        assert_eq!(dropped_on(&mut app, &d, &lnk, MK_CONTROL.0), 0);
        assert_eq!(there().len(), 2);
        // One to an archive: only one of the two would get in, and a move would delete both.
        std::fs::write(o.0.join("c.zip"), [b"PK\x05\x06".as_slice(), &[0; 18]].concat()).unwrap();
        o.link(&o.0.join("c.zip"));
        let zip = o.0.join("c.zip – zástupce.lnk");
        let d = crate::shell::data_object(HWND::default(), &[a.clone(), b.clone()]).unwrap();
        assert_eq!(dropped_on(&mut app, &d, &zip, MK_SHIFT.0), 0);
        assert!(app.status_note.take().is_some_and(|n| n.bad) && a.exists() && b.exists());
        // Its folder has another name now: the shortcut still finds it, as in Explorer.
        let (now, d) = (o.0.join("jinak"), crate::shell::data_object(HWND::default(), &[a.clone()]).unwrap());
        std::fs::remove_dir_all(&to).unwrap();
        std::fs::create_dir(&to).unwrap();
        std::fs::remove_file(&lnk).unwrap();
        o.link(&to);
        std::fs::rename(&to, &now).unwrap();
        assert_eq!(dropped_on(&mut app, &d, &lnk, MK_CONTROL.0), COPY, "{:?}", app.status_note.take().map(|n| n.text));
        assert!(now.join("a.txt").exists() && a.exists() && !to.exists());
        // It leads nowhere: the file stays where it is, and what is missing is the folder.
        std::fs::remove_dir_all(&now).unwrap();
        for keys in [MK_SHIFT.0, MK_CONTROL.0] {
            assert_eq!(dropped_on(&mut app, &d, &lnk, keys), 0);
            assert_eq!(app.status_note.take().map(|n| n.text).as_deref(), Some("Složka, na kterou zástupce vede, tu už není."));
        }
        assert!(a.exists() && !to.exists());
    }

    /// The folder is in the bin: Windows knows it by its number there too, but it does not lead there.
    #[test]
    fn a_shortcut_does_not_lead_into_the_bin() {
        // Deleted where the shortcut knows it, after it got another name, and with the folder it is in.
        for (n, (at, deleted)) in [("cil", "cil"), ("jinak", "jinak"), ("x/cil", "x")].into_iter().enumerate() {
            let o = Own::new(&format!("lnkbin{n}"));
            o.link(&o.0.join("cil"));
            let lnk = o.0.join("cil – zástupce.lnk");
            std::fs::create_dir_all(o.0.join(at).parent().unwrap()).unwrap();
            std::fs::rename(o.0.join("cil"), o.0.join(at)).unwrap();
            assert_eq!(crate::shell::link_moved(&lnk), Some(o.0.join(at.replace('/', "\\"))));
            let bin = o.deleted_dir(deleted).0;
            let (mut app, a) = (offscreen(), o.file("a.txt"));
            let d = crate::shell::data_object(HWND::default(), &[a.clone()]).unwrap();
            for keys in [0, MK_SHIFT.0, MK_CONTROL.0] {
                assert_eq!(dropped_on(&mut app, &d, &lnk, keys), 0);
                assert_eq!(app.status_note.take().map(|n| n.text).as_deref(), Some("Složka, na kterou zástupce vede, tu už není."));
            }
            assert!(a.exists() && bin.exists() && !o.0.join("cil").exists());
        }
    }

    /// Opened, it leads to its folder under another name and in another place, and is not rewritten. Not
    /// into the bin, nor away from a new folder at the place it knows.
    #[test]
    fn a_shortcut_opens_its_folder_where_it_is_now() {
        let o = Own::new("lnkopen");
        let to = o.0.join("cil");
        o.link(&to);
        let lnk = o.0.join("cil – zástupce.lnk");
        let was = std::fs::read(&lnk).unwrap();
        let opened = || match crate::open::place(&lnk) {
            Some(Loc::Folder(p)) => p,
            _ => panic!("no folder"),
        };
        assert_eq!(opened(), to);
        let mut now = to.clone();
        for at in ["jinak", r"x\cil"] {
            std::fs::create_dir_all(o.0.join("x")).unwrap();
            std::fs::rename(&now, o.0.join(at)).unwrap();
            now = o.0.join(at);
            assert_eq!(opened(), now);
        }
        std::fs::create_dir(&to).unwrap();
        assert_eq!(opened(), to);
        std::fs::remove_dir(&to).unwrap();
        o.deleted_dir("x/cil");
        assert_eq!(opened(), to, "it says that it is not there");
        assert_eq!(std::fs::read(&lnk).unwrap(), was);
    }

    /// A disk that is only waking up is no reason to refuse a drop: the operation waits for it.
    #[test]
    fn a_shortcut_to_a_slow_disk_takes_a_drop() {
        let o = Own::new("lnkslow");
        let to = o.0.join("cil");
        o.link(&to);
        let lnk = o.0.join("cil – zástupce.lnk");
        let slow = |_: &Path| {
            std::thread::sleep(crate::shell::DRAG_WAIT * 3);
            Ok(true)
        };
        assert_eq!(linked(lnk.clone(), slow), Ok(Want::Path(to.clone())));
        // One that says something else than "it is not here" has not said that either.
        assert_eq!([&*to, Path::new("<"), &o.0.join("neni"), &lnk].map(folder_there), [Ok(true), Ok(true), Ok(false), Ok(false)]);
    }

    /// A shortcut to the folder `to`, written by hand: Windows makes none to a drive that is out.
    fn lnk_to(at: &Path, to: &Path) {
        // The computer, the drive, then a folder each (type, no size nor time, attributes, name).
        let mut ids = vec![[&[0x1F, 0x50][..], &0x20D0_4FE0_u32.to_le_bytes(), &[0xEA, 0x3A, 0x69, 0x10, 0xA2, 0xD8, 8, 0, 0x2B, 0x30, 0x30, 0x9D]].concat()];
        let to = to.to_str().unwrap();
        ids.push([&[0x2F], &to.as_bytes()[..3], &[0; 19]].concat());
        ids.extend(to[3..].split('\\').map(|n| [&[0x31, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10, 0], n.as_bytes(), &[0; 2][n.len() % 2..]].concat()));
        let ids = ids.iter().flat_map(|i| [&(i.len() as u16 + 2).to_le_bytes()[..], i].concat()).chain([0, 0]).collect::<Vec<u8>>();
        // Its header says that the items follow, and that it is a folder.
        let mut head = vec![0x4C, 0, 0, 0, 1, 0x14, 2, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46, 1, 0, 0, 0, 0x10];
        head.resize(60, 0);
        head.extend([1, 0, 0, 0]);
        head.resize(76, 0);
        std::fs::write(at, [&head[..], &(ids.len() as u16).to_le_bytes(), &ids, &[0; 4]].concat()).unwrap();
    }

    /// Nothing is said to be gone from a drive that is out or does not answer, and nothing starts there.
    #[test]
    fn a_shortcut_to_a_drive_that_cannot_be_reached_says_so() {
        let o = Own::new("lnkout");
        let (a, lnk) = (o.file("a.txt"), o.0.join("x.lnk"));
        let drive = crate::fsys::free_drive(1);
        lnk_to(&lnk, &drive.join("zakazky"));
        let d = crate::shell::data_object(HWND::default(), &[a.clone()]).unwrap();
        let mut app = offscreen();
        for text in ["Jednotka není připojená.", crate::shell::HUNG] {
            for keys in [0, MK_SHIFT.0, MK_CONTROL.0] {
                assert_eq!(dropped_on(&mut app, &d, &lnk, keys), 0);
                assert_eq!(app.status_note.take().map(|n| n.text).as_deref(), Some(text));
            }
            crate::fsys::mark_dead(&drive);
        }
        assert!(a.exists());
    }

    /// Undo takes back what came out of the bin and leaves what the folder there had.
    #[test]
    fn a_deleted_folder_joins_the_one_that_is_there() {
        let o = Own::new("merge");
        let to = o.0.join("cil");
        o.file("cil/X/tam.txt");
        o.file("X/nahled.txt");
        let (inside, _, _) = o.deleted("X/smazany.txt");
        let (bin, _, d) = o.deleted_dir("X");
        assert_eq!(dropped(&mut offscreen(), &d, &to, MOVE), 0);
        assert!(to.join("X/tam.txt").exists() && to.join("X/nahled.txt").exists() && !bin.exists() && inside.exists());
        let mut app = offscreen();
        crate::undo::undo(&mut app);
        assert!(to.join("X/tam.txt").exists() && !to.join("X/nahled.txt").exists(), "{:?}", app.status_note.map(|n| n.text));
    }

    /// Gone from the bin before the drop came to it (it was emptied).
    #[test]
    fn a_deleted_file_that_is_gone_by_now_is_not_made_up() {
        let o = Own::new("gone");
        let (bin, _, d) = o.deleted("smlouva.txt");
        crate::undo::empty_bin_of(&o.0);
        assert!(!bin.exists());
        dropped(&mut offscreen(), &d, &o.0.join("cil"), MOVE);
        assert_eq!(std::fs::read_dir(o.0.join("cil")).unwrap().count(), 0);
        assert_eq!(crate::undo::next(true).as_deref(), Some("přesun do koše „smlouva.txt“"));
    }

    /// The preview shows a deleted file, and it is dragged into a folder.
    #[test]
    fn a_preview_lets_go_of_a_file_that_is_dragged_out_of_the_bin() {
        let o = Own::new("draghold");
        let (bin, _, d) = o.deleted("nahled.txt");
        let t = crate::preview::hold::tests::handler(&bin);
        dropped(&mut offscreen(), &d, &o.0.join("cil"), MOVE);
        t.join().unwrap();
        assert!(!bin.exists() && o.0.join("cil/nahled.txt").exists());
    }

    /// Out of the bin by a drag (or by Ctrl+X and Ctrl+V, which go the same way).
    #[test]
    fn a_deleted_file_gets_its_name_back_and_keeps_its_tags() {
        let o = Own::new("bin");
        let to = o.0.join("cil");
        assert!(!What::of(&crate::shell::data_object(HWND::default(), &[o.file("bezny.txt")]).unwrap()).renamed);
        crate::tags::toggle(&[o.0.join("smlouva.txt")], 1);
        let (bin, _, d) = o.deleted("smlouva.txt");
        let w = What::of(&d);
        assert_eq!((&*w.files, w.renamed), (&vec![bin.clone()], true));
        let all = COPY | MOVE | LINK;
        assert_eq!((w.possible(&to, all), effect_for(&w, &to, 0, true, all)), (COPY | MOVE, 0));
        // A tag would hold on to its path in the bin.
        let mut app = App::new(Loc::Computer);
        app.offscreen = true;
        app.relayout();
        let k = app.side_rows.iter().position(|r| matches!(r, Row::Tag(0))).unwrap();
        let r = crate::paint::side_row_rect(&app, k);
        let pt = POINTL { x: r.cx() as i32, y: r.cy() as i32 };
        for (what, e) in [(w.clone(), 0), (What { renamed: false, ..w.clone() }, LINK)] {
            ST.with(|s| *s.borrow_mut() = State { what, ..Default::default() });
            assert_eq!(over(&mut app, 0, &pt, all), e);
        }
        // Nor would a favourite: a folder, between the favourites and the drives.
        let k = app.side_rows.iter().position(|r| matches!(r, Row::Divider)).unwrap();
        let r = crate::paint::side_row_rect(&app, k);
        let pt = POINTL { x: r.cx() as i32, y: r.y as i32 };
        for (renamed, e) in [(true, 0), (false, LINK)] {
            let what = What { files: Rc::new(vec![to.clone()]), renamed, ..w.clone() };
            ST.with(|s| *s.borrow_mut() = State { what, ..Default::default() });
            assert_eq!(over(&mut app, 0, &pt, all), e);
            assert!(ST.with(|s| matches!(s.borrow().cur.as_ref().unwrap().want, Want::Pin(_))));
        }
        ST.with(|s| *s.borrow_mut() = State::default());
        let mut app = offscreen();
        assert_eq!(dropped(&mut app, &d, &to, COPY), COPY);
        assert!(bin.exists() && to.join("smlouva.txt").exists());
        std::fs::remove_file(to.join("smlouva.txt")).unwrap();
        assert_eq!(dropped(&mut app, &d, &to, MOVE), 0, "complete, the source has nothing to delete");
        assert_eq!(std::fs::read_to_string(to.join("smlouva.txt")).unwrap(), "smlouva.txt");
        let record = bin.with_file_name(bin.file_name().unwrap().to_string_lossy().replacen("$R", "$I", 1));
        assert!(!bin.exists() && !record.exists());
        assert_eq!(crate::tags::mask(&to.join("smlouva.txt")), 2);
        crate::tags::clear(&[to.join("smlouva.txt")]);
    }

    /// Explorer's "Obnovit": the tags wait in the bin and come back with the file.
    #[test]
    fn restoring_by_windows_brings_the_tags_back() {
        let o = Own::new("undelete");
        let f = o.0.join("obnovit.txt");
        crate::tags::toggle(&[f.clone()], 2);
        let (bin, id, _) = o.deleted("obnovit.txt");
        assert_eq!((crate::tags::mask(&f), crate::shellns::fs_path(&id)), (0, Some(bin.clone())));
        let cm: IContextMenu = crate::shellns::ui_object(HWND::default(), &[id]).unwrap();
        crate::undo::out_of_bin(&[bin.clone()], None, || crate::shell::invoke_named(&cm, HWND::default(), "undelete"));
        assert!(f.exists() && !bin.exists());
        assert_eq!(crate::tags::mask(&f), 4);
        crate::tags::clear(&[f]);
    }

    /// The preview of a deleted file has it open when "Obnovit" is pressed.
    #[test]
    fn a_preview_lets_go_of_a_file_that_leaves_the_bin() {
        let o = Own::new("held");
        let (bin, id, _) = o.deleted("nahled.txt");
        let t = crate::preview::hold::tests::handler(&bin);
        let mut app = App::new(Loc::Computer);
        app.offscreen = true;
        crate::shellns::invoke(&app, vec![id], "undelete");
        t.join().unwrap();
        while !o.0.join("nahled.txt").exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!bin.exists());
    }

    /// The effect a finished move returns is "nothing"; what really happened is in the data.
    #[test]
    fn a_move_by_another_program_is_noticed() {
        let o = Own::new("moved");
        let to = crate::shell::folder_target(HWND::default(), &o.0.join("cil")).unwrap();
        for (name, moving) in [("kopie.txt", false), ("presun.txt", true)] {
            let f = o.file(name);
            let d = crate::shell::data_object(HWND::default(), &[f.clone()]).unwrap();
            assert!(!crate::shell::moved_away(&d));
            unsafe { crate::shellns::put(&to, &d, moving) }.unwrap();
            assert!(o.0.join("cil").join(name).exists());
            assert_eq!((crate::shell::moved_away(&d), f.exists()), (moving, !moving));
        }
    }
}
