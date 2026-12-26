//! The clipboard: files cut or copied here or elsewhere, and everything else that can become one.
use super::ops::Report;
use super::*;
use crate::undo::{run_plan, run_quick};
use std::time::Instant;

fn format(name: PCWSTR) -> u32 {
    unsafe { RegisterClipboardFormatW(name) }
}

fn has(f: u32) -> bool {
    unsafe { IsClipboardFormatAvailable(f).is_ok() }
}

/// Reads one clipboard format as bytes; the clipboard must be open.
unsafe fn bytes(f: u32) -> Option<Vec<u8>> {
    unsafe {
        let h = HGLOBAL(GetClipboardData(f).ok()?.0);
        let n = GlobalSize(h);
        let p = GlobalLock(h) as *const u8;
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p, n).to_vec();
        let _ = GlobalUnlock(h);
        Some(v)
    }
}

/// Opens the clipboard for `f`. Another program may hold it for a moment.
fn open<R>(hwnd: HWND, f: impl FnOnce() -> R) -> Option<R> {
    for wait in [0, 10, 30, 60] {
        std::thread::sleep(std::time::Duration::from_millis(wait));
        if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
            let r = f();
            let _ = unsafe { CloseClipboard() };
            return Some(r);
        }
    }
    None
}

/// File paths on the clipboard and whether they were cut (Preferred DropEffect = move).
pub(super) fn clipboard_files(hwnd: HWND) -> Option<(Vec<PathBuf>, bool)> {
    open(hwnd, || unsafe {
        let effect = bytes(format(CFSTR_PREFERREDDROPEFFECT)).and_then(|b| Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?))).unwrap_or(0);
        let drop = HDROP(GetClipboardData(CF_HDROP.0 as u32).ok()?.0);
        let paths = crate::droptarget::drop_files(drop);
        (!paths.is_empty()).then_some((paths, effect & DROPEFFECT_MOVE.0 != 0))
    })?
}

/// What Ctrl+V would do with the clipboard.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Content {
    Files,
    /// Items without a path: from an archive, a phone, a mail, a remote desktop.
    Virtual,
    Text,
    Image,
}

fn content() -> Option<Content> {
    // Items from the Recycle Bin are files called `$R…`; Windows knows their real names.
    let renamed = has(format(CFSTR_FILENAMEMAPW));
    if has(CF_HDROP.0 as u32) && !renamed {
        Some(Content::Files)
    } else if renamed || has(format(CFSTR_SHELLIDLIST)) || has(format(CFSTR_FILEDESCRIPTORW)) || has(format(CFSTR_FILEDESCRIPTORA)) {
        Some(Content::Virtual)
    } else if has(CF_UNICODETEXT.0 as u32) {
        Some(Content::Text)
    } else if has(format(w!("PNG"))) || has(CF_BITMAP.0 as u32) {
        Some(Content::Image)
    } else {
        None
    }
}

pub(super) fn can_paste() -> bool {
    content().is_some()
}

/// The menu's Vložit: says when it would make a new file.
pub(super) fn paste_label() -> &'static str {
    match content() {
        Some(Content::Text) => "Vložit text jako soubor\tCtrl+V",
        Some(Content::Image) => "Vložit obrázek jako soubor\tCtrl+V",
        _ => "Vložit\tCtrl+V",
    }
}

pub fn paste(app: &mut App) {
    paste_into(app, None);
}

/// Where Ctrl+V puts things: what the window shows or, outside a folder, the one selected folder
/// (Explorer's menu of a folder).
fn paste_place(app: &App) -> (Option<PathBuf>, Option<crate::shellns::ShellId>) {
    let t = app.tab();
    let one = || match &t.sel.indices()[..] {
        [i] if t.entries.get(*i).is_some_and(|e| e.is_dir && e.shell.is_none()) => Some(t.path_of(*i)),
        _ => None,
    };
    let shell = if let Loc::Shell { id, .. } = &t.loc { Some(id.clone()).filter(|id| !crate::shellns::is_recycle_bin(id)) } else { None };
    (t.loc.folder().map(Path::to_path_buf).or_else(one), shell)
}

/// Text and pictures become files only in a folder.
pub(super) fn takes_paste(app: &App) -> bool {
    match paste_place(app) {
        (Some(_), _) => true,
        (None, shell) => shell.is_some() && !matches!(content(), Some(Content::Text | Content::Image)),
    }
}

