//! `fm --read-pdf`: Windows' own engine draws the pages, in this process of its own at low rights.
//! It gets no path, only a file lent for one request (helper.rs):
//!
//!     ready                                                  -> nothing, once it can work
//!     open <file>                                            -> width f32, height f32 of each page
//!     all <file>                                             -> the same, however long it takes
//!     again <file>                                           -> nothing: they are known
//!     page <file> <n> <width> <height> <left> <top> <right> <bottom>
//!                                    -> width u32, height u32, BGRA, the page's width f32, height f32
//!
//! The page is enlarged to so many pixels, and the part of it with these edges comes back. An answer
//! that is not [`OK`] carries Windows' error.
use crate::helper::{self, Borrowed, Frame};
use std::time::{Duration, Instant};
use windows::{
    Data::Pdf::PdfDocument,
    Storage::Streams::IRandomAccessStream,
    Win32::{
        Foundation::*,
        Graphics::{
            Direct2D::{Common::*, *},
            Direct3D::*,
            Direct3D11::*,
            DirectWrite::*,
            Dxgi::{Common::*, IDXGIDevice},
        },
        Security::*,
        System::{Com::*, LibraryLoader::*, SystemServices::SE_GROUP_INTEGRITY, Threading::*, WinRT::{BSOS_DEFAULT, CreateRandomAccessStreamOverStream, Pdf::*}},
    },
    core::*,
};

pub const OK: u8 = 0;
/// It cannot be opened without a password.
pub const PASSWORD: u8 = 1;
/// The engine makes nothing of it.
pub const DAMAGED: u8 = 2;
/// The file could not be read.
pub const UNREAD: u8 = 3;
/// It is encrypted in a way this engine does not know: AES-256 of PDF 2.0, which Acrobat writes, or
/// the keys of a program's own. It may even open without a password.
pub const ENCRYPTED: u8 = 4;
/// It has more than [`PAGES`].
pub const MANY: u8 = 5;

/// Pages of one document. A small file may claim any number of them, and the size of each is sent.
pub const PAGES: u32 = 100_000;

/// For so long opening asks the pages for their sizes. Each has to be read for it, and there may be
/// thousands on a slow drive: the rest count as large as the last one, until they are drawn.
const MEASURING: Duration = Duration::from_secs(2);

pub fn serve() -> i32 {
    let mut engine = None;
    helper::serve(move |line| {
        // Here and not before: only now a crash shows no window.
        let e = engine.get_or_insert_with(|| Engine::new().unwrap_or_else(|_| std::process::exit(1)));
        Some(e.answer(line))
    })
}

struct Engine {
    renderer: IPdfRendererNative,
    dc: ID2D1DeviceContext,
    _fonts: (IDWriteFactory, IDWriteFontFace),
    file: Borrowed,
    /// Stays between requests, when its file cannot be read.
    doc: Option<PdfDocument>,
    #[cfg(debug_assertions)]
    slow: u64,
    #[cfg(debug_assertions)]
    spoilt: bool,
}

