//! The window's text fields: search, path, rename, batch rename and palette as child EDITs.
use super::*;

pub fn colorref(c: crate::theme::Color) -> COLORREF {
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
        EditKind::Side => crate::resize::edit_rect(app),
        EditKind::Palette => crate::palette::edit_rect(app),
        EditKind::Search => app
            .lay
            .search
            .cut_left(30.0)
            .cut_right(8.0)
            .center(app.lay.search.w - 38.0, 18.0),
        EditKind::Path => crate::address::edit_rect(app),
        EditKind::Rename => match app.tab().view {
            crate::app::View::Icons => {
                let (_, name) = paint::tile_parts(app, index);
                Rect::new(name.x, name.y, name.w, 18.0)
            }
            crate::app::View::Tiles => {
                let (_, name) = paint::tiles_parts(app, index);
                Rect::new(name.x - 3.0, name.y, name.w + 3.0, 18.0)
            }
            crate::app::View::Columns => crate::views::column_name(app, app.row_rect(index)),
            crate::app::View::Gallery => crate::views::gallery_name(app),
            crate::app::View::Names => crate::names::edit_rect(app, index),
            _ => {
                let r = app.row_rect(index);
                let name_x = r.x + crate::layout::INSET + 28.0 + crate::boxes::indent(app);
                let w = paint::name_col_width(app) - 36.0 - crate::boxes::indent(app);
                Rect::new(name_x - 3.0, r.cy() - 9.0, w.max(80.0), 18.0)
            }
        },
    }
}

/// A text field's ground on `base`: solid, for the text box in it cannot be see-through. Dark
/// glass recesses it, as the search field at rest.
pub fn field_ground(t: &crate::theme::Theme, base: crate::theme::Color) -> crate::theme::Color {
    paint::over(t.glass.as_ref().filter(|_| t.is_dark()).map_or(t.field, |g| g.field), base)
}

pub fn address_ground(t: &crate::theme::Theme) -> crate::theme::Color {
    field_ground(t, if t.glass.is_some() { t.chrome } else { t.card })
}

fn edit_colors(app: &App, kind: EditKind) -> (COLORREF, COLORREF) {
    let t = &app.theme;
    let bg = match kind {
        EditKind::Search => field_ground(t, t.chrome),
        EditKind::Path => address_ground(t),
        EditKind::Palette if t.glass.is_some() => field_ground(t, t.card),
        EditKind::Rename | EditKind::Palette => t.card,
        EditKind::BatchA | EditKind::BatchB | EditKind::Side => field_ground(t, t.card),
    };
    (colorref(bg), colorref(t.ink))
}

