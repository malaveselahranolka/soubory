//! The glass look's backdrop: the live picture of whatever lies behind the window, blurred by
//! Windows (`HostBackdropBrush`), with fm's frame composed over it.
//!
//! Not DWM's acrylic (`DWMSBT_TRANSIENTWINDOW`): that turns flat grey whenever the window is not
//! the active one, and a file manager is mostly looked at while another app has the focus.
//! A window has room for one composition target below its child windows (the EDITs must stay on
//! top), so in this look the swap chain moves into the same Windows.UI.Composition tree.
use std::{
    sync::{Mutex, mpsc::channel},
    time::Duration,
};
use windows::{
    System::{DispatcherQueueController, DispatcherQueueHandler},
    UI::Composition::{Compositor, Desktop::DesktopWindowTarget},
    Win32::{
        Foundation::{E_FAIL, HWND},
        Graphics::{
            Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute},
            Dxgi::IDXGISwapChain1,
        },
        System::WinRT::{
            Composition::{ICompositorDesktopInterop, ICompositorInterop},
            CreateDispatcherQueueController, DQTAT_COM_STA, DQTYPE_THREAD_DEDICATED, DispatcherQueueOptions,
        },
    },
    core::{BOOL, Error, Interface, Result},
};
use windows_numerics::Vector2;

/// Made with the first glass window and kept, on a thread with a queue of its own. Changes of a
/// tree reach DWM when the loop of the compositor's thread turns. On the UI thread that was after
/// the window was shown and after all that fm does before its loop: so long the window was black,
/// or white in the light theme, but for its caption buttons.
static COMPOSITOR: Mutex<Option<(DispatcherQueueController, Compositor)>> = Mutex::new(None);

fn compositor() -> Result<Compositor> {
    let mut c = COMPOSITOR.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, k)) = &*c {
        return Ok(k.clone());
    }
    let opts = DispatcherQueueOptions {
        dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
        threadType: DQTYPE_THREAD_DEDICATED,
        apartmentType: DQTAT_COM_STA,
    };
    let q = unsafe { CreateDispatcherQueueController(opts)? };
    let (tx, rx) = channel();
    q.DispatcherQueue()?.TryEnqueue(&DispatcherQueueHandler::new(move || {
        let _ = tx.send(Compositor::new());
        Ok(())
    }))?;
    let k = rx.recv().map_err(|_| Error::from(E_FAIL))??;
    *c = Some((q, k.clone()));
    Ok(k)
}

/// Whether the window can have a [`Tree`] (Windows 11). Asked before anything is painted for it:
/// that is see-through.
pub fn ready(hwnd: HWND) -> Result<()> {
    host_backdrop(hwnd, true)?;
    compositor().map(|_| ()).inspect_err(|_| _ = host_backdrop(hwnd, false))
}

pub struct Tree {
    target: DesktopWindowTarget,
}

impl Tree {
    pub fn new(hwnd: HWND, swap: &IDXGISwapChain1) -> Result<Tree> {
        host_backdrop(hwnd, true)?;
        let k = compositor()?;
        let full = Vector2 { X: 1.0, Y: 1.0 };
        unsafe {
            let target = k.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(hwnd, false)?;
            let root = k.CreateContainerVisual()?;
            root.SetRelativeSizeAdjustment(full)?;
            let behind = k.CreateSpriteVisual()?;
            behind.SetRelativeSizeAdjustment(full)?;
            behind.SetBrush(&k.CreateHostBackdropBrush()?)?;
            let surface = k.cast::<ICompositorInterop>()?.CreateCompositionSurfaceForSwapChain(swap)?;
            let brush = k.CreateSurfaceBrushWithSurface(&surface)?;
            // Pixel for pixel from the top left: a frame that lags a resize is cut, never stretched.
            brush.SetStretch(windows::UI::Composition::CompositionStretch::None)?;
            brush.SetHorizontalAlignmentRatio(0.0)?;
            brush.SetVerticalAlignmentRatio(0.0)?;
            let frame = k.CreateSpriteVisual()?;
            frame.SetRelativeSizeAdjustment(full)?;
            frame.SetBrush(&brush)?;
            root.Children()?.InsertAtBottom(&behind)?;
            root.Children()?.InsertAtTop(&frame)?;
            target.SetRoot(&root)?;
            // Until DWM has it (about one of its frames), so that the window can be shown now.
            // The limit is for a DWM that is stuck.
            let (tx, rx) = channel();
            k.RequestCommitAsync()?.when(move |_| _ = tx.send(()))?;
            let _ = rx.recv_timeout(Duration::from_millis(500));
            Ok(Tree { target })
        }
    }
}

impl Drop for Tree {
    /// Frees the window's one target slot now; the next look attaches in the same call.
    fn drop(&mut self) {
        let _ = self.target.SetRoot(None);
        let _ = self.target.Close();
    }
}

/// Lets the window's composition tree read what is behind it (Windows 11; fails before).
pub fn host_backdrop(hwnd: HWND, on: bool) -> Result<()> {
    let on = BOOL::from(on);
    unsafe { DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, (&on as *const BOOL).cast(), 4) }
}

/// Settings → Personalization → Colors → Transparency effects, and never over Remote Desktop.
pub fn transparency_allowed() -> bool {
    use windows::Win32::{
        System::Registry::*,
        UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION},
    };
    let (mut v, mut n) = (1u32, 4u32);
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            windows::core::w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            windows::core::w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut v as *mut u32).cast()),
            Some(&mut n),
        );
        v != 0 && GetSystemMetrics(SM_REMOTESESSION) == 0
    }
}
