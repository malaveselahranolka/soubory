//! Pictures as pages of the new document, by Windows' decoders, so the thread needs COM.
use super::parts::{CUT, check, jpeg, png};
use super::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::PROPBAG2;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, STREAM_SEEK_CUR, STREAM_SEEK_SET};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{GUID, PWSTR, w};

/// A4 in points, upright.
const PAPER: (f32, f32) = (595.28, 841.89);
/// Of one picture. All pages of a TIFF may have a hundred times as many: a thick book, scanned well.
const PIXELS_MAX: u64 = 400_000_000;

impl From<windows::core::Error> for Failed {
    fn from(_: windows::core::Error) -> Failed {
        Unfit(BAD, "Windows' decoder")
    }
}

/// What is taken for a picture; anything else has to be a PDF. An icon is many pictures of one thing.
pub fn is_picture(path: &Path) -> bool {
    let ext = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    ext != "ico" && crate::preview::is_image(&ext)
}

/// How many pages it makes.
pub fn pages(b: &[u8]) -> Res<usize> {
    decoder(b).map(|d| d.3 as usize)
}

/// The decoder, which reads from `b` as long as it lives, the format, and how many pages it makes.
fn decoder(b: &[u8]) -> Res<(IWICImagingFactory, IWICBitmapDecoder, GUID, u32)> {
    check(b)?;
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let s = wic.CreateStream()?;
        s.InitializeFromMemory(b)?;
        let d = wic.CreateDecoderFromStream(&s, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        let (kind, first) = (d.GetContainerFormat()?, d.GetFrame(0)?);
        let all = if kind == GUID_ContainerFormatTiff { d.GetFrameCount()? } else { 1 };
        must(all as usize <= PAGES_MAX, Unfit(LARGE, "pages"))?;
        size(&first).map(|_| (wic, d, kind, all))
    }
}

/// Asked before there is room made for pixels.
fn size(of: &IWICBitmapSource) -> Res<(u32, u32)> {
    let (mut w, mut h) = (0, 0);
    unsafe { of.GetSize(&mut w, &mut h)? };
    must(w > 0 && h > 0, Unfit(BAD, "no pixels"))?;
    must(w.max(h) <= 1_000_000 && w as u64 * h as u64 <= PIXELS_MAX, Unfit(LARGE, "pixels")).map(|_| (w, h))
}

/// Decodes all pixels, some rows at a time: `to` gets their number and bytes.
fn rows(of: &IWICBitmapSource, bits: usize, stopped: Stopped, mut to: impl FnMut(u32, &mut [u8]) -> Res<()>) -> Res<()> {
    let (w, h) = size(of)?;
    let row = (w as usize * bits).div_ceil(8);
    let some = (4 << 20) / row + 1;
    let mut px = vec![0; row * some];
    (0..h).step_by(some).try_for_each(|y| {
        must(!stopped(), Failed::Stopped)?;
        let n = (h - y).min(some as u32);
        let px = &mut px[..row * n as usize];
        unsafe { of.CopyPixels(&WICRect { X: 0, Y: y as i32, Width: w as i32, Height: n as i32 }, row as u32, px)? };
        to(n, px)
    })
}

/// Its colour profile, if it is one for this kind of colours: "RGB " or "GRAY".
fn profile(wic: &IWICImagingFactory, frame: &IWICBitmapFrameDecode, kind: &[u8; 4]) -> Option<Vec<u8>> {
    let (mut n, mut all) = (0, [(); 8].map(|_| unsafe { wic.CreateColorContext().ok() }));
    unsafe { frame.GetColorContexts(&mut all, &mut n).ok()? };
    all.into_iter().flatten().find_map(|c| {
        let mut b = vec![0; 8 << 20];
        unsafe { c.GetProfileBytes(&mut b, &mut n).ok()? };
        b.truncate(n as usize);
        (b.get(16..20)? == kind && b.get(36..40)? == b"acsp").then_some(b)
    })
}

