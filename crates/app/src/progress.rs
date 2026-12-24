//! Running file operations. Each has an anchor: a hidden window of ours that owns every question
//! about it, so that the fm window stays usable meanwhile and may close without the question.
use std::cell::{Cell, RefCell};
use windows::Win32::{Foundation::*, UI::Input::KeyboardAndMouse::*, UI::WindowsAndMessaging::*};
use windows::core::w;

thread_local! {
    static ANCHORS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

/// The anchor of an operation started in `owner`, in the same place: questions open in the middle
/// of it. Without a window (tests) there is none.
pub fn anchor(owner: HWND) -> HWND {
    const CLASS: windows::core::PCWSTR = w!("FmAnchor");
    thread_local!(static KNOWN: Cell<bool> = const { Cell::new(false) });
    unsafe {
        if !IsWindow(Some(owner)).as_bool() {
            return HWND::default();
        }
        if !KNOWN.replace(true) {
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(anchor_proc), lpszClassName: CLASS, ..Default::default() });
        }
        let mut r = RECT::default();
        let _ = GetWindowRect(owner, &mut r);
        let h = CreateWindowExW(WS_EX_TOOLWINDOW, CLASS, None, WS_POPUP, r.left, r.top, r.right - r.left, r.bottom - r.top, Some(owner), None, None, None).unwrap_or_default();
        ANCHORS.with(|a| a.borrow_mut().push(h.0 as isize));
        h
    }
}

pub fn drop_anchor(h: HWND) {
    ANCHORS.with(|a| a.borrow_mut().retain(|x| *x != h.0 as isize));
    let _ = unsafe { DestroyWindow(h) };
}

/// The fm window behind an operation's `owner` (any thread).
pub fn window(owner: HWND) -> HWND {
    unsafe { GetWindow(owner, GW_OWNER) }.unwrap_or(owner)
}

/// What owns a question of `owner`'s: nothing once no window is behind it, or the question would
/// have no button in the taskbar.
pub fn asks(owner: HWND) -> HWND {
    let seen = unsafe { IsWindowVisible(owner).as_bool() || GetWindow(owner, GW_OWNER).is_ok() };
    if seen { owner } else { HWND::default() }
}

/// `hwnd` closes (WM_CLOSE): its operations go on and belong to another fm window.
pub fn window_closing(hwnd: HWND) {
    let next = crate::win::windows().into_iter().rfind(|h| *h != hwnd).unwrap_or_default();
    for a in ANCHORS.with(|a| a.borrow().clone()).into_iter().map(|a| HWND(a as *mut _)).filter(|a| window(*a) == hwnd) {
        unsafe {
            SetWindowLongPtrW(a, GWLP_HWNDPARENT, next.0 as isize);
        }
    }
}

unsafe extern "system" fn anchor_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        // A question closed and Windows made its owner active, which nobody sees.
        if msg == WM_ACTIVATE && w.0 as u32 & 0xFFFF != WA_INACTIVE {
            let _ = PostMessageW(Some(hwnd), WM_APP, WPARAM(0), LPARAM(0));
        }
        if msg == WM_APP && GetActiveWindow() == hwnd {
            let _ = SetActiveWindow(window(hwnd));
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}