impl Engine {
    fn new() -> Result<Engine> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            // Low rights keep DirectWrite from Windows' font cache. What it loads now stays, and the
            // first page comes two to three times sooner.
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut all = None;
            write.GetSystemFontCollection(&mut all, false)?;
            let face = all.ok_or(E_FAIL)?.GetFontFamily(0)?.GetFont(0)?.CreateFontFace()?;
            lower_rights()?;
            // Drawn by the processor: a device of the graphics card takes over a second to make.
            let mut d3d = None;
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None)?;
            let dxgi: IDXGIDevice = d3d.ok_or(E_FAIL)?.cast()?;
            let dc = D2D1CreateDevice(&dxgi, None)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            Ok(Engine {
                renderer: renderer(&dxgi)?,
                dc,
                _fonts: (write, face),
                file: Borrowed::default(),
                doc: None,
                #[cfg(debug_assertions)]
                slow: 0,
                #[cfg(debug_assertions)]
                spoilt: false,
            })
        }
    }

    fn answer(&mut self, line: &str) -> Frame {
        let mut words = line.split(' ');
        let what = words.next();
        let n: Vec<usize> = words.map_while(|w| w.parse().ok()).collect();
        let made = match (what, &n[..]) {
            (Some("open"), &[file]) => self.open(file, Some(MEASURING)),
            (Some("all"), &[file]) => self.open(file, Some(Duration::MAX)),
            (Some("again"), &[file]) => self.open(file, None),
            (Some("page"), &[file, n, w, h, l, t, r, b]) => self.page(file, n as u32, [w, h, l, t, r, b].map(|v| v as u32)),
            #[cfg(debug_assertions)]
            (Some("hang"), _) => loop {
                std::thread::park();
            },
            // For tests: a drive that takes so many ms for each page, a drawing device that is gone.
            #[cfg(debug_assertions)]
            (Some("slow"), &[ms]) => {
                self.slow = ms as u64;
                Ok(Vec::new())
            }
            #[cfg(debug_assertions)]
            (Some("spoil"), _) => {
                unsafe { self.dc.SetTarget(None) };
                self.spoilt = true;
                Ok(Vec::new())
            }
            _ => Ok(Vec::new()),
        };
        // The file is closed by now, so the answer may go.
        match (made, self.file.failed()) {
            (Ok(b), _) => (OK, b),
            (Err(_), Some(why)) => (UNREAD, why.to_le_bytes().to_vec()),
            (Err(e), None) => {
                let status = match e.code() {
                    c if c == HRESULT::from_win32(ERROR_WRONG_PASSWORD.0) => PASSWORD,
                    // The engine's own.
                    HRESULT(c) if matches!(c as u32, 0x8004_8040 | 0x8004_8042) => ENCRYPTED,
                    E_BOUNDS => MANY,
                    _ => DAMAGED,
                };
                (status, e.code().0.to_le_bytes().to_vec())
            }
        }
    }

    fn open(&mut self, file: usize, measure: Option<Duration>) -> Result<Vec<u8>> {
        self.doc = None;
        let _in_use = self.file.lend(file)?;
        let s: IRandomAccessStream = unsafe { CreateRandomAccessStreamOverStream(&self.file.stream(), BSOS_DEFAULT)? };
        let doc = PdfDocument::LoadFromStreamAsync(&s)?.join()?;
        self.read()?;
        if doc.PageCount()? > PAGES {
            return Err(E_BOUNDS.into());
        }
        let mut sizes = Vec::new();
        // A page that is broken itself is as large as the one before it; drawing it fails later.
        let mut size = (794.0f32, 1123.0f32);
        let (pages, start) = (if measure.is_some() { doc.PageCount()? } else { 0 }, Instant::now());
        for i in 0..pages {
            if measure.is_some_and(|m| start.elapsed() < m) {
                #[cfg(debug_assertions)]
                std::thread::sleep(Duration::from_millis(self.slow));
                if let Ok(s) = doc.GetPage(i).and_then(|p| p.Size()) {
                    size = (s.Width, s.Height);
                }
            }
            sizes.extend(size.0.to_le_bytes());
            sizes.extend(size.1.to_le_bytes());
        }
        self.doc = Some(doc);
        Ok(sizes)
    }

    fn page(&mut self, file: usize, n: u32, [w, h, l, t, r, b]: [u32; 6]) -> Result<Vec<u8>> {
        let _in_use = self.file.lend(file)?;
        let page = self.doc.as_ref().ok_or(E_FAIL)?.GetPage(n)?;
        #[cfg(debug_assertions)]
        if self.spoilt {
            return Err(windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED.into());
        }
        let (paper, size) = (page.Size()?, D2D_SIZE_U { width: r.saturating_sub(l), height: b.saturating_sub(t) });
        let (kx, ky) = (paper.Width / w as f32, paper.Height / h as f32);
        let how = PDF_RENDER_PARAMS {
            SourceRect: D2D_RECT_F { left: l as f32 * kx, top: t as f32 * ky, right: r as f32 * kx, bottom: b as f32 * ky },
            DestinationWidth: size.width,
            DestinationHeight: size.height,
            BackgroundColor: D2D_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 },
            // fm's theme decides about its looks, not a setting of Windows that it may not share.
            IgnoreHighContrast: true,
        };
        unsafe {
            let bitmap = |options| {
                let format = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
                self.dc.CreateBitmap(size, None, 0, &D2D1_BITMAP_PROPERTIES1 { pixelFormat: format, dpiX: 96.0, dpiY: 96.0, bitmapOptions: options, ..Default::default() })
            };
            let target = bitmap(D2D1_BITMAP_OPTIONS_TARGET)?;
            self.dc.SetTarget(&target);
            self.dc.BeginDraw();
            self.dc.Clear(Some(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }));
            let drawn = self.renderer.RenderPageToDeviceContext(&page, &self.dc, Some(&how));
            let ended = self.dc.EndDraw(None, None);
            self.dc.SetTarget(None);
            drawn.and(ended)?;
            let copy = bitmap(D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW)?;
            copy.CopyFromBitmap(None, &target, None)?;
            let m = copy.Map(D2D1_MAP_OPTIONS_READ)?;
            let row = size.width as usize * 4;
            let mut out = Vec::with_capacity(16 + row * size.height as usize);
            out.extend(size.width.to_le_bytes());
            out.extend(size.height.to_le_bytes());
            for y in 0..size.height as usize {
                out.extend_from_slice(std::slice::from_raw_parts(m.bits.add(y * m.pitch as usize), row));
            }
            copy.Unmap()?;
            out.extend(paper.Width.to_le_bytes());
            out.extend(paper.Height.to_le_bytes());
            self.read()?;
            Ok(out)
        }
    }

    /// The engine goes on without what it could not read, and says nothing of it.
    fn read(&self) -> Result<()> {
        self.file.failed().map_or(Ok(()), |e| Err(HRESULT::from_win32(e as u32).into()))
    }
}

/// Fetched by hand: a direct call would have every start of fm load the engine.
unsafe fn renderer(device: &IDXGIDevice) -> Result<IPdfRendererNative> {
    unsafe {
        let dll = LoadLibraryExW(w!("Windows.Data.Pdf.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        let make = GetProcAddress(dll, s!("PdfCreateRenderer")).ok_or_else(Error::from_thread)?;
        type Make = unsafe extern "system" fn(*mut std::ffi::c_void, *mut *mut std::ffi::c_void) -> HRESULT;
        let make: Make = std::mem::transmute(make);
        let mut p = std::ptr::null_mut();
        make(device.as_raw(), &mut p).and_then(|| Type::from_abi(p))
    }
}

/// A hole in the engine would be used with this process's rights: at low integrity it cannot write
/// to the user's files, and its job lets it start no other process.
unsafe fn lower_rights() -> Result<()> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_DEFAULT | TOKEN_QUERY, &mut token)?;
        let _token = Owned::new(token);
        let (mut sid, mut n) = ([0u8; SECURITY_MAX_SID_SIZE as usize], SECURITY_MAX_SID_SIZE);
        let sid = PSID(sid.as_mut_ptr().cast());
        CreateWellKnownSid(WinLowLabelSid, None, Some(sid), &mut n)?;
        let label = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: sid, Attributes: SE_GROUP_INTEGRITY as u32 } };
        SetTokenInformation(token, TokenIntegrityLevel, (&raw const label).cast(), size_of_val(&label) as u32 + GetLengthSid(sid))
    }
}
