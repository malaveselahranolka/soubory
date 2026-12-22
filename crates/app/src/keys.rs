//! Keys by what they type and what Explorer does with them. A Czech keyboard has no `/` or `[` of
//! its own and writes `+` with the 1 key, so shortcuts named by a character ask the layout.
use crate::app::{App, Focus, Loc, View};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

/// The character this key types alone in the current layout; None for a dead key or no character.
fn typed(vk: VIRTUAL_KEY, layout: HKL) -> Option<char> {
    let c = unsafe { MapVirtualKeyExW(vk.0 as u32, MAPVK_VK_TO_CHAR, Some(layout)) };
    // The top bit marks a dead key (an accent waiting for its letter).
    char::from_u32(c).filter(|&c| c != '\0')
}

/// Whether `vk` is the key of the character `c`.
pub fn types(vk: VIRTUAL_KEY, c: char) -> bool {
    typed(vk, unsafe { GetKeyboardLayout(0) }) == Some(c)
}

/// Ctrl and + or -: 1 to enlarge, -1 to shrink. The 1 key stays a view's shortcut also where it
/// types `+`; Ctrl with `=` works as with Shift it types `+` in the English layout.
pub fn zoom(vk: VIRTUAL_KEY) -> Option<f32> {
    zoom_in(vk, unsafe { GetKeyboardLayout(0) })
}

fn zoom_in(vk: VIRTUAL_KEY, layout: HKL) -> Option<f32> {
    match (vk, typed(vk, layout)) {
        (VK_ADD, _) => Some(1.0),
        (VK_SUBTRACT, _) => Some(-1.0),
        (VIRTUAL_KEY(0x30..=0x39), _) => None,
        (_, Some('+' | '=')) => Some(1.0),
        (_, Some('-')) => Some(-1.0),
        _ => None,
    }
}

/// Explorer's Ctrl+Shift+1 to 8: four icon sizes, list, details, tiles, content. fm's list is
/// both list and details, its tiles stand for content too.
pub fn explorer_view(app: &mut App, n: u16) {
    let (view, icon) = match n {
        1 => (View::Icons, 256.0),
        2 => (View::Icons, 96.0),
        3 => (View::Icons, 64.0),
        4 => (View::Icons, 32.0),
        5 | 6 => (View::List, 0.0),
        _ => (View::Tiles, 0.0),
    };
    if view == View::Icons {
        app.prefs.icon_size = icon;
    }
    app.set_view(view);
}

/// F6: from the items to the address, to the search field and back to the items.
pub fn next_area(app: &mut App, back: bool) {
    let at = if crate::win::path_editing(app) {
        1
    } else if app.focus == Focus::Search {
        2
    } else {
        0
    };
    match (at + if back { 2 } else { 1 }) % 3 {
        1 => crate::win::go_to_folder(app),
        2 => crate::win::focus_search(app),
        _ => {
            app.focus = Focus::Content;
            crate::win::focus_window(app);
        }
    }
}

/// F4: the address with the places opened before.
pub fn address_list(app: &mut App) {
    crate::win::go_to_folder(app);
    crate::suggest::recent(app, crate::history::Kind::Address);
}

/// Ctrl+Shift+F: a search that starts in the other scope than usual: the shown folder, or the
/// whole computer.
pub fn search_other(app: &mut App) {
    crate::win::focus_search(app);
    if matches!(app.tab().loc, Loc::Folder(_)) {
        app.search_other = true;
    }
}

/// Ctrl+Enter: the picked folders in tabs of their own; Shift+Enter: in windows of their own.
/// Files open as with Enter.
pub fn open_apart(app: &mut App, window: bool) {
    if app.pick.is_some() {
        app.open_selection();
        return;
    }
    let t = app.tab();
    let shell = matches!(t.loc, Loc::Shell { .. });
    let picked = t.sel.indices();
    if window && !shell && picked.iter().all(|&i| t.entries.get(i).is_some_and(|e| e.is_dir)) {
        let dirs: Vec<_> = picked.iter().map(|&i| t.path_of(i)).collect();
        if dirs.len() > 1 && !crate::win::confirm(app, &format!("Otevřít {} složek, každou v samostatném okně?", dirs.len())) {
            return;
        }
        for d in dirs {
            crate::win::open_target(crate::target::Target::Open { loc: Loc::Folder(d), select: None }, Some(app.hwnd));
        }
    } else if picked.len() == 1 {
        app.open(picked[0], true);
    } else {
        app.open_selection();
    }
}

