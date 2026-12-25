//! Picture files, one at a time and on a worker: what one says about itself, turning it, and the same
//! picture in a new file (turned, smaller, in another format). Knows nothing of the window.
use crate::swap::{Old, Stamp, time_after};
use crate::{exif, png};
use std::io;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::SystemTime;
use windows::Win32::Foundation::{E_FAIL, E_OUTOFMEMORY};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::{PROPBAG2, PROPVARIANT};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IStream, STATFLAG_NONAME, STREAM_SEEK_SET};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{GUID, HRESULT, Interface, w};

/// How the camera was held (EXIF): what makes the stored picture stand upright. None: it does.
pub fn orientation(frame: &IWICBitmapFrameDecode) -> Option<WICBitmapTransformOptions> {
    let n = unsafe {
        let reader = frame.GetMetadataQueryReader().ok()?;
        let mut v = PROPVARIANT::default();
        reader.GetMetadataByName(w!("/app1/ifd/{ushort=274}"), &mut v).ok()?;
        v.Anonymous.Anonymous.Anonymous.uiVal
    };
    let mirrored = |turn: WICBitmapTransformOptions| WICBitmapTransformOptions(turn.0 | WICBitmapTransformFlipHorizontal.0);
    match n {
        2 => Some(WICBitmapTransformFlipHorizontal),
        3 => Some(WICBitmapTransformRotate180),
        4 => Some(WICBitmapTransformFlipVertical),
        // Mirrored and on its side. Windows mirrors first, then turns.
        5 => Some(mirrored(WICBitmapTransformRotate270)),
        6 => Some(WICBitmapTransformRotate90),
        7 => Some(mirrored(WICBitmapTransformRotate90)),
        8 => Some(WICBitmapTransformRotate270),
        _ => None,
    }
}

/// Why nothing came of it.
#[derive(Debug, PartialEq)]
pub enum No {
    ReadOnly,
    /// An animation or a file of several pictures, which cannot be turned.
    Several,
    Large,
    /// Windows' reader makes no picture of it.
    Unread,
    /// It is not larger than asked for.
    Small,
    /// It is not the file any more that was to be turned back.
    Changed,
    /// The file is whole and as it was, but it could not get its name back: it has this one now.
    Aside(String),
    Disk(HRESULT),
}

impl From<io::Error> for No {
    fn from(e: io::Error) -> No {
        match e.kind() {
            io::ErrorKind::OutOfMemory => No::Large,
            _ if e.get_ref().is_some() => No::Aside(e.to_string()),
            _ => No::Disk(HRESULT::from_win32(e.raw_os_error().unwrap_or(0) as u32)),
        }
    }
}

impl From<windows::core::Error> for No {
    fn from(e: windows::core::Error) -> No {
        if e.code() == E_OUTOFMEMORY { No::Large } else { No::Unread }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format {
    Jpg,
    Png,
}

impl Format {
    pub fn ext(self) -> &'static str {
        if self == Format::Jpg { "jpg" } else { "png" }
    }
}

/// The contents of a new file.
#[derive(Debug)]
pub struct New {
    pub bytes: Vec<u8>,
    pub format: Format,
    /// Parts one could see through are white.
    pub white: bool,
    /// It is the first of several pictures.
    pub first: bool,
}

pub enum Turned {
    /// In the file itself: when it was written before, and how the turn left it.
    Here(SystemTime, Stamp),
    /// Without a loss, but only for a new file: the old one has more names, and under the others it
    /// would stay as it was.
    Linked(New),
    /// Only a new file can hold it, and it is not the same to the last pixel.
    Beside(New),
}

/// No file of more bytes, no picture of more pixels.
const FILE_MAX: u64 = 1 << 30;
const PIXELS_MAX: u64 = 400_000_000;

/// An undo: the file has to be as it was left, and gets back the time it had.
pub type Back = Option<(Stamp, SystemTime)>;

/// The file to turn, when it was written, and the time for it. Asked through the handle that keeps
/// others from writing: before that they may have.
fn opened(path: &Path, write: bool, back: Back) -> Result<(Old, SystemTime, SystemTime), No> {
    let old = Old::open(path, write)?;
    let now = old.stamp()?;
    match back {
        Some((was, _)) if was != now => Err(No::Changed),
        Some((_, time)) => Ok((old, now.1, time)),
        None => Ok((old, now.1, time_after(now.1))),
    }
}

/// Turns the picture right by `quarters` in its file, if that loses nothing. If it would, or that
/// cannot be proved, the file stays as it is and the turned picture comes back.
pub fn turn(path: &Path, quarters: u8, back: Back) -> Result<Turned, No> {
    let (mut old, before, time) = opened(path, false, back)?;
    let mut bytes = old.read(1 << 20)?;
    let all = |old: &mut Old, bytes: &mut Vec<u8>| -> Result<(), No> {
        if bytes.len() == 1 << 20 {
            *bytes = whole(old)?;
        }
        Ok(())
    };
    let made = if bytes.starts_with(&[0xFF, 0xD8]) {
        let mut change = exif::turn(&bytes, quarters);
        if change == Err(exif::No::Cut) {
            all(&mut old, &mut bytes)?;
            change = exif::turn(&bytes, quarters);
        }
        match change {
            Ok(exif::Change::Byte(..)) => {
                if old.read_only()? {
                    return Err(No::ReadOnly);
                }
                drop(old);
                return turn_byte(path, quarters, back);
            }
            Ok(exif::Change::Block(place, block)) => {
                all(&mut old, &mut bytes)?;
                bytes.try_reserve_exact(block.len()).or(Err(No::Large))?;
                bytes.splice(place, block);
                Some(New { bytes, format: Format::Jpg, white: false, first: false })
            }
            Err(_) => None,
        }
    } else if bytes.starts_with(b"\x89PNG") {
        // Before anything is unpacked: a small file may say that it holds billions of pixels.
        let size = png::size(&bytes);
        if size.is_some_and(|s| s.w as u64 * s.h as u64 > PIXELS_MAX) {
            return Err(No::Large);
        }
        let _alone = alone(size.map_or(0, png::Size::bytes));
        all(&mut old, &mut bytes)?;
        match png::turn(&bytes, quarters) {
            Ok(new) => match same_picture(&bytes, &new, quarters) {
                Ok(true) => Some(New { bytes: new, format: Format::Png, white: false, first: false }),
                Err(No::Large) => return Err(No::Large),
                _ => None,
            },
            Err(png::No::Several) => return Err(No::Several),
            Err(png::No::Large) => return Err(No::Large),
            _ => None,
        }
    } else {
        None
    };
    match made {
        None => drop(old),
        Some(_) if old.read_only()? => return Err(No::ReadOnly),
        Some(new) if old.names()? > 1 => return Ok(Turned::Linked(new)),
        Some(new) => return Ok(Turned::Here(before, old.replace(&new.bytes, time)?)),
    }
    made_of(path, &Job { quarters, ..Default::default() }).map(Turned::Beside)
}

/// The file says how it is held, so one byte of it changes. It is looked at anew through the handle
/// that writes: others could have changed it until then.
fn turn_byte(path: &Path, quarters: u8, back: Back) -> Result<Turned, No> {
    let (mut old, before, time) = opened(path, true, back)?;
    let bytes = whole(&mut old)?;
    match exif::turn(&bytes, quarters) {
        Ok(exif::Change::Byte(at, v)) => Ok(Turned::Here(before, old.write_byte(at as u64, v, time)?)),
        _ => Err(No::Disk(windows::Win32::Foundation::ERROR_SHARING_VIOLATION.to_hresult())),
    }
}

fn whole(old: &mut Old) -> Result<Vec<u8>, No> {
    let b = old.read(FILE_MAX + 1)?;
    if b.len() as u64 > FILE_MAX { Err(No::Large) } else { Ok(b) }
}

/// What a new file gets.
#[derive(Default)]
pub struct Job {
    /// Turned right by so many quarters...
    pub quarters: u8,
    /// ... made smaller until the longer side has so many pixels...
    pub side: Option<u32>,
    /// ... and of that this part.
    pub crop: Option<WICRect>,
    /// It was chosen in the file as it was then.
    pub was: Option<Stamp>,
    /// None: whichever keeps the picture as it is.
    pub format: Option<Format>,
}

/// The picture of the file for a new one.
pub fn made_of(path: &Path, job: &Job) -> Result<New, No> {
    let mut old = Old::open(path, false)?;
    if job.was.is_some() && job.was != old.stamp().ok() {
        return Err(No::Changed);
    }
    let bytes = whole(&mut old)?;
    drop(old);
    let animated = png::animated(&bytes);
    unsafe {
        let wic = factory()?;
        let (dec, frame) = first_frame(&wic, &bytes)?;
        drop(bytes);
        let first = animated || dec.GetFrameCount()? > 1;
        if first && job.quarters > 0 {
            return Err(No::Several);
        }
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h)?;
        let to = match job.side {
            Some(side) => Some(smaller((w, h), side).ok_or(No::Small)?),
            None => None,
        };
        let lossless = [GUID_ContainerFormatPng, GUID_ContainerFormatGif, GUID_ContainerFormatBmp, GUID_ContainerFormatTiff, GUID_ContainerFormatDds].contains(&dec.GetContainerFormat()?);
        let kind: IWICPixelFormatInfo2 = wic.CreateComponentInfo(&frame.GetPixelFormat()?)?.cast()?;
        let palette = wic.CreatePalette()?;
        // Only a picture with a palette has one.
        let clear = kind.SupportsTransparency()?.as_bool() || frame.CopyPalette(&palette).is_ok() && palette.HasAlpha()?.as_bool();
        let deep = kind.GetBitsPerPixel()? / kind.GetChannelCount()?.max(1) > 8
            && kind.GetNumericRepresentation()? == WICPixelFormatNumericRepresentationUnsignedInteger
            && job.format.map_or(lossless, |f| f == Format::Png);
        // Straight and multiplied, as scaling needs it: else the hidden colours shine through the edges.
        let (straight, multiplied, opaque, one) = if deep {
            (GUID_WICPixelFormat64bppRGBA, GUID_WICPixelFormat64bppPRGBA, GUID_WICPixelFormat48bppRGB, 2)
        } else {
            (GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat32bppPBGRA, GUID_WICPixelFormat24bppBGR, 1)
        };
        let one_pixel = if clear { 4 } else { 3 } * one;
        let _alone = alone(w as usize * h as usize * one_pixel);
        let (mut src, colours) = coloured(&wic, &frame, &straight, one)?;
        if let Some((w, h)) = to {
            let scaler = wic.CreateBitmapScaler()?;
            scaler.Initialize(&converted(&wic, &src, if clear { &multiplied } else { &opaque })?, w, h, WICBitmapInterpolationModeHighQualityCubic)?;
            src = scaler.cast()?;
        }
        let turns = [orientation(&frame), (job.quarters > 0).then_some(WICBitmapTransformOptions(job.quarters as i32 % 4))];
        for t in turns.into_iter().flatten() {
            // It asks for the rows of the source again and again.
            let kept = wic.CreateBitmapFromSource(&src, WICBitmapCacheOnLoad)?;
            let turned = wic.CreateBitmapFlipRotator()?;
            turned.Initialize(&kept, t)?;
            src = turned.cast()?;
        }
        if let Some(part) = &job.crop {
            let clipper = wic.CreateBitmapClipper()?;
            clipper.Initialize(&src, part)?;
            src = clipper.cast()?;
        }
        let mut px = pixels(&converted(&wic, &src, if clear { &straight } else { &opaque })?, one_pixel)?;
        let seen_through = clear && px.chunks_exact(4 * one).any(|p| p[3 * one..].iter().any(|&a| a != 0xFF));
        let format = job.format.unwrap_or(if seen_through || lossless { Format::Png } else { Format::Jpg });
        let white = seen_through && format == Format::Jpg;
        if clear && (white || !seen_through) {
            without_alpha(&mut px, one);
        }
        let (mut w, mut h) = (0, 0);
        src.GetSize(&mut w, &mut h)?;
        let layout = if clear && seen_through && !white { straight } else { opaque };
        let bytes = encoded(&wic, format, (w, h), layout, &px, colours, &frame)?;
        Ok(New { bytes, format, white, first })
    }
}