pub(super) fn create_edit(
    app: &mut App,
    kind: EditKind,
    index: usize,
    text: &str,
    sel: (i32, i32),
) -> Option<HWND> {
    destroy_edit(app.hwnd, kind);
    let (bgc, fgc) = edit_colors(app, kind);
    let r = edit_rect(app, kind, index);
    let id = match kind {
        EditKind::Search => EDIT_SEARCH,
        EditKind::Rename => EDIT_RENAME,
        EditKind::Path => EDIT_PATH,
        EditKind::BatchA => EDIT_BATCH_A,
        EditKind::BatchB => EDIT_BATCH_B,
        EditKind::Palette => EDIT_PALETTE,
        EditKind::Side => EDIT_SIDE,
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
        let batch = app.batch.as_ref().map_or(("", ""), |b| crate::batch::labels(b.mode));
        crate::uia::name_field(hwnd, match kind {
            EditKind::Search => "Hledat",
            EditKind::Rename => "Nový název",
            EditKind::Path => "Cesta",
            EditKind::BatchA => batch.0.trim_end_matches(':'),
            EditKind::BatchB => batch.1.trim_end_matches(':'),
            EditKind::Palette if crate::palette::of_columns(app) => "Hledat sloupec",
            EditKind::Palette => "Příkaz nebo místo",
            EditKind::Side => "Delší strana nejvýš v pixelech",
        });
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
                fg: fgc,
                scale: app.scale,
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
            // Its focus loss is ours, not the user's: the field's own handler must not see it.
            let _ = RemoveWindowSubclass(ed.hwnd, Some(edit_proc), GetDlgCtrlID(ed.hwnd) as usize);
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

pub(crate) fn position_edits(app: &App) {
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

/// After a DPI or theme change: the fields are recreated with the new font and colours, each
/// with its text. Windows sends these broadcasts also when nothing here changed; then the
/// fields stay as they are (a half-composed letter, their undo).
pub(super) fn rebuild_edits(app: &mut App) {
    let same = EDITS.with(|e| e.borrow().iter().filter(|x| x.owner == app.hwnd).all(|x| x.scale == app.scale && (x.bg, x.fg) == edit_colors(app, x.kind)));
    if same {
        position_edits(app);
        return;
    }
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
    if app.resize.is_some() {
        resize_field(app);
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

/// (Re)creates the batch rename sheet's fields for its current mode, or removes them.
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

/// (Re)creates the resize sheet's field, or removes it.
pub fn resize_field(app: &mut App) {
    destroy_edit(app.hwnd, EditKind::Side);
    let Some(r) = &app.resize else {
        unsafe {
            let _ = SetFocus(Some(app.hwnd));
        }
        return;
    };
    let (text, focus) = (r.side.clone(), r.focus);
    create_edit(app, EditKind::Side, 0, &text, (0, -1));
    // (A new field takes the keyboard.)
    app.resize.iter_mut().for_each(|r| r.focus = focus);
    resize_focus(app);
}

/// The keyboard goes where the resize sheet's focus is.
pub fn resize_focus(app: &mut App) {
    let field = edit_of(app.hwnd, EditKind::Side).filter(|_| app.resize.as_ref().is_some_and(|r| r.focus == crate::resize::Control::Side));
    unsafe {
        let _ = SetFocus(Some(field.map_or(app.hwnd, |f| f.0)));
        if let Some((h, _)) = field {
            SendMessageW(h, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    }
}

/// The field says what the sheet has picked.
pub fn resize_text(app: &App) {
    if let (Some(r), Some((h, _))) = (&app.resize, edit_of(app.hwnd, EditKind::Side)) {
        let w = wide(&r.side);
        let _ = unsafe { SetWindowTextW(h, PCWSTR(w.as_ptr())) };
    }
}

pub fn search_active(app: &App) -> bool {
    edit_of(app.hwnd, EditKind::Search).is_some()
}

pub fn renaming_index(app: &App) -> Option<usize> {
    if app.guest {
        return None;
    }
    rename_edit(app).and_then(|e| e.1)
}

/// A rename field is open in this window.
pub fn renaming(app: &App) -> bool {
    edit_of(app.hwnd, EditKind::Rename).is_some()
}

/// fm renamed or moved a folder above the item whose name is being typed (follow.rs): the item is there now.
pub fn follow_rename(owner: HWND, ways: &crate::follow::Ways) {
    EDITS.with(|e| {
        for x in e.borrow_mut().iter_mut().filter(|x| x.owner == owner && x.kind == EditKind::Rename) {
            x.path = ways.path(&x.path).unwrap_or(std::mem::take(&mut x.path));
        }
    });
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

pub fn path_editing(app: &App) -> bool {
    !app.guest && edit_of(app.hwnd, EditKind::Path).is_some()
}

pub fn focus_search(app: &mut App) {
    app.search_other = false;
    if let Some((h, _)) = edit_of(app.hwnd, EditKind::Search) {
        unsafe {
            let _ = SetFocus(Some(h));
            SendMessageW(h, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    } else {
        let text = app.search_text.clone();
        let n = text.encode_utf16().count() as i32;
        // A folded field opens first: the EDIT takes its place from the layout.
        app.focus = Focus::Search;
        app.relayout();
        create_edit(app, EditKind::Search, 0, &text, (0, n));
    }
    if app.search_text.is_empty() {
        crate::suggest::recent(app, crate::history::Kind::Search);
    }
    app.focus = Focus::Search;
    app.invalidate();
}

/// Another part of the window takes the keyboard from the search or the address field.
pub fn end_field_focus(app: &mut App) {
    if path_editing(app) {
        close_address(app);
    }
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
    crate::search::leave(app);
    app.relayout();
    app.invalidate();
}

pub(super) fn search_changed(app: &mut App, text: String) {
    app.search_text = text.clone();
    crate::search::typed(app, &text);
    set_title(app);
    app.invalidate();
}

/// The search field shows the current tab's query: after Back/Forward, a tab switch or a saved
/// search it would otherwise keep a stale one, and the next keystroke would search for that.
pub fn sync_search_field(app: &mut App) {
    if app.guest {
        return;
    }
    let want = crate::search::text_of(app.tab()).to_string();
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

/// The path bar becomes a text field with the whole path selected (a click on its empty part,
/// Ctrl+L, Alt+D, F4).
pub fn go_to_folder(app: &mut App) {
    if app.sheet_open() {
        return;
    }
    let text = crate::address::text_of(app);
    let n = text.encode_utf16().count() as i32;
    create_edit(app, EditKind::Path, 0, &text, (0, n));
    app.focus = Focus::Content;
    app.invalidate();
}

/// The address that was not found, back in the field to be corrected; not when the user has
/// started typing elsewhere meanwhile.
pub fn edit_address_again(app: &mut App, text: &str) {
    if app.offscreen || app.sheet_open() || unsafe { GetFocus() } != app.hwnd {
        return;
    }
    let n = text.encode_utf16().count() as i32;
    create_edit(app, EditKind::Path, 0, text, (n, n));
}

pub(super) fn close_address(app: &mut App) {
    crate::suggest::close(app);
    app.children = None;
    let had_focus = edit_of(app.hwnd, EditKind::Path).is_some_and(|(h, _)| unsafe { GetFocus() } == h);
    destroy_edit(app.hwnd, EditKind::Path);
    if had_focus {
        focus_window(app);
    }
    app.invalidate();
}

pub fn submit_address(app: &mut App, text: &str, how: crate::address::How) {
    close_address(app);
    crate::address::enter(app, text, how);
}

/// The text in the address or the search field ("" when it is not open).
pub fn field_text(app: &App, of: crate::history::Kind) -> String {
    let kind = if of == crate::history::Kind::Address { EditKind::Path } else { EditKind::Search };
    edit_of(app.hwnd, kind).map(|(h, _)| edit_text(h)).unwrap_or_default()
}

fn set_text(h: HWND, text: &str) {
    let w = wide(text);
    let n = text.encode_utf16().count();
    unsafe {
        let _ = SetWindowTextW(h, PCWSTR(w.as_ptr()));
        SendMessageW(h, EM_SETSEL, Some(WPARAM(n)), Some(LPARAM(n as isize)));
    }
}

/// Puts a suggestion into the address field without asking for new ones.
pub fn fill_address(app: &mut App, text: &str) {
    if let Some((h, _)) = edit_of(app.hwnd, EditKind::Path) {
        app.address.filling = true;
        set_text(h, text);
        app.address.filling = false;
    }
}

/// A recent search picked from the list: the field gets it, and so the search runs.
pub fn search_for(app: &mut App, text: &str) {
    if let Some((h, _)) = edit_of(app.hwnd, EditKind::Search) {
        set_text(h, text);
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
    // (It asks by itself.)
    if app.tab().sel.count() > 1 {
        if matches!(app.tab().loc, Loc::Shell { .. } | Loc::Computer) {
            return crate::shellns::no_rename(app);
        }
        crate::batch::open(app);
        return;
    }
    if app.refuses() {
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
    if t.bin_row(i) {
        return;
    }
    let e = &t.entries[i];
    let name = match crate::shellns::edit_name(app, i) {
        Some(n) => n,
        None if matches!(t.loc, Loc::Shell { .. } | Loc::Computer) => return crate::shellns::no_rename(app),
        None => e.name.clone(),
    };
    let (name, stem) = to_type(app, i, &name);
    app.tab_mut().sel.select_only(i);
    app.reveal_focus();
    create_edit(app, EditKind::Rename, i, &name, (0, stem));
    app.invalidate();
}

/// The end of a name that lists do not show (the user's setting): the field leaves it out, and it stays.
fn hidden_ext(app: &App, i: usize) -> &str {
    let e = &app.tab().entries[i];
    if e.label.is_some() { "" } else { &e.name[e.shown(app.prefs.show_ext).len()..] }
}

/// What of `name` stands in the field of item `i`, and how much of it is selected.
fn to_type(app: &App, i: usize, name: &str) -> (String, i32) {
    let ext = hidden_ext(app, i);
    let shown = name.strip_suffix(ext).unwrap_or(name);
    (shown.into(), stem_len(shown, !ext.is_empty() || app.tab().entries[i].is_dir))
}

/// The whole name that `text` in the field of item `i` stands for.
fn typed(app: &App, i: usize, text: String) -> String {
    let (ext, name) = (hidden_ext(app, i), &app.tab().entries[i].name);
    match text.trim_end() {
        "" => text,
        _ if ext.is_empty() => text,
        _ if name.strip_suffix(ext) == Some(&text) => name.clone(),
        t => format!("{t}{ext}"),
    }
}

/// Commits an open rename (before anything reorders the list under it).
pub fn end_rename(app: &mut App) {
    close_rename(app, false, false);
}

/// Enter, Esc, a click in the list. False: the name cannot be used and the field stays open.
pub fn commit_rename(app: &mut App, cancel: bool) -> bool {
    close_rename(app, cancel, true)
}

fn close_rename(app: &mut App, cancel: bool, keep: bool) -> bool {
    let Some((h, row, path)) = rename_edit(app).filter(|_| !app.guest) else {
        return true;
    };
    let text = edit_text(h);
    let text = if let Some(i) = row { typed(app, i, text) } else { text };
    // A drive's label and a phone's item are the shell's to judge.
    let own = !matches!(app.tab().loc, Loc::Shell { .. } | Loc::Computer);
    let bad = row.filter(|_| !cancel && own).and_then(|i| name_problem(app, i, &text));
    if let Some(msg) = &bad {
        app.fail(msg);
        if keep {
            return false;
        }
    }
    // Only take focus back when the edit still has it (not when the user clicked into search).
    let had_focus = unsafe { GetFocus() } == h;
    destroy_edit(app.hwnd, EditKind::Rename);
    if had_focus {
        unsafe {
            let _ = SetFocus(Some(app.hwnd));
        }
    }
    app.invalidate();
    if !cancel && bad.is_none() {
        match row {
            Some(i) => apply_rename(app, i, text),
            None if path.file_name().is_some_and(|n| *n != *text.trim_end()) => {
                app.fail("Položka mezitím zmizela, nic se nepřejmenovalo.")
            }
            None => {}
        }
    }
    // What waited for the field to close: search results, a re-sort by folder size.
    app.flush_deferred();
    true
}

/// Why item `i` cannot be called `name`, as far as the window knows without asking the disk.
fn name_problem(app: &App, i: usize, name: &str) -> Option<String> {
    let t = app.tab();
    // (Its own name may end in a space.)
    if [name, name.trim_end()].iter().any(|n| n.is_empty() || *n == t.entries[i].name) {
        return None;
    }
    let name = name.trim_end();
    if let Err(e) = fm_fs::validate_name(name) {
        return Some(e.to_string());
    }
    let same = |e: &crate::fsys::Entry| e.name.to_lowercase() == name.to_lowercase();
    let taken = matches!(t.loc, Loc::Folder(_)) && t.entries.iter().enumerate().any(|(k, e)| k != i && same(e));
    taken.then(|| format!("Položka s názvem „{name}“ už existuje."))
}

/// A file that would stop opening in its program under the new name.
fn loses_type(old: &str, new: &str) -> bool {
    let ext = |n: &str| Path::new(n).extension().map(|e| e.to_string_lossy().to_lowercase());
    ext(old).is_some() && ext(old) != ext(new)
}

pub(super) fn apply_rename(app: &mut App, i: usize, text: String) {
    // (Whether a part of a cut list was meant, `begin_rename` has asked.)
    if let Some(why) = app.tab().loc.refusal() {
        return app.fail(why);
    }
    if crate::shellns::rename(app, i, &text) {
        return;
    }
    let old = app.tab().path_of(i);
    let (old_name, is_dir) = (app.tab().entries[i].name.clone(), app.tab().entries[i].is_dir);
    let new_name = text.trim_end().to_string();
    if text == old_name || new_name == old_name || new_name.is_empty() {
        return;
    }
    if !is_dir && loses_type(&old_name, &new_name) && !confirm(app, "Pokud změníte příponu názvu souboru, nemusí jít soubor otevřít.\n\nChcete ji opravdu změnit?") {
        return;
    }
    let id = app.tab().id;
    crate::shell::rename(app, &old, &new_name, move |app, old, name, r| {
        let k = crate::panes::shown(app).find(|&k| app.tabs[k].id == id);
        match (k, r) {
            (Some(k), Ok(())) if k != app.cur => crate::panes::with_pane(app, k, |app| renamed(app, old, name, Ok(()))),
            // Listed when it is shown.
            (None, Ok(())) => {}
            (_, r) => renamed(app, old, name, r),
        }
    });
}

/// The disk has answered: the list follows the new name, or the typed one goes back into the
/// field to be corrected.
fn renamed(app: &mut App, old: &Path, name: &str, r: std::result::Result<(), String>) {
    let row = (0..app.tab().entries.len()).find(|&k| app.tab().path_of(k) == old);
    if let Err(msg) = r {
        app.fail(&msg);
        // Not when a slow disk took so long that the user is doing something else.
        if let Some(i) = row
            && !app.busy()
            && !app.sheet_open()
            && unsafe { GetFocus() } == app.hwnd
        {
            app.tab_mut().sel.select_only(i);
            app.reveal_focus();
            let (name, stem) = to_type(app, i, name);
            create_edit(app, EditKind::Rename, i, &name, (0, stem));
        }
        return;
    }
    app.past_error();
    // Its new place in the order; the selection only if it is still on it.
    let sel = &app.tab().sel;
    let here = if row.is_some() { row == sel.focus } else { sel.count() == 0 };
    if matches!(app.tab().loc, Loc::Folder(_)) {
        if app.tab().loc.folder() == crate::fsys::parent(old).as_deref() {
            app.reload(here.then_some(name));
        }
        return;
    }
    let Some(i) = row else { return };
    let folders_first = app.prefs.folders_first;
    let t = app.tab_mut();
    let was = t.entries[i].clone();
    t.entries[i].name = name.to_string();
    t.names_w.take();
    if let Some(f) = &mut t.entries[i].full {
        *f = crate::fsys::named(&f.with_file_name(name));
    }
    let now = t.entries[i].clone();
    crate::sieve::renamed(t, &was, &now);
    // Search and Recents patch the item in place: its sort place and group follow.
    t.resort(folders_first);
    if here {
        app.reveal_focus();
    }
    if matches!(app.tab().loc, Loc::Search { .. }) {
        crate::search::after_rename(app, old, name);
    }
    if matches!(app.tab().loc, Loc::Usage { .. }) {
        crate::usage::after_rename(app, old, name);
    }
    app.invalidate();
}

/// Tab and Shift+Tab: this name is done, the next or previous item gets the field.
fn rename_next(app: &mut App, back: bool) {
    let Some((_, Some(i), _)) = rename_edit(app) else {
        commit_rename(app, false);
        return;
    };
    let next = if back { i.checked_sub(1) } else { Some(i + 1).filter(|&k| k < app.tab().entries.len()) };
    let next = next.and_then(|k| app.geo().open_item(k, !back));
    let path = next.map(|k| app.tab().path_of(k));
    // A name that was refused has its field again.
    if !commit_rename(app, false) || renaming(app) {
        return;
    }
    // By path: closing the field may have let the list move.
    let Some(k) = path.and_then(|p| (0..app.tab().entries.len()).find(|&k| app.tab().path_of(k) == p)) else { return };
    let t = app.tab_mut();
    t.sel.select_only(k);
    // The renamed item's new listing may be on its way: it must not take the selection back.
    t.pending_select = None;
    begin_rename(app);
}

/// F2 in the field: the name, the extension, all of it, and round again.
fn next_part(h: HWND, stem: i32) {
    let len = edit_text(h).encode_utf16().count() as i32;
    let (mut a, mut b) = (0u32, 0u32);
    unsafe {
        SendMessageW(h, EM_GETSEL, Some(WPARAM(&mut a as *mut u32 as usize)), Some(LPARAM(&mut b as *mut u32 as isize)));
        let (a, b) = part_after((a as i32, b as i32), stem, len);
        SendMessageW(h, EM_SETSEL, Some(WPARAM(a as usize)), Some(LPARAM(b as isize)));
    }
}

fn part_after(sel: (i32, i32), stem: i32, len: i32) -> (i32, i32) {
    if stem >= len {
        (0, len)
    } else if sel == (0, stem) {
        (stem + 1, len)
    } else if sel == (stem + 1, len) {
        (0, len)
    } else {
        (0, stem)
    }
}

/// How much of a name renaming usually changes: all but the extension.
fn stem_len(name: &str, is_dir: bool) -> i32 {
    let dot = name.rfind('.').filter(|&k| k > 0 && !is_dir);
    dot.map_or(name, |k| &name[..k]).encode_utf16().count() as i32
}

// ---- the slow second click ----------------------------------------------------------------------

/// After the time of a double-click.
pub const TIMER_SLOW: usize = 0xD0A4;

thread_local! {
    /// The pressed item, when a second click on its name would rename it.
    static SLOW: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    static ACTIVATED: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

/// The click that brings the window or the other pane forward only does that.
pub fn activated() {
    ACTIVATED.with(|a| a.set(Some(std::time::Instant::now())));
}

/// Any press or key: a rename waiting for its time is off.
pub fn slow_off() {
    SLOW.with(|s| s.borrow_mut().take());
}

#[cfg(test)]
pub fn slow_armed() -> bool {
    SLOW.with(|s| s.borrow().is_some())
}

/// A press on row `i` before it changes the selection.
pub fn slow_press(app: &App, i: usize, x: f32, y: f32) {
    let t = app.tab();
    let alone = t.sel.is(i) && t.sel.count() == 1 && !app.prefs.single_click;
    let fresh = ACTIVATED.with(|a| a.get()).is_some_and(|a| a.elapsed() < std::time::Duration::from_millis(400));
    let on_name = || {
        let r = edit_rect(app, EditKind::Rename, i);
        let icons = app.tab().view == crate::app::View::Icons;
        let w = app.gfx().map_or(r.w, |g| g.measure(&t.entries[i].name, crate::gfx::Font::Body) + 8.0);
        // In a list the rest of the row is for selecting and dragging, not the name.
        r.contains(x, y) && (icons || x < r.x + w)
    };
    // Where nothing is renamed a slow second click is no request to be refused.
    if alone && !fresh && app.focus == Focus::Content && !t.loc.only_shows() && on_name() {
        SLOW.with(|s| *s.borrow_mut() = Some(t.path_of(i)));
    }
}

/// The button is up on the same row: rename unless a second click makes it a double one.
pub fn slow_release(app: &App) {
    if SLOW.with(|s| s.borrow().is_some()) {
        unsafe {
            SetTimer(Some(app.hwnd), TIMER_SLOW, GetDoubleClickTime() + 50, None);
        }
    }
}

pub fn slow_tick(app: &mut App) {
    unsafe {
        let _ = KillTimer(Some(app.hwnd), TIMER_SLOW);
    }
    let Some(p) = SLOW.with(|s| s.borrow_mut().take()) else { return };
    let t = app.tab();
    let there = t.sel.count() == 1 && t.sel.focus.is_some_and(|f| t.sel.is(f) && f < t.entries.len() && t.path_of(f) == p);
    if there && app.active && !app.busy() && !app.sheet_open() {
        begin_rename(app);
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
    if matches!(m, WM_KEYDOWN | WM_SYSKEYDOWN) && matches!(id, EDIT_SEARCH | EDIT_PATH) {
        if field_key(app, h, id, VIRTUAL_KEY(w.0 as u16)) {
            return LRESULT(0);
        }
    }
    if m == WM_KEYDOWN && w.0 as u16 == VK_BACK.0 && mods() == (true, false, false) {
        delete_word(h);
        return LRESULT(0);
    }
    // What those keys leave behind as characters would only beep.
    if m == WM_CHAR && (w.0 == 0x7F || w.0 < 32 && !matches!(w.0, 3 | 8 | 9 | 13 | 22 | 24 | 26 | 27)) {
        return LRESULT(0);
    }
    if m == WM_SYSCHAR && w.0 != 32 {
        return LRESULT(0);
    }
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
                    if !is_char && vk == VK_TAB {
                        rename_next(app, mods().1);
                        return LRESULT(0);
                    }
                    if !is_char && vk == VK_F2 {
                        let whole = rename_edit(app).and_then(|e| e.1).is_some_and(|i| app.tab().entries[i].is_dir || !hidden_ext(app, i).is_empty());
                        next_part(h, stem_len(&edit_text(h), whole));
                        return LRESULT(0);
                    }
                    if is_char && matches!(w.0, 9 | 13 | 27) {
                        return LRESULT(0);
                    }
                }
                EDIT_SEARCH => {
                    if is_char && matches!(w.0, 9 | 13 | 27) {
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
                EDIT_SIDE => {
                    if !is_char && matches!(vk, VK_RETURN | VK_ESCAPE | VK_TAB) {
                        crate::resize::key(app, vk, unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0);
                        return LRESULT(0);
                    }
                    if is_char && matches!(w.0, 9 | 13 | 27) {
                        return LRESULT(0);
                    }
                }
                EDIT_PATH => {
                    if is_char && matches!(w.0, 9 | 13 | 27) {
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
        }
        (WM_KILLFOCUS, EDIT_RENAME) => {
            let r = unsafe { DefSubclassProc(h, m, w, l) };
            end_rename(app);
            return r;
        }
        (WM_SETFOCUS, EDIT_BATCH_A | EDIT_BATCH_B) => {
            if let Some(b) = app.batch.as_mut() {
                b.focus = if id == EDIT_BATCH_A { crate::batch::Control::A } else { crate::batch::Control::B };
                app.invalidate();
            }
        }
        (WM_SETFOCUS, EDIT_SIDE) => {
            if let Some(r) = app.resize.as_mut() {
                r.focus = crate::resize::Control::Side;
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
            // Another app in front (to copy an address from it) leaves the field open.
            let to = HWND(w.0 as *mut c_void);
            if to == app.hwnd || unsafe { GetParent(to) } == Ok(app.hwnd) {
                close_address(app);
            } else if !dev_run() {
                crate::suggest::close(app);
            }
            return r;
        }
        (WM_KILLFOCUS, EDIT_SEARCH) => {
            crate::suggest::close(app);
            if app.focus == Focus::Search {
                app.focus = Focus::Content;
            }
            if app.search_text.is_empty() {
                let r = unsafe { DefSubclassProc(h, m, w, l) };
                destroy_edit(app.hwnd, EditKind::Search);
                app.relayout();
                app.invalidate();
                return r;
            }
            app.invalidate();
        }
        _ => {}
    }
    unsafe { DefSubclassProc(h, m, w, l) }
}

/// Keys of the search and the address field that are not text editing: their own (Enter, Esc,
/// the list below), then the window's shortcuts, which work from here too. True when taken.
fn field_key(app: &mut App, h: HWND, id: usize, vk: VIRTUAL_KEY) -> bool {
    use crate::address::How;
    use crate::history::Kind;
    let (ctrl, shift, alt) = mods();
    let address = id == EDIT_PATH;
    let of = if address { Kind::Address } else { Kind::Search };
    if !ctrl && !alt && crate::suggest::key(app, of, vk) {
        return true;
    }
    match (vk, ctrl, shift, alt) {
        (VK_ESCAPE, false, false, false) if crate::progress::view::close(app) => {}
        (VK_ESCAPE, false, false, false) if address => close_address(app),
        (VK_ESCAPE, false, false, false) if crate::sieve::on(app.tab()) => crate::sieve::clear(app),
        (VK_ESCAPE, false, false, false) => clear_search(app),
        (VK_RETURN, ..) if address => {
            let how = match (ctrl, shift, alt) {
                (true, true, false) => How::Admin,
                (false, false, true) | (true, false, false) => How::NewTab,
                _ => How::Here,
            };
            let text = edit_text(h);
            submit_address(app, &text, how);
        }
        (VK_RETURN | VK_DOWN, false, false, false) => {
            crate::history::add(Kind::Search, &app.search_text);
            app.focus = Focus::Content;
            unsafe {
                let _ = SetFocus(Some(app.hwnd));
            }
            if app.tab().sel.count() == 0 && !app.tab().entries.is_empty() {
                app.tab_mut().sel.select_only(0);
                app.reveal_focus();
            }
            app.kb = true;
            app.invalidate();
        }
        (VK_TAB, false, _, false) => crate::focus::next(app, shift),
        _ if window_key(vk, ctrl, shift, alt) => {
            // The command may close this very field, its tab or open another field: from here on
            // only what the window says is trusted.
            let before = (app.cur, app.tabs.len(), app.tab().loc.clone());
            if !app.key(vk, ctrl, shift, alt) {
                return false;
            }
            if unsafe { GetFocus() } == h {
                if address {
                    close_address(app);
                } else if before != (app.cur, app.tabs.len(), app.tab().loc.clone()) {
                    app.focus = Focus::Content;
                    focus_window(app);
                }
            }
        }
        _ => return false,
    }
    true
}

/// A key the field leaves to the window: not one that edits or walks text, nor one that types
/// (AltGr arrives as Ctrl+Alt; a Czech keyboard writes @, \ and [ with it).
fn window_key(vk: VIRTUAL_KEY, ctrl: bool, shift: bool, alt: bool) -> bool {
    match vk {
        _ if ctrl && alt => false,
        VK_F10 if shift => false,
        VIRTUAL_KEY(0x70..=0x87) | VK_BROWSER_BACK | VK_BROWSER_FORWARD | VK_BROWSER_HOME => true, // F1 to F24
        // Alt+digits write a character by its number.
        VIRTUAL_KEY(0x60..=0x69) | VK_BACK if alt => false,
        VK_CONTROL | VK_SHIFT | VK_MENU | VK_SPACE => false,
        _ if alt => true,
        VK_BACK | VK_DELETE | VK_INSERT | VK_LEFT | VK_RIGHT | VK_HOME | VK_END => false,
        VK_A | VK_X | VK_V | VK_Z | VK_Y => false,
        VK_C if !shift => false,
        // „Odložit na poličku“ is for the list's selection, which is out of sight for who types here.
        VK_O if shift => false,
        _ => ctrl,
    }
}

/// Ctrl+Backspace, which a plain text box does not know: the word before the caret goes.
fn delete_word(h: HWND) {
    unsafe {
        let (mut a, mut b) = (0u32, 0u32);
        SendMessageW(h, EM_GETSEL, Some(WPARAM(&mut a as *mut u32 as usize)), Some(LPARAM(&mut b as *mut u32 as isize)));
        if a == b {
            let text: Vec<u16> = edit_text(h).encode_utf16().collect();
            let start = word_start(&text, a as usize);
            SendMessageW(h, EM_SETSEL, Some(WPARAM(start)), Some(LPARAM(b as isize)));
        }
        let none = [0u16];
        SendMessageW(h, EM_REPLACESEL, Some(WPARAM(1)), Some(LPARAM(none.as_ptr() as isize)));
    }
}

/// Where the word that ends at `end` begins; path separators and dots end words too.
fn word_start(t: &[u16], end: usize) -> usize {
    let brk = |c: u16| c < 128 && matches!(c as u8, b' ' | b'\\' | b'/' | b'.' | b'-' | b'_' | b',');
    let mut i = end.min(t.len());
    while i > 0 && brk(t[i - 1]) {
        i -= 1;
    }
    while i > 0 && !brk(t[i - 1]) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_keys_stay_with_the_field() {
        let k = |vk, c, s, a| window_key(vk, c, s, a);
        // AltGr on a Czech keyboard.
        for vk in [VK_Q, VK_V, VK_F, VK_G, VK_OEM_5] {
            assert!(!k(vk, true, false, true));
        }
        for vk in [VK_A, VK_C, VK_X, VK_V, VK_Z, VK_LEFT, VK_BACK, VK_HOME, VK_DELETE, VK_INSERT] {
            assert!(!k(vk, true, false, false) && !k(vk, false, false, false));
        }
        assert!(!k(VK_INSERT, false, true, false), "Shift+Insert pastes text here, not files");
        assert!(!k(VK_T, false, false, false) && !k(VK_T, false, true, false));
        assert!(!k(VK_NUMPAD6, false, false, true));
        assert!(!k(VK_O, true, true, false) && !k(VK_V, true, true, false));
        for (vk, c, s, a) in [(VK_T, true, false, false), (VK_W, true, false, false), (VK_TAB, true, false, false), (VK_1, true, false, false), (VK_C, true, true, false), (VK_LEFT, false, false, true), (VK_UP, false, false, true), (VK_F5, false, false, false), (VK_F11, false, false, false), (VK_K, true, false, false)] {
            assert!(k(vk, c, s, a), "{vk:?}");
        }
    }

    #[test]
    fn a_name_and_its_parts() {
        assert_eq!((stem_len("Žlutý.kůň.docx", false), stem_len(".gitignore", false), stem_len("v1.2", true)), (9, 10, 4));
        let mut s = (0, 9);
        for want in [(10, 14), (0, 14), (0, 9)] {
            s = part_after(s, 9, 14);
            assert_eq!(s, want);
        }
        assert_eq!(part_after((3, 3), 9, 14), (0, 9));
        assert_eq!(part_after((0, 4), 4, 4), (0, 4));
        assert!(loses_type("a.txt", "a.docx") && loses_type("a.txt", "a") && loses_type("a.b.txt", "a.b"));
        assert!(!loses_type("a.txt", "b.TXT") && !loses_type("a", "a.txt") && !loses_type(".gitignore", "x"));
    }

    #[test]
    fn a_bad_name_is_told_before_the_disk_is_asked() {
        let mut app = App::new(Loc::Folder(r"X:\a".into()));
        let e = |n: &str| crate::fsys::Entry { name: n.into(), is_dir: false, size: 0, modified: 0, created: 0, attrs: 0, full: None, shell: None, origin: None, sized: false, label: None };
        app.tab_mut().entries = vec![e("a.txt"), e("Účet.txt")];
        assert!(name_problem(&app, 0, "a?.txt").is_some());
        assert!(name_problem(&app, 0, "účet.TXT").unwrap().contains("už existuje"));
        // Only the case of its own name, nothing, or the same.
        for n in ["A.txt", "", "a.txt", "b.txt"] {
            assert_eq!(name_problem(&app, 0, n), None);
        }
    }

    /// The folder is renamed in another window while a name is being typed: it is still that item's.
    #[test]
    fn a_name_being_typed_goes_with_the_folder() {
        let dir = std::env::temp_dir().join(format!("fm-rename-follow-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a")).unwrap();
        ["1.txt", "2.txt"].iter().for_each(|n| std::fs::write(dir.join("a").join(n), "x").unwrap());
        let mut app = Box::new(App::new(Loc::Folder(dir.join("a"))));
        app.offscreen = true;
        app.reload(None);
        super::super::stand_in(&mut app);
        let path = app.tab().path_of(1);
        EDITS.with(|e| e.borrow_mut().push(Edit { owner: app.hwnd, hwnd: HWND::default(), kind: EditKind::Rename, index: 1, path, font: Default::default(), brush: Default::default(), bg: Default::default(), fg: Default::default(), scale: 1.0 }));
        let mut other = App::new(Loc::Folder(dir.clone()));
        other.offscreen = true;
        crate::shell::rename(&mut other, &dir.join("a"), "b", |_, _, _, r| assert_eq!(r, Ok(())));
        let field = rename_edit(&app);
        EDITS.with(|e| e.borrow_mut().clear());
        assert_eq!(app.tab().loc, Loc::Folder(dir.join("b")));
        assert_eq!(field.map(|e| (e.1, e.2)), Some((Some(1), dir.join(r"b\2.txt"))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_rename_shows_what_the_disk_says() {
        let dir = std::env::temp_dir().join(format!("fm-rename-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["a.txt", "b.txt", "z.txt"] {
            std::fs::write(dir.join(n), "x").unwrap();
        }
        let mut app = App::new(Loc::Folder(dir.clone()));
        app.offscreen = true;
        app.reload(Some("a.txt"));
        let names = |a: &App| a.tab().entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        apply_rename(&mut app, 0, "k.txt ".into());
        assert_eq!(names(&app), ["b.txt", "k.txt", "z.txt"]);
        assert_eq!(app.tab().sel.focus, Some(1));
        assert!(dir.join("k.txt").exists());
        assert_eq!(crate::undo::next(true).unwrap(), "přejmenování na „k.txt“");
        // Taken on the disk though the window does not know yet.
        std::fs::write(dir.join("nový.txt"), "x").unwrap();
        apply_rename(&mut app, 2, "nový.txt".into());
        assert_eq!(names(&app), ["b.txt", "k.txt", "z.txt"]);
        assert!(app.status_note.as_ref().unwrap().text.contains("už existuje"));
        assert!(dir.join("z.txt").exists());
        // A field that was open when the place became one that only shows its files.
        for loc in [Loc::Duplicates(dir.clone()), Loc::Home] {
            let mut rows = app.tab().entries.clone();
            rows.iter_mut().for_each(|e| e.full = Some(dir.join(&e.name)));
            app.tab_mut().loc = loc.clone();
            app.fill(rows);
            apply_rename(&mut app, 0, "jinak.txt".into());
            assert_eq!(app.status_note.take().unwrap().text, loc.refusal().unwrap());
        }
        assert!(!dir.join("jinak.txt").exists() && crate::undo::next(true).unwrap() == "přejmenování na „k.txt“");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// With extensions hidden the field has what the list shows, and the rest of the name stays; and what
    /// was wrong with a name is not told on after a good one.
    #[test]
    fn a_hidden_extension_stays_and_a_good_name_ends_the_error() {
        let dir = std::env::temp_dir().join(format!("fm-rename-ext-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Složka.d")).unwrap();
        ["data.json", "x.y.txt", ".env"].iter().for_each(|n| std::fs::write(dir.join(n), n).unwrap());
        let mut app = Box::new(App::new(Loc::Folder(dir.clone())));
        (app.offscreen, app.prefs.show_ext) = (true, false);
        app.reload(None);
        super::super::stand_in(&mut app);
        let rename = |app: &mut App, n: &str, to: &str| {
            let i = app.tab().entries.iter().position(|e| e.name == n).unwrap();
            app.tab_mut().sel.select_only(i);
            begin_rename(app);
            let h = rename_edit(app).unwrap().0;
            let (mut a, mut b) = (0u32, 0u32);
            unsafe { SendMessageW(h, EM_GETSEL, Some(WPARAM(&mut a as *mut u32 as usize)), Some(LPARAM(&mut b as *mut u32 as isize))) };
            let was = (edit_text(h), a, b);
            let _ = unsafe { SetWindowTextW(h, PCWSTR(wide(to).as_ptr())) };
            (was, commit_rename(app, false))
        };
        assert_eq!(rename(&mut app, "data.json", "co:je?to"), (("data".to_string(), 0, 4), false));
        assert!(app.status_note.as_ref().unwrap().bad);
        assert_eq!(rename(&mut app, "data.json", "data tri"), (("data".to_string(), 0, 4), true));
        assert!(app.status_note.is_none(), "{:?}", app.status_note.as_ref().map(|n| &n.text));
        assert_eq!(rename(&mut app, "x.y.txt", "x.y").0, ("x.y".to_string(), 0, 3));
        assert_eq!(rename(&mut app, ".env", ".env").0.0, ".env");
        assert_eq!(rename(&mut app, "Složka.d", "Složka.e").0, ("Složka.d".to_string(), 0, 8));
        let mut left = crate::shell::names(&dir).into_iter().collect::<Vec<_>>();
        left.sort();
        assert_eq!(left, [".env", "data tri.json", "složka.e", "x.y.txt"]);
        app.fail("Cesta neexistuje.");
        app.go(Loc::Computer);
        assert!(app.status_note.is_none());
        app.fail("Cesta neexistuje.");
        app.back();
        assert!(app.status_note.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn deletes_one_word() {
        let at = |s: &str| {
            let v: Vec<u16> = s.encode_utf16().collect();
            String::from_utf16_lossy(&v[..word_start(&v, v.len())])
        };
        assert_eq!(at(r"C:\Users\Jana"), r"C:\Users\");
        assert_eq!(at(r"C:\Users\"), r"C:\");
        assert_eq!(at("faktura leden  "), "faktura ");
        assert_eq!(at("x"), "");
    }
}
