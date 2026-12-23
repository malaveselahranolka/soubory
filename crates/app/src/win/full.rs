//! F11: the window over the whole monitor, without Windows' title bar and the taskbar.
use super::*;

pub struct Full {
    style: isize,
    before: WINDOWPLACEMENT,
}

/// The window's own place, also while it covers the monitor.
pub fn full_placement(app: &App) -> Option<([i32; 4], bool)> {
    let f = app.full.as_ref()?;
    let r = f.before.rcNormalPosition;
    Some(([r.left, r.top, r.right, r.bottom], f.before.showCmd == SW_SHOWMAXIMIZED.0 as u32))
}

/// The whole monitor.
pub(super) fn screen(mon: HMONITOR) -> Option<RECT> {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool().then_some(mi.rcMonitor)
}

pub fn toggle_full(app: &mut App) {
    // A picker is a dialog over its program.
    if app.offscreen || app.pick.is_some() {
        return;
    }
    end_rename(app);
    unsafe {
        let corner = |c: DWM_WINDOW_CORNER_PREFERENCE| {
            let _ = DwmSetWindowAttribute(app.hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, (&c as *const DWM_WINDOW_CORNER_PREFERENCE).cast(), 4);
        };
        if let Some(f) = app.full.take() {
            corner(DWMWCP_ROUND);
            app.status_note = None;
            SetWindowLongPtrW(app.hwnd, GWL_STYLE, f.style);
            let _ = SetWindowPlacement(app.hwnd, &f.before);
            let _ = SetWindowPos(app.hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
            return;
        }
        let mut before = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        let Some(r) = screen(MonitorFromWindow(app.hwnd, MONITOR_DEFAULTTONEAREST)) else { return };
        if GetWindowPlacement(app.hwnd, &mut before).is_err() {
            return;
        }
        let style = GetWindowLongPtrW(app.hwnd, GWL_STYLE);
        app.full = Some(Full { style, before });
        corner(DWMWCP_DONOTROUND);
        SetWindowLongPtrW(app.hwnd, GWL_STYLE, style & !((WS_OVERLAPPEDWINDOW | WS_MAXIMIZE).0 as isize));
        let _ = SetWindowPos(app.hwnd, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_FRAMECHANGED | SWP_NOOWNERZORDER);
    }
    app.note("Celá obrazovka. Zpět klávesou F11 nebo Esc.");
}