/// `place`: the folder whose menu was used, otherwise what the window shows.
pub(super) fn paste_into(app: &mut App, place: Option<PathBuf>) {
    if app.offscreen {
        return;
    }
    let (here, shell) = paste_place(app);
    let dir = place.or(here);
    if dir.is_none() && shell.is_none() {
        app.fail("Sem nelze vkládat. Otevřete složku.");
        return;
    }
    // What is on the clipboard is what was copied before. (Not when its window has closed or
    // another program copied something since.)
    let (n, hwnd, seq) = COPYING.with(|c| c.get());
    if n != 0 && seq == unsafe { GetClipboardSequenceNumber() } && crate::win::windows().iter().any(|h| h.0 as isize == hwnd) {
        app.fail("Kopírování do schránky ještě běží. Zkuste to za chvíli.");
        return;
    }
    let Some(what) = content() else {
        app.fail("Ve schránce není nic, co by šlo vložit.");
        return;
    };
    if dir.as_ref().is_some_and(|d| fsys::hung(d)) {
        app.fail("Jednotka neodpovídá.");
        return;
    }
    // fm knows the names of deleted files itself.
    let deleted = || has(CF_HDROP.0 as u32) && clipboard_files(app.hwnd).is_some_and(|c| c.0.iter().all(|p| crate::undo::deleted(p)));
    match (what, dir) {
        (Content::Files, Some(dir)) => paste_files(app, dir),
        (Content::Virtual, Some(dir)) if deleted() => paste_files(app, dir),
        (Content::Files | Content::Virtual, dir) => paste_by_shell(app, dir, shell),
        (what, Some(dir)) => paste_new(app, dir, what == Content::Image),
        (_, None) => app.fail("Sem nelze vkládat. Otevřete složku."),
    }
}

fn paste_files(app: &mut App, dir: PathBuf) {
    let Some((paths, moving)) = clipboard_files(app.hwnd) else {
        app.fail("Schránku teď používá jiný program. Zkuste to znovu.");
        return;
    };
    let here = paths.iter().all(|p| p.parent().is_some_and(|d| ops::same(d, &dir)));
    if moving && here {
        // Cut and pasted back into the same folder: nothing to do.
        return;
    }
    let seq = unsafe { GetClipboardSequenceNumber() };
    let select = select_made(dir.clone(), Instant::now());
    let cut = if moving { paths.clone() } else { Vec::new() };
    transfer(app.hwnd, paths, dir, moving, Box::new(move |app, r| {
        match app {
            Some(app) => {
                if moving {
                    use_up_cut(app, seq, &cut, r);
                }
                select(Some(app), r);
            }
            None if moving && stayed(&cut, r).is_empty() => forget(seq),
            None => {}
        }
    }));
}

/// A cut is used up by its paste (Explorer), but only once the files are really gone from where
/// they were: what stayed behind can still be pasted elsewhere.
fn use_up_cut(app: &mut App, seq: u32, cut: &[PathBuf], r: &Report) {
    let left = stayed(cut, r);
    if left.is_empty() {
        forget(seq);
    } else if left.len() < cut.len() {
        crate::bg::run(app, move || ids(&left).lists(), move |_, found| {
            if unsafe { GetClipboardSequenceNumber() } == seq && !put(crate::win::hub(), &found, true) {
                forget(seq);
            }
        });
    }
}

/// What of the cut the operation did not take away, by its own report: the disk it was on may be
/// slow or gone by now.
pub(super) fn stayed(cut: &[PathBuf], r: &Report) -> Vec<PathBuf> {
    let gone: HashSet<String> = r.facts.iter().filter_map(|f| if let ops::Fact::Moved(p, _) | ops::Fact::DirGone(p) = f { Some(ops::key(p)) } else { None }).collect();
    // With its folder an item inside it went too.
    cut.iter().filter(|p| !p.ancestors().any(|a| gone.contains(&ops::key(a)))).cloned().collect()
}

/// Empties the clipboard, unless something newer than `seq` is there.
fn forget(seq: u32) {
    if unsafe { GetClipboardSequenceNumber() } == seq {
        open(crate::win::hub(), || {
            let _ = unsafe { EmptyClipboard() };
        });
    }
}