/// The size with the longer side only `side` long. None: it is no longer now.
pub fn smaller((w, h): (u32, u32), side: u32) -> Option<(u32, u32)> {
    let long = w.max(h);
    let part = |v: u32| ((v as u64 * side as u64 + long as u64 / 2) / long as u64).max(1) as u32;
    (long > side).then(|| (part(w), part(h)))
}

static BIG: Mutex<()> = Mutex::new(());

/// Pictures of more than 200 MB of pixels one after another: each takes about four times as much while
/// it is unpacked, turned, packed and compared.
fn alone(bytes: usize) -> Option<MutexGuard<'static, ()>> {
    (bytes > 200_000_000).then(|| BIG.lock().unwrap_or_else(|e| e.into_inner()))
}

/// How large the picture is, standing upright. None: nothing can be made of it.
pub fn size(path: &Path) -> Option<(u32, u32)> {
    let bytes = whole(&mut Old::open(path, false).ok()?).ok()?;
    unsafe {
        let (_, frame) = first_frame(&factory().ok()?, &bytes).ok()?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h).ok()?;
        let lies = orientation(&frame).is_some_and(|t| t.0 & WICBitmapTransformRotate90.0 != 0);
        Some(if lies { (h, w) } else { (w, h) })
    }
}

fn factory() -> windows::core::Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

/// From a copy of the bytes: a reader on the file itself would be in the way of changing it.
fn first_frame(wic: &IWICImagingFactory, bytes: &[u8]) -> Result<(IWICBitmapDecoder, IWICBitmapFrameDecode), No> {
    unsafe {
        let stream = SHCreateMemStream(Some(bytes)).ok_or(No::Large)?;
        let dec = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        let frame = dec.GetFrame(0)?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h)?;
        if w as u64 * h as u64 > PIXELS_MAX { Err(No::Large) } else { Ok((dec, frame)) }
    }
}