/// Packs a picture anew: a photo as a JPEG, anything else as a PNG, white where one could see through.
/// Gives back the file, the number of its colours and the bits of each.
fn packed(wic: &IWICImagingFactory, frame: &IWICBitmapFrameDecode, photo: bool, stopped: Stopped) -> Res<(Vec<u8>, u8, u8)> {
    let (w, h) = size(frame)?;
    unsafe {
        let (kind, few) = (frame.GetPixelFormat()?, wic.CreatePalette()?);
        let has = frame.CopyPalette(&few).is_ok();
        let two = !photo && (kind == GUID_WICPixelFormatBlackWhite || has && few.IsBlackWhite()?.as_bool());
        let greys = [GUID_WICPixelFormat2bppGray, GUID_WICPixelFormat4bppGray, GUID_WICPixelFormat8bppGray, GUID_WICPixelFormat16bppGray];
        let (from, mut to, bits, colours) = match two {
            true => (GUID_WICPixelFormatBlackWhite, GUID_WICPixelFormatBlackWhite, 1, 1),
            _ if greys.contains(&kind) || has && few.IsGrayscale()?.as_bool() => (GUID_WICPixelFormat8bppGray, GUID_WICPixelFormat8bppGray, 8, 1),
            _ => (GUID_WICPixelFormat32bppPBGRA, GUID_WICPixelFormat24bppBGR, 32, 3),
        };
        // It works out inks by their profile.
        let c = wic.CreateFormatConverter()?;
        c.Initialize(frame, &from, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        // (One on an HGLOBAL is copied whole with each piece that is written.)
        let out = SHCreateMemStream(None).ok_or(Unfit(LARGE, "memory"))?;
        let file = wic.CreateEncoder(if photo { &GUID_ContainerFormatJpeg } else { &GUID_ContainerFormatPng }, std::ptr::null())?;
        file.Initialize(&out, WICBitmapEncoderNoCache)?;
        let (mut page, mut how) = (None, None);
        file.CreateNewFrame(&mut page, &mut how)?;
        let (page, how) = page.zip(how).ok_or(Unfit(BAD, "Windows' encoder"))?;
        // (A PNG has none.)
        let _ = how.Write(1, &PROPBAG2 { pstrName: PWSTR(w!("ImageQuality").as_ptr().cast_mut()), ..Default::default() }, &0.92f32.into());
        page.Initialize(&how)?;
        page.SetSize(w, h)?;
        page.SetPixelFormat(&mut to)?;
        rows(&c, bits, stopped, |n, px| {
            let clear = if bits == 32 { px.len() / 4 } else { 0 };
            (0..3 * clear).for_each(|i| px[i] = px[i / 3 * 4 + i % 3].saturating_add(255 - px[i / 3 * 4 + 3]));
            let px = &px[..px.len() - clear];
            Ok(page.WritePixels(n, px.len() as u32 / n, px)?)
        })?;
        page.Commit()?;
        file.Commit()?;
        let (mut len, mut b) = (0, Vec::new());
        out.Seek(0, STREAM_SEEK_CUR, Some(&mut len))?;
        b.try_reserve_exact(len as usize).or(Err(Unfit(LARGE, "memory")))?;
        b.resize(len as usize, 0);
        out.Seek(0, STREAM_SEEK_SET, None)?;
        out.Read(b.as_mut_ptr().cast(), len as u32, None).ok()?;
        Ok((b, colours, bits.min(8) as u8))
    }
}

impl<W: Write> Doc<W> {
    /// A new object, or a stream of these data.
    fn object(&mut self, says: &str, data: &[&[u8]]) -> Res<u32> {
        self.places.push(0);
        let (n, len) = (self.places.len() as u32 - 1, data.iter().map(|d| d.len()).sum::<usize>());
        let (says, end) = if data.is_empty() { (format!("<<{says}>>"), "") } else { (format!("<<{says}/Length {len}>>stream\n"), "\nendstream") };
        self.put(n, &[&[says.as_bytes()], data, &[end.as_bytes()]].concat()).map(|_| n)
    }

    /// A picture on a page of its own, all pages of a TIFF. Gives back width and height of each as
    /// Windows' engine will say them.
    pub(super) fn add_picture(&mut self, b: &[u8], i: usize, title: &str, stopped: Stopped) -> Res<Vec<f32>> {
        let ((wic, d, kind, all), mut sizes, mut kids, mut pixels) = (decoder(b)?, Vec::new(), Vec::new(), 0);
        let (is_jpeg, is_png) = (kind == GUID_ContainerFormatJpeg, kind == GUID_ContainerFormatPng);
        let photo = is_jpeg || kind == GUID_ContainerFormatHeif || kind == GUID_ContainerFormatWebp;
        // A PNG that moves is one picture for the decoder; the others in a DDS are smaller copies.
        let moves = if is_png { b.windows(4).take_while(|w| w != b"IDAT").any(|w| w == b"acTL") } else { unsafe { d.GetFrameCount()? > all } };
        self.left.extend((moves && kind != GUID_ContainerFormatDds).then_some((i, "Frames")));
        let tree = self.object("", &[])?;
        for n in 0..all {
            let frame = unsafe { d.GetFrame(n)? };
            let (w, h) = size(&frame)?;
            pixels += w as u64 * h as u64;
            must(pixels <= 100 * PIXELS_MAX, Unfit(LARGE, "pixels"))?;
            let own = if is_jpeg { jpeg(b).ok_or(CUT)? } else { Default::default() };
            if own.1 > 0 {
                // What goes in has to be a picture, to its end.
                let own_frame = unsafe { decoder(&own.0)?.1.GetFrame(0)? };
                rows(&own_frame, 8 * own.1 as usize, stopped, |_, _| Ok(()))?;
            }
            let (data, colours, bits) = if own.1 > 0 { (own.0, own.1, 8) } else { packed(&wic, &frame, photo, stopped)? };
            let (mut space, of) = if colours == 1 { ("/DeviceGray".into(), b"GRAY") } else { ("/DeviceRGB".into(), b"RGB ") };
            if let Some(p) = profile(&wic, &frame, of).filter(|_| kind != GUID_ContainerFormatWmp) {
                space = format!("[/ICCBased {} 0 R]", self.object(&format!("/N {colours}/Alternate{space}"), &[&p])?);
            }
            let how = if photo { "/DCTDecode".into() } else { format!("/FlateDecode/DecodeParms<</Predictor 15/Colors {colours}/BitsPerComponent {bits}/Columns {w}>>") };
            let mut parts = Vec::new();
            if photo { parts.push(&data[..]) } else { png(&data, |p| parts.push(p)).ok_or(CUT)? }
            let image = self.object(&format!("/Type/XObject/Subtype/Image/Width {w}/Height {h}/ColorSpace{space}/BitsPerComponent {bits}/Filter{how}"), &parts)?;
            // Mirrored first, then turned to the right, as Windows means it.
            let turn = crate::picture::orientation(&frame).filter(|_| is_jpeg).unwrap_or_default().0 as usize;
            let (across, up) = if turn & 1 == 1 { (h as f32, w as f32) } else { (w as f32, h as f32) };
            let (x, y) = if across > up { (PAPER.1, PAPER.0) } else { PAPER };
            let k = (x / across).min(y / up).min(1.0);
            let (w, h) = (if turn & 8 == 0 { k } else { -k } * w as f32, if turn & 16 == 0 { k } else { -k } * h as f32);
            let turned = ["1 0 0 1", "0 -1 1 0", "-1 0 0 -1", "0 1 -1 0"][turn & 3];
            let draw = format!("q {turned} {} {} cm {w} 0 0 {h} {} {} cm /P Do Q", x / 2.0, y / 2.0, -w / 2.0, -h / 2.0);
            let draw = self.object("", &[draw.as_bytes()])?;
            kids.push(self.object(&format!("/Type/Page/Parent {tree} 0 R/MediaBox[0 0 {x} {y}]/Resources<</XObject<</P {image} 0 R>>>>/Contents {draw} 0 R"), &[])?);
            sizes.extend([x, y].map(|s| s * 96.0 / 72.0));
        }
        let list: String = kids.iter().map(|n| format!("{n} 0 R ")).collect();
        self.put(tree, &[format!("<</Type/Pages/Parent 2 0 R/Count {all}/Kids[{list}]>>").as_bytes()])?;
        // It says nothing of colours for print.
        self.colours.1 = 0;
        let mark = self.join(i, title, tree, kids.len(), kids[0]);
        self.put(4 + i as u32, &[format!("<<{mark}>>").as_bytes()]).map(|_| sizes)
    }
}