thread_local! {
    /// The copy that waits for a slow drive or phone: its number (0: none), its window and the
    /// clipboard's number when it began.
    static COPYING: std::cell::Cell<(u32, isize, u32)> = const { std::cell::Cell::new((0, 0, 0)) };
}

static COPIES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

/// Copy `me`, which began when the clipboard's number was `seq`, is still the last thing copied,
/// here or in another program. From any thread.
pub(crate) fn copy_is_last(me: u32, seq: u32) -> bool {
    COPIES.load(std::sync::atomic::Ordering::Relaxed) == me + 1 && unsafe { GetClipboardSequenceNumber() } == seq
}

pub(crate) fn copy_begins(app: &App) -> u32 {
    let me = COPIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    COPYING.with(|c| c.set((me, app.hwnd.0 as isize, unsafe { GetClipboardSequenceNumber() })));
    me
}

/// The clipboard's number when copy `me` began; None when a later copy took its place.
pub(crate) fn copy_ends(me: u32) -> Option<u32> {
    COPYING.with(|c| (c.get().0 == me).then(|| c.replace((0, 0, 0)).2))
}

/// Copy ("copy") or cut ("cut") the selection, wherever its items live.
pub fn verb_on_selection(app: &mut App, verb: &'static str) {
    if verb == "cut" && app.refuses() || verb == "copy" && crate::search::declines_part(app) {
        return;
    }
    // A drive among the files of „Domů“ is not one to copy with them: all that is on it would go.
    if app.tab().loc == crate::app::Loc::Home && app.tab().sel.count() > 0 && crate::shellns::selected_files(app).is_none() {
        app.fail("Tyto položky nejsou soubory na disku.");
        return;
    }
    if app.offscreen || crate::shellns::command(app, verb) {
        return;
    }
    let paths = app.tab().selected_paths();
    if paths.is_empty() {
        return;
    }
    if paths.iter().any(|p| fsys::hung(p)) {
        app.fail(HUNG);
        return;
    }
    let (me, cut, asked) = (copy_begins(app), verb == "cut", paths.len());
    crate::bg::run_quick(app, move || ids(&paths).lists(), move |app, found| {
        // Another copy came meanwhile, here or in another program: that one stays.
        if copy_ends(me) != Some(unsafe { GetClipboardSequenceNumber() }) {
            return;
        }
        let ok = put(app.hwnd, &found, cut);
        if ok {
            app.note(if cut { "Vyjmuto – vložte klávesami Ctrl+V" } else { "Zkopírováno do schránky" });
            super::note_left_out(app);
        } else if found.count() > 0 {
            app.fail("Schránku teď používá jiný program. Zkuste to znovu.");
            return;
        }
        note_missing(app, found.count(), asked, found.away);
    });
}

/// Puts items on the clipboard as copied or cut.
pub(super) fn put(hwnd: HWND, found: &Lists, cut: bool) -> bool {
    found.data_object(hwnd).is_some_and(|d| {
        let effect = if cut { DROPEFFECT_MOVE } else { DROPEFFECT_COPY | DROPEFFECT_LINK };
        set_effect(&d, CFSTR_PREFERREDDROPEFFECT, effect) && unsafe { OleSetClipboard(&d) }.is_ok()
    })
}

