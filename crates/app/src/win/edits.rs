//! The window's text fields: search, path, rename, batch rename and palette as child EDITs.
use super::*;

pub(super) fn colorref(c: crate::theme::Color) -> COLORREF {
    COLORREF(
        (c.r * 255.0).round() as u32
            | (((c.g * 255.0).round() as u32) << 8)
            | (((c.b * 255.0).round() as u32) << 16),
    )
}

pub(super) fn ui_font(app: &App, px: f32) -> HFONT {
    unsafe {
        CreateFontW(
            -((px * app.scale).round() as i32),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            w!("Segoe UI Variable Text"),
        )
    }
}

pub(super) fn edit_rect(app: &App, kind: EditKind, index: usize) -> crate::geom::Rect {
    use crate::geom::Rect;
    match kind {
        EditKind::BatchA => crate::batch::edit_rect(app, 0),
        EditKind::BatchB => crate::batch::edit_rect(app, 1),
        EditKind::Palette => crate::palette::edit_rect(app),
        EditKind::Search => app
            .lay
            .search
            .cut_left(30.0)
            .cut_right(8.0)
            .center(app.lay.search.w - 38.0, 18.0),
        EditKind::Path => {
            let t = app.lay.title;
            Rect::new(t.x + 8.0, t.cy() - 9.0, t.w - 16.0, 18.0)
        }
        EditKind::Rename => match app.tab().view {
            crate::app::View::Icons => {
                let (_, name) = paint::tile_parts(app, index);
                Rect::new(name.x, name.y, name.w, 18.0)
            }
            crate::app::View::Tiles => {
                let (_, name) = paint::tiles_parts(app, index);
                Rect::new(name.x - 3.0, name.y, name.w + 3.0, 18.0)
            }
            crate::app::View::Columns => crate::views::column_name(app.row_rect(index)),
            crate::app::View::Gallery => crate::views::gallery_name(app),
            _ => {
                let r = app.row_rect(index);
                let name_x = app.lay.body.x + crate::layout::INSET + 28.0;
                let w = paint::name_col_width(app) - 36.0;
                Rect::new(name_x - 3.0, r.cy() - 9.0, w.max(80.0), 18.0)
            }
        },
    }
}

pub(super) fn create_edit(
    app: &mut App,
    kind: EditKind,
    index: usize,
    text: &str,
    sel: (i32, i32),
) -> Option<HWND> {
    destroy_edit(app.hwnd, kind);
    let t = &app.theme;
    let (bg, fg) = match kind {
        EditKind::Search | EditKind::Path => (paint::over(t.field, t.chrome), t.ink),
        EditKind::Rename => (t.card, t.ink),
        EditKind::BatchA | EditKind::BatchB => (paint::over(t.field, t.card), t.ink),
        EditKind::Palette => (t.card, t.ink),
    };
    let r = edit_rect(app, kind, index);
    let id = match kind {
        EditKind::Search => EDIT_SEARCH,
        EditKind::Rename => EDIT_RENAME,
        EditKind::Path => EDIT_PATH,
        EditKind::BatchA => EDIT_BATCH_A,
        EditKind::BatchB => EDIT_BATCH_B,
        EditKind::Palette => EDIT_PALETTE,
    };
    let w = wide(text);
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED,
            w!("EDIT"),
            PCWSTR(w.as_ptr()),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            (r.x * app.scale).round() as i32,
            (r.y * app.scale).round() as i32,
            (r.w * app.scale).round() as i32,
            (r.h * app.scale).round() as i32,
            Some(app.hwnd),
            Some(HMENU(id as *mut c_void)),
            None,
            None,
        )
        .ok()?;
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        let font = ui_font(app, 13.0);
        SendMessageW(
            hwnd,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
        SendMessageW(
            hwnd,
            EM_SETMARGINS,
            Some(WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize)),
            Some(LPARAM(0)),
        );
        let _ = SetWindowSubclass(hwnd, Some(edit_proc), id, 0);
        if kind == EditKind::Path {
            let _ = SHAutoComplete(hwnd, SHACF_FILESYS_DIRS | SHACF_AUTOSUGGEST_FORCE_ON);
        }
        let bgc = colorref(bg);
        let brush = CreateSolidBrush(bgc);
        EDITS.with(|e| {
            e.borrow_mut().push(Edit {
                owner: app.hwnd,
                hwnd,
                kind,
                index,
                path: if kind == EditKind::Rename { app.tab().path_of(index) } else { PathBuf::new() },
                font,
                brush,
                bg: bgc,
                fg: colorref(fg),
            })
        });
        SendMessageW(
            hwnd,
            EM_SETSEL,
            Some(WPARAM(sel.0 as usize)),
            Some(LPARAM(sel.1 as isize)),
        );
        let _ = SetFocus(Some(hwnd));
        Some(hwnd)
    }
}

