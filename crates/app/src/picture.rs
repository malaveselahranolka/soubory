//! What a picture file says about itself.
use windows::{Win32::Graphics::Imaging::*, Win32::System::Com::StructuredStorage::PROPVARIANT, core::w};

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use windows::Win32::Foundation::GENERIC_WRITE;
    use windows::Win32::System::Com::*;
    use windows::core::HSTRING;

    /// A JPEG of four coloured quarters with the EXIF orientation `n`.
    fn write(path: &Path, n: u16, w: u32, h: u32, quarters: [[u8; 3]; 4]) {
        unsafe {
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
            let out = wic.CreateStream().unwrap();
            out.InitializeFromFilename(&HSTRING::from(path.as_os_str()), GENERIC_WRITE.0).unwrap();
            let enc = wic.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null()).unwrap();
            enc.Initialize(&out, WICBitmapEncoderNoCache).unwrap();
            let mut frame = None;
            enc.CreateNewFrame(&mut frame, std::ptr::null_mut()).unwrap();
            let frame = frame.unwrap();
            frame.Initialize(None).unwrap();
            frame.SetSize(w, h).unwrap();
            let mut format = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut format).unwrap();
            let mut v = PROPVARIANT::default();
            (*v.Anonymous.Anonymous).vt = windows::Win32::System::Variant::VT_UI2;
            (*v.Anonymous.Anonymous).Anonymous.uiVal = n;
            frame.GetMetadataQueryWriter().unwrap().SetMetadataByName(w!("/app1/ifd/{ushort=274}"), &v).unwrap();
            let px: Vec<u8> = (0..h).flat_map(|y| (0..w).flat_map(move |x| quarters[(usize::from(y >= h / 2)) * 2 + usize::from(x >= w / 2)])).collect();
            frame.WritePixels(h, w * 3, &px).unwrap();
            frame.Commit().unwrap();
            enc.Commit().unwrap();
        }
    }

    #[test]
    fn a_picture_stands_upright_however_the_camera_was_held() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let d = std::env::temp_dir().join(format!("fm-orientation-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let q = [[0, 0, 220], [0, 200, 0], [220, 0, 0], [240, 240, 240]];
        // Which stored quarter (0 1 above 2 3) is to be seen at the top left, top right, bottom left
        // and bottom right, by the EXIF definition of where the first row and column belong.
        let upright = [[0, 1, 2, 3], [1, 0, 3, 2], [3, 2, 1, 0], [2, 3, 0, 1], [0, 2, 1, 3], [2, 0, 3, 1], [3, 1, 2, 0], [1, 3, 0, 2]];
        for (n, want) in (1..).zip(upright) {
            let f = d.join(format!("{n}.jpg"));
            write(&f, n, 64, 32, q);
            let (w, h, px) = crate::preview::decode_image(&f, 4096).unwrap();
            assert_eq!((w, h), if n < 5 { (64, 32) } else { (32, 64) }, "orientation {n}");
            let seen = [(w / 4, h / 4), (w * 3 / 4, h / 4), (w / 4, h * 3 / 4), (w * 3 / 4, h * 3 / 4)].map(|(x, y)| {
                let p = &px[((y * w + x) * 4) as usize..][..3];
                (0..4).min_by_key(|&k| (0..3).map(|c| (p[c] as i32 - q[k][c] as i32).pow(2)).sum::<i32>()).unwrap()
            });
            assert_eq!(seen, want, "orientation {n}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }
}