/// Items without paths (and any paste into a phone, an archive or another shell place) are made
/// by the place's own drop target, exactly as when they are dropped there.
fn paste_by_shell(app: &mut App, dir: Option<PathBuf>, shell: Option<crate::shellns::ShellId>) {
    let place = dir.clone();
    let from = app.tab().loc.clone();
    let made = std::sync::Arc::new(std::sync::Mutex::new(None::<PathBuf>));
    let made2 = made.clone();
    let seq = unsafe { GetClipboardSequenceNumber() };
    // Only files are read here, on the UI thread; a phone or a remote desktop may take its time.
    let files = if has(CF_HDROP.0 as u32) { clipboard_files(app.hwnd).map(|c| c.0) } else { Some(Vec::new()) };
    let Some(sources) = files else {
        app.fail("Schránku teď používá jiný program. Zkuste to znovu.");
        return;
    };
    let zip = shell.as_ref().and_then(crate::shellns::archive_of);
    if let Some(why) = zip.as_ref().and_then(|_| crate::archive::twins(&sources)) {
        app.fail(&why);
        return;
    }
    let target = dir.clone().or_else(|| Some(zip.as_ref()?.parent()?.to_path_buf()));
    let plan = crate::progress::Plan { sources, target, ..Default::default() };
    let used = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let used2 = used.clone();
    run_plan(app.hwnd, "vložení".into(), plan, move |h| {
        let ok = (|| unsafe {
            OleInitialize(None).ok()?;
            let r = OleGetClipboard().ok().and_then(|d| {
                let files = crate::droptarget::hdrop_paths(&d);
                let before = dir.as_ref().map(|d| names(d)).unwrap_or_default();
                let target = match (&dir, &shell) {
                    (Some(p), _) => folder_target(h, p)?,
                    (None, id) => crate::shellns::drop_target(h, id.as_ref()?)?,
                };
                let cut = effect_of(&d, CFSTR_PREFERREDDROPEFFECT).is_some_and(|e| e.0 & DROPEFFECT_MOVE.0 != 0);
                let _away = crate::preview::let_go(files.iter().filter(|_| cut).chain(&zip).map(|p| &**p));
                let done = crate::undo::out_of_bin(&files, dir.as_deref(), || crate::archive::hand_over(zip.as_deref(), || crate::shellns::put(&target, &d, cut).is_ok()));
                used2.store(done && cut && !files.is_empty() && !files.iter().any(|p| ops::there(p)), std::sync::atomic::Ordering::Relaxed);
                *made2.lock().unwrap() = dir.as_ref().and_then(|d| created_since(d, &before).map(|n| d.join(n)));
                done.then_some(())
            });
            OleUninitialize();
            r
        })();
        Report { unsure: ok.is_some(), cancelled: ok.is_none(), ..Default::default() }
    }, Box::new(move |app, r| {
        if used.load(std::sync::atomic::Ordering::Relaxed) {
            forget(seq);
        }
        let Some(app) = app else { return };
        let made = made.lock().unwrap().take();
        if r.cancelled {
            app.fail(if place.is_some() { "Vložení se nepodařilo." } else { "Sem nelze vložit to, co je ve schránce." });
        } else if app.busy() {
            // The user went on meanwhile.
        } else if let Some(p) = made.filter(|p| crate::panes::with_folder(app, p.parent()).is_some()) {
            show(app, vec![p], false);
        } else if place.is_none() {
            // Not every place reports its changes.
            crate::panes::showing(app, &from, |app| app.reload(None));
        }
    }));
}

/// Text or a picture becomes a new file, which is renamed right away.
fn paste_new(app: &mut App, dir: PathBuf, image: bool) {
    let data = open(app.hwnd, || unsafe {
        if !image {
            let b = bytes(CF_UNICODETEXT.0 as u32)?;
            let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
            return Some(String::from_utf16_lossy(&w).into_bytes());
        }
        let png = bytes(format(w!("PNG"))).filter(|b| b.starts_with(b"\x89PNG"));
        png.or_else(|| png_of(windows::Win32::Graphics::Gdi::HBITMAP(GetClipboardData(CF_BITMAP.0 as u32).ok()?.0)).ok())
    })
    .flatten();
    let Some(data) = data else {
        app.fail("Vložení se nepodařilo.");
        return;
    };
    let (stem, ext, label) = if image { ("Obrázek ze schránky", "png", "vložení obrázku") } else { ("Text ze schránky", "txt", "vložení textu") };
    run_quick(app, label.into(), move |_| write_new(&dir, stem, ext, &data), name_it("Soubor"));
}

pub(super) fn write_new(dir: &Path, stem: &str, ext: &str, data: &[u8]) -> Report {
    let made = fm_fs::create_new_file(dir, stem, ext).and_then(|p| match std::fs::write(&p, data) {
        Ok(()) => Ok(p),
        Err(e) => {
            let _ = std::fs::remove_file(&p);
            Err(e)
        }
    });
    match made {
        Ok(p) => {
            notify_created(&p, false);
            Report { facts: vec![ops::Fact::Created(p.clone())], made: vec![p], ..Default::default() }
        }
        Err(e) => ops::failed(dir.join(stem), None, HRESULT::from_win32(e.raw_os_error().unwrap_or(0) as u32)),
    }
}

