//! The glass look's backdrop: the live picture of whatever lies behind the window, blurred by
//! Windows (`HostBackdropBrush`), with fm's frame composed over it.
//!
//! Not DWM's acrylic (`DWMSBT_TRANSIENTWINDOW`): that turns flat grey whenever the window is not
//! the active one, and a file manager is mostly looked at while another app has the focus.
//! A window has room for one composition target below its child windows (the EDITs must stay on
//! top), so in this look the swap chain moves into the same Windows.UI.Composition tree.
use windows::{
    System::DispatcherQueueController,
    UI::Composition::{Compositor, Desktop::DesktopWindowTarget},
    Win32::{
        Foundation::HWND,
        Graphics::{
            Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute},
            Dxgi::IDXGISwapChain1,
        },
        System::WinRT::{
            Composition::{ICompositorDesktopInterop, ICompositorInterop},
            CreateDispatcherQueueController, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions,
        },
    },
    core::{BOOL, Interface, Result},
};
use windows_numerics::Vector2;

thread_local! {
    /// One per UI thread, made with the first glass window and kept: the compositor needs the
    /// thread's dispatcher queue, which the ordinary message loop drives.
    static COMPOSITOR: std::cell::RefCell<Option<(DispatcherQueueController, Compositor)>> = const { std::cell::RefCell::new(None) };
}

fn compositor() -> Result<Compositor> {
    COMPOSITOR.with(|c| {
        if let Some((_, k)) = &*c.borrow() {
            return Ok(k.clone());
        }
        let opts = DispatcherQueueOptions {
            dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_STA,
        };
        let q = unsafe { CreateDispatcherQueueController(opts)? };
        let k = Compositor::new()?;
        *c.borrow_mut() = Some((q, k.clone()));
        Ok(k)
    })
}

pub struct Tree {
    target: DesktopWindowTarget,
}

impl Tree {
    pub fn new(hwnd: HWND, swap: &IDXGISwapChain1) -> Result<Tree> {
        host_backdrop(hwnd, true)?;
        let made = Self::build(hwnd, swap);
        if made.is_err() {
            let _ = host_backdrop(hwnd, false);
        }
        made
    }

    fn build(hwnd: HWND, swap: &IDXGISwapChain1) -> Result<Tree> {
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
