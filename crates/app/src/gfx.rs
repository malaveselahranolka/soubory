//! Direct2D/DirectWrite drawing on a DirectComposition swap chain, plus the same paint path into
//! a WIC bitmap for PNG output (`fm --render`).
use crate::geom::Rect;
use crate::glass::{LATE, LIMIT, in_time};
use crate::theme::Color;
use std::{
    cell::RefCell,
    collections::HashMap,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{
            Direct2D::{Common::*, *},
            Direct3D::*,
            Direct3D11::*,
            DirectComposition::*,
            DirectWrite::*,
            Dxgi::{Common::*, *},
            Gdi::InvalidateRect,
            Imaging::*,
        },
        System::{Com::*, Threading::{CreateEventW, INFINITE, RegisterWaitForSingleObject, UnregisterWaitEx, WT_EXECUTEONLYONCE, WaitForSingleObject}},
    },
    core::*,
};
use windows_numerics::{Matrix3x2, Vector2};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Font {
    /// 13 px regular: rows, sidebar, fields.
    Body,
    /// 13 px semibold.
    BodyStrong,
    /// 12 px: column headers, path bar, buttons.
    Small,
    /// 11 px: captions, section headers, status.
    Caption,
    /// 11 px semibold: sidebar section headers.
    CaptionStrong,
    /// 15 px semibold: window title in the toolbar.
    Title,
    /// 20 px semibold: Quick Look / gallery headings.
    Heading,
    /// 28 px semibold: empty states.
    Display,
    /// Segoe Fluent Icons at the given px.
    Glyph(u8),
    /// 12 px Cascadia Mono for text previews.
    Mono,
    /// 14 px: sidebar places.
    Side,
    /// 14 px semibold: the selected sidebar place.
    SideStrong,
    /// Semibold at the given px: the extension on a file icon.
    Label(u8),
}

/// How a stretch of a text differs from the rest ([`Gfx::dressed_layout`]).
#[derive(Clone)]
pub enum Dress {
    Strong,
    Slanted,
    Mono,
    Under,
    /// A brush of the device it is drawn on: the layout goes with the device ([`Canvas::ink`]).
    Ink(ID2D1SolidColorBrush),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Align {
    Start,
    Center,
    End,
}

pub struct Gfx {
    pub d2d: ID2D1Factory1,
    pub dwrite: IDWriteFactory,
    pub wic: IWICImagingFactory,
    formats: RefCell<HashMap<(Font, u8, bool), IDWriteTextFormat>>,
    ellipsis: RefCell<HashMap<Font, IDWriteInlineObject>>,
    text_family: String,
    display_family: String,
    glyph_family: String,
    mono_family: String,
    dev: Option<Device>,
    /// What the device before it drew last stays on the window until the new one has drawn.
    old: Option<Comp>,
    /// SVG path data (keyed by its static address) as geometry; factory resources, so they
    /// outlive a lost device.
    geos: RefCell<HashMap<usize, Option<ID2D1PathGeometry1>>>,
    pub trouble: Trouble,
    /// So many times in a row DWM did not take a picture over the blurred desktop in time.
    late: u32,
    /// After so long that is to be tried again, for nothing else would bring it to this window.
    pub again: Option<Duration>,
}

/// Frames that failed in a row, and when to try again: a broken driver must cost neither the
/// processor nor a flashing window, and a window must not stay blank after one bad moment.
#[derive(Default)]
pub struct Trouble {
    fails: usize,
    waiting: bool,
}

impl Trouble {
    /// How long to wait before the next try.
    pub fn failed(&mut self) -> Duration {
        let wait = Duration::from_millis([10, 250, 1000, 5000][self.fails.min(3)]);
        self.fails += 1;
        self.waiting = true;
        wait
    }

    pub fn over(&mut self) {
        *self = Trouble::default();
    }

    pub fn waiting(&self) -> bool {
        self.waiting
    }

    /// The pause is over. Said by its timer, not read off a clock: a timer that fires a moment
    /// early would find itself too soon and nothing would try again.
    pub fn try_now(&mut self) {
        self.waiting = false;
    }

    /// The graphics card failed over and over: draw without it.
    fn software(&self) -> bool {
        self.fails >= 3
    }

