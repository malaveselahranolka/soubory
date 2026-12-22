//! Watching the folder a window shows (ReadDirectoryChangesW on a thread of its own).
use super::*;

pub fn stop_watch(hwnd: HWND) {
    let gone = WATCHES.with(|w| {
        let mut v = w.borrow_mut();
        v.iter().position(|(h, _)| *h == hwnd.0 as isize).map(|i| v.remove(i).1)
    });
    if let Some(mut old) = gone {
        crate::shellns::unwatch(old.shell);
        unsafe {
            let _ = SetEvent(old.stop.0);
        }
        if let Some(t) = old.thread.take() {
            // Detach rather than freeze the UI if FindFirstChangeNotificationW is stuck on a failing drive.
            use std::os::windows::io::AsRawHandle;
            let th = HANDLE(t.as_raw_handle());
            if unsafe { WaitForSingleObject(th, 20) } == WAIT_OBJECT_0 {
                let _ = t.join();
            }
        }
    }
}

/// Watches the current folder (not its subtree) and posts WM_APP_FS on any change.
pub fn watch_current(app: &mut App) {
    if app.offscreen || app.hwnd.is_invalid() {
        return;
    }
    stop_watch(app.hwnd);
    if let Loc::Shell { id, .. } = &app.tab().loc {
        let reg = crate::shellns::watch(app.hwnd, id);
        if let Ok(stop) = unsafe { CreateEventW(None, true, false, None) } {
            WATCHES.with(|w| {
                w.borrow_mut().push((
                    app.hwnd.0 as isize,
                    Watch {
                        stop: std::sync::Arc::new(StopEvent(stop)),
                        thread: None,
                        shell: reg,
                    },
                ))
            });
        }
        return;
    }
    let Some(dir) = app.tab().loc.folder().map(Path::to_path_buf) else {
        return;
    };
    if crate::fsys::hung(&dir) {
        return;
    }
    let hwnd = app.hwnd.0 as usize;
    unsafe {
        let Ok(stop) = CreateEventW(None, true, false, None) else {
            return;
        };
        let stop = std::sync::Arc::new(StopEvent(stop));
        let stop_worker = std::sync::Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            let w = crate::fsys::wide_path(&dir);
            let filter = FILE_NOTIFY_CHANGE_FILE_NAME
                | FILE_NOTIFY_CHANGE_DIR_NAME
                | FILE_NOTIFY_CHANGE_SIZE
                | FILE_NOTIFY_CHANGE_LAST_WRITE
                | FILE_NOTIFY_CHANGE_ATTRIBUTES;
            let Ok(ch) = FindFirstChangeNotificationW(PCWSTR(w.as_ptr()), false, filter) else {
                return;
            };
            loop {
                let r = WaitForMultipleObjects(&[stop_worker.0, ch], false, INFINITE);
                if r != WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
                    break;
                }
                let _ = PostMessageW(
                    Some(HWND(hwnd as *mut c_void)),
                    WM_APP_FS,
                    WPARAM(0),
                    LPARAM(0),
                );
                if FindNextChangeNotification(ch).is_err() {
                    break;
                }
            }
            let _ = FindCloseChangeNotification(ch);
        });
        WATCHES.with(|w| {
            w.borrow_mut().push((
                hwnd as isize,
                Watch {
                    stop,
                    thread: Some(thread),
                    shell: 0,
                },
            ))
        });
    }
}
