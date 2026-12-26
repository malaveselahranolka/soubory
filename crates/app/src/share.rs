//! "Sdílet…": Windows' own share dialog (nearby computers, mail, apps) for the selected files.
//! The shell's menu has an entry for it, but it works only inside Explorer.
use crate::app::App;
use std::path::PathBuf;
use windows::ApplicationModel::DataTransfer::{DataRequestedEventArgs, DataTransferManager};
use windows::Foundation::TypedEventHandler;
use windows::Storage::{IStorageItem, StorageFile};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::UI::Shell::IDataTransferManagerInterop;
use windows::core::{AgileReference, HSTRING, Interface, Result};

/// The selection can be shared: only files, as in Explorer.
pub fn can(app: &App) -> bool {
    let t = app.tab();
    let idx = t.sel.indices();
    app.pick.is_none() && !idx.is_empty() && idx.iter().all(|&i| !t.entries[i].is_dir) && crate::shellns::selected_files(app).is_some()
}

pub fn share(app: &mut App) {
    if !can(app) {
        return app.fail("Sdílet lze jen soubory.");
    }
    if crate::search::declines_part(app) {
        return;
    }
    let paths = app.tab().selected_paths();
    if crate::shell::refused(app.hwnd, &paths) {
        return;
    }
    crate::bg::run(
        app,
        move || {
            // A thread that only waits: the answers come on others.
            std::thread::spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                paths.iter().map(item).collect::<Result<Vec<File>>>()
            })
            .join()
            .unwrap_or_else(|_| Err(windows::Win32::Foundation::E_FAIL.into()))
        },
        |app, items| {
            if let Err(e) = items.and_then(|i| show(app, i)) {
                crate::prefs::log(&format!("sharing failed: {e}"));
                app.fail("Sdílení se nepodařilo otevřít.");
            }
        },
    );
}

/// Made on a worker, handed over on the thread of the share dialog's request.
type File = AgileReference<StorageFile>;

fn item(p: &PathBuf) -> Result<File> {
    AgileReference::new(&StorageFile::GetFileFromPathAsync(&HSTRING::from(p.as_os_str()))?.join()?)
}

fn show(app: &App, items: Vec<File>) -> Result<()> {
    let interop = windows::core::factory::<DataTransferManager, IDataTransferManagerInterop>()?;
    let manager: DataTransferManager = unsafe { interop.GetForWindow(app.hwnd)? };
    let title = match &items[..] {
        [one] => one.resolve()?.Name()?,
        _ => HSTRING::from(crate::shell::items_text(items.len())),
    };
    let token = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0));
    let handler = TypedEventHandler::<DataTransferManager, DataRequestedEventArgs>::new({
        let token = token.clone();
        move |m, args| {
            // One request for one share.
            if let Some(m) = &*m {
                let _ = m.RemoveDataRequested(token.load(std::sync::atomic::Ordering::SeqCst));
            }
            if let Some(a) = &*args {
                let data = a.Request()?.Data()?;
                data.Properties()?.SetTitle(&title)?;
                data.SetStorageItems(&windows_collections::IIterable::<IStorageItem>::from(items.iter().map(|f| f.resolve().and_then(|f| f.cast()).ok()).collect::<Vec<_>>()), true)?;
            }
            Ok(())
        }
    });
    token.store(manager.DataRequested(&handler)?, std::sync::atomic::Ordering::SeqCst);
    unsafe { interop.ShowShareUIForWindow(app.hwnd) }
}