    /// Each failure is logged at its first try only.
    pub fn first(&self) -> bool {
        self.fails == 1
    }
}

/// The device is gone and only a new one helps. Other errors (one bad bitmap) leave it usable.
pub fn device_lost(e: &Error) -> bool {
    [D2DERR_RECREATE_TARGET, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DRIVER_INTERNAL_ERROR].contains(&e.code())
}

/// Debug builds: `FM_FAKE_DRAW=attach:3` (or `lost`, `error`, `glass`) makes the first three tries fail,
/// `swap` the first three swap chains of the graphics card (`both` those of software drawing),
/// `card`, `commit`, `thread` and `late` the first three waits: for the graphics card, for DWM, and in
/// the glass look for the compositor's thread and for DWM.
pub fn fake_failure(kind: &str, code: HRESULT) -> Result<()> {
    #[cfg(test)]
    if tests::FAKE.with_borrow_mut(|f| f.take_if(|k| *k == kind)).is_some() {
        tests::FAKE.set(tests::AFTER.take());
        return Err(code.into());
    }
    static LEFT: std::sync::Mutex<Option<u32>> = std::sync::Mutex::new(None);
    let Some(v) = cfg!(debug_assertions).then(|| std::env::var("FM_FAKE_DRAW").ok()).flatten() else { return Ok(()) };
    let Some((k, n)) = v.split_once(':').filter(|(k, _)| *k == kind) else { return Ok(()) };
    let mut left = LEFT.lock().unwrap();
    let left = left.get_or_insert(n.parse().unwrap_or(0));
    if *left == 0 {
        return Ok(());
    }
    *left -= 1;
    crate::prefs::log(&format!("fake draw failure: {k}"));
    Err(code.into())
}

struct Device {
    dc: ID2D1DeviceContext,
    swap: IDXGISwapChain1,
    /// Whether it is over the blurred desktop, and what carries it: made after the first frame.
    glass: bool,
    comp: Option<Comp>,
    size: (u32, u32),
    _gone: Option<Gone>,
    /// For [`Gfx::nudge`]; none in software.
    awake: Option<(ID3D11DeviceContext, ID3D11Query)>,
}

/// How often the graphics card gets something to do after a frame, and for how long. Some fall asleep 0.2 s
/// after the last work and take half a second for it, in which every program that draws waits (measured with
/// Intel UHD and a program of nothing else: none waited while there was work every 0.15 s).
pub const NUDGE: u32 = 120;
const AWAKE: Duration = Duration::from_secs(3);

thread_local! {
    /// When the last frame was drawn, in whichever window.
    static LAST: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    /// The graphics card takes no swap chain for a window: the shared one of Windows Sandbox. It is not
    /// asked again ([`Gfx::attach`]), for that alone takes it a second or two. Quick Look draws on it still.
    static NO_CARD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Asks the window for a frame when the graphics device is gone (a new driver, a card that hung
/// or came back changed from sleep). An idle window would learn it from its next frame only.
struct Gone {
    d3d: ID3D11Device4,
    cookie: u32,
    event: HANDLE,
    wait: HANDLE,
}

impl Gone {
    fn watch(d3d: &ID3D11Device, hwnd: HWND) -> Result<Gone> {
        unsafe extern "system" fn paint(hwnd: *mut std::ffi::c_void, _: bool) {
            unsafe {
                let _ = InvalidateRect(Some(HWND(hwnd)), None, false);
            }
        }
        unsafe {
            let d3d: ID3D11Device4 = d3d.cast()?;
            let event = CreateEventW(None, false, false, None)?;
            let mut g = Gone { d3d, cookie: 0, event, wait: HANDLE::default() };
            g.cookie = g.d3d.RegisterDeviceRemovedEvent(event)?;
            RegisterWaitForSingleObject(&mut g.wait, event, Some(paint), Some(hwnd.0), INFINITE, WT_EXECUTEONLYONCE)?;
            Ok(g)
        }
    }
}

impl Drop for Gone {
    fn drop(&mut self) {
        unsafe {
            self.d3d.UnregisterDeviceRemoved(self.cookie);
            if !self.wait.is_invalid() {
                let _ = UnregisterWaitEx(self.wait, Some(INVALID_HANDLE_VALUE));
            }
            let _ = CloseHandle(self.event);
        }
    }
}

/// Waits until the graphics card is through with the frame. Until then DWM has nothing to show of
/// a swap chain that is new. After the limit the error is [`LATE`].
fn finished(swap: &IDXGISwapChain1) -> Result<()> {
    unsafe {
        let event = CreateEventW(None, false, false, None)?;
        let r = swap.GetDevice::<IDXGIDevice2>().and_then(|d| d.EnqueueSetEvent(event));
        let late = r.is_ok() && WaitForSingleObject(event, LIMIT.as_millis() as u32) != WAIT_OBJECT_0;
        let _ = CloseHandle(event);
        r?;
        if late || fake_failure("card", LATE).is_err() {
            crate::prefs::log("the graphics card did not finish the first picture in time");
            return Err(LATE.into());
        }
        Ok(())
    }
}

/// How the swap chain reaches the window.
enum Comp {
    /// DirectComposition: the frame alone, over whatever DWM draws behind it (Mica). Its place is
    /// below the child EDITs (search, rename). A window has one more `above` them: only for the
    /// moment while what is below changes.
    Plain { _dcomp: IDCompositionDevice, _target: IDCompositionTarget, _visual: IDCompositionVisual, swap: IDXGISwapChain1, above: bool },
    /// The glass look: the frame over the live, blurred picture of what lies behind the window.
    Glass(crate::glass::Tree),
}

impl Comp {
    fn plain(hwnd: HWND, swap: &IDXGISwapChain1, above: bool) -> Result<Comp> {
        unsafe {
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(None)?;
            let target = dcomp.CreateTargetForHwnd(hwnd, above)?;
            let visual = dcomp.CreateVisual()?;
            visual.SetContent(swap)?;
            target.SetRoot(&visual)?;
            dcomp.Commit()?;
            Ok(Comp::Plain { _dcomp: dcomp, _target: target, _visual: visual, swap: swap.clone(), above })
        }
    }

    /// Waits until DWM has it: only then may go what it stands in for. After the limit it goes all
    /// the same, for a DWM that is late takes both changes with one frame.
    fn there(self) -> Comp {
        // On another thread, for the wait itself knows no limit, and with a device of that thread:
        // whoever waits holds his own, so not even a visual of it could be let go meanwhile. DWM takes
        // all that is committed at once, so what was before has arrived with this.
        let _ = in_time("commit", LIMIT, "DWM did not take a picture in time", |tx| {
            std::thread::spawn(move || {
                let wait = || unsafe {
                    let d: IDCompositionDevice = DCompositionCreateDevice(None)?;
                    d.Commit()?;
                    d.WaitForCommitCompletion()
                };
                tx.send(wait())
            });
            Ok(())
        });
        self
    }

    /// Out of the place below. What is glass can only be there.
    fn raised(self, hwnd: HWND) -> Option<Comp> {
        match &self {
            Comp::Plain { swap, above: false, .. } => Comp::plain(hwnd, swap, true).ok().map(Comp::there),
            Comp::Plain { .. } => Some(self),
            Comp::Glass(_) => None,
        }
    }
}

impl Gfx {
    pub fn new() -> Result<Gfx> {
        unsafe {
            let d2d: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let wic: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let has = |name: &str| -> bool {
                let mut coll = None;
                if dwrite.GetSystemFontCollection(&mut coll, false).is_err() {
                    return false;
                }
                let Some(coll) = coll else { return false };
                let (mut idx, mut exists) = (0u32, BOOL(0));
                let w: Vec<u16> = name.encode_utf16().chain([0]).collect();
                coll.FindFamilyName(PCWSTR(w.as_ptr()), &mut idx, &mut exists)
                    .is_ok()
                    && exists.as_bool()
            };
            let pick = |names: &[&str]| {
                names
                    .iter()
                    .find(|n| has(n))
                    .unwrap_or(names.last().unwrap())
                    .to_string()
            };
            Ok(Gfx {
                text_family: pick(&["Segoe UI Variable Text", "Segoe UI"]),
                display_family: pick(&["Segoe UI Variable Display", "Segoe UI"]),
                glyph_family: pick(&["Segoe Fluent Icons", "Segoe MDL2 Assets"]),
                mono_family: pick(&["Cascadia Mono", "Consolas"]),
                d2d,
                dwrite,
                wic,
                formats: RefCell::new(HashMap::new()),
                ellipsis: RefCell::new(HashMap::new()),
                dev: None,
                old: None,
                geos: RefCell::new(HashMap::new()),
                trouble: Trouble::default(),
                late: 0,
                again: None,
            })
        }
    }

    /// Text format for a font, with ellipsis trimming and no wrapping unless `wrap`.
    pub fn format(&self, font: Font, align: Align, wrap: bool) -> IDWriteTextFormat {
        let key = (font, align as u8, wrap);
        if let Some(f) = self.formats.borrow().get(&key) {
            return f.clone();
        }
        let (family, size, weight) = match font {
            Font::Body => (&self.text_family, 13.0, DWRITE_FONT_WEIGHT_NORMAL),
            Font::BodyStrong => (&self.text_family, 13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD),
            Font::Small => (&self.text_family, 12.0, DWRITE_FONT_WEIGHT_NORMAL),
            Font::Caption => (&self.text_family, 11.0, DWRITE_FONT_WEIGHT_NORMAL),
            Font::CaptionStrong => (&self.text_family, 11.0, DWRITE_FONT_WEIGHT_SEMI_BOLD),
            Font::Title => (&self.display_family, 15.0, DWRITE_FONT_WEIGHT_SEMI_BOLD),
            Font::Heading => (&self.display_family, 20.0, DWRITE_FONT_WEIGHT_SEMI_BOLD),
            Font::Display => (&self.display_family, 28.0, DWRITE_FONT_WEIGHT_SEMI_BOLD),
            Font::Glyph(px) => (&self.glyph_family, px as f32, DWRITE_FONT_WEIGHT_NORMAL),
            Font::Mono => (&self.mono_family, 12.0, DWRITE_FONT_WEIGHT_NORMAL),
            Font::Side => (&self.text_family, 14.0, DWRITE_FONT_WEIGHT_NORMAL),
            Font::SideStrong => (&self.text_family, 14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD),
            Font::Label(px) => (&self.display_family, px as f32, DWRITE_FONT_WEIGHT_SEMI_BOLD),
        };
        let fam: Vec<u16> = family.encode_utf16().chain([0]).collect();
        let f = unsafe {
            let f = self
                .dwrite
                .CreateTextFormat(
                    PCWSTR(fam.as_ptr()),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("cs-CZ"),
                )
                .expect("text format");
            let _ = f.SetTextAlignment(match align {
                Align::Start => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::End => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            let _ = f.SetParagraphAlignment(if wrap {
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR
            } else {
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER
            });
            let _ = f.SetWordWrapping(if wrap {
                DWRITE_WORD_WRAPPING_EMERGENCY_BREAK
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            });
            if !matches!(font, Font::Glyph(_)) {
                let sign = self.ellipsis_for(font, &f);
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = f.SetTrimming(&trim, sign.as_ref());
            }
            f
        };
        self.formats.borrow_mut().insert(key, f.clone());
        f
    }

    fn ellipsis_for(&self, font: Font, f: &IDWriteTextFormat) -> Option<IDWriteInlineObject> {
        if let Some(e) = self.ellipsis.borrow().get(&font) {
            return Some(e.clone());
        }
        let e = unsafe { self.dwrite.CreateEllipsisTrimmingSign(f).ok()? };
        self.ellipsis.borrow_mut().insert(font, e.clone());
        Some(e)
    }

    /// Width of a single line of text in DIPs.
    pub fn measure(&self, text: &str, font: Font) -> f32 {
        let fmt = self.format(font, Align::Start, false);
        let w: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let Ok(layout) = self.dwrite.CreateTextLayout(&w, &fmt, 10_000.0, 100.0) else {
                return 0.0;
            };
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = layout.GetMetrics(&mut m);
            m.widthIncludingTrailingWhitespace
        }
    }

    /// Wrapped text height for a given width.
    pub fn measure_wrapped(&self, text: &str, font: Font, width: f32) -> f32 {
        let fmt = self.format(font, Align::Start, true);
        let w: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let Ok(layout) = self.dwrite.CreateTextLayout(&w, &fmt, width, 10_000.0) else {
                return 0.0;
            };
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = layout.GetMetrics(&mut m);
            m.height
        }
    }

    /// Wrapped text laid out once for many frames (a long file), and its height.
    pub fn text_layout(&self, text: &str, font: Font, width: f32) -> Option<(IDWriteTextLayout, f32)> {
        self.dressed_layout(text, font, Align::Start, false, width, &[])
    }

    /// The same with stretches of it dressed otherwise.
    /// `one`: a single line, cut at `width`. The stretches count UTF-16 units, as DirectWrite does.
    pub fn dressed_layout(&self, text: &str, font: Font, align: Align, one: bool, width: f32, parts: &[(std::ops::Range<u32>, Dress)]) -> Option<(IDWriteTextLayout, f32)> {
        let fmt = self.format(font, align, !one);
        let w: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = self.dwrite.CreateTextLayout(&w, &fmt, width, if one { 100.0 } else { 10_000_000.0 }).ok()?;
            if one {
                layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR).ok()?;
            }
            for (r, d) in parts {
                let range = DWRITE_TEXT_RANGE { startPosition: r.start, length: r.end - r.start };
                match d {
                    Dress::Strong => layout.SetFontWeight(DWRITE_FONT_WEIGHT_SEMI_BOLD, range),
                    Dress::Slanted => layout.SetFontStyle(DWRITE_FONT_STYLE_ITALIC, range),
                    Dress::Mono => {
                        let fam: Vec<u16> = self.mono_family.encode_utf16().chain([0]).collect();
                        // Its letters look larger than Segoe's of the same size.
                        layout.SetFontFamilyName(PCWSTR(fam.as_ptr()), range).and_then(|_| layout.SetFontSize(fmt.GetFontSize() - 1.0, range))
                    }
                    Dress::Under => layout.SetUnderline(true, range),
                    Dress::Ink(b) => layout.SetDrawingEffect(b, range),
                }
                .ok()?;
            }
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m).ok()?;
            Some((layout, m.height))
        }
    }