/// Ctrl+Shift+Enter: the picked program as administrator.
pub fn open_as_admin(app: &mut App) {
    let t = app.tab();
    let Some(i) = t.sel.focus.filter(|&f| t.sel.is(f) && t.sel.count() == 1 && app.pick.is_none()) else { return };
    let (p, dir) = (t.path_of(i), t.entries[i].is_dir);
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if !dir && matches!(ext.as_str(), "exe" | "com" | "bat" | "cmd" | "msi" | "msc" | "lnk") {
        crate::commands::start(app.hwnd, &p.to_string_lossy(), "", p.parent(), true);
    } else {
        app.note("Jako správce lze spustit jen program.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The layouts the user has; a test must not add one.
    fn layout(lang: isize) -> Option<HKL> {
        let mut v = [HKL::default(); 16];
        let n = unsafe { GetKeyboardLayoutList(Some(&mut v)) } as usize;
        v[..n].iter().copied().find(|h| h.0 as isize & 0xFFFF == lang)
    }

    #[test]
    fn characters_decide_on_a_czech_keyboard() {
        // Not the Czech programmers' layout, which types digits.
        if let Some(cz) = layout(0x0405).filter(|&cz| typed(VK_1, cz) == Some('+')) {
            // Ctrl+1 stays the icon view though its key types +.
            assert_eq!(zoom_in(VK_1, cz), None);
            let minus = (0x30..=0xFE).map(VIRTUAL_KEY).find(|&v| v != VK_SUBTRACT && typed(v, cz) == Some('-')).unwrap();
            assert_eq!(zoom_in(minus, cz), Some(-1.0));
            for vk in [VK_OEM_2, VK_OEM_4, VK_OEM_6] {
                assert!(!matches!(typed(vk, cz), Some('/' | '[' | ']')), "{vk:?}");
            }
            assert_eq!((typed(VK_OEM_COMMA, cz), typed(VK_OEM_PERIOD, cz)), (Some(','), Some('.')));
            assert_eq!((zoom_in(VK_ADD, cz), zoom_in(VK_A, cz)), (Some(1.0), None));
        }
        if let Some(us) = layout(0x0409) {
            assert_eq!((zoom_in(VK_OEM_PLUS, us), zoom_in(VK_OEM_MINUS, us)), (Some(1.0), Some(-1.0)));
            assert_eq!((typed(VK_OEM_2, us), typed(VK_OEM_4, us)), (Some('/'), Some('[')));
        }
    }

    #[test]
    fn explorer_keys() {
        let mut a = App::new(Loc::Folder(r"X:\a".into()));
        a.offscreen = true;
        let mut key = |a: &mut App, vk, c, s, m| assert!(a.key(vk, c, s, m), "{vk:?}");
        a.go(Loc::Folder(r"X:\a\b".into()));
        key(&mut a, VK_BACK, false, false, false);
        assert_eq!(a.tab().loc, Loc::Folder(r"X:\a".into()));
        for (vk, view) in [(VK_1, View::Icons), (VK_6, View::List), (VK_7, View::Tiles), (VK_5, View::List)] {
            key(&mut a, vk, true, true, false);
            assert_eq!(a.tab().view, view);
        }
        key(&mut a, VK_4, true, true, false);
        assert_eq!(a.prefs.icon_size, 32.0);
        key(&mut a, VK_4, true, false, false);
        assert_eq!(a.tab().view, View::Gallery);
        let on = a.preview_on;
        key(&mut a, VK_P, false, false, true);
        assert_ne!(a.preview_on, on);
        let c = Loc::Folder(r"X:\a\c".into());
        key(&mut a, VK_T, true, false, false);
        a.go(c.clone());
        key(&mut a, VK_W, true, false, false);
        assert_eq!((a.tabs.len(), a.tab().loc != c), (1, true));
        key(&mut a, VK_T, true, true, false);
        assert_eq!((a.tabs.len(), &a.tab().loc), (2, &c), "the closed tab, not a new one");
    }

    #[test]
    fn enter_with_ctrl_opens_the_folder_in_a_tab() {
        let dir = std::env::temp_dir().join(format!("fm-keys-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("uvnitř")).unwrap();
        let mut a = App::new(Loc::Folder(dir.clone()));
        a.offscreen = true;
        a.reload(None);
        a.tab_mut().sel.select_only(0);
        assert!(a.key(VK_RETURN, true, false, false));
        assert_eq!((a.tabs.len(), &a.tab().loc), (2, &Loc::Folder(dir.join("uvnitř"))));
        assert_eq!(a.tabs[0].loc, Loc::Folder(dir.clone()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