pub(super) unsafe fn png_of(b: windows::Win32::Graphics::Gdi::HBITMAP) -> Result<Vec<u8>> {
    use windows::Win32::Graphics::Imaging::*;
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let bmp = wic.CreateBitmapFromHBITMAP(b, windows::Win32::Graphics::Gdi::HPALETTE::default(), WICBitmapIgnoreAlpha)?;
        let out = SHCreateMemStream(None).ok_or_else(|| Error::from_hresult(E_OUTOFMEMORY))?;
        let enc = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        enc.Initialize(&out, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        enc.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.unwrap();
        frame.Initialize(None)?;
        frame.WriteSource(&bmp, std::ptr::null())?;
        frame.Commit()?;
        enc.Commit()?;
        let mut end = 0;
        out.Seek(0, STREAM_SEEK_END, Some(&mut end))?;
        out.Seek(0, STREAM_SEEK_SET, None)?;
        let mut v = vec![0u8; end as usize];
        out.Read(v.as_mut_ptr() as *mut c_void, end as u32, None).ok()?;
        Ok(v)
    }
}

// ---- cut items -----------------------------------------------------------------------------------

thread_local! {
    /// What is cut right now, in fm or elsewhere: drawn pale until it is pasted.
    static CUT: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

pub fn is_cut(p: &Path) -> bool {
    CUT.with(|c| {
        let c = c.borrow();
        !c.is_empty() && c.contains(&p.to_string_lossy().to_lowercase())
    })
}

/// How strongly an item's icon and name are drawn: hidden items are pale, of cut ones only the
/// icon (Explorer): they are still selected then, and the name must stay readable.
pub fn dim(e: &Entry, path: impl FnOnce() -> PathBuf) -> (f32, f32) {
    if e.is_hidden() || e.missing() {
        (0.55, 0.55)
    } else if CUT.with(|c| !c.borrow().is_empty()) && is_cut(&path()) {
        (0.5, 1.0)
    } else {
        (1.0, 1.0)
    }
}

pub fn set_cut(paths: &[PathBuf]) {
    CUT.with(|c| *c.borrow_mut() = paths.iter().map(|p| p.to_string_lossy().to_lowercase()).collect());
}

/// WM_CLIPBOARDUPDATE in the hub.
pub fn clipboard_changed() {
    let cut = if has(CF_HDROP.0 as u32) && has(format(CFSTR_PREFERREDDROPEFFECT)) {
        clipboard_files(crate::win::hub()).filter(|f| f.1).map(|f| f.0).unwrap_or_default()
    } else {
        Vec::new()
    };
    let was = CUT.with(|c| !c.borrow().is_empty());
    set_cut(&cut);
    if was || !cut.is_empty() {
        crate::win::for_each_app(|a| a.invalidate());
    }
}

/// Esc takes back a cut made in this process. False when there is none.
pub fn cancel_cut(app: &mut App) -> bool {
    let mut pid = 0;
    unsafe {
        if let Ok(o) = GetClipboardOwner() {
            GetWindowThreadProcessId(o, Some(&mut pid));
        }
    }
    if app.offscreen || pid != std::process::id() || CUT.with(|c| c.borrow().is_empty()) {
        return false;
    }
    open(app.hwnd, || {
        let _ = unsafe { EmptyClipboard() };
    });
    app.note("Vyjmutí zrušeno");
    true
}

/// Explorer's "Copy as path": quoted full paths, one per line.
pub fn copy_path(app: &mut App) {
    if crate::search::declines_part(app) {
        return;
    }
    let paths = app.tab().selected_paths();
    let text = if let Some(t) = crate::shellns::paths_text(app) {
        t
    } else if paths.is_empty() {
        app.tab()
            .loc
            .folder()
            .map(|d| format!("\"{}\"", d.display()))
            .unwrap_or_default()
    } else {
        paths
            .iter()
            .map(|p| format!("\"{}\"", p.display()))
            .collect::<Vec<_>>()
            .join("\r\n")
    };
    if set_clipboard_text(app.hwnd, &text) {
        app.note("Cesta zkopírována");
        super::note_left_out(app);
    }
}

pub(crate) fn set_clipboard_text(hwnd: HWND, text: &str) -> bool {
    let w = wide(text);
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let bytes = w.len() * 2;
        let ok = (|| -> Option<()> {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes).ok()?;
            let p = GlobalLock(h) as *mut u16;
            if p.is_null() {
                return None;
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            let _ = GlobalUnlock(h);
            SetClipboardData(13, Some(HANDLE(h.0))).ok()?; // CF_UNICODETEXT
            Some(())
        })()
        .is_some();
        let _ = CloseClipboard();
        ok
    }
}