    // ---- window swap chain -------------------------------------------------------------------

    /// Creates the composition swap chain for `hwnd` (created with WS_EX_NOREDIRECTIONBITMAP).
    /// It is on the window only after its first frame ([`Gfx::show`]).
    /// `glass`: over the blurred desktop (glass.rs); where Windows cannot give it, over nothing,
    /// and the caller paints an opaque background ([`Gfx::see_through`]).
    pub fn attach(&mut self, hwnd: HWND, w: u32, h: u32, glass: bool) -> Result<()> {
        unsafe {
            fake_failure("attach", E_FAIL)?;
            let mut software = self.trouble.software() || NO_CARD.get();
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w.max(1),
                Height: h.max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
                Stereo: FALSE,
            };
            let make = |software: bool| -> Result<_> {
                let d3d = take_prewarmed().filter(|_| !software).or_else(|| create_d3d(software)).ok_or(Error::from(E_FAIL))?;
                crate::win::trace("d3d11_device");
                let dxgi: IDXGIDevice = d3d.cast()?;
                let d2d_dev = self.d2d.CreateDevice(&dxgi)?;
                let dc = d2d_dev.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
                let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
                crate::win::trace("d2d_dc_factory");
                fake_failure(if software { "both" } else { "swap" }, E_INVALIDARG)?;
                let swap = factory.CreateSwapChainForComposition(&dxgi, &desc, None)?;
                crate::win::trace("swapchain");
                Ok((d3d, dc, swap))
            };
            let made = match make(software) {
                Err(e) if !software && e.code() == E_INVALIDARG => {
                    crate::prefs::log(&format!("no picture from the graphics card, drawing without it: {e}"));
                    // Only when software drawing works was it the card's fault.
                    make(true).inspect(|_| {
                        NO_CARD.set(true);
                        software = true;
                    })
                }
                m => m,
            };
            let (d3d, dc, swap) = made?;
            let glass = glass && crate::glass::ready(hwnd).inspect_err(|e| self.no_glass(e)).is_ok();
            self.drop_device();
            self.dev = Some(Device {
                dc,
                swap,
                glass,
                comp: None,
                size: (w.max(1), h.max(1)),
                _gone: Gone::watch(&d3d, hwnd).ok(),
                awake: if software { None } else { awake(&d3d).ok() },
            });
            Ok(())
        }
    }

    /// Puts a new device's picture on the window in place of what was there, after its first frame:
    /// the window never shows a device that has not drawn. `dress`: with it, the window's frame.
    /// False: Windows gives no backdrop, and this frame needs one. The caller draws the next one
    /// at once, which does not ([`Gfx::see_through`]); what was there stays until then. So it does
    /// after an error, also when the graphics card is not through with the frame ([`LATE`]).
    pub fn show(&mut self, hwnd: HWND, dress: impl FnOnce()) -> Result<bool> {
        let Some(d) = self.dev.as_mut().filter(|d| d.comp.is_none()) else { return Ok(true) };
        if let Err(e) = finished(&d.swap)
            && self.old.is_some()
            && (e.code() == LATE || device_lost(&e))
        {
            return Err(e);
        }
        if d.glass {
            // Only the frame over the blurred desktop is another one.
            let kept = if let Some(Comp::Glass(t)) = &self.old { t.show(&d.swap) } else { Err(E_FAIL.into()) };
            let comp = match kept {
                Ok(()) => Ok(self.old.take()),
                Err(e) if e.code() == LATE => Err(e),
                Err(_) => {
                    self.old = self.old.take().and_then(|c| c.raised(hwnd));
                    fake_failure("glass", E_FAIL).and_then(|_| crate::glass::Tree::new(hwnd, &d.swap)).map(|t| Some(Comp::Glass(t)))
                }
            };
            match comp {
                Ok(c) => (d.comp, self.late) = (c, 0),
                Err(e) => {
                    d.glass = false;
                    self.no_glass(&e);
                    return Ok(false);
                }
            }
            dress();
        } else {
            // The new picture covers what was there until that is gone.
            let cover = matches!(self.old, Some(Comp::Glass(_) | Comp::Plain { above: false, .. })).then(|| Comp::plain(hwnd, &d.swap, true).map(Comp::there));
            dress();
            if let Some(c) = cover {
                self.old = c.ok();
            }
            let _ = crate::glass::host_backdrop(hwnd, false);
            let c = Comp::plain(hwnd, &d.swap, false)?;
            d.comp = Some(if self.old.is_some() { c.there() } else { c });
        }
        self.old = None;
        crate::win::trace("on_window");
        Ok(true)
    }

    /// A plain HWND render target, for windows that host foreign child windows (Quick Look's
    /// preview handlers), which a composition-only window cannot show.
    pub fn hwnd_target(&self, hwnd: HWND, w: u32, h: u32, scale: f32) -> Result<ID2D1HwndRenderTarget> {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0 * scale,
            dpiY: 96.0 * scale,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let hp = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U { width: w.max(1), height: h.max(1) },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        unsafe { self.d2d.CreateHwndRenderTarget(&props, &hp) }
    }

    /// Draws one frame into an HWND render target. False when the target must be recreated.
    pub fn frame_hwnd(&self, rt: &ID2D1HwndRenderTarget, scale: f32, paint: impl FnOnce(&mut Canvas)) -> bool {
        if fake_failure("lost", D2DERR_RECREATE_TARGET).is_err() {
            return false;
        }
        let Ok(dc) = rt.cast::<ID2D1DeviceContext>() else { return false };
        unsafe { dc.SetDpi(96.0 * scale, 96.0 * scale) };
        LAST.set(Some(Instant::now()));
        draw_into(self, &dc, scale, paint).is_ok()
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        if let Some(d) = &mut self.dev {
            let (w, h) = (w.max(1), h.max(1));
            if d.size == (w, h) {
                return;
            }
            unsafe {
                d.dc.SetTarget(None);
                if d.swap
                    .ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))
                    .is_ok()
                {
                    d.size = (w, h);
                }
            }
        }
    }

    /// The window shows the blurred desktop behind its frame.
    pub fn see_through(&self) -> bool {
        self.dev.as_ref().is_some_and(|d| d.glass)
    }

    fn no_glass(&mut self, e: &Error) {
        crate::prefs::log(&format!("no glass: {e}"));
        let late = e.code() == LATE;
        self.again = late.then(|| Duration::from_secs(10 << self.late.min(5)));
        self.late = if late { self.late + 1 } else { 0 };
    }

    pub fn has_device(&self) -> bool {
        self.dev.is_some()
    }

    /// The device's picture is on the window.
    pub fn on_window(&self) -> bool {
        self.dev.as_ref().is_some_and(|d| d.comp.is_some())
    }

    /// Draws one frame into the window. The caller decides by the error (`device_lost`).
    pub fn frame(&self, scale: f32, paint: impl FnOnce(&mut Canvas)) -> Result<()> {
        let Some(d) = &self.dev else { return Err(E_FAIL.into()) };
        unsafe {
            fake_failure("lost", DXGI_ERROR_DEVICE_REMOVED)?;
            fake_failure("error", E_INVALIDARG)?;
            let surface = d.swap.GetBuffer::<IDXGISurface>(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0 * scale,
                dpiY: 96.0 * scale,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let bmp = d.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
            d.dc.SetTarget(&bmp);
            d.dc.SetDpi(96.0 * scale, 96.0 * scale);
            let drawn = draw_into(self, &d.dc, scale, paint);
            d.dc.SetTarget(None);
            drawn?;
            crate::thumbs::drawn(d.dc.as_raw() as usize);
            LAST.set(Some(Instant::now()));
            d.swap.Present(1, DXGI_PRESENT(0)).ok()
        }
    }

    /// Keeps the graphics card awake between frames, so that the next one does not wait. False: long enough,
    /// or this device cannot.
    pub fn nudge(&self) -> bool {
        let Some((c, q)) = self.dev.as_ref().and_then(|d| d.awake.as_ref()) else { return false };
        unsafe {
            c.End(q);
            c.Flush();
            if !c.GetDevice().is_ok_and(|d| d.GetDeviceRemovedReason().is_ok()) {
                return false;
            }
        }
        LAST.get().is_some_and(|t| t.elapsed() < AWAKE)
    }

    /// The next frame needs a new device. What this one drew stays on the window until then.
    pub fn drop_device(&mut self) {
        if let Some(c) = self.dev.take().and_then(|d| d.comp) {
            self.old = Some(c);
        }
    }

    /// The window's device context, for creating bitmaps that are drawn into the window.
    pub fn dc(&self) -> Option<&ID2D1DeviceContext> {
        self.dev.as_ref().map(|d| &d.dc)
    }

    // ---- offscreen PNG ----------------------------------------------------------------------

    /// Paints into a WIC bitmap of `w`×`h` DIPs at `scale` and writes a PNG.
    pub fn render_png(
        &self,
        path: &std::path::Path,
        w: f32,
        h: f32,
        scale: f32,
        paint: impl FnOnce(&mut Canvas),
    ) -> Result<()> {
        unsafe {
            let (pw, ph) = ((w * scale).round() as u32, (h * scale).round() as u32);
            let bmp = self.wic.CreateBitmap(
                pw,
                ph,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0 * scale,
                dpiY: 96.0 * scale,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt = self.d2d.CreateWicBitmapRenderTarget(&bmp, &props)?;
            let dc: ID2D1DeviceContext = rt.cast()?;
            draw_into(self, &dc, scale, paint)?;
            let w: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0]).collect();
            let stream = self.wic.CreateStream()?;
            stream.InitializeFromFilename(PCWSTR(w.as_ptr()), GENERIC_WRITE.0)?;
            let enc = self
                .wic
                .CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
            enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            enc.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
            let frame = frame.unwrap();
            frame.Initialize(None)?;
            frame.SetSize(pw, ph)?;
            let mut fmt = GUID_WICPixelFormat32bppPBGRA;
            frame.SetPixelFormat(&mut fmt)?;
            frame.WriteSource(&bmp, std::ptr::null())?;
            frame.Commit()?;
            enc.Commit()?;
            Ok(())
        }
    }
}