pub(super) fn destroy_edit(owner: HWND, kind: EditKind) {
    let gone = EDITS.with(|e| {
        let mut v = e.borrow_mut();
        v.iter().position(|x| x.owner == owner && x.kind == kind).map(|i| v.remove(i))
    });
    if let Some(ed) = gone {
        unsafe {
            let _ = RemoveWindowSubclass(ed.hwnd, Some(edit_proc), 0);
            let _ = DestroyWindow(ed.hwnd);
            let _ = DeleteObject(ed.font.into());
            let _ = DeleteObject(ed.brush.into());
        }
    }
}

pub(super) fn edit_of(owner: HWND, kind: EditKind) -> Option<(HWND, usize)> {
    EDITS.with(|e| {
        e.borrow()
            .iter()
            .find(|x| x.owner == owner && x.kind == kind)
            .map(|x| (x.hwnd, x.index))
    })
}

pub(super) fn edit_text(h: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(h);
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(h, &mut buf);
        String::from_utf16_lossy(&buf[..got as usize])
    }
}

pub(super) fn position_edits(app: &App) {
    let list: Vec<(HWND, EditKind, usize)> = EDITS.with(|e| {
        e.borrow()
            .iter()
            .filter(|x| x.owner == app.hwnd)
            .map(|x| (x.hwnd, x.kind, x.index))
            .collect()
    });
    for (h, kind, index) in list {
        let r = edit_rect(app, kind, index);
        unsafe {
            let _ = SetWindowPos(
                h,
                None,
                (r.x * app.scale).round() as i32,
                (r.y * app.scale).round() as i32,
                (r.w * app.scale).round() as i32,
                (r.h * app.scale).round() as i32,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

/// (Re)creates the batch rename sheet's fields for its current mode, or removes them.
/// After a DPI or theme change: the fields are recreated on demand with the new font and
/// colours; the palette's comes back at once with its query.
pub(super) fn rebuild_edits(app: &mut App) {
    // An open rename comes back with its text and selection: a system broadcast must neither
    // commit half a name nor drop it.
    let rename = rename_edit(app).and_then(|(h, row, _)| {
        let (mut a, mut b) = (0u32, 0u32);
        unsafe {
            SendMessageW(h, EM_GETSEL, Some(WPARAM(&mut a as *mut u32 as usize)), Some(LPARAM(&mut b as *mut u32 as isize)));
        }
        row.map(|r| (r, edit_text(h), (a as i32, b as i32)))
    });
    let query = edit_of(app.hwnd, EditKind::Palette).map(|(h, _)| edit_text(h));
    // So does what is being typed into search or the path, with the focus where it was.
    let typed: Vec<(EditKind, String, (i32, i32), bool)> = [EditKind::Search, EditKind::Path]
        .into_iter()
        .filter_map(|k| {
            let (h, _) = edit_of(app.hwnd, k)?;
            let (mut a, mut b) = (0u32, 0u32);
            unsafe {
                SendMessageW(h, EM_GETSEL, Some(WPARAM(&mut a as *mut u32 as usize)), Some(LPARAM(&mut b as *mut u32 as isize)));
                Some((k, edit_text(h), (a as i32, b as i32), GetFocus() == h))
            }
        })
        .collect();
    for k in [EditKind::Search, EditKind::Rename, EditKind::Path, EditKind::Palette] {
        destroy_edit(app.hwnd, k);
    }
    for (k, text, sel, focused) in typed {
        let focus = app.focus;
        let before = unsafe { GetFocus() };
        create_edit(app, k, 0, &text, sel);
        if !focused {
            unsafe {
                let _ = SetFocus(Some(before));
            }
            app.focus = focus;
        } else if k == EditKind::Search {
            app.focus = Focus::Search;
        }
    }
    if app.batch.is_some() {
        batch_fields(app);
    }
    if let Some((row, text, sel)) = rename {
        create_edit(app, EditKind::Rename, row, &text, sel);
    }
    if app.palette.is_some() {
        palette_field(app, true);
        if let (Some(q), Some((h, _))) = (query, edit_of(app.hwnd, EditKind::Palette)) {
            let w = wide(&q);
            let n = q.encode_utf16().count();
            unsafe {
                // EN_CHANGE filters the list again.
                let _ = SetWindowTextW(h, PCWSTR(w.as_ptr()));
                SendMessageW(h, EM_SETSEL, Some(WPARAM(n)), Some(LPARAM(n as isize)));
            }
        }
    }
}

/// Shows (and focuses) or removes the palette's text field.
pub fn palette_field(app: &mut App, on: bool) {
    if !on {
        // Only when the field still has the focus: not when the user clicked elsewhere.
        let had_focus = edit_of(app.hwnd, EditKind::Palette).is_some_and(|(h, _)| unsafe { GetFocus() } == h);
        destroy_edit(app.hwnd, EditKind::Palette);
        if had_focus {
            unsafe {
                let _ = SetFocus(Some(app.hwnd));
            }
        }
        return;
    }
    let h = match edit_of(app.hwnd, EditKind::Palette) {
        Some((h, _)) => Some(h),
        None => create_edit(app, EditKind::Palette, 0, "", (0, 0)),
    };
    if let Some(h) = h {
        unsafe {
            let _ = SetFocus(Some(h));
        }
    }
}

pub fn batch_fields(app: &mut App) {
    destroy_edit(app.hwnd, EditKind::BatchA);
    destroy_edit(app.hwnd, EditKind::BatchB);
    let Some(b) = &app.batch else {
        unsafe {
            let _ = SetFocus(Some(app.hwnd));
        }
        return;
    };
    let (a, bt, mode) = (b.a.clone(), b.b.clone(), b.mode);
    if crate::batch::has_b(mode) {
        let n = bt.encode_utf16().count() as i32;
        create_edit(app, EditKind::BatchB, 0, &bt, (n, n));
    }
    let n = a.encode_utf16().count() as i32;
    create_edit(app, EditKind::BatchA, 0, &a, (0, n));
}

/// The keyboard goes where the batch sheet's focus is: into a text field, or to the window.
pub fn batch_focus(app: &mut App) {
    use crate::batch::Control;
    let Some(b) = &app.batch else { return };
    let field = match b.focus {
        Control::A => edit_of(app.hwnd, EditKind::BatchA),
        Control::B => edit_of(app.hwnd, EditKind::BatchB),
        _ => None,
    };
    unsafe {
        let _ = SetFocus(Some(field.map_or(app.hwnd, |f| f.0)));
        if let Some((h, _)) = field {
            SendMessageW(h, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    }
}

pub fn search_active(app: &App) -> bool {
    edit_of(app.hwnd, EditKind::Search).is_some()
}

pub fn renaming_index(app: &App) -> Option<usize> {
    rename_edit(app).and_then(|e| e.1)
}

/// A rename field is open in this window.
pub fn renaming(app: &App) -> bool {
    edit_of(app.hwnd, EditKind::Rename).is_some()
}

/// The open rename field, the row of the item it was opened on and that item's path. The row
/// follows the item when the list changed under the field; None when the item is gone.
pub(super) fn rename_edit(app: &App) -> Option<(HWND, Option<usize>, PathBuf)> {
    let (h, i, p) = EDITS.with(|e| {
        e.borrow()
            .iter()
            .find(|x| x.owner == app.hwnd && x.kind == EditKind::Rename)
            .map(|x| (x.hwnd, x.index, x.path.clone()))
    })?;
    let t = app.tab();
    let dir = t.dir();
    let at = |k: usize| t.entries.get(k).is_some_and(|e| e.path_in(&dir) == p);
    let row = if at(i) { Some(i) } else { (0..t.entries.len()).find(|&k| at(k)) };
    if let Some(r) = row.filter(|&r| r != i) {
        EDITS.with(|e| {
            if let Some(x) = e.borrow_mut().iter_mut().find(|x| x.hwnd == h) {
                x.index = r;
            }
        });
    }
    Some((h, row, p))
}

/// Where the rename field sits, so paint can draw its frame around the EDIT.
pub fn rename_rect(app: &App) -> Option<crate::geom::Rect> {
    renaming_index(app).map(|i| edit_rect(app, EditKind::Rename, i))
}

/// Quick Look forwards navigation keys to its owner window's selection.
pub fn forward_key(ql: HWND, vk: VIRTUAL_KEY) {
    let owner = unsafe { GetWindow(ql, GW_OWNER) }.unwrap_or_default();
    let Some(app) = (unsafe { app_of(owner).as_mut() }) else { return };
    app.key(vk, false, false, false);
    app.invalidate();
}

pub fn path_editing(app: &App) -> bool {
    edit_of(app.hwnd, EditKind::Path).is_some()
}

pub fn focus_search(app: &mut App) {
    if let Some((h, _)) = edit_of(app.hwnd, EditKind::Search) {
        unsafe {
            let _ = SetFocus(Some(h));
            SendMessageW(h, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    } else {
        let text = app.search_text.clone();
        let n = text.encode_utf16().count() as i32;
        create_edit(app, EditKind::Search, 0, &text, (0, n));
    }
    app.focus = Focus::Search;
    app.invalidate();
}

/// Another part of the window takes the keyboard from the search field.
pub fn end_search_focus(app: &mut App) {
    if app.focus == Focus::Search {
        app.focus = Focus::Content;
        unsafe {
            let _ = SetFocus(Some(app.hwnd));
        }
    }
}

pub fn clear_search(app: &mut App) {
    destroy_edit(app.hwnd, EditKind::Search);
    app.search_text.clear();
    app.focus = Focus::Content;
    unsafe {
        let _ = SetFocus(Some(app.hwnd));
    }
    if matches!(app.tab().loc, Loc::Search { .. }) {
        let prev = app.search_prev.take();
        let t = app.tab_mut();
        t.loc = prev.unwrap_or(Loc::Computer);
        t.scroll = 0.0;
        app.reload(None);
    }
    app.invalidate();
}

pub(super) fn search_changed(app: &mut App, text: String) {
    app.search_text = text.clone();
    if text.trim().is_empty() {
        if matches!(app.tab().loc, Loc::Search { .. }) {
            let prev = app.search_prev.take();
            let t = app.tab_mut();
            t.loc = prev.unwrap_or(Loc::Computer);
            app.reload(None);
        }
        app.invalidate();
        return;
    }
    let scope = match &app.tab().loc {
        Loc::Search { scope, .. } => scope.clone(),
        other => {
            let prev = Some(other.clone());
            let scope = crate::search::default_scope(other);
            app.search_prev = prev;
            scope
        }
    };
    let t = app.tab_mut();
    if !matches!(t.loc, Loc::Search { .. }) {
        t.by_rank = true;
    }
    t.loc = Loc::Search { text, scope };
    t.scroll = 0.0;
    crate::search::run(app);
    set_title(app);
    app.relayout();
    app.invalidate();
}

/// The search field shows the current tab's query: after Back/Forward, a tab switch or a saved
/// search it would otherwise keep a stale one, and the next keystroke would search for that.
pub fn sync_search_field(app: &mut App) {
    let want = match &app.tab().loc {
        Loc::Search { text, .. } => text.clone(),
        _ => String::new(),
    };
    if app.search_text == want {
        return;
    }
    app.search_text = want.clone();
    if let Some((h, _)) = edit_of(app.hwnd, EditKind::Search) {
        if want.is_empty() && unsafe { GetFocus() } != h {
            destroy_edit(app.hwnd, EditKind::Search);
        } else {
            // EN_CHANGE sees the text equal to search_text and does not search again.
            let w = wide(&want);
            let n = want.encode_utf16().count();
            unsafe {
                let _ = SetWindowTextW(h, PCWSTR(w.as_ptr()));
                SendMessageW(h, EM_SETSEL, Some(WPARAM(n)), Some(LPARAM(n as isize)));
            }
        }
    }
}

pub fn go_to_folder(app: &mut App) {
    let text = app
        .tab()
        .loc
        .folder()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let n = text.encode_utf16().count() as i32;
    create_edit(app, EditKind::Path, 0, &text, (0, n));
    app.invalidate();
}

pub(super) fn path_entered(app: &mut App, text: &str) {
    destroy_edit(app.hwnd, EditKind::Path);
    unsafe {
        let _ = SetFocus(Some(app.hwnd));
    }
    let raw = text.trim().trim_matches('"');
    if raw.is_empty() {
        return;
    }
    let expanded = expand_env(raw);
    let mut p = PathBuf::from(&expanded);
    if expanded.starts_with('~') {
        if let Some(home) = crate::fsys::known_folder(&FOLDERID_Profile) {
            p = home.join(
                expanded
                    .trim_start_matches('~')
                    .trim_start_matches(['\\', '/']),
            );
        }
    } else if p.is_relative() {
        if let Some(cur) = app.tab().loc.folder() {
            p = cur.join(&p);
        }
    }
    if p.is_dir() {
        app.go(Loc::Folder(p));
    } else if p.is_file() {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
        if let Some(parent) = p.parent() {
            app.go_select(Loc::Folder(parent.to_path_buf()), name);
        }
    } else {
        app.note(&format!("Složka „{raw}“ neexistuje."));
    }
}

pub fn expand_env(s: &str) -> String {
    let w = wide(s);
    let mut buf = vec![0u16; 4096];
    let n = unsafe {
        windows::Win32::System::Environment::ExpandEnvironmentStringsW(
            PCWSTR(w.as_ptr()),
            Some(&mut buf),
        )
    };
    if n == 0 || n as usize > buf.len() {
        return s.to_string();
    }
    String::from_utf16_lossy(&buf[..(n as usize).saturating_sub(1)])
}

pub fn begin_rename(app: &mut App) {
    if app.tab().sel.count() > 1 {
        crate::batch::open(app);
        return;
    }
    let t = app.tab();
    if t.loading && t.pending_select.is_some() && !matches!(t.loc, Loc::Shell { .. }) {
        // The new item is not listed yet (a slow drive): renamed once it is.
        app.tab_mut().rename_on_load = true;
        return;
    }
    let Some(i) = t
        .sel
        .focus
        .filter(|&f| t.sel.is(f))
        .or_else(|| t.sel.first())
    else {
        return;
    };
    let e = &t.entries[i];
    let name = match crate::shellns::edit_name(app, i) {
        Some(n) => n,
        None if matches!(t.loc, Loc::Shell { .. } | Loc::Computer) => return,
        None => e.name.clone(),
    };
    let stem = if e.is_dir {
        name.encode_utf16().count()
    } else {
        name.rfind('.')
            .filter(|&k| k > 0)
            .map(|k| name[..k].encode_utf16().count())
            .unwrap_or(name.encode_utf16().count())
    };
    app.tab_mut().sel.select_only(i);
    app.reveal_focus();
    create_edit(app, EditKind::Rename, i, &name, (0, stem as i32));
    app.invalidate();
}

/// Commits an open rename (before anything reorders the list under it).
pub fn end_rename(app: &mut App) {
    if edit_of(app.hwnd, EditKind::Rename).is_some() {
        commit_rename(app, false);
    }
}

pub(super) fn commit_rename(app: &mut App, cancel: bool) {
    let Some((h, row, path)) = rename_edit(app) else {
        return;
    };
    let text = edit_text(h);
    // Only take focus back when the edit still has it (not when the user clicked into search).
    let had_focus = unsafe { GetFocus() } == h;
    destroy_edit(app.hwnd, EditKind::Rename);
    if had_focus {
        unsafe {
            let _ = SetFocus(Some(app.hwnd));
        }
    }
    app.invalidate();
    if !cancel {
        match row {
            Some(i) => apply_rename(app, i, text),
            None if path.file_name().is_some_and(|n| *n != *text.trim_end()) => {
                app.note("Položka mezitím zmizela, nic se nepřejmenovalo.")
            }
            None => {}
        }
    }
    // What waited for the field to close: search results, a re-sort by folder size.
    app.flush_deferred();
}

pub(super) fn apply_rename(app: &mut App, i: usize, text: String) {
    if crate::shellns::rename(app, i, &text) {
        return;
    }
    let old = app.tab().path_of(i);
    let old_name = app.tab().entries[i].name.clone();
    let new_name = text.trim_end().to_string();
    if new_name == old_name || new_name.is_empty() {
        return;
    }
    crate::shell::rename(app, &old, &new_name, renamed);
}

/// The item is renamed on the disk: the list follows.
fn renamed(app: &mut App, old: &Path, new_name: &str) {
    if matches!(app.tab().loc, Loc::Folder(_)) {
        if app.tab().loc.folder() == old.parent() {
            app.reload(Some(new_name));
        }
        return;
    }
    let Some(i) = (0..app.tab().entries.len()).find(|&i| app.tab().path_of(i) == old) else { return };
    let folders_first = app.prefs.folders_first;
    let t = app.tab_mut();
    t.entries[i].name = new_name.to_string();
    if let Some(f) = &mut t.entries[i].full {
        f.set_file_name(new_name);
    }
    // Search and Recents patch the item in place: its sort place and group follow.
    t.resort(folders_first);
    app.reveal_focus();
    if matches!(app.tab().loc, Loc::Search { .. }) {
        crate::search::after_rename(app);
    }
}

pub(super) unsafe extern "system" fn edit_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM, id: usize, d: usize) -> LRESULT {
    // Reached from the message loop, not through wndproc: a dialog started from the field (the
    // palette's commands) must see itself nested.
    let r = {
        let _busy = Busy::new();
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { edit_proc_inner(h, m, w, l, id, d) }))
    };
    match r {
        Ok(r) => r,
        Err(e) => {
            crate::prefs::log(&format!("panic in edit_proc (msg {m:#x}): {}", panic_text(&e)));
            unsafe { DefSubclassProc(h, m, w, l) }
        }
    }
}

pub(super) unsafe fn edit_proc_inner(
    h: HWND,
    m: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    let app = app_of(unsafe { GetParent(h) }.unwrap_or_default());
    if app.is_null() {
        return unsafe { DefSubclassProc(h, m, w, l) };
    }
    let app = unsafe { &mut *app };
    match (m, id) {
        (WM_KEYDOWN, _) | (WM_CHAR, _) => {
            let vk = VIRTUAL_KEY(w.0 as u16);
            let is_char = m == WM_CHAR;
            match id {
                EDIT_RENAME => {
                    if !is_char && vk == VK_RETURN {
                        commit_rename(app, false);
                        return LRESULT(0);
                    }
                    if !is_char && vk == VK_ESCAPE {
                        commit_rename(app, true);
                        return LRESULT(0);
                    }
                    if is_char && (w.0 == 13 || w.0 == 27) {
                        return LRESULT(0);
                    }
                }
                EDIT_SEARCH => {
                    if !is_char && vk == VK_ESCAPE {
                        clear_search(app);
                        return LRESULT(0);
                    }
                    if !is_char && (vk == VK_RETURN || vk == VK_DOWN) {
                        app.focus = Focus::Content;
                        unsafe {
                            let _ = SetFocus(Some(app.hwnd));
                        }
                        if app.tab().sel.count() == 0 && !app.tab().entries.is_empty() {
                            app.tab_mut().sel.select_only(0);
                        }
                        app.kb = true;
                        app.invalidate();
                        return LRESULT(0);
                    }
                    if !is_char && (vk == VK_TAB || vk == VK_F6) {
                        crate::focus::next(app, unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0);
                        return LRESULT(0);
                    }
                    if is_char && (w.0 == 13 || w.0 == 27 || w.0 == 9) {
                        return LRESULT(0);
                    }
                }
                EDIT_PALETTE => {
                    // Home/End stay with the text; the list takes the rest.
                    if !is_char && !matches!(vk, VK_HOME | VK_END) && crate::palette::key(app, vk) {
                        return LRESULT(0);
                    }
                    if is_char && (w.0 == 13 || w.0 == 27) {
                        return LRESULT(0);
                    }
                }
                EDIT_BATCH_A | EDIT_BATCH_B => {
                    if !is_char && vk == VK_RETURN {
                        crate::batch::apply(app);
                        return LRESULT(0);
                    }
                    if !is_char && vk == VK_ESCAPE {
                        crate::batch::close(app);
                        return LRESULT(0);
                    }
                    if !is_char && vk == VK_TAB {
                        crate::batch::tab(app, unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0);
                        return LRESULT(0);
                    }
                    if is_char && (w.0 == 13 || w.0 == 27 || w.0 == 9) {
                        return LRESULT(0);
                    }
                }
                EDIT_PATH => {
                    if !is_char && vk == VK_RETURN {
                        let t = edit_text(h);
                        path_entered(app, &t);
                        return LRESULT(0);
                    }
                    if !is_char && vk == VK_ESCAPE {
                        destroy_edit(app.hwnd, EditKind::Path);
                        unsafe {
                            let _ = SetFocus(Some(app.hwnd));
                        }
                        app.invalidate();
                        return LRESULT(0);
                    }
                    if is_char && (w.0 == 13 || w.0 == 27) {
                        return LRESULT(0);
                    }
                }
                _ => {}
            }
            // Ctrl+A selects all (single-line EDIT does not by default).
            if !is_char && vk == VK_A && unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0 {
                unsafe { SendMessageW(h, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1))) };
                return LRESULT(0);
            }
            if is_char && w.0 == 1 {
                return LRESULT(0);
            }
        }
        (WM_KILLFOCUS, EDIT_RENAME) => {
            let r = unsafe { DefSubclassProc(h, m, w, l) };
            commit_rename(app, false);
            return r;
        }
        (WM_SETFOCUS, EDIT_BATCH_A | EDIT_BATCH_B) => {
            if let Some(b) = app.batch.as_mut() {
                b.focus = if id == EDIT_BATCH_A { crate::batch::Control::A } else { crate::batch::Control::B };
                app.invalidate();
            }
        }
        (WM_KILLFOCUS, EDIT_PALETTE) => {
            // A click in the window keeps it open (the click decides); another app closes it.
            let r = unsafe { DefSubclassProc(h, m, w, l) };
            if w.0 as *mut c_void != app.hwnd.0 {
                crate::palette::close(app);
            }
            return r;
        }
        (WM_KILLFOCUS, EDIT_PATH) => {
            let r = unsafe { DefSubclassProc(h, m, w, l) };
            destroy_edit(app.hwnd, EditKind::Path);
            app.invalidate();
            return r;
        }
        (WM_KILLFOCUS, EDIT_SEARCH) => {
            if app.focus == Focus::Search {
                app.focus = Focus::Content;
            }
            if app.search_text.is_empty() {
                let r = unsafe { DefSubclassProc(h, m, w, l) };
                destroy_edit(app.hwnd, EditKind::Search);
                app.invalidate();
                return r;
            }
            app.invalidate();
        }
        _ => {}
    }
    unsafe { DefSubclassProc(h, m, w, l) }
}