fn converted(wic: &IWICImagingFactory, src: &IWICBitmapSource, to: &GUID) -> windows::core::Result<IWICBitmapSource> {
    unsafe {
        if src.GetPixelFormat()? == *to {
            return Ok(src.clone());
        }
        let c = wic.CreateFormatConverter()?;
        c.Initialize(src, to, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        c.cast()
    }
}

/// The picture with the colour profile a new file can have. One for ink or for greys does not fit
/// the pixels written there: their colours are worked out for a screen (sRGB), as `straight` pixels
/// with `one` byte in a channel or two.
fn coloured(wic: &IWICImagingFactory, frame: &IWICBitmapFrameDecode, straight: &GUID, one: usize) -> Result<(IWICBitmapSource, Option<IWICColorContext>), No> {
    unsafe {
        let src: IWICBitmapSource = frame.cast()?;
        let mut n = 0;
        let _ = frame.GetColorContexts(&mut [], &mut n);
        let mut all = (0..n).map(|_| wic.CreateColorContext().map(Some)).collect::<windows::core::Result<Vec<_>>>()?;
        if n == 0 || frame.GetColorContexts(&mut all, &mut n).is_err() {
            return Ok((src, None));
        }
        let space = |c: &IWICColorContext| {
            let mut n = 0;
            // (Says how long it is, and that it does not fit.)
            let _ = c.GetProfileBytes(&mut [], &mut n);
            let mut b = png::zeroes(n as usize)?;
            c.GetProfileBytes(&mut b, &mut n).ok()?;
            <[u8; 4]>::try_from(b.get(16..20)?).ok()
        };
        for c in all.into_iter().flatten() {
            let kind = c.GetType()?;
            let said = if kind == WICColorContextProfile { space(&c) } else { None };
            let from = match said.as_ref() {
                Some(b"RGB ") => return Ok((src, Some(c))),
                Some(b"GRAY") => converted(wic, &src, if one == 2 { &GUID_WICPixelFormat16bppGray } else { &GUID_WICPixelFormat8bppGray })?,
                Some(_) => src.clone(),
                // Adobe RGB is told by a number.
                None if kind == WICColorContextExifColorSpace && c.GetExifColorSpace()? == 2 => converted(wic, &src, straight)?,
                None => continue,
            };
            let (srgb, t) = (wic.CreateColorContext()?, wic.CreateColorTransformer()?);
            srgb.InitializeFromExifColorSpace(1)?;
            if t.Initialize(&from, &c, &srgb, straight).is_err() {
                continue;
            }
            if said.as_ref() != Some(b"GRAY") {
                return Ok((t.cast()?, None));
            }
            // Windows reads greys that can be seen through as colours, and as greys they have lost that.
            // (And some colours only say that they are greys.)
            let (was, mut px) = (pixels(&converted(wic, &src, straight)?, 4 * one)?, pixels(&t.cast()?, 4 * one)?);
            if was.chunks_exact(4 * one).all(|p| p[..2 * one] == p[one..3 * one]) {
                px.chunks_exact_mut(4 * one).zip(was.chunks_exact(4 * one)).for_each(|(p, was)| p[3 * one..].copy_from_slice(&was[3 * one..]));
                let (mut w, mut h) = (0, 0);
                src.GetSize(&mut w, &mut h)?;
                return Ok((wic.CreateBitmapFromMemory(w, h, straight, w * 4 * one as u32, &px)?.cast()?, None));
            }
        }
        Ok((src, None))
    }
}

/// All pixels, `one` bytes each, without gaps between the rows.
fn pixels(src: &IWICBitmapSource, one: usize) -> Result<Vec<u8>, No> {
    unsafe {
        let (mut w, mut h) = (0, 0);
        src.GetSize(&mut w, &mut h)?;
        let row = w as usize * one;
        let mut px = png::zeroes(row * h as usize).ok_or(No::Large)?;
        for (k, rows) in px.chunks_mut(row * ROWS as usize).enumerate() {
            let y = k as i32 * ROWS;
            let part = WICRect { X: 0, Y: y, Width: w as i32, Height: ROWS.min(h as i32 - y) };
            src.CopyPixels(&part, row as u32, rows)?;
        }
        Ok(px)
    }
}

/// So many go to and from Windows at once: the length of all of them may not fit its numbers.
const ROWS: i32 = 256;

/// Puts the pixels, whose alpha comes last, on white and closes the gaps. `one`: bytes of a channel.
fn without_alpha(px: &mut Vec<u8>, one: usize) {
    for i in 0..px.len() / (4 * one) {
        for k in 0..3 * one {
            let v = px[i * 4 * one + k];
            px[i * 3 * one + k] = if one == 1 {
                let a = px[i * 4 + 3] as u32;
                ((v as u32 * a + 255 * (255 - a) + 127) / 255) as u8
            } else {
                v
            };
        }
    }
    px.truncate(px.len() / 4 * 3);
}

/// What a new file takes along of the old one, by the names Windows has for it in every format. What
/// is no whole number goes as the two that are stored: Windows says it as one, but takes it back only so.
const KEPT: [windows::core::PCWSTR; 26] = [
    w!("System.Photo.DateTaken"),
    w!("System.Photo.CameraManufacturer"),
    w!("System.Photo.CameraModel"),
    w!("System.Photo.LensManufacturer"),
    w!("System.Photo.LensModel"),
    w!("System.Photo.ExposureTimeNumerator"),
    w!("System.Photo.ExposureTimeDenominator"),
    w!("System.Photo.FNumberNumerator"),
    w!("System.Photo.FNumberDenominator"),
    w!("System.Photo.ISOSpeed"),
    w!("System.Photo.FocalLengthNumerator"),
    w!("System.Photo.FocalLengthDenominator"),
    w!("System.GPS.LatitudeNumerator"),
    w!("System.GPS.LatitudeDenominator"),
    w!("System.GPS.LatitudeRef"),
    w!("System.GPS.LongitudeNumerator"),
    w!("System.GPS.LongitudeDenominator"),
    w!("System.GPS.LongitudeRef"),
    w!("System.GPS.AltitudeNumerator"),
    w!("System.GPS.AltitudeDenominator"),
    w!("System.GPS.AltitudeRef"),
    w!("System.Title"),
    w!("System.Author"),
    w!("System.Copyright"),
    w!("System.Keywords"),
    w!("System.Rating"),
];

fn encoded(wic: &IWICImagingFactory, format: Format, (w, h): (u32, u32), mut layout: GUID, px: &[u8], colours: Option<IWICColorContext>, from: &IWICBitmapFrameDecode) -> Result<Vec<u8>, No> {
    unsafe {
        let out = SHCreateMemStream(None).ok_or(No::Large)?;
        let enc = wic.CreateEncoder(if format == Format::Jpg { &GUID_ContainerFormatJpeg } else { &GUID_ContainerFormatPng }, std::ptr::null())?;
        enc.Initialize(&out, WICBitmapEncoderNoCache)?;
        let (mut frame, mut options) = (None, None);
        enc.CreateNewFrame(&mut frame, &mut options)?;
        let (frame, options) = (frame.ok_or(No::Unread)?, options.ok_or(No::Unread)?);
        if format == Format::Jpg {
            let name = PROPBAG2 { pstrName: windows::core::PWSTR(w!("ImageQuality").as_ptr().cast_mut()), ..Default::default() };
            options.Write(1, &name, &windows::Win32::System::Variant::VARIANT::from(0.92f32))?;
        }
        frame.Initialize(&options)?;
        frame.SetSize(w, h)?;
        let asked = layout;
        frame.SetPixelFormat(&mut layout)?;
        if layout != asked {
            return Err(No::Unread);
        }
        let (mut x, mut y) = (0.0, 0.0);
        if from.GetResolution(&mut x, &mut y).is_ok() && x == y {
            let _ = frame.SetResolution(x, y);
        }
        if let Some(c) = colours {
            let _ = frame.SetColorContexts(&[Some(c)]);
        }
        if let (Ok(old), Ok(new)) = (from.GetMetadataQueryReader(), frame.GetMetadataQueryWriter()) {
            for name in KEPT {
                let mut v = PROPVARIANT::default();
                if old.GetMetadataByName(name, &mut v).is_ok() {
                    // A format that has no place for one of them goes without it.
                    let _ = new.SetMetadataByName(name, &v);
                }
            }
        }
        let row = px.len() / h as usize;
        for rows in px.chunks(row * ROWS as usize) {
            frame.WritePixels((rows.len() / row) as u32, row as u32, rows)?;
        }
        frame.Commit()?;
        enc.Commit()?;
        Ok(read_out(&out)?)
    }
}

fn read_out(s: &IStream) -> windows::core::Result<Vec<u8>> {
    unsafe {
        let mut stat = Default::default();
        s.Stat(&mut stat, STATFLAG_NONAME)?;
        s.Seek(0, STREAM_SEEK_SET, None)?;
        let mut b = png::zeroes(stat.cbSize as usize).ok_or(E_OUTOFMEMORY)?;
        for part in b.chunks_mut(1 << 30) {
            let mut n = 0;
            s.Read(part.as_mut_ptr().cast(), part.len() as u32, Some(&mut n)).ok()?;
            if n as usize != part.len() {
                return Err(E_FAIL.into());
            }
        }
        Ok(b)
    }
}

/// Whether Windows' reader sees in `new` the picture of `old` turned right by `quarters`: the same
/// kind of pixels, the same palette, every pixel. An error: it cannot tell.
fn same_picture(old: &[u8], new: &[u8], quarters: u8) -> Result<bool, No> {
    let wic = factory()?;
    let stored = |bytes: &[u8]| unsafe {
        let (_, frame) = first_frame(&wic, bytes)?;
        let layout = frame.GetPixelFormat()?;
        let kind: IWICPixelFormatInfo = wic.CreateComponentInfo(&layout)?.cast()?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h)?;
        let size = png::Size { w: w as usize, h: h as usize, bits: kind.GetBitsPerPixel()? as usize };
        let mut px = png::zeroes(size.bytes()).ok_or(No::Large)?;
        frame.CopyPixels(std::ptr::null(), (size.bytes() / size.h) as u32, &mut px)?;
        let (palette, mut colours, mut n) = (wic.CreatePalette()?, [0; 256], 0);
        if frame.CopyPalette(&palette).is_ok() {
            palette.GetColors(&mut colours, &mut n)?;
        }
        Ok::<_, No>((layout, size, px, n, colours))
    };
    let (a, b) = (stored(old)?, stored(new)?);
    let (size, px) = png::turn_pixels(a.1, &a.2, quarters).ok_or(No::Large)?;
    Ok((a.0, size, px, a.3, a.4) == b)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::swap::tests::Dir;
    use std::path::PathBuf;
    use windows::Win32::System::Com::StructuredStorage::{PropVariantGetElementCount, PropVariantGetUInt32Elem};
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Variant::*;
    use windows::core::PCWSTR;

    /// What a made picture says beside its pixels: the place or the name, and the value.
    pub type Said<'a> = (PCWSTR, PROPVARIANT);

    pub fn com() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    }

    pub fn number(n: u16) -> PROPVARIANT {
        let mut v = PROPVARIANT::default();
        unsafe {
            (*v.Anonymous.Anonymous).vt = VT_UI2;
            (*v.Anonymous.Anonymous).Anonymous.uiVal = n;
        }
        v
    }

    /// A picture file of these frames, each `w` by `h` pixels of this layout.
    pub fn file(container: &GUID, mut layout: GUID, (w, h): (u32, u32), frames: &[&[u8]], says: &[Said]) -> Vec<u8> {
        com();
        unsafe {
            let wic = factory().unwrap();
            let out = SHCreateMemStream(None).unwrap();
            let enc = wic.CreateEncoder(container, std::ptr::null()).unwrap();
            enc.Initialize(&out, WICBitmapEncoderNoCache).unwrap();
            for px in frames {
                let mut frame = None;
                enc.CreateNewFrame(&mut frame, std::ptr::null_mut()).unwrap();
                let frame = frame.unwrap();
                frame.Initialize(None).unwrap();
                frame.SetSize(w, h).unwrap();
                let asked = layout;
                frame.SetPixelFormat(&mut layout).unwrap();
                assert_eq!(layout, asked);
                for (name, v) in says {
                    frame.GetMetadataQueryWriter().unwrap().SetMetadataByName(*name, v).unwrap_or_else(|e| panic!("{}: {e}", name.to_string().unwrap()));
                }
                if layout == GUID_WICPixelFormat8bppIndexed {
                    let p = wic.CreatePalette().unwrap();
                    p.InitializeCustom(&(0..=255u32).map(|v| 0xFF00_0000 | v << 16 | (255 - v)).collect::<Vec<_>>()).unwrap();
                    frame.SetPalette(&p).unwrap();
                }
                frame.WritePixels(h, px.len() as u32 / h, px).unwrap();
                frame.Commit().unwrap();
            }
            enc.Commit().unwrap();
            read_out(&out).unwrap()
        }
    }

    const ORIENTATION: PCWSTR = w!("/app1/ifd/{ushort=274}");

    /// Smooth in both directions, so that no two corners are alike.
    pub fn colours(w: u32, h: u32) -> Vec<u8> {
        (0..h).flat_map(|y| (0..w).flat_map(move |x| [(x * 255 / w) as u8, (y * 255 / h) as u8, ((x + y) % 7 * 30) as u8])).collect()
    }

    /// A JPEG of `w` by `h` with this orientation, or without a word about it.
    pub fn jpeg(n: Option<u16>, w: u32, h: u32) -> Vec<u8> {
        let says: Vec<Said> = n.map(|n| (ORIENTATION, number(n))).into_iter().collect();
        file(&GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR, (w, h), &[&colours(w, h)], &says)
    }

    type Seen = (u32, u32, Vec<u8>);

    /// As fm shows it.
    pub fn seen(p: &Path) -> Seen {
        crate::preview::decode_image(p, 1 << 20).unwrap()
    }

    /// The reference: one quarter to the right, the first row becomes the last column.
    pub fn by_hand((w, h, px): &Seen, quarters: u8) -> Seen {
        let mut now = (*w, *h, px.clone());
        for _ in 0..quarters {
            let (w, h) = (now.0 as usize, now.1 as usize);
            let mut out = vec![0; now.2.len()];
            for y in 0..h {
                for x in 0..w {
                    out[(x * h + h - 1 - y) * 4..][..4].copy_from_slice(&now.2[(y * w + x) * 4..][..4]);
                }
            }
            now = (h as u32, w as u32, out);
        }
        now
    }

    #[test]
    fn a_picture_stands_upright_however_the_camera_was_held() {
        let d = Dir::new("orientation");
        let q = [[0, 0, 220], [0, 200, 0], [220, 0, 0], [240, 240, 240]];
        let (w, h) = (64, 32);
        let px: Vec<u8> = (0..h).flat_map(|y| (0..w).flat_map(move |x| q[(usize::from(y >= h / 2)) * 2 + usize::from(x >= w / 2)])).collect();
        // Which stored quarter (0 1 above 2 3) is to be seen at the top left, top right, bottom left
        // and bottom right, by the EXIF definition of where the first row and column belong.
        let upright = [[0, 1, 2, 3], [1, 0, 3, 2], [3, 2, 1, 0], [2, 3, 0, 1], [0, 2, 1, 3], [2, 0, 3, 1], [3, 1, 2, 0], [1, 3, 0, 2]];
        for (n, want) in (1..).zip(upright) {
            let f = d.file("a.jpg", &file(&GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR, (w, h), &[&px], &[(ORIENTATION, number(n))]));
            let (w, h, px) = seen(&f);
            assert_eq!((w, h), if n < 5 { (64, 32) } else { (32, 64) }, "orientation {n}");
            assert_eq!(size(&f), Some((w, h)));
            let seen = [(w / 4, h / 4), (w * 3 / 4, h / 4), (w / 4, h * 3 / 4), (w * 3 / 4, h * 3 / 4)].map(|(x, y)| {
                let p = &px[((y * w + x) * 4) as usize..][..3];
                (0..4).min_by_key(|&k| (0..3).map(|c| (p[c] as i32 - q[k][c] as i32).pow(2)).sum::<i32>()).unwrap()
            });
            assert_eq!(seen, want, "orientation {n}");
        }
    }

    #[test]
    fn a_jpeg_is_turned_in_its_file_and_every_pixel_stays() {
        let d = Dir::new("jpeg");
        for n in 1..=8 {
            for quarters in 1..=3 {
                let was = [jpeg(Some(n), 50, 34), b"what a phone hides behind the picture".to_vec()].concat();
                let p = d.file("a.jpg", &was);
                let before = seen(&p);
                assert!(matches!(turn(&p, quarters, None), Ok(Turned::Here(..))));
                assert_eq!(seen(&p), by_hand(&before, quarters), "orientation {n}, {quarters} quarters");
                let now = std::fs::read(&p).unwrap();
                assert_eq!((now.len(), now.iter().zip(&was).filter(|b| b.0 != b.1).count()), (was.len(), 1));
                assert!(matches!(turn(&p, 4 - quarters, None), Ok(Turned::Here(..))));
                assert_eq!(std::fs::read(&p).unwrap(), was, "there and back again");
            }
        }
        assert_eq!(d.names(), ["a.jpg"]);
    }

    #[test]
    fn a_jpeg_that_does_not_say_how_it_is_held_learns_it() {
        let d = Dir::new("untold");
        let plain = jpeg(None, 50, 34);
        // Taken by a camera that says who made it, but not how it was held.
        let made = file(&GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR, (50, 34), &[&colours(50, 34)], &[(w!("System.Photo.CameraManufacturer"), PROPVARIANT::from("Nikon")), (w!("System.Photo.ISOSpeed"), number(400))]);
        for was in [plain, made] {
            let was = [was, b"what a phone hides behind the picture".to_vec()].concat();
            let p = d.file("a.jpg", &was);
            let before = seen(&p);
            for k in 1..=4 {
                assert!(matches!(turn(&p, 1, None), Ok(Turned::Here(..))));
                assert_eq!(seen(&p), by_hand(&before, k));
            }
            // From the first table on nothing of the picture has changed.
            let now = std::fs::read(&p).unwrap();
            let picture = |f: &[u8]| f[f.windows(2).position(|w| w == [0xFF, 0xDB]).unwrap()..].to_vec();
            assert!(picture(&now) == picture(&was) && now.len() > was.len());
        }
        let says = said(&d.0.join("a.jpg"), &[w!("System.Photo.CameraManufacturer"), w!("System.Photo.ISOSpeed")]);
        assert_eq!(says, ["Nikon", "400"]);
        assert_eq!(d.names(), ["a.jpg"]);
    }

    /// The value of each name as text; empty: the file does not say.
    pub fn said(p: &Path, names: &[PCWSTR]) -> Vec<String> {
        com();
        unsafe {
            let bytes = std::fs::read(p).unwrap();
            let (_, frame) = first_frame(&factory().unwrap(), &bytes).unwrap();
            let r = frame.GetMetadataQueryReader().unwrap();
            names.iter().map(|n| {
                let mut v = PROPVARIANT::default();
                if r.GetMetadataByName(*n, &mut v).is_err() {
                    return String::new();
                }
                let several = v.Anonymous.Anonymous.vt.0 & VT_VECTOR.0 != 0;
                if several { (0..PropVariantGetElementCount(&v)).map(|k| format!("{} ", PropVariantGetUInt32Elem(&v, k).unwrap())).collect() } else { v.to_string() }
            }).collect()
        }
    }

    #[test]
    fn a_png_of_every_kind_is_turned_in_its_file() {
        com();
        let d = Dir::new("png");
        for (colour, depth, bits) in png::tests::KINDS {
            let s = png::Size { w: 37, h: 23, bits };
            let mut before = [png::tests::block(b"tEXt", b"Title\0A"), png::tests::block(b"pHYs", &[0, 0, 0, 9, 0, 0, 0, 8, 1])].concat();
            if colour == 3 {
                let palette: Vec<u8> = (0..3 << depth).map(|v: u32| (v * 5) as u8).collect();
                before = [png::tests::block(b"PLTE", &palette), png::tests::block(b"tRNS", &[0, 90]), before].concat();
            }
            let was = png::tests::file(s, depth, colour, &png::tests::pixels(s), &before, &png::tests::block(b"eXIf", b"MM\0*"));
            for quarters in 1..=3 {
                let p = d.file("a.png", &was);
                let before = seen(&p);
                assert!(matches!(turn(&p, quarters, None), Ok(Turned::Here(..))), "colour {colour}, depth {depth}");
                assert_eq!(seen(&p), by_hand(&before, quarters), "colour {colour}, depth {depth}, {quarters} quarters");
                assert!(matches!(turn(&p, 4 - quarters, None), Ok(Turned::Here(..))));
                assert_eq!(seen(&p), before);
                let kept = |f: &[u8]| png::tests::blocks(f).into_iter().filter(|b| b.0 != "IDAT").collect::<Vec<_>>();
                assert_eq!(kept(&std::fs::read(&p).unwrap()), kept(&was));
            }
        }
        assert_eq!(d.names(), ["a.png"]);
    }

    /// The proof before the swap sees each kind of difference.
    #[test]
    fn a_picture_that_is_not_the_same_is_not_taken_for_it() {
        com();
        let s = png::Size { w: 9, h: 9, bits: 8 };
        let px = png::tests::pixels(s);
        let palette = |v: u8| png::tests::block(b"PLTE", &(0..=255).flat_map(|k: u8| [k, k ^ v, 7]).collect::<Vec<_>>());
        let old = png::tests::file(s, 8, 3, &px, &palette(0), &[]);
        let (size, turned) = png::turn_pixels(s, &px, 1).unwrap();
        let new = |px: &[u8], v, colour| png::tests::file(size, 8, colour, px, &if colour == 3 { palette(v) } else { Vec::new() }, &[]);
        assert_eq!(same_picture(&old, &new(&turned, 0, 3), 1), Ok(true));
        assert_eq!(same_picture(&old, &new(&turned, 0, 3), 3), Ok(false));
        assert_eq!(same_picture(&old, &new(&turned, 1, 3), 1), Ok(false));
        assert_eq!(same_picture(&old, &new(&turned, 0, 0), 1), Ok(false));
        for at in 0..turned.len() {
            let mut other = turned.clone();
            other[at] ^= 1;
            assert_eq!(same_picture(&old, &new(&other, 0, 3), 1), Ok(false), "pixel {at}");
        }
        assert_eq!(same_picture(&old, b"\x89PNG no more", 1), Err(No::Unread));
    }

    #[test]
    fn a_file_with_more_names_is_not_replaced() {
        com();
        let d = Dir::new("linked");
        let s = png::Size { w: 9, h: 5, bits: 8 };
        for (name, was) in [("a.jpg", jpeg(None, 20, 10)), ("a.png", png::tests::file(s, 8, 0, &png::tests::pixels(s), &[], &[]))] {
            let p = d.file(name, &was);
            std::fs::hard_link(&p, d.0.join("b")).unwrap();
            let Ok(Turned::Linked(new)) = turn(&p, 1, None) else { panic!("{name}") };
            assert!(std::fs::read(&p).unwrap() == was && std::fs::read(d.0.join("b")).unwrap() == was);
            assert_eq!(seen(&d.file("c", &new.bytes)), by_hand(&seen(&p), 1));
            std::fs::remove_file(d.0.join("b")).unwrap();
        }
        // One byte changes for all the names.
        let p = d.file("a.jpg", &jpeg(Some(1), 20, 10));
        std::fs::hard_link(&p, d.0.join("b")).unwrap();
        assert!(matches!(turn(&p, 1, None), Ok(Turned::Here(..))));
        assert_eq!(seen(&p), seen(&d.0.join("b")));
    }

    #[test]
    fn a_file_that_must_not_change_does_not() {
        com();
        let d = Dir::new("refused");
        let s = png::Size { w: 9, h: 5, bits: 8 };
        let files = [("a.jpg", jpeg(Some(1), 20, 10)), ("b.jpg", jpeg(None, 20, 10)), ("c.png", png::tests::file(s, 8, 0, &png::tests::pixels(s), &[], &[]))];
        for (name, was) in &files {
            let p = d.file(name, was);
            let set = |on: bool| {
                let mut m = std::fs::metadata(&p).unwrap().permissions();
                m.set_readonly(on);
                std::fs::set_permissions(&p, m).unwrap();
            };
            set(true);
            assert_eq!(turn(&p, 1, None).err(), Some(No::ReadOnly), "{name}");
            set(false);
            for share in [1, 3] {
                // Another program shows it, or writes to it.
                let other = std::os::windows::fs::OpenOptionsExt::share_mode(std::fs::OpenOptions::new().read(true).write(share == 3), share).open(&p).unwrap();
                assert_eq!(turn(&p, 1, None).err(), Some(No::Disk(HRESULT::from_win32(32))), "{name}");
                drop(other);
            }
            assert_eq!(&std::fs::read(&p).unwrap(), was);
        }
        assert_eq!(d.names(), ["a.jpg", "b.jpg", "c.png"]);
        assert_eq!(turn(&d.0.join("nowhere.jpg"), 1, None).err(), Some(No::Disk(HRESULT::from_win32(2))));
    }

    #[test]
    fn other_formats_get_a_turned_copy() {
        com();
        let d = Dir::new("others");
        let (w, h) = (24, 10);
        let grey: Vec<u8> = (0..w * h).map(|v| (v % 251) as u8).collect();
        let bgr = colours(w, h);
        for (c, layout, px) in [
            (&GUID_ContainerFormatBmp, GUID_WICPixelFormat24bppBGR, &bgr),
            (&GUID_ContainerFormatTiff, GUID_WICPixelFormat24bppBGR, &bgr),
            (&GUID_ContainerFormatGif, GUID_WICPixelFormat8bppIndexed, &grey),
        ] {
            let was = file(c, layout, (w, h), &[px], &[]);
            let p = d.file("a", &was);
            let Ok(Turned::Beside(new)) = turn(&p, 1, None) else { panic!("{c:?}") };
            assert_eq!((new.format, new.white, new.first), (Format::Png, false, false));
            assert_eq!(seen(&d.file("b", &new.bytes)), by_hand(&seen(&p), 1));
            assert_eq!(std::fs::read(&p).unwrap(), was);
        }
        // What an interlaced PNG or a JPEG with a broken block needs.
        let mut odd = jpeg(Some(6), w, h);
        let at = odd.windows(4).position(|w| w == [0x12, 1, 3, 0] || w == [1, 0x12, 0, 3]).unwrap();
        odd[at + 2..at + 4].rotate_left(1);
        odd[at + 2] ^= 7;
        let p = d.file("a.jpg", &odd);
        let Ok(Turned::Beside(new)) = turn(&p, 1, None) else { panic!() };
        assert_eq!(new.format, Format::Jpg);
        assert_eq!(std::fs::read(&p).unwrap(), odd);
    }

    /// 128 by 64 (AVIF: 64 by 32) pixels, red and green above blue and white, and a word that they are
    /// mirrored and lie on their side (HEIC) or lie on it (AVIF), as phones and cameras store them.
    const HELD: [(&str, [usize; 4], &str); 2] = [
        ("heic", [0, 2, 1, 3], "000000206674797068656963000000006d696631686569636d6961664d6948420000018d6d657461000000000000002168646c72000000000000000070696374000000000000000000000000000000000e7069746d0000000000010000003869696e6600000000000200000015696e66650200000000010000687663310000000015696e6665020000010002000045786966000000002c696c6f630000000044000002000100000001000001e1000000490002000000010000022a00000046000000d469707270000000b46970636f00000014697370650000000000000080000000400000007668766343010140000000b0000000000003f000fcfdf8f801000b03a00001001840010c01ffff014000000300b000000300000300032a0240a100010029420101014000000300b00000030000030003a010204172a4edcb937010d02040000019000003001902a2000100074401c071809b20000000107069786900000000030808080000000969726f740100000009696d6972000000001869706d61000000000000000100010501820384850000001a69726566000000000000000e636473630002000100010000002c66726565000000000000000000000000000000000000000000000000000000000000000000000000000000976d646174000000452801af0bc01aa63ff48efffe47f65eac873b0eb078b5dbd1de3ff063e47cd8b17f725951715b5f4a60f58f23b27f57eaff4d6670000adaffd4ff151ebc15265a97416004fc0000000049492a000800000003001a01050001000000320000001b010500010000003a0000002801030001000000020000000000000060000000010000006000000001000000"),
        ("avif", [2, 0, 3, 1], "00000020667479706176696600000000617669666d6966316d6961664d413142000000f56d657461000000000000002168646c72000000000000000070696374000000000000000000000000000000000e7069746d0000000000010000001e696c6f6300000000440000010001000000010000011d000000710000002869696e660000000000010000001a696e6665020000000001000061763031436f6c6f72000000007469707270000000546970636f0000001469737065000000000000004000000020000000107069786900000000030808080000000c6176314381000c0000000013636f6c726e636c780001000d0006800000000969726f74030000001869706d6100000000000000010001050102830485000000796d64617412000a0918153ffb4404341a10326213c78786650186187e10000008f1653de89eaee555bcbdcc1e9d71bb65d72ad0932eb4875f9f9a2bc845f9c46922f416a76194cf6e3636492e1ae4c6c7476947dc654f4455e0fbd98c36682dd0cc6c13e884dc546d8358c1ed52cee97811a223b4c0"),
    ];

    /// Windows turns these itself and says nothing of it, so fm must not turn them once more.
    #[test]
    fn a_picture_from_a_phone_is_turned_from_how_it_stands() {
        com();
        let d = Dir::new("phone");
        for (kind, stands, hex) in HELD {
            let was: Vec<u8> = (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..][..2], 16).unwrap()).collect();
            if first_frame(&factory().unwrap(), &was).is_err() {
                eprintln!("Windows here does not read {kind}: not tested");
                continue;
            }
            let p = d.file(&format!("a.{kind}"), &was);
            let quarters = |p: &Path| {
                let (w, h, px) = seen(p);
                let colours = [[0, 0, 220], [0, 200, 0], [220, 0, 0], [240, 240, 240]];
                let of = |x, y| (0..4).min_by_key(|&k: &usize| (0..3).map(|c| (px[((y * w + x) * 4) as usize + c] as i32 - colours[k][c]).pow(2)).sum::<i32>()).unwrap();
                (w < h, [of(w / 4, h / 4), of(w * 3 / 4, h / 4), of(w / 4, h * 3 / 4), of(w * 3 / 4, h * 3 / 4)])
            };
            assert_eq!(quarters(&p), (true, stands), "{kind}");
            let [a, b, c, e] = stands;
            let Ok(Turned::Beside(new)) = turn(&p, 1, None) else { panic!("{kind}") };
            assert_eq!((new.format, quarters(&d.file("b.jpg", &new.bytes))), (Format::Jpg, (false, [c, a, e, b])), "{kind}");
            let new = made_of(&p, &Job { format: Some(Format::Png), ..Default::default() }).unwrap();
            assert_eq!(quarters(&d.file("b.png", &new.bytes)), (true, stands), "{kind}");
            assert_eq!(std::fs::read(&p).unwrap(), was);
        }
    }

    #[test]
    fn several_pictures_in_a_file_cannot_be_turned_but_the_first_one_converts() {
        com();
        let d = Dir::new("several");
        let (w, h) = (24, 10);
        let (one, two) = (colours(w, h), vec![9; 3 * 24 * 10]);
        let (i1, i2) = (vec![5; 240], vec![6; 240]);
        let s = png::Size { w: 9, h: 5, bits: 8 };
        let files = [
            file(&GUID_ContainerFormatTiff, GUID_WICPixelFormat24bppBGR, (w, h), &[&one, &two], &[]),
            file(&GUID_ContainerFormatGif, GUID_WICPixelFormat8bppIndexed, (w, h), &[&i1, &i2], &[]),
            png::tests::file(s, 8, 0, &png::tests::pixels(s), &png::tests::block(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]), &[]),
        ];
        for was in files {
            let p = d.file("a", &was);
            assert_eq!(turn(&p, 1, None).err(), Some(No::Several));
            let new = made_of(&p, &Job { format: Some(Format::Png), ..Default::default() }).unwrap();
            assert!(new.first);
            assert_eq!(seen(&d.file("b", &new.bytes)), seen(&p));
            assert_eq!(std::fs::read(&p).unwrap(), was);
        }
    }

    /// The raw pixels of a file in this layout.
    fn raw(bytes: &[u8], layout: GUID, one: usize) -> Vec<u8> {
        let wic = factory().unwrap();
        let (_, frame) = first_frame(&wic, bytes).unwrap();
        pixels(&converted(&wic, &frame.cast().unwrap(), &layout).unwrap(), one).unwrap()
    }

    #[test]
    fn what_one_could_see_through_is_white_in_a_jpeg_and_stays_in_a_png() {
        com();
        let d = Dir::new("alpha");
        // Every alpha with one and the same colour under it.
        let px: Vec<u8> = (0..16 * 16).flat_map(|v| [200, 100, 50, v as u8]).collect();
        let p = d.file("a.tif", &file(&GUID_ContainerFormatTiff, GUID_WICPixelFormat32bppBGRA, (16, 16), &[&px], &[]));
        let png = made_of(&p, &Job::default()).unwrap();
        assert_eq!((png.format, png.white), (Format::Png, false));
        assert_eq!(raw(&png.bytes, GUID_WICPixelFormat32bppBGRA, 4), px, "not rounded on the way");
        // Large flat parts, which a JPEG keeps.
        let px: Vec<u8> = (0..64 * 32).flat_map(|v| if v % 64 < 32 { [200, 100, 50, 0] } else { [200, 100, 50, 128] }).collect();
        let p = d.file("a.tif", &file(&GUID_ContainerFormatTiff, GUID_WICPixelFormat32bppBGRA, (64, 32), &[&px], &[]));
        let jpg = made_of(&p, &Job { format: Some(Format::Jpg), ..Default::default() }).unwrap();
        assert_eq!((jpg.format, jpg.white), (Format::Jpg, true));
        let got = raw(&jpg.bytes, GUID_WICPixelFormat24bppBGR, 3);
        for (x, want) in [(8, [255, 255, 255]), (56, [227, 177, 152])] {
            let at = (16 * 64 + x) * 3;
            assert!(got[at..at + 3].iter().zip(want).all(|(a, b)| a.abs_diff(b) < 4), "{:?}", &got[at..at + 3]);
        }
        // A channel for it that nothing uses is no reason for a note.
        let full: Vec<u8> = px.chunks(4).flat_map(|p| [p[0], p[1], p[2], 255]).collect();
        let p = d.file("a.tif", &file(&GUID_ContainerFormatTiff, GUID_WICPixelFormat32bppBGRA, (64, 32), &[&full], &[]));
        assert!(!made_of(&p, &Job { format: Some(Format::Jpg), ..Default::default() }).unwrap().white);
        // Made smaller, the colour hidden under the clear part does not show at the edge.
        let px: Vec<u8> = (0..64 * 32).flat_map(|v| if v % 64 < 31 { [0, 0, 255, 0] } else { [255, 0, 0, 255] }).collect();
        let p = d.file("a.tif", &file(&GUID_ContainerFormatTiff, GUID_WICPixelFormat32bppBGRA, (64, 32), &[&px], &[]));
        let small = made_of(&p, &Job { side: Some(20), ..Default::default() }).unwrap();
        assert!(raw(&small.bytes, GUID_WICPixelFormat32bppPBGRA, 4).chunks(4).all(|p| p[2] < 8 && p[0].abs_diff(p[3]) < 8));
    }

    /// A megabyte of a file that says it holds billions of pixels is refused by its first bytes: nothing
    /// else is there.
    #[test]
    fn a_picture_that_is_too_large_is_never_unpacked() {
        com();
        let d = Dir::new("bomb");
        let head = |w: u32, h: u32| [b"\x89PNG\r\n\x1a\n", &png::tests::block(b"IHDR", &[&w.to_be_bytes()[..], &h.to_be_bytes(), &[1, 0, 0, 0, 0]].concat())[..]].concat();
        assert_eq!(turn(&d.file("a.png", &head(92_000, 92_000)), 1, None).err(), Some(No::Large));
        assert_eq!(turn(&d.file("a.png", &head(20_000, 20_000)), 1, None).err(), Some(No::Unread));
    }

    /// Where the memory runs out, wherever that is, the picture stays as it is and fm goes on. (The
    /// limit is for a whole process, so this test starts itself once more.)
    #[test]
    fn little_memory_ends_nothing() {
        use windows::Win32::System::{JobObjects::*, ProcessStatus::*, Threading::GetCurrentProcess};
        const FILE: &str = "FM_TEST_LITTLE_MEMORY";
        let Some(p) = std::env::var_os(FILE).map(PathBuf::from) else {
            let d = Dir::new("little-memory");
            let s = png::Size { w: 600, h: 350, bits: 64 };
            let p = d.file("a.png", &png::tests::file(s, 16, 6, &png::tests::pixels(s), &[], &[]));
            let out = crate::helper::quiet(&std::env::current_exe().unwrap().to_string_lossy()).args(["--exact", "picture::tests::little_memory_ends_nothing", "--nocapture"]).env(FILE, &p).output().unwrap();
            print!("{}", String::from_utf8_lossy(&out.stdout));
            assert!(out.status.success(), "{:?} {}", out.status, String::from_utf8_lossy(&out.stderr));
            return;
        };
        com();
        let was = std::fs::read(&p).unwrap();
        let (mut large, mut made) = (0, 0);
        unsafe {
            let job = CreateJobObjectW(None, None).unwrap();
            AssignProcessToJobObject(job, GetCurrentProcess()).unwrap();
            let limit = |bytes: usize| {
                let mut l = JOBOBJECT_EXTENDED_LIMIT_INFORMATION { ProcessMemoryLimit: bytes, ..Default::default() };
                l.BasicLimitInformation.LimitFlags = if bytes > 0 { JOB_OBJECT_LIMIT_PROCESS_MEMORY } else { JOB_OBJECT_LIMIT(0) };
                SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const l).cast(), size_of_val(&l) as u32).unwrap();
            };
            // Everything that is loaded only once is there.
            turn(&p, 1, None).unwrap();
            for mb in (1..16).step_by(2) {
                std::fs::write(&p, &was).unwrap();
                let mut now = PROCESS_MEMORY_COUNTERS::default();
                GetProcessMemoryInfo(GetCurrentProcess(), &mut now, size_of_val(&now) as u32).unwrap();
                limit(now.PagefileUsage + (mb << 20));
                let r = turn(&p, 1, None);
                limit(0);
                match r {
                    Ok(_) => made += 1,
                    Err(e) => {
                        assert_eq!((e, std::fs::read(&p).unwrap() == was), (No::Large, true), "{mb} MB");
                        large += 1;
                    }
                }
            }
        }
        println!("{large} times too little, {made} times enough");
        assert!(large > 0 && made > 0);
    }

    #[test]
    fn huge_pictures_wait_for_each_other() {
        // 60 megapixels in three bytes each and 20 in eight, but not 50 of those.
        assert!(alone(60_000_000 * 3).is_none() && alone(20_000_000 * 8).is_none());
        let one = alone(50_000_000 * 8);
        assert!(one.is_some() && BIG.try_lock().is_err());
        drop(one);
        assert!(BIG.try_lock().is_ok());
    }

    #[test]
    fn a_smaller_picture_has_the_side_asked_for() {
        com();
        let d = Dir::new("smaller");
        let at = |side| Job { side: Some(side), ..Default::default() };
        for (n, w, h) in [(1, 25, 12), (6, 12, 25), (8, 12, 25)] {
            let p = d.file("a.jpg", &jpeg(Some(n), 100, 50));
            let new = made_of(&p, &at(25)).unwrap();
            assert_eq!(new.format, Format::Jpg);
            let q = d.file("b.jpg", &new.bytes);
            let s = seen(&q);
            assert_eq!((s.0, s.1.abs_diff(h) < 2 && s.0.abs_diff(w) < 2), (w.max(s.0.min(w + 1)), true));
            assert_eq!(size(&q), Some((s.0, s.1)));
            assert_eq!(said(&q, &[ORIENTATION])[0], "", "it stands upright by itself");
        }
        let p = d.file("a.jpg", &jpeg(None, 100, 50));
        assert_eq!(made_of(&p, &at(100)).err(), Some(No::Small));
        assert_eq!(made_of(&p, &at(5000)).err(), Some(No::Small));
        let thin = d.file("a.bmp", &file(&GUID_ContainerFormatBmp, GUID_WICPixelFormat24bppBGR, (1000, 2), &[&colours(1000, 2)], &[]));
        assert_eq!(size(&d.file("b.png", &made_of(&thin, &at(16)).unwrap().bytes)), Some((16, 1)));
    }

    #[test]
    fn a_part_is_cut_from_what_stands_upright() {
        com();
        let d = Dir::new("part");
        let p = d.file("a.jpg", &jpeg(Some(6), 100, 50));
        let all = seen(&p);
        let new = made_of(&p, &Job { crop: Some(WICRect { X: 10, Y: 20, Width: 30, Height: 40 }), format: Some(Format::Png), ..Default::default() }).unwrap();
        let got = seen(&d.file("b.png", &new.bytes));
        assert_eq!((got.0, got.1), (30, 40));
        assert_eq!(got.2[..120], all.2[(20 * 50 + 10) * 4..][..120]);
        assert!(made_of(&p, &Job { crop: Some(WICRect { X: 30, Y: 0, Width: 30, Height: 40 }), ..Default::default() }).is_err());
    }

    #[test]
    fn sixteen_bits_stay_sixteen_in_a_png() {
        com();
        let d = Dir::new("deep");
        let px: Vec<u8> = (0..20 * 10 * 3u16).flat_map(|v| (v * 109).to_le_bytes()).collect();
        let was = file(&GUID_ContainerFormatTiff, GUID_WICPixelFormat48bppRGB, (20, 10), &[&px], &[]);
        let p = d.file("a.tif", &was);
        let new = made_of(&p, &Job { format: Some(Format::Png), ..Default::default() }).unwrap();
        assert_eq!(new.bytes[24..26], [16, 2]);
        assert_eq!(raw(&new.bytes, GUID_WICPixelFormat48bppRGB, 6), px);
        let small = made_of(&p, &Job { side: Some(16), ..Default::default() }).unwrap();
        assert_eq!(small.bytes[24..26], [16, 2]);
        assert_eq!(made_of(&p, &Job { format: Some(Format::Jpg), ..Default::default() }).unwrap().format, Format::Jpg);
    }

    #[test]
    fn a_new_file_keeps_when_where_and_by_whom() {
        com();
        let d = Dir::new("says");
        let text = |s: &str| PROPVARIANT::from(s);
        let mut when = PROPVARIANT::default();
        unsafe {
            (*when.Anonymous.Anonymous).vt = VT_FILETIME;
            (*when.Anonymous.Anonymous).Anonymous.filetime = windows::Win32::Foundation::FILETIME { dwLowDateTime: 0xE16A_8000, dwHighDateTime: 0x01DA_9F00 };
        }
        // 50 degrees, 6 minutes, 7.5 seconds; each is a number and what it is divided by.
        let place = unsafe { windows::Win32::System::Com::StructuredStorage::InitPropVariantFromUInt64Vector(Some(&[1 << 32 | 50, 1 << 32 | 6, 10 << 32 | 75])).unwrap() };
        let says = [
            (w!("System.Photo.DateTaken"), when),
            (w!("System.Photo.CameraManufacturer"), text("Nikon")),
            (w!("System.Photo.CameraModel"), text("Z 6")),
            (w!("System.Photo.ISOSpeed"), number(400)),
            (w!("System.Title"), text("Moře")),
            (w!("System.Copyright"), text("Jana")),
            (w!("System.GPS.LatitudeRef"), text("N")),
            (w!("System.GPS.AltitudeRef"), PROPVARIANT::from(1u8)),
            (w!("/app1/ifd/gps/{ushort=2}"), place),
            (w!("/app1/ifd/gps/{ushort=6}"), PROPVARIANT::from(10u64 << 32 | 2345)),
            (w!("/app1/ifd/exif/{ushort=33434}"), PROPVARIANT::from(200u64 << 32 | 1)),
            (w!("/app1/ifd/exif/{ushort=33437}"), PROPVARIANT::from(10u64 << 32 | 28)),
            (w!("/app1/ifd/exif/{ushort=37386}"), PROPVARIANT::from(10u64 << 32 | 505)),
            (ORIENTATION, number(6)),
        ];
        let names: Vec<PCWSTR> = says[..8].iter().map(|s| s.0).chain([w!("System.GPS.LatitudeNumerator"), w!("System.GPS.LatitudeDenominator"), w!("System.GPS.Altitude"), w!("System.Photo.ExposureTime"), w!("System.Photo.FNumber"), w!("System.Photo.FocalLength")]).collect();
        let p = d.file("a.jpg", &file(&GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR, (100, 50), &[&colours(100, 50)], &says));
        let was = said(&p, &names);
        assert!(was.iter().all(|s| !s.is_empty()), "{was:?}");
        let to = |format| made_of(&p, &Job { side: Some(20), format: Some(format), ..Default::default() }).unwrap().bytes;
        let jpg = d.file("b.jpg", &to(Format::Jpg));
        assert_eq!(said(&jpg, &names), was);
        assert_eq!(said(&jpg, &[ORIENTATION])[0], "");
        // Of a crop too, and nothing that would show what was cut away.
        let whole = b"\xFF\xD8\xFFthe whole picture, small";
        let mut with = std::fs::read(&p).unwrap();
        with.splice(2..2, [&[0xFF, 0xE3, 0, whole.len() as u8 + 2][..], whole].concat());
        std::fs::write(&p, &with).unwrap();
        let crop = made_of(&p, &Job { crop: Some(WICRect { X: 5, Y: 5, Width: 40, Height: 40 }), ..Default::default() }).unwrap();
        assert!(crop.format == Format::Jpg && !crop.bytes.windows(whole.len()).any(|w| w == whole));
        assert_eq!(said(&d.file("c.jpg", &crop.bytes), &names), was);
        // It has no place for where that was.
        let png = said(&d.file("b.png", &to(Format::Png)), &names);
        assert_eq!((&png[1..6], &png[11..]), (&was[1..6], &was[11..]));
    }

    #[test]
    fn colours_come_with_their_profile_or_are_worked_out() {
        com();
        let d = Dir::new("profile");
        unsafe {
            let wic = factory().unwrap();
            let c = wic.CreateColorContext().unwrap();
            c.InitializeFromExifColorSpace(1).unwrap();
            // Ink: no profile of it may end up in a file with colours for a screen.
            let px: Vec<u8> = (0..64 * 32).flat_map(|v| if v % 64 < 32 { [0, 255, 255, 0] } else { [0, 0, 0, 0] }).collect();
            let was = file(&GUID_ContainerFormatJpeg, GUID_WICPixelFormat32bppCMYK, (64, 32), &[&px], &[]);
            let new = made_of(&d.file("a.jpg", &was), &Job { format: Some(Format::Png), ..Default::default() }).unwrap();
            let got = raw(&new.bytes, GUID_WICPixelFormat24bppBGR, 3);
            let at = |x: usize| <[u8; 3]>::try_from(&got[(16 * 64 + x) * 3..][..3]).unwrap();
            assert!(at(8)[2] > 180 && at(8)[1] < 80 && at(8)[0] < 80, "red: {:?}", at(8));
            assert!(at(56).iter().all(|v| *v > 240), "white: {:?}", at(56));
        }
        let icc = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\spool\drivers\color\sRGB Color Space Profile.icm");
        let icc = std::fs::read(icc).unwrap();
        let zipped = miniz_oxide::deflate::compress_to_vec_zlib(&icc, 6);
        let s = png::Size { w: 40, h: 20, bits: 24 };
        let profile = |space: &[u8; 4]| {
            let mut icc = icc.clone();
            icc[16..20].copy_from_slice(space);
            png::tests::block(b"iCCP", &[b"p\0\0", &miniz_oxide::deflate::compress_to_vec_zlib(&icc, 6)[..]].concat())
        };
        assert!(!zipped.is_empty());
        let p = d.file("a.png", &png::tests::file(s, 8, 2, &png::tests::pixels(s), &profile(b"RGB "), &[]));
        for format in [Format::Jpg, Format::Png] {
            let new = made_of(&p, &Job { side: Some(20), format: Some(format), ..Default::default() }).unwrap();
            let wic = factory().unwrap();
            let (_, frame) = first_frame(&wic, &new.bytes).unwrap();
            let c = unsafe { wic.CreateColorContext().unwrap() };
            let mut n = 0;
            unsafe { frame.GetColorContexts(&mut [Some(c.clone())], &mut n).unwrap() };
            let mut b = vec![0; icc.len()];
            unsafe { c.GetProfileBytes(&mut b, &mut n).unwrap() };
            assert!(b == icc, "{format:?}");
        }
    }

    /// A profile for greys that says nothing special but that their light is even.
    fn grey_profile() -> Vec<u8> {
        let tags: [(&[u8; 4], Vec<u8>); 4] = [
            (b"desc", [&b"desc\0\0\0\0\0\0\0\x05grey\0"[..], &[0; 78]].concat()),
            (b"cprt", b"text\0\0\0\0none\0".to_vec()),
            (b"wtpt", b"XYZ \0\0\0\0\0\0\xF6\xD6\0\x01\0\0\0\0\xD3\x2D".to_vec()),
            (b"kTRC", b"curv\0\0\0\0\0\0\0\x01\x01\0".to_vec()),
        ];
        let (mut table, mut data) = (4u32.to_be_bytes().to_vec(), Vec::new());
        for (name, mut b) in tags {
            let at = 128 + 4 + 4 * 12 + data.len() as u32;
            table.extend([&name[..], &at.to_be_bytes(), &(b.len() as u32).to_be_bytes()].concat());
            b.resize(b.len().next_multiple_of(4), 0);
            data.extend(b);
        }
        let mut head = [0; 128];
        head[..4].copy_from_slice(&((128 + table.len() + data.len()) as u32).to_be_bytes());
        head[8..24].copy_from_slice(b"\x02\x40\0\0mntrGRAYXYZ ");
        head[24..36].copy_from_slice(&[7, 208, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0]);
        head[36..44].copy_from_slice(b"acspMSFT");
        head[68..80].copy_from_slice(b"\0\0\xF6\xD6\0\x01\0\0\0\0\xD3\x2D");
        [&head[..], &table, &data].concat()
    }

    /// Greys and pictures with a palette have one number in a pixel, and Windows reads greys that can be
    /// seen through as colours. None of them loses the tones, the bits or what can be seen through.
    #[test]
    fn greys_and_palettes_keep_what_they_are() {
        com();
        let d = Dir::new("greys");
        let icc = |icc: &[u8]| png::tests::block(b"iCCP", &[b"p\0\0", &miniz_oxide::deflate::compress_to_vec_zlib(icc, 6)[..]].concat());
        let grey = icc(&grey_profile());
        let rgb = icc(&std::fs::read(PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\spool\drivers\color\sRGB Color Space Profile.icm")).unwrap());
        let palette = [&rgb[..], &png::tests::block(b"PLTE", &[0, 0, 0, 10, 128, 200]), &png::tests::block(b"tRNS", &[0, 128])].concat();
        let has_profile = |b: &[u8]| b.windows(4).any(|w| w == b"iCCP");
        // Half the light is 188 on a screen.
        let near = |px: &[u8], want: [u8; 4]| px.chunks_exact(4).all(|p| p.iter().zip(want).all(|(a, b)| a.abs_diff(b) < 2));
        for (what, bits, depth, colour, one, extra, want, profile) in [
            ("grey", 8, 8, 0, &[128][..], &grey, [188, 188, 188, 255], false),
            ("four greys", 2, 2, 0, &[0b01010101], &grey, [156, 156, 156, 255], false),
            ("clear grey", 16, 8, 4, &[128, 100], &grey, [188, 188, 188, 100], false),
            ("deep clear grey", 32, 16, 4, &[128, 128, 100, 100], &grey, [188, 188, 188, 100], false),
            ("palette", 8, 8, 3, &[1], &palette, [200, 128, 10, 128], true),
            ("colours that say they are greys", 24, 8, 2, &[10, 128, 200], &grey, [200, 128, 10, 255], false),
        ] {
            let s = png::Size { w: 16, h: 8, bits };
            let p = d.file("a.png", &png::tests::file(s, depth, colour, &one.repeat(s.bytes() / one.len()), extra, &[]));
            for side in [None, Some(8)] {
                let new = made_of(&p, &Job { side, format: Some(Format::Png), ..Default::default() }).unwrap();
                let got = raw(&new.bytes, GUID_WICPixelFormat32bppBGRA, 4);
                assert!(near(&got, want) && has_profile(&new.bytes) == profile, "{what} {side:?}: {:?}, profile {}", &got[..4], has_profile(&new.bytes));
            }
        }
        // 1024 greys that differ in what the first eight bits do not say.
        let s = png::Size { w: 64, h: 16, bits: 16 };
        let px: Vec<u8> = (0..1024u16).flat_map(|v| (30_000 + 8 * v).to_be_bytes()).collect();
        let new = made_of(&d.file("a.png", &png::tests::file(s, 16, 0, &px, &grey, &[])), &Job { format: Some(Format::Png), ..Default::default() }).unwrap();
        let greens: std::collections::BTreeSet<[u8; 2]> = raw(&new.bytes, GUID_WICPixelFormat48bppRGB, 6).chunks_exact(6).map(|p| [p[2], p[3]]).collect();
        assert!(greens.len() > 1000, "{} greys are left", greens.len());
    }

    #[test]
    fn broken_files_make_no_picture_and_no_harm() {
        com();
        let d = Dir::new("broken");
        for b in [&b""[..], b"\xFF\xD8", b"\x89PNG\r\n\x1a\n", b"no picture at all", b"GIF89a", b"RIFF\0\0\0\0WEBPVP8 "] {
            let p = d.file("a.jpg", b);
            assert_eq!(turn(&p, 1, None).err(), Some(No::Unread), "{b:?}");
            assert_eq!(made_of(&p, &Job::default()).err(), Some(No::Unread));
            assert_eq!((size(&p), std::fs::read(&p).unwrap()), (None, b.to_vec()));
        }
    }
}