/// Creating the D3D device is the slowest step of a cold start (driver load); `prewarm` starts
/// it on another thread while the window and the first listing are built, `attach` collects it.
struct SendDevice(ID3D11Device);
// SAFETY: ID3D11Device is free-threaded; only the immediate context is not, and it is not shared.
unsafe impl Send for SendDevice {}
static PREWARM: std::sync::Mutex<Option<std::thread::JoinHandle<Option<SendDevice>>>> = std::sync::Mutex::new(None);

pub fn prewarm() {
    let h = std::thread::spawn(|| create_d3d(false).map(SendDevice));
    *PREWARM.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
}

fn awake(d: &ID3D11Device) -> Result<(ID3D11DeviceContext, ID3D11Query)> {
    let mut q = None;
    unsafe {
        d.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut q))?;
        Ok((d.GetImmediateContext()?, q.ok_or(E_FAIL)?))
    }
}

fn take_prewarmed() -> Option<ID3D11Device> {
    let h = PREWARM.lock().unwrap_or_else(|e| e.into_inner()).take()?;
    h.join().ok().flatten().map(|d| d.0)
}

/// The power-saving GPU first: DWM composes there anyway, and waking a discrete GPU costs half
/// a second at start and battery afterwards. Then any hardware adapter, then WARP. `software`:
/// WARP only.
fn create_d3d(software: bool) -> Option<ID3D11Device> {
    unsafe {
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        let make = |a: Option<&IDXGIAdapter1>, kind| {
            let mut d3d = None;
            let a: Option<IDXGIAdapter> = a.and_then(|a| a.cast().ok());
            D3D11CreateDevice(a.as_ref(), kind, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None)
                .ok()
                .and(d3d)
        };
        if software {
            return make(None, D3D_DRIVER_TYPE_WARP);
        }
        let low: Option<IDXGIAdapter1> = CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|f| f.EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_MINIMUM_POWER))
            .ok();
        low.as_ref()
            .and_then(|a| make(Some(a), D3D_DRIVER_TYPE_UNKNOWN))
            .or_else(|| make(None, D3D_DRIVER_TYPE_HARDWARE))
            .or_else(|| make(None, D3D_DRIVER_TYPE_WARP))
    }
}

fn draw_into(
    g: &Gfx,
    dc: &ID2D1DeviceContext,
    scale: f32,
    paint: impl FnOnce(&mut Canvas),
) -> Result<()> {
    unsafe {
        let brush = dc.CreateSolidColorBrush(
            &Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
            None,
        )?;
        dc.BeginDraw();
        dc.SetTransform(&Matrix3x2::identity());
        dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        dc.Clear(Some(&Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        }));
        let mut c = Canvas {
            g,
            dc,
            brush,
            scale,
            clips: 0,
        };
        paint(&mut c);
        while c.clips > 0 {
            c.pop_clip();
        }
        dc.EndDraw(None, None)
    }
}

/// What paint code draws with. Coordinates are DIPs.
pub struct Canvas<'a> {
    pub g: &'a Gfx,
    pub dc: &'a ID2D1DeviceContext,
    brush: ID2D1SolidColorBrush,
    pub scale: f32,
    clips: u32,
}

/// Outline of a rounded rect, for shapes a brush or a clip needs.
fn round_geometry(g: &Gfx, r: Rect, radius: f32) -> Option<ID2D1RoundedRectangleGeometry> {
    unsafe { g.d2d.CreateRoundedRectangleGeometry(&D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius }).ok() }
}

