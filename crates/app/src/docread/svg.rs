//! SVG drawings, by Direct2D: it draws what icons, logos and most diagrams are made of, but no text, no
//! style sheets and no filters, and without a word. So only a file that has nothing else is drawn; of
//! any other the preview shows the source. It runs in the process of host.rs, and follows no address.
use super::PART;
use crate::helper::Borrowed;
use crate::xml::{Event, Xml};
use windows::Win32::Graphics::{Direct2D::Common::*, Direct2D::*, Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM, Imaging::*};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{Interface, w};
use windows_numerics::Matrix3x2;

/// As many as go into one answer (`wire::MOST`).
const PIXELS: f32 = 4_000_000.0;
const DRAWN: &[&str] = &[
    "svg", "g", "defs", "use", "path", "rect", "circle", "ellipse", "line", "polyline", "polygon", "linearGradient", "radialGradient", "stop", "clipPath", "image", "title", "desc", "metadata",
];

/// The size, in the units of the file. None: Direct2D would leave something out.
fn size(text: &str) -> Option<(f32, f32)> {
    // Only the older name of the attribute is known to it, and not this way to name a colour.
    if text.match_indices("href=").any(|(i, _)| !text[..i].ends_with("xlink:")) || text.contains("hsl(") {
        return None;
    }
    let mut size = None;
    let mut x = Xml::new(text, &|| true);
    while let Some(e) = x.next() {
        let Event::Open(name) = e else { continue };
        // What the programs that draw keep for themselves has a prefix.
        if !matches!(x.prefix, "" | "svg") || name == "metadata" {
            x.skip();
            continue;
        }
        if !DRAWN.contains(&name) || x.attr("href").is_some_and(|h| !h.starts_with('#') && !h.starts_with("data:")) {
            return None;
        }
        if size.is_none() {
            let of = |side: &str| x.attr(side)?.trim_end_matches("px").parse().ok();
            size = Some(match x.attr("viewBox") {
                Some(v) => match v.split([' ', ',']).filter_map(|n| n.parse().ok()).collect::<Vec<f32>>()[..] {
                    [_, _, w, h] => (w, h),
                    _ => return None,
                },
                None => (of("width")?, of("height")?),
            });
        }
    }
    size.filter(|&(w, h)| w > 0.0 && h > 0.0 && (w / h).is_finite() && (0.01..100.0).contains(&(w / h)))
}

/// Width, height and the pixels, the longer side at most `max`. None: better the source.
pub fn draw(file: &Borrowed, max: u32) -> Option<Vec<u8>> {
    let mut b = vec![0; usize::try_from(file.size()).ok().filter(|&n| n <= PART)?];
    let n = file.read_at(0, &mut b).ok()?;
    b.truncate(n);
    let (w, h) = size(&String::from_utf8_lossy(&b))?;
    let k = (max as f32 / w.max(h)).min((PIXELS / w / h).sqrt());
    let (pw, ph) = (((w * k) as u32).max(1), ((h * k) as u32).max(1));
    let mut out = [pw.to_le_bytes(), ph.to_le_bytes()].concat();
    out.resize(8 + (pw * ph * 4) as usize, 0);
    pixels(&b, (w, h), k, (pw, ph), &mut out[8..]).ok()?;
    ground(&mut out[8..]).then_some(out)
}

fn pixels(svg: &[u8], (w, h): (f32, f32), k: f32, (pw, ph): (u32, u32), out: &mut [u8]) -> windows::core::Result<()> {
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let d2d: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let bmp = wic.CreateBitmap(pw, ph, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
        let format = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
        let dc: ID2D1DeviceContext5 = d2d.CreateWicBitmapRenderTarget(&bmp, &D2D1_RENDER_TARGET_PROPERTIES { pixelFormat: format, dpiX: 96.0, dpiY: 96.0, ..Default::default() })?.cast()?;
        let stream = SHCreateMemStream(Some(svg)).ok_or_else(windows::core::Error::from_thread)?;
        let doc = dc.CreateSvgDocument(&stream, D2D_SIZE_F { width: w, height: h })?;
        let root = doc.GetRoot()?;
        // All of it, however large it wants to be on a page.
        if root.IsAttributeSpecified(w!("viewBox"), None).as_bool() {
            for side in [w!("width"), w!("height")] {
                if root.IsAttributeSpecified(side, None).as_bool() {
                    root.RemoveAttribute(side)?;
                }
            }
        }
        dc.BeginDraw();
        dc.SetTransform(&Matrix3x2::scale(k, k));
        dc.DrawSvgDocument(&doc);
        dc.EndDraw(None, None)?;
        bmp.CopyPixels(std::ptr::null(), pw * 4, out)
    }
}

/// Black icons and white ones, in a light window and in a dark one: what is seen through is paper, or
/// dark under a light drawing. False: there is nothing to be seen.
fn ground(px: &mut [u8]) -> bool {
    let (mut light, mut all) = (0u64, 0u64);
    for p in px.chunks_exact(4) {
        light += p[0] as u64 + 6 * p[1] as u64 + 3 * p[2] as u64;
        all += 10 * p[3] as u64;
    }
    let ground = if light * 4 > all * 3 { 0x20 } else { 0xFF };
    for p in px.chunks_exact_mut(4) {
        let through = (ground * (255 - p[3] as u32) / 255) as u8;
        p.iter_mut().for_each(|c| *c = c.saturating_add(through));
        p[3] = 255;
    }
    all > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_direct2d_draws_whole_is_drawn() {
        let of = |attrs: &str, inner: &str| size(&format!("<?xml version=\"1.0\"?><!DOCTYPE svg><svg {attrs}>{inner}</svg>"));
        let b = "viewBox='0 0,24 12'";
        for inner in ["<path d='M0 0h9'/>", "<g><use xlink:href='#a'/></g>", "<image xlink:href='data:image/png;base64,AA'/>", "<metadata><style/></metadata><inkscape:style/>", "<title>a</title>"] {
            assert_eq!(of(b, inner), Some((24.0, 12.0)), "{inner}");
        }
        for inner in ["<text>a</text>", "<style>.a{}</style>", "<g><mask/></g>", "<symbol/>", "<use href='#a'/>", "<image xlink:href='file:///C:/a.png'/>", r"<image xlink:href='\\server\a.png'/>", "<rect fill='hsl(1,2%,3%)'/>"] {
            assert_eq!(of(b, inner), None, "{inner}");
        }
        assert_eq!([of("width='20px' height='30'", ""), of("width='100%' height='30'", ""), of("", ""), of("viewBox='0 0 0 9'", ""), of("viewBox='0 0 1e9 1'", "")], [Some((20.0, 30.0)), None, None, None, None]);
        assert_eq!(size("<html></html>"), None);
    }

    #[test]
    fn a_light_drawing_stands_on_dark() {
        let on = |p: [u8; 4]| {
            let mut px = [p, [0; 4]].concat();
            (ground(&mut px), px[..3].to_vec(), px[4..7].to_vec())
        };
        assert_eq!(on([0, 0, 0, 255]), (true, vec![0; 3], vec![255; 3]));
        assert_eq!(on([255; 4]), (true, vec![255; 3], vec![0x20; 3]));
        assert!(!on([0; 4]).0);
    }
}