impl Canvas<'_> {
    fn gradient(&self, a: (f32, f32), b: (f32, f32), stops: &[(f32, Color)]) -> Option<ID2D1LinearGradientBrush> {
        let stops: Vec<D2D1_GRADIENT_STOP> = stops.iter().map(|&(position, color)| D2D1_GRADIENT_STOP { position, color }).collect();
        unsafe {
            let coll: ID2D1GradientStopCollection = ID2D1RenderTarget::CreateGradientStopCollection(self.dc, &stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).ok()?;
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: a.0, Y: a.1 }, endPoint: Vector2 { X: b.0, Y: b.1 } };
            self.dc.CreateLinearGradientBrush(&props, None, &coll).ok()
        }
    }

    /// Fills `r` with a gradient running from its top left to its bottom right corner.
    pub fn fill_diagonal(&mut self, r: Rect, a: Color, b: Color) {
        if let Some(br) = self.gradient((r.x, r.y), (r.r(), r.b()), &[(0.0, a), (1.0, b)]) {
            unsafe { self.dc.FillRectangle(&r.d2d(), &br) };
        }
    }

    /// A pane of glass: tint, light falling in from the top, and a rim lit from the top left.
    pub fn pane(&mut self, r: Rect, radius: f32, tint: Color, g: &crate::theme::Glass) {
        self.round(r, radius, tint);
        let rr = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius };
        let deep = (r.h * 0.5).min(120.0);
        if let Some(b) = self.gradient((r.x, r.y), (r.x, r.y + deep), &[(0.0, g.sheen), (1.0, Color { a: 0.0, ..g.sheen })]) {
            unsafe { self.dc.FillRoundedRectangle(&rr, &b) };
        }
        self.rim(r, radius, g);
    }

    pub fn rim(&mut self, r: Rect, radius: f32, g: &crate::theme::Glass) {
        // One physical pixel, on whole pixels: a blurred rim reads as dirt.
        let w = (self.scale.round().max(1.0)) / self.scale;
        let i = r.snap(self.scale).inset(w / 2.0, w / 2.0);
        // Across the short side, so a wide bar is lit along its whole top edge.
        let d = r.w.min(r.h);
        let end = (i.x + d * 0.35 + (r.w - d) * 0.2, i.b());
        if let Some(b) = self.gradient((i.x, i.y), end, &[(0.0, g.rim[0]), (0.45, g.rim[1]), (0.8, g.rim[1]), (1.0, g.rim[2])]) {
            let rr = D2D1_ROUNDED_RECT { rect: i.d2d(), radiusX: radius - w / 2.0, radiusY: radius - w / 2.0 };
            unsafe { self.dc.DrawRoundedRectangle(&rr, &b, w, None) };
        }
    }

    /// A soft shadow around `r`, never under it: glass would show it through.
    pub fn glow(&mut self, r: Rect, radius: f32, spread: f32, alpha: f32) {
        let n = spread.ceil() as i32;
        for k in 0..n {
            let f = 1.0 - (k as f32 + 0.5) / n as f32;
            let grow = k as f32 + 1.0;
            let o = r.inset(-grow, -grow).offset(0.0, grow * 0.28);
            self.round_stroke(o, radius + grow, Color { r: 0.0, g: 0.0, b: 0.0, a: alpha * f * f * 0.42 }, 1.25);
        }
    }

    /// Blurs what is painted so far under the rounded rect (a dialog's glass over the window).
    pub fn frost(&mut self, r: Rect, radius: f32, sigma: f32) {
        unsafe {
            let size = self.dc.GetPixelSize();
            let (mut dx, mut dy) = (0.0, 0.0);
            self.dc.GetDpi(&mut dx, &mut dy);
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: self.dc.GetPixelFormat(),
                dpiX: dx,
                dpiY: dy,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            // Only the panel and what its blur reaches.
            let reach = r.inset(-3.0 * sigma, -3.0 * sigma);
            let px = |v: f32, max: u32| ((v * self.scale).round().max(0.0) as u32).min(max);
            let src = D2D_RECT_U {
                left: px(reach.x, size.width),
                top: px(reach.y, size.height),
                right: px(reach.r(), size.width),
                bottom: px(reach.b(), size.height),
            };
            if src.right <= src.left || src.bottom <= src.top {
                return;
            }
            let dim = D2D_SIZE_U { width: src.right - src.left, height: src.bottom - src.top };
            let Ok(copy) = self.dc.CreateBitmap(dim, None, 0, &props) else { return };
            let _ = self.dc.Flush(None, None);
            let Ok(rt) = self.dc.cast::<ID2D1RenderTarget>() else { return };
            if copy.CopyFromRenderTarget(None, &rt, Some(&src)).is_err() {
                return;
            }
            let Ok(fx) = self.dc.CreateEffect(&CLSID_D2D1GaussianBlur) else { return };
            fx.SetInput(0, &copy, true);
            let _ = fx.SetValue(D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &sigma.to_ne_bytes());
            let _ = fx.SetValue(D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32, D2D1_PROPERTY_TYPE_ENUM, &(D2D1_BORDER_MODE_HARD.0 as u32).to_ne_bytes());
            let Ok(img) = fx.GetOutput() else { return };
            let ib = D2D1_IMAGE_BRUSH_PROPERTIES {
                sourceRectangle: D2D_RECT_F { left: 0.0, top: 0.0, right: dim.width as f32 / self.scale, bottom: dim.height as f32 / self.scale },
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
            };
            let at = D2D1_BRUSH_PROPERTIES {
                opacity: 1.0,
                transform: Matrix3x2::translation(src.left as f32 / self.scale, src.top as f32 / self.scale),
            };
            let Ok(brush) = self.dc.CreateImageBrush(&img, &ib, Some(&at)) else { return };
            // Replaces the sharp picture; blended over, that would stay visible under the blur.
            self.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
            self.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius }, &brush);
            self.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
        }
    }

    fn push_mask(&self, mask: &ID2D1Geometry, r: Rect) {
        let p = D2D1_LAYER_PARAMETERS1 {
            contentBounds: r.d2d(),
            geometricMask: std::mem::ManuallyDrop::new(Some(mask.clone())),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity: 1.0,
            opacityBrush: std::mem::ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        unsafe {
            self.dc.PushLayer(&p, None);
            drop(std::mem::ManuallyDrop::into_inner(p.geometricMask));
        }
    }

    /// Everything until [`Canvas::pop_round_clip`] stays inside the rounded rect.
    pub fn push_round_clip(&mut self, r: Rect, radius: f32) -> bool {
        let Some(mask) = round_geometry(self.g, r, radius).and_then(|g| g.cast::<ID2D1Geometry>().ok()) else { return false };
        self.push_mask(&mask, r);
        true
    }

    pub fn pop_round_clip(&mut self) {
        unsafe { self.dc.PopLayer() };
    }

    fn b(&self, c: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&c) };
        &self.brush
    }

    pub fn fill(&mut self, r: Rect, c: Color) {
        if c.a <= 0.0 {
            return;
        }
        unsafe { self.dc.FillRectangle(&r.d2d(), self.b(c)) };
    }

    pub fn round(&mut self, r: Rect, radius: f32, c: Color) {
        if c.a <= 0.0 {
            return;
        }
        let rr = D2D1_ROUNDED_RECT {
            rect: r.d2d(),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe { self.dc.FillRoundedRectangle(&rr, self.b(c)) };
    }

    /// Rounded outline drawn inside `r` (hairline = 1 physical pixel when `width` is 0).
    pub fn round_stroke(&mut self, r: Rect, radius: f32, c: Color, width: f32) {
        let w = if width <= 0.0 {
            1.0 / self.scale
        } else {
            width
        };
        let r = r.inset(w / 2.0, w / 2.0);
        let rr = D2D1_ROUNDED_RECT {
            rect: r.d2d(),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe { self.dc.DrawRoundedRectangle(&rr, self.b(c), w, None) };
    }

    /// Rounded rect with only some corners rounded: [top-left, top-right, bottom-right, bottom-left].
    pub fn round_corners(&mut self, r: Rect, radii: [f32; 4], fill: Color, stroke: Option<Color>) {
        unsafe {
            let Ok(geo) = self.g.d2d.CreatePathGeometry() else {
                return;
            };
            let Ok(sink) = geo.Open() else { return };
            let [tl, tr, br, bl] = radii;
            let arc = |x: f32, y: f32, rad: f32| D2D1_ARC_SEGMENT {
                point: Vector2 { X: x, Y: y },
                size: D2D_SIZE_F {
                    width: rad,
                    height: rad,
                },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_SMALL,
            };
            sink.BeginFigure(
                Vector2 {
                    X: r.x + tl,
                    Y: r.y,
                },
                D2D1_FIGURE_BEGIN_FILLED,
            );
            sink.AddLine(Vector2 {
                X: r.r() - tr,
                Y: r.y,
            });
            if tr > 0.0 {
                sink.AddArc(&arc(r.r(), r.y + tr, tr));
            }
            sink.AddLine(Vector2 {
                X: r.r(),
                Y: r.b() - br,
            });
            if br > 0.0 {
                sink.AddArc(&arc(r.r() - br, r.b(), br));
            }
            sink.AddLine(Vector2 {
                X: r.x + bl,
                Y: r.b(),
            });
            if bl > 0.0 {
                sink.AddArc(&arc(r.x, r.b() - bl, bl));
            }
            sink.AddLine(Vector2 {
                X: r.x,
                Y: r.y + tl,
            });
            if tl > 0.0 {
                sink.AddArc(&arc(r.x + tl, r.y, tl));
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            let _ = sink.Close();
            self.dc.FillGeometry(&geo, self.b(fill), None);
            if let Some(s) = stroke {
                self.dc
                    .DrawGeometry(&geo, self.b(s), 1.0 / self.scale, None);
            }
        }
    }

    pub fn circle(&mut self, cx: f32, cy: f32, radius: f32, c: Color) {
        let e = D2D1_ELLIPSE {
            point: Vector2 { X: cx, Y: cy },
            radiusX: radius,
            radiusY: radius,
        };
        unsafe { self.dc.FillEllipse(&e, self.b(c)) };
    }

    /// A circle without the part that another one, `dx` to the right with radius `bite`, covers.
    pub fn moon(&mut self, cx: f32, cy: f32, radius: f32, dx: f32, bite: f32, c: Color) {
        let a = (dx * dx + radius * radius - bite * bite) / (2.0 * dx);
        let h = (radius * radius - a * a).max(0.0).sqrt();
        let arc = |y: f32, r: f32, sweep, size| D2D1_ARC_SEGMENT { point: Vector2 { X: cx + a, Y: y }, size: D2D_SIZE_F { width: r, height: r }, rotationAngle: 0.0, sweepDirection: sweep, arcSize: size };
        unsafe {
            let Ok(geo) = self.g.d2d.CreatePathGeometry() else { return };
            let Ok(sink) = geo.Open() else { return };
            sink.BeginFigure(Vector2 { X: cx + a, Y: cy - h }, D2D1_FIGURE_BEGIN_FILLED);
            sink.AddArc(&arc(cy + h, radius, D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE, if a > 0.0 { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL }));
            sink.AddArc(&arc(cy - h, bite, D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1_ARC_SIZE_SMALL));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            if sink.Close().is_ok() {
                self.dc.FillGeometry(&geo, self.b(c), None);
            }
        }
    }

    pub fn circle_stroke(&mut self, cx: f32, cy: f32, radius: f32, c: Color, width: f32) {
        let e = D2D1_ELLIPSE {
            point: Vector2 { X: cx, Y: cy },
            radiusX: radius,
            radiusY: radius,
        };
        unsafe { self.dc.DrawEllipse(&e, self.b(c), width, None) };
    }

    /// Horizontal hairline (1 physical pixel) at `y`.
    pub fn hline(&mut self, x0: f32, x1: f32, y: f32, c: Color) {
        let px = 1.0 / self.scale;
        let y = (y * self.scale).floor() / self.scale;
        self.fill(Rect::new(x0, y, x1 - x0, px), c);
    }

    pub fn vline(&mut self, x: f32, y0: f32, y1: f32, c: Color) {
        let px = 1.0 / self.scale;
        let x = (x * self.scale).floor() / self.scale;
        self.fill(Rect::new(x, y0, px, y1 - y0), c);
    }

    pub fn line(&mut self, a: (f32, f32), b: (f32, f32), c: Color, width: f32) {
        unsafe {
            self.dc.DrawLine(
                Vector2 { X: a.0, Y: a.1 },
                Vector2 { X: b.0, Y: b.1 },
                self.b(c),
                width,
                None,
            )
        };
    }

    /// One line of text, vertically centered in `r`, trimmed with an ellipsis.
    pub fn text(&mut self, s: &str, r: Rect, font: Font, c: Color, align: Align) {
        if s.is_empty() || r.w <= 0.0 {
            return;
        }
        let fmt = self.g.format(font, align, false);
        let w: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.dc.DrawText(
                &w,
                &fmt,
                &r.d2d(),
                self.b(c),
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    /// Wrapped text from the top of `r`.
    pub fn text_wrapped(&mut self, s: &str, r: Rect, font: Font, c: Color, align: Align) {
        let fmt = self.g.format(font, align, true);
        let w: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.dc.DrawText(
                &w,
                &fmt,
                &r.d2d(),
                self.b(c),
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    pub fn ink(&self, c: Color) -> Option<ID2D1SolidColorBrush> {
        unsafe { self.dc.CreateSolidColorBrush(&c, None).ok() }
    }

    pub fn draw_layout(&mut self, l: &IDWriteTextLayout, x: f32, y: f32, c: Color) {
        unsafe { self.dc.DrawTextLayout(Vector2 { X: x, Y: y }, l, self.b(c), D2D1_DRAW_TEXT_OPTIONS_NONE) }
    }

    /// A Segoe Fluent Icons glyph centered in `r`.
    pub fn glyph(&mut self, ch: char, r: Rect, px: u8, c: Color) {
        let mut buf = [0u16; 2];
        let s = ch.encode_utf16(&mut buf);
        let fmt = self.g.format(Font::Glyph(px), Align::Center, false);
        unsafe {
            self.dc.DrawText(
                s,
                &fmt,
                &r.d2d(),
                self.b(c),
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    fn geometry(&self, d: &'static str) -> Option<ID2D1PathGeometry1> {
        let key = d.as_ptr() as usize;
        if let Some(g) = self.g.geos.borrow().get(&key) {
            return g.clone();
        }
        let geo = match crate::svgpath::parse(d) {
            Ok(segs) => unsafe {
                let geo = self.g.d2d.CreatePathGeometry().ok();
                geo.filter(|g| {
                    g.Open().is_ok_and(|sink| {
                        crate::svgpath::build(&sink, &segs);
                        sink.Close().is_ok()
                    })
                })
            },
            Err(e) => {
                crate::prefs::log(&format!("svg path: {e}"));
                None
            }
        };
        self.g.geos.borrow_mut().insert(key, geo.clone());
        geo
    }

    /// SVG path data `d`, drawn in a `vb`-unit square scaled onto `r` (square): filled, and
    /// outlined with `stroke` (colour, width in DIPs).
    pub fn path(&mut self, d: &'static str, vb: f32, r: Rect, fill: Color, stroke: Option<(Color, f32)>) {
        let Some(geo) = self.geometry(d) else { return };
        let k = r.w / vb;
        unsafe {
            let mut old = Matrix3x2::identity();
            self.dc.GetTransform(&mut old);
            self.dc.SetTransform(&(Matrix3x2::scale(k, k) * Matrix3x2::translation(r.x, r.y) * old));
            if fill.a > 0.0 {
                self.dc.FillGeometry(&geo, self.b(fill), None);
            }
            if let Some((c, w)) = stroke {
                self.dc.DrawGeometry(&geo, self.b(c), w / k, None);
            }
            self.dc.SetTransform(&old);
        }
    }

    /// `path` filled with any brush (a gradient); the brush's coordinates are in `vb` units.
    pub fn path_brush(&mut self, d: &'static str, vb: f32, r: Rect, brush: &ID2D1Brush) {
        let Some(geo) = self.geometry(d) else { return };
        let k = r.w / vb;
        unsafe {
            let mut old = Matrix3x2::identity();
            self.dc.GetTransform(&mut old);
            self.dc.SetTransform(&(Matrix3x2::scale(k, k) * Matrix3x2::translation(r.x, r.y) * old));
            self.dc.FillGeometry(&geo, brush, None);
            self.dc.SetTransform(&old);
        }
    }

    /// A Phosphor icon `px` DIPs square, centred in `r` on whole pixels.
    pub fn icon(&mut self, ico: crate::phosphor::Ico, w: crate::phosphor::Weight, r: Rect, px: f32, c: Color) {
        if c.a <= 0.0 {
            return;
        }
        let b = Rect::new(self.px(r.x + (r.w - px) / 2.0), self.px(r.y + (r.h - px) / 2.0), px, px);
        self.path(ico.path(w), 256.0, b, c, None);
    }

    pub fn bitmap(&mut self, bmp: &ID2D1Bitmap, r: Rect, opacity: f32) {
        unsafe {
            self.dc.DrawBitmap(
                bmp,
                Some(&r.d2d()),
                opacity,
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                None,
                None,
            );
        }
    }

    pub fn push_clip(&mut self, r: Rect) {
        unsafe {
            self.dc
                .PushAxisAlignedClip(&r.d2d(), D2D1_ANTIALIAS_MODE_ALIASED)
        };
        self.clips += 1;
    }

    pub fn pop_clip(&mut self) {
        if self.clips > 0 {
            unsafe { self.dc.PopAxisAlignedClip() };
            self.clips -= 1;
        }
    }

    /// Creates a bitmap usable on this canvas from premultiplied BGRA pixels. None also when there
    /// are fewer of them than its size says: Direct2D would read on.
    pub fn bitmap_from_bgra(&self, w: u32, h: u32, pixels: &[u8]) -> Option<ID2D1Bitmap> {
        if ((pixels.len() / 4) as u64) < u64::from(w) * u64::from(h) {
            return None;
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let rt: &ID2D1RenderTarget = self.dc;
        unsafe {
            rt.CreateBitmap(
                D2D_SIZE_U {
                    width: w,
                    height: h,
                },
                Some(pixels.as_ptr().cast()),
                w * 4,
                &props,
            )
            .ok()
        }
    }

    pub fn measure(&self, s: &str, font: Font) -> f32 {
        self.g.measure(s, font)
    }

    /// A path shortened from the left so it fits `w`: "…\\demo\\Projekty".
    pub fn fit_path(&self, s: &str, font: Font, w: f32) -> String {
        if self.measure(s, font) <= w {
            return s.to_string();
        }
        let parts: Vec<&str> = s.split('\\').collect();
        for k in 1..parts.len() {
            let t = format!("…\\{}", parts[k..].join("\\"));
            if self.measure(&t, font) <= w {
                return t;
            }
        }
        format!("…\\{}", parts.last().unwrap_or(&""))
    }

    /// Pixel snap helper.
    pub fn px(&self, v: f32) -> f32 {
        (v * self.scale).round() / self.scale
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{GetUpdateRect, ValidateRect};

    /// Direct2D reads as much as the size says, whatever there is: past the end that ends fm.
    #[test]
    fn a_bitmap_needs_all_its_pixels() {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let out = std::env::temp_dir().join(format!("fm-pixels-{}.png", std::process::id()));
        let frame = Gfx::new().unwrap().render_png(&out, 10.0, 10.0, 1.0, |c| {
            for (w, h, n) in [(10, 10, 0), (10, 10, 399), (1, 1, 3), (1 << 16, 1 << 16, 0), (u32::MAX, u32::MAX, 16)] {
                assert!(c.bitmap_from_bgra(w, h, &vec![0; n]).is_none(), "{w} x {h} of {n} bytes");
            }
            assert!(c.bitmap_from_bgra(10, 10, &[0; 400]).is_some());
        });
        let _ = std::fs::remove_file(out);
        frame.unwrap();
    }

    #[test]
    fn failures_back_off_and_only_a_lost_device_is_made_anew() {
        let mut t = Trouble::default();
        assert!(!t.waiting() && !t.software());
        let waits: Vec<u128> = (0..6).map(|_| t.failed().as_millis()).collect();
        assert_eq!(waits, [10, 250, 1000, 5000, 5000, 5000]);
        assert!(t.waiting() && t.software(), "the card had its chances");
        t.try_now();
        assert!(!t.waiting() && t.failed().as_millis() == 5000);
        t.over();
        assert!(!t.waiting() && !t.software());
        assert!(device_lost(&DXGI_ERROR_DEVICE_REMOVED.into()) && device_lost(&D2DERR_RECREATE_TARGET.into()));
        assert!(!device_lost(&E_INVALIDARG.into()) && !device_lost(&D2DERR_WRONG_RESOURCE_DOMAIN.into()));
    }

    /// What `paint` draws, four bytes a pixel.
    pub fn drawn((w, h): (u32, u32), paint: impl FnOnce(&mut Canvas)) -> Vec<u8> {
        let out = std::env::temp_dir().join(format!("fm-drawn-{}-{:?}.png", std::process::id(), std::thread::current().id()));
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        Gfx::new().unwrap().render_png(&out, w as f32, h as f32, 1.0, paint).unwrap();
        let px = crate::preview::decode_image(&out, 4096).unwrap().2;
        let _ = std::fs::remove_file(out);
        px
    }

    thread_local! {
        /// The next drawing step of this name fails in this thread, once (`fake_failure`).
        pub static FAKE: std::cell::RefCell<Option<&'static str>> = const { std::cell::RefCell::new(None) };
        /// And after it this one.
        pub static AFTER: std::cell::RefCell<Option<&'static str>> = const { std::cell::RefCell::new(None) };
    }

    impl Gfx {
        pub fn swap(&self) -> &IDXGISwapChain1 {
            &self.dev.as_ref().unwrap().swap
        }

        /// How opaque the plain picture that is on the window is near its top edge.
        pub fn alpha(&self) -> u8 {
            let Some(Comp::Plain { swap, .. }) = self.old.as_ref().or(self.dev.as_ref().and_then(|d| d.comp.as_ref())) else { panic!("no plain picture") };
            unsafe {
                // The one that was presented last.
                let (from, d3d): (ID3D11Texture2D, ID3D11Device) = (swap.GetBuffer(1).unwrap(), swap.GetDevice().unwrap());
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                from.GetDesc(&mut desc);
                desc = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0, ..desc };
                let mut to = None;
                d3d.CreateTexture2D(&desc, None, Some(&mut to)).unwrap();
                let (to, dc) = (to.unwrap(), d3d.GetImmediateContext().unwrap());
                dc.CopyResource(&to, &from);
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                dc.Map(&to, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
                *m.pData.cast::<u8>().add(4 * m.RowPitch as usize + desc.Width as usize / 3 * 4 + 3)
            }
        }
    }

    const DIM: (u32, u32) = (320, 240);

    /// A window as the main one is, on the desktop the tests run on.
    pub fn window() -> HWND {
        use windows::Win32::UI::{Controls::MARGINS, WindowsAndMessaging::*};
        unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            unsafe { DefWindowProcW(h, m, w, l) }
        }
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let class = w!("FmGfxTest");
            RegisterClassExW(&WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(proc), lpszClassName: class, ..Default::default() });
            let h = CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, w!(""), WS_POPUP, 50, 50, DIM.0 as i32, DIM.1 as i32, None, None, None, None).unwrap();
            let _ = windows::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea(h, &MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 });
            h
        }
    }

    /// The colour in the middle of the window as Windows composes it. No message loop turns while
    /// it is waited for.
    fn is_seen(h: HWND, want: u32) -> std::result::Result<(), String> {
        let t = std::time::Instant::now();
        loop {
            let (w, px) = crate::win::dev::picture(h);
            let got = px[px.len() / w / 2 * w + w / 2] & 0xFF_FFFF;
            if got == want {
                return Ok(());
            }
            if t.elapsed() > Duration::from_secs(20) {
                return Err(format!("{got:06x} is seen, not {want:06x}"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// How often the log says it. Compared for being another number: a log that has grown too large
    /// starts anew.
    pub fn logged(what: &str) -> usize {
        let log = std::env::temp_dir().join("fm-test-log").join("fm.log");
        std::fs::read_to_string(log).unwrap_or_default().matches(what).count()
    }

    /// A frame as paint_now draws it.
    fn draw(g: &mut Gfx, h: HWND, rgb: u32) {
        draw_dressed(g, h, rgb, 1, || ())
    }

    /// The same `times` over, to give the graphics card some work.
    fn draw_dressed(g: &mut Gfx, h: HWND, rgb: u32, times: usize, dress: impl FnOnce()) {
        let part = |n: u32| (rgb >> n & 255) as f32 / 255.0;
        let c = Color { r: part(16), g: part(8), b: part(0), a: 1.0 };
        g.frame(1.0, |k| (0..times).for_each(|_| k.round(Rect::new(-50.0, -50.0, DIM.0 as f32 + 100.0, DIM.1 as f32 + 100.0), 9.0, c))).unwrap();
        assert!(g.show(h, dress).unwrap());
    }

    #[test]
    fn a_window_is_shown_with_its_picture() {
        use windows::Win32::UI::WindowsAndMessaging::*;
        for glass in [false, true] {
            let (h, mut g) = (window(), Gfx::new().unwrap());
            g.attach(h, DIM.0, DIM.1, glass).unwrap();
            draw(&mut g, h, 0x20A040);
            assert_eq!(g.see_through(), glass);
            let _ = unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
            let seen = is_seen(h, 0x20A040);
            drop(g);
            let _ = unsafe { DestroyWindow(h) };
            assert_eq!(seen, Ok(()), "glass {glass}");
        }
    }

    impl Gfx {
        /// Microsoft's renderer draws, not a graphics card.
        pub fn without_card(&self) -> bool {
            unsafe {
                let d: IDXGIDevice = self.dev.as_ref().unwrap().swap.GetDevice().unwrap();
                d.GetAdapter().unwrap().GetDesc().unwrap().VendorId == 0x1414
            }
        }
    }

    /// Windows Sandbox: its share of the card draws, but no window takes what it has drawn.
    #[test]
    fn a_card_that_gives_no_window_a_picture_is_asked_once() {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let (h, mut g) = (window(), Gfx::new().unwrap());
        FAKE.set(Some("swap"));
        g.attach(h, DIM.0, DIM.1, false).unwrap();
        assert!(FAKE.take().is_none() && g.without_card());
        draw(&mut g, h, 0x20A040);
        let _ = unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
        let seen = is_seen(h, 0x20A040);
        // The next window goes without it from the start.
        let mut next = Gfx::new().unwrap();
        FAKE.set(Some("swap"));
        next.attach(h, DIM.0, DIM.1, false).unwrap();
        let asked = FAKE.take().is_none();
        drop((g, next));
        let _ = unsafe { DestroyWindow(h) };
        assert_eq!((seen, asked), (Ok(()), false));
    }

    /// It fails without the card too: not the card's fault, and the next try has it again.
    #[test]
    fn a_failure_with_and_without_the_card_does_not_leave_it() {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let (h, mut g) = (window(), Gfx::new().unwrap());
        g.attach(h, DIM.0, DIM.1, false).unwrap();
        let none = g.without_card(); // this computer has none
        g.drop_device();
        FAKE.set(Some("swap"));
        AFTER.set(Some("both"));
        assert!(g.attach(h, DIM.0, DIM.1, false).is_err());
        assert!(FAKE.take().is_none() && AFTER.take().is_none());
        g.attach(h, DIM.0, DIM.1, false).unwrap();
        let without = g.without_card();
        drop(g);
        let _ = unsafe { DestroyWindow(h) };
        assert_eq!(without, none);
    }

    #[test]
    fn the_last_picture_stays_until_the_next_one_is_there() {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let (h, mut g) = (window(), Gfx::new().unwrap());
        g.attach(h, DIM.0, DIM.1, false).unwrap();
        draw(&mut g, h, 0x100000);
        let _ = unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
        let mut seen = vec![is_seen(h, 0x100000)];
        // Another look, and a device lost in the same one.
        for (n, glass) in [true, false, true, true, false, false].into_iter().enumerate() {
            let (old, new) = (0x100000 + n as u32, 0x100001 + n as u32);
            g.drop_device();
            seen.push(is_seen(h, old));
            g.attach(h, DIM.0, DIM.1, glass).unwrap();
            seen.push(is_seen(h, old));
            draw(&mut g, h, new);
            assert_eq!(g.see_through(), glass);
            seen.push(is_seen(h, new));
        }
        drop(g);
        let _ = unsafe { DestroyWindow(h) };
        assert!(seen.iter().all(|s| s.is_ok()), "{seen:#?}");
    }

    /// The window has a thread of its own that answers for it, and another one looks at it all the
    /// time: so the moments between two pictures are seen too. A look says nothing when one picture
    /// went and the other came while it lasted (a loaded computer): it is put together of the
    /// pictures there were at its start, and none of them may be left at its end.
    #[test]
    fn no_moment_without_a_picture() {
        use std::sync::{atomic::{AtomicBool, Ordering::SeqCst}, mpsc::channel};
        use windows::Win32::UI::WindowsAndMessaging::*;
        const GREEN: u32 = 0x20A040;
        let (tx, rx) = channel();
        let answers = std::thread::spawn(move || unsafe {
            let h = window();
            tx.send(h.0 as usize).unwrap();
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                DispatchMessageW(&m);
            }
            let _ = DestroyWindow(h);
        });
        let raw = rx.recv().unwrap();
        let (h, stop) = (HWND(raw as *mut _), AtomicBool::new(false));
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let mut g = Gfx::new().unwrap();
        g.attach(h, DIM.0, DIM.1, false).unwrap();
        draw(&mut g, h, GREEN);
        let _ = unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
        let first = is_seen(h, GREEN);
        let mut changes = Vec::new();
        let looks = std::thread::scope(|s| {
            let eye = s.spawn(|| {
                let mut looks = Vec::new();
                while !stop.load(SeqCst) {
                    let from = std::time::Instant::now();
                    let (w, px) = crate::win::dev::picture(HWND(raw as *mut _));
                    looks.push((from, std::time::Instant::now(), px[px.len() / w / 2 * w + w / 2] & 0xFF_FFFF));
                }
                looks
            });
            // A device lost in the plain look, the other look, one lost there, and back.
            for glass in [false, true, true, false].repeat(15) {
                g.drop_device();
                g.attach(h, DIM.0, DIM.1, glass).unwrap();
                draw_dressed(&mut g, h, GREEN, 3000, || changes.push(std::time::Instant::now()));
                assert_eq!(g.see_through(), glass);
                std::thread::sleep(Duration::from_millis(20));
            }
            stop.store(true, SeqCst);
            eye.join().unwrap()
        });
        drop(g);
        let _ = unsafe { PostThreadMessageW(windows::Win32::System::Threading::GetThreadId(HANDLE(std::os::windows::io::AsRawHandle::as_raw_handle(&answers))), WM_QUIT, WPARAM(0), LPARAM(0)) };
        answers.join().unwrap();
        let not = looks.iter().filter(|(a, b, got)| *got != GREEN && !changes.iter().any(|t| a < t && t < b)).count();
        assert_eq!((first, not), (Ok(()), 0), "of {} looks", looks.len());
    }

    #[test]
    fn a_dwm_that_does_not_answer_holds_nothing_up() {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let (h, mut g) = (window(), Gfx::new().unwrap());
        g.attach(h, DIM.0, DIM.1, false).unwrap();
        draw(&mut g, h, 0x20A040);
        let _ = unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
        let mut seen = vec![is_seen(h, 0x20A040)];
        let before = logged("did not take a picture");
        g.drop_device();
        g.attach(h, DIM.0, DIM.1, false).unwrap();
        FAKE.set(Some("commit"));
        draw(&mut g, h, 0x2040A0);
        let after = logged("did not take a picture");
        seen.push(is_seen(h, 0x2040A0));
        drop(g);
        let _ = unsafe { DestroyWindow(h) };
        assert!(seen.iter().all(|s| s.is_ok()), "{seen:?}");
        assert_ne!(after, before);
    }

    /// Whatever is on the window stays, however often it is tried: a swap chain that is not on a
    /// window yet takes any number of frames.
    #[test]
    fn a_picture_that_is_not_finished_takes_none_away() {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let (h, mut g) = (window(), Gfx::new().unwrap());
        g.attach(h, DIM.0, DIM.1, false).unwrap();
        // There is none yet: better this one a little later than nothing.
        FAKE.set(Some("card"));
        draw(&mut g, h, 0x20A040);
        let _ = unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
        let mut seen = vec![is_seen(h, 0x20A040)];
        g.drop_device();
        g.attach(h, DIM.0, DIM.1, false).unwrap();
        let mut shown = Vec::new();
        for _ in 0..8 {
            g.frame(1.0, |k| k.fill(Rect::new(0.0, 0.0, 999.0, 999.0), Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 })).unwrap();
            FAKE.set(Some("card"));
            shown.push(g.show(h, || ()).is_ok());
        }
        FAKE.set(None);
        std::thread::sleep(Duration::from_millis(300));
        seen.push(is_seen(h, 0x20A040));
        draw(&mut g, h, 0x2040A0);
        seen.push(is_seen(h, 0x2040A0));
        drop(g);
        let _ = unsafe { DestroyWindow(h) };
        assert!(seen.iter().all(|s| s.is_ok()) && !shown.contains(&true), "{seen:?} {shown:?}");
    }

    #[test]
    fn an_idle_window_is_painted_when_its_device_is_gone() {
        use windows::Win32::{System::Threading::SetEvent, UI::WindowsAndMessaging::*};
        let (h, mut g) = (window(), Gfx::new().unwrap());
        g.attach(h, DIM.0, DIM.1, false).unwrap();
        draw(&mut g, h, 0x20A040);
        let _ = unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
        let wanted = || unsafe { GetUpdateRect(h, None, false).as_bool() };
        unsafe {
            let _ = ValidateRect(Some(h), None);
        }
        assert!(!wanted());
        // As Windows sets it for a removed device.
        unsafe { SetEvent(g.dev.as_ref().unwrap()._gone.as_ref().unwrap().event).unwrap() };
        let t = std::time::Instant::now();
        while !wanted() && t.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let asked = wanted();
        drop(g);
        let _ = unsafe { DestroyWindow(h) };
        assert!(asked);
    }
}
