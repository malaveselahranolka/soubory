use super::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::*;
use windows::core::GUID;

fn com() {
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
}

/// Format, width, height and pixels.
type Page<'a> = (GUID, u32, u32, &'a [u8]);
type More<'a> = &'a dyn Fn(&IWICImagingFactory, &IWICBitmapFrameEncode);

/// A file as Windows writes it. `more` adds what it says about itself.
fn file(kind: &GUID, pages: &[Page], more: More) -> Vec<u8> {
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
        let out = CreateStreamOnHGlobal(Default::default(), true).unwrap();
        let to = wic.CreateEncoder(kind, std::ptr::null()).unwrap();
        to.Initialize(&out, WICBitmapEncoderNoCache).unwrap();
        for (format, w, h, px) in pages {
            let mut page = None;
            to.CreateNewFrame(&mut page, std::ptr::null_mut()).unwrap();
            let page = page.unwrap();
            page.Initialize(None).unwrap();
            page.SetSize(*w, *h).unwrap();
            let mut got = *format;
            page.SetPixelFormat(&mut got).unwrap();
            assert_eq!(got, *format, "the encoder does not write this format");
            more(&wic, &page);
            page.WritePixels(*h, px.len() as u32 / h, px).unwrap();
            page.Commit().unwrap();
        }
        to.Commit().unwrap();
        let mut len = 0;
        out.Seek(0, STREAM_SEEK_END, Some(&mut len)).unwrap();
        let mut b = vec![0; len as usize];
        out.Seek(0, STREAM_SEEK_SET, None).unwrap();
        out.Read(b.as_mut_ptr().cast(), b.len() as u32, None).unwrap();
        b
    }
}

fn plain(_: &IWICImagingFactory, _: &IWICBitmapFrameEncode) {}

/// With these colours, each blue, green, red and how solid it is.
fn palette(colours: &'static [[u8; 4]]) -> impl Fn(&IWICImagingFactory, &IWICBitmapFrameEncode) {
    move |wic, page| unsafe {
        let p = wic.CreatePalette().unwrap();
        p.InitializeCustom(&colours.iter().map(|c| u32::from_le_bytes(*c)).collect::<Vec<_>>()).unwrap();
        page.SetPalette(&p).unwrap();
    }
}

/// Red, green, blue and light grey, as they lie in memory: the blue part first.
const QUARTERS: [[u8; 3]; 4] = [[0, 0, 220], [0, 200, 0], [220, 0, 0], [200, 200, 200]];

/// Pixels of which each quarter is one of these.
fn quarters<const N: usize>(w: u32, h: u32, of: [[u8; N]; 4]) -> Vec<u8> {
    (0..h).flat_map(|y| (0..w).flat_map(move |x| of[usize::from(y >= h / 2) * 2 + usize::from(x >= w / 2)])).collect()
}

/// Rows of one bit a pixel, black at the top left and the bottom right.
fn bits(w: u32, h: u32) -> Vec<u8> {
    (0..h).flat_map(|y| (0..w.div_ceil(8)).map(move |x| if (y >= h / 2) == (x >= w / 16) { 0 } else { 0xFF })).collect()
}

fn photo(w: u32, h: u32) -> Vec<u8> {
    file(&GUID_ContainerFormatJpeg, &[(GUID_WICPixelFormat24bppBGR, w, h, &quarters(w, h, QUARTERS))], &plain)
}

/// A document of one picture, the sizes of its pages and whether some of it stays out.
fn alone(b: &[u8]) -> Res<(Vec<u8>, Vec<f32>, bool)> {
    let mut doc = Doc::new(Vec::new(), 1)?;
    let sizes = doc.add_picture(b, 0, "a", GO)?;
    doc.finish()?;
    assert_eq!(sizes.len(), 2 * doc.pages);
    Ok((doc.to, sizes, doc.left.contains(&(0, "Frames"))))
}

fn holds(b: &[u8], part: &[u8]) -> bool {
    b.windows(part.len()).any(|w| w == part)
}

/// The colours in the middle of each quarter of a picture that is so many points large.
fn seen(s: &mut Shown, n: usize, w: f32, h: f32) -> [[u8; 3]; 4] {
    let (x, y) = (s.sizes[2 * n] * 0.375, s.sizes[2 * n + 1] * 0.375);
    [(-0.25, 0.25), (0.25, 0.25), (-0.25, -0.25), (0.25, -0.25)].map(|(a, b)| s.at(n, x + a * w, y + b * h))
}

fn near(a: [u8; 3], b: [u8; 3]) -> bool {
    a.iter().zip(b).all(|(a, b)| a.abs_diff(b) < 12)
}

/// A part of a JPEG that says something about it.
fn segment(kind: u8, b: &[u8]) -> Vec<u8> {
    [&[0xFF, kind][..], &(b.len() as u16 + 2).to_be_bytes(), b].concat()
}

/// What a camera notes down: its maker and how it was held.
fn exif(held: u8) -> Vec<u8> {
    let maker = [0x0F, 1, 2, 0, 6, 0, 0, 0, 38, 0, 0, 0];
    segment(0xE1, &[b"Exif\0\0II*\0\x08\0\0\0\x02\0", &maker[..], &[0x12, 1, 3, 0, 1, 0, 0, 0, held, 0, 0, 0], b"\0\0\0\0Fotak\0"].concat())
}

/// Behind the JFIF header that Windows writes, where the picture itself begins.
fn body(b: &[u8]) -> &[u8] {
    assert_eq!(b[..4], [0xFF, 0xD8, 0xFF, 0xE0]);
    &b[4 + u16::from_be_bytes([b[4], b[5]]) as usize..]
}

/// Held in each way there is, and with all that must not get out of the house.
#[test]
fn a_photo_goes_in_as_it_is_and_stands_upright() {
    com();
    let d = Dir::new("photo");
    let b = photo(160, 80);
    // Which stored quarter is to be seen at the top left, top right, bottom left and bottom right.
    let upright = [[0, 1, 2, 3], [1, 0, 3, 2], [3, 2, 1, 0], [2, 3, 0, 1], [0, 2, 1, 3], [2, 0, 3, 1], [3, 1, 2, 0], [1, 3, 0, 2]];
    for (held, want) in (1..).zip(upright) {
        let noted = [exif(held), segment(0xE2, b"MPF\0 druhy"), segment(0xED, b"Photoshop 3.0\08BIM"), segment(0xFE, b"poznamka"), segment(0xE0, b"JFXX\0nahled")].concat();
        let b2 = [b"\xFF\xD8", &noted[..], b"\xFF", body(&b), b"\xFF\xD8 druhy snimek \xFF\xD9"].concat();
        let (new, sizes, some) = alone(&b2).unwrap();
        assert!(!some && holds(&new, body(&b)), "{held}");
        for gone in ["Exif", "Fotak", "MPF", "8BIM", "poznamka", "nahled", "druhy snimek", "JFIF"] {
            assert!(!holds(&new, gone.as_bytes()), "{held} {gone}");
        }
        let mut s = Shown::open(&d.file("new.pdf", &new)).unwrap();
        assert!(s.sizes.iter().zip(&sizes).all(|(a, b)| (a - b).abs() < 0.5) && (sizes[0] > sizes[1]) == (held < 5), "{held} {sizes:?}");
        let colours = if held < 5 { seen(&mut s, 0, 160.0, 80.0) } else { seen(&mut s, 0, 80.0, 160.0) };
        assert!(colours.iter().zip(want).all(|(c, q)| near(*c, QUARTERS[q])), "{held} {colours:?}");
    }
}

/// The pixels of page `n` as they lie in the document, their number of colours and bits, with nothing lost.
fn pixels(new: &[u8], n: usize) -> (Vec<u8>, String, String) {
    let (mut p, pages) = inside(new);
    let image = p.at(pages[n].as_bytes(), "Resources.XObject.P");
    let o = p.0.load(reference(image.as_bytes()).unwrap()).unwrap();
    (p.0.unpack(&o).unwrap(), p.at(image.as_bytes(), "ColorSpace"), p.at(image.as_bytes(), "BitsPerComponent"))
}

fn hex(s: &str) -> Vec<u8> {
    meant(format!("<{s}>").as_bytes())
}

/// 64 x 32 pixels in our four colours; the second one can be seen through on the left, the third one moves.
const WEBP: [&str; 3] = [
    "524946463e000000574542505650384c310000002f3fc007001f30c80201428cff0e116204028418ff1d22c4cc7fe056a1804880c4939ef4a4894c8de8ff041487be82475f00",
    "524946462e000000574542505650384c210000002f3fc007101730c8833cc8f31f9006226d9b99bcc9fb1c1e8de8ff04a0d36ed75e00",
    "52494646e000000057454250565038580a000000020000003f00001f0000414e494d06000000000000000000414e4d46560000000000000000003f00001f0000000000025650384c3d0000002f3fc007001f20164c8695ff15a2402009627f9eb18402884c10f9af208299ffe083530261b6d1242739c943b86f44ff63dbb64d55f52f004055d5dd0000414e4d46560000000000000000003f00001f0000000000005650384c3d0000002f3fc007001f20164c8695ff15a2402009627f9eb18402884c10f9af208299ffe083530261b6d12427799243b86f44ff63dbb60d00e0afaa6a55d5dd0000",
];
const AVIF: &str = "00000020667479706176696600000000617669666d6966316d6961664d413142000000eb6d657461000000000000002168646c72000000000000000070696374000000000000000000000000000000000e7069746d0000000000010000001e696c6f63000000004400000100010000000100000113000000510000002869696e660000000000010000001a696e6665020000000001000061763031436f6c6f72000000006a697072700000004b6970636f0000001469737065000000000000004000000020000000107069786900000000030808080000000c6176314381000c0000000013636f6c726e636c780001000d0006800000001769706d61000000000000000100010401028304000000596d64617412000a0918153ffb4404341a10324217878786218492492650000008ebb239621f2a4e668f4ba3e3ac3b61a91b6c51452462fcfd42c06c5fefa4cfa3ef5ff53b410aba05b03776c4ed4a8a86122e6180ea";

/// Pictures without loss, of 64 x 32 pixels, and with how many colours and bits they are to stand there.
fn exact() -> Vec<(&'static str, Vec<u8>, &'static str, &'static str)> {
    let one = |kind: &GUID, format, px: &[u8], more: More| file(kind, &[(format, 64, 32, px)], more);
    let (rgb, bw) = (quarters(64, 32, QUARTERS), bits(64, 32));
    let clear = quarters(64, 32, [[0, 0, 220, 0], [0, 200, 0, 128], [220, 0, 0, 255], [9, 9, 9, 1]]);
    let deep: Vec<u8> = quarters(64, 32, QUARTERS.map(|c| [c[0], c[0], c[1], c[1], c[2], c[2]]));
    let number = quarters(64, 32, [[0], [1], [2], [3]]);
    let (png, tiff) = (&GUID_ContainerFormatPng, &GUID_ContainerFormatTiff);
    let greys = &[[0, 0, 0, 255], [90, 90, 90, 255], [255, 255, 255, 255], [7, 7, 7, 255]];
    let colours = &[[0, 0, 220, 255], [0, 200, 0, 255], [220, 0, 0, 255], [1, 2, 3, 0]];
    let mut all = vec![
        ("png", one(png, GUID_WICPixelFormat24bppBGR, &rgb, &plain), "/DeviceRGB", "8"),
        ("png 16", one(png, GUID_WICPixelFormat48bppBGR, &deep, &plain), "/DeviceRGB", "8"),
        ("png clear", one(png, GUID_WICPixelFormat32bppBGRA, &clear, &plain), "/DeviceRGB", "8"),
        ("png grey", one(png, GUID_WICPixelFormat8bppGray, &quarters(64, 32, [[0], [90], [255], [7]]), &plain), "/DeviceGray", "8"),
        ("png grey 16", one(png, GUID_WICPixelFormat16bppGray, &quarters(64, 32, [[0, 0], [90, 90], [255, 255], [7, 7]]), &plain), "/DeviceGray", "8"),
        ("png black", one(png, GUID_WICPixelFormatBlackWhite, &bw, &plain), "/DeviceGray", "1"),
        ("png few", one(png, GUID_WICPixelFormat8bppIndexed, &number, &palette(colours)), "/DeviceRGB", "8"),
        ("png few greys", one(png, GUID_WICPixelFormat8bppIndexed, &number, &palette(greys)), "/DeviceGray", "8"),
        ("png two", one(png, GUID_WICPixelFormat1bppIndexed, &bw, &palette(&[[255; 4], [0, 0, 0, 255]])), "/DeviceGray", "1"),
        ("png red", one(png, GUID_WICPixelFormat1bppIndexed, &bw, &palette(&[[255; 4], [0, 0, 220, 255]])), "/DeviceRGB", "8"),
        ("gif clear greys", one(&GUID_ContainerFormatGif, GUID_WICPixelFormat8bppIndexed, &number, &palette(&[[0, 0, 0, 255], [90, 90, 90, 255], [255, 255, 255, 255], [0, 0, 0, 0]])), "/DeviceRGB", "8"),
        ("gif", one(&GUID_ContainerFormatGif, GUID_WICPixelFormat8bppIndexed, &number, &palette(colours)), "/DeviceRGB", "8"),
        ("bmp", one(&GUID_ContainerFormatBmp, GUID_WICPixelFormat24bppBGR, &rgb, &plain), "/DeviceRGB", "8"),
        ("tiff", one(tiff, GUID_WICPixelFormat24bppBGR, &rgb, &plain), "/DeviceRGB", "8"),
        ("tiff grey", one(tiff, GUID_WICPixelFormat8bppGray, &quarters(64, 32, [[0], [90], [255], [7]]), &plain), "/DeviceGray", "8"),
        ("tiff black", one(tiff, GUID_WICPixelFormatBlackWhite, &bw, &plain), "/DeviceGray", "1"),
        ("tiff ink", one(tiff, GUID_WICPixelFormat32bppCMYK, &quarters(64, 32, [[0, 255, 255, 0], [255, 0, 255, 0], [255, 255, 0, 0], [0, 0, 0, 99]]), &plain), "/DeviceRGB", "8"),
        ("jxr", one(&GUID_ContainerFormatWmp, GUID_WICPixelFormat24bppBGR, &rgb, &plain), "/DeviceRGB", "8"),
    ];
    // A grey PNG of which one grey can be seen through, as Windows does not write it.
    let grey = |more: &[u8]| {
        let row: Vec<u8> = (0..32).flat_map(|y| std::iter::once(0).chain((0..64).map(move |x| [0, 90, 255, 7][usize::from(y >= 16) * 2 + usize::from(x >= 32)]))).collect();
        [b"\x89PNG\r\n\x1A\n", &chunk(b"IHDR", b"\0\0\0\x40\0\0\0\x20\x08\0\0\0\0")[..], more, &chunk(b"IDAT", &compress_to_vec_zlib(&row, 6)), &chunk(b"IEND", b"")].concat()
    };
    all.extend([("tiff by hand", by_hand(false), "/DeviceGray", "8"), ("tiff of a Mac", by_hand(true), "/DeviceGray", "8")]);
    all.push(("png clear two", one(png, GUID_WICPixelFormat1bppIndexed, &bw, &palette(&[[255; 4], [0; 4]])), "/DeviceRGB", "8"));
    all.push(("png clear grey", grey(&chunk(b"tRNS", b"\0\x5A")), "/DeviceRGB", "8"));
    all.extend([("dds", dds(1), "/DeviceRGB", "8"), ("dds in two sizes", dds(2), "/DeviceRGB", "8")]);
    all
}

/// A TIFF whose list comes before its data, which lie in two strips.
fn by_hand(mac: bool) -> Vec<u8> {
    let number = |n: u32, len: usize| if mac { n.to_be_bytes()[4 - len..].to_vec() } else { n.to_le_bytes()[..len].to_vec() };
    let said: [(u32, &[u32]); 9] = [(256, &[64]), (257, &[32]), (258, &[8]), (259, &[1]), (262, &[1]), (273, &[138, 1162]), (277, &[1]), (278, &[16]), (279, &[1024, 1024])];
    let (mut list, mut far) = (number(9, 2), Vec::new());
    for (tag, values) in said {
        list.extend([number(tag, 2), number(4, 2), number(values.len() as u32, 4)].concat());
        list.extend(number(if values.len() > 1 { 122 + far.len() as u32 } else { values[0] }, 4));
        far.extend(values.iter().filter(|_| values.len() > 1).flat_map(|v| number(*v, 4)));
    }
    [if mac { b"MM" } else { b"II" }, &number(42, 2)[..], &number(8, 4), &list, &number(0, 4), &far, &quarters(64, 32, [[0], [90], [255], [7]])].concat()
}

/// A TIFF of these pages: what each says, in whole numbers, and its data in one strip.
fn tiff(pages: &[(&[(u16, u32)], &[u8])]) -> Vec<u8> {
    let mut b = b"II*\0\x08\0\0\0".to_vec();
    for (i, (said, data)) in pages.iter().enumerate() {
        let at = (b.len() + 2 + 12 * (said.len() + 2) + 4) as u32;
        let mut said = [said, &[(273, at), (279, data.len() as u32)][..]].concat();
        said.sort();
        b.extend((said.len() as u16).to_le_bytes());
        // (Only the old mark of a small copy has to be a short number.)
        b.extend(said.iter().flat_map(|(tag, v)| [&tag.to_le_bytes()[..], &[4 - (*tag == 255) as u8, 0, 1, 0, 0, 0], &v.to_le_bytes()].concat()));
        b.extend(if i + 1 < pages.len() { at + data.len() as u32 } else { 0 }.to_le_bytes());
        b.extend(*data);
    }
    b
}

/// What a TIFF says of a grey page of one strip, and more.
fn grey_page(w: u32, h: u32, more: &[(u16, u32)]) -> Vec<(u16, u32)> {
    [&[(256, w), (257, h), (258, 8), (259, 1), (262, 1), (277, 1), (278, h)], more].concat()
}

/// A texture of blocks of one colour, and again half as large.
fn dds(sizes: u32) -> Vec<u8> {
    let head = [124, 0xA1007, 32, 64, 1024, 0, sizes, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 32, 4, u32::from_le_bytes(*b"DXT1"), 0, 0, 0, 0, 0, 0x40_1008, 0, 0, 0, 0];
    let blocks = (0..sizes).flat_map(|k| quarters(16 >> k, 8 >> k, [[0, 0xF8, 0, 0, 0, 0, 0, 0], [0xE0, 7, 0, 0, 0, 0, 0, 0], [31, 0, 0, 0, 0, 0, 0, 0], [0x18, 0xC6, 0, 0, 0, 0, 0, 0]]));
    b"DDS ".iter().copied().chain(head.iter().flat_map(|n| n.to_le_bytes())).chain(blocks).collect()
}

/// A piece of a PNG.
fn chunk(kind: &[u8; 4], b: &[u8]) -> Vec<u8> {
    let of = [kind, b].concat();
    let sum = !of.iter().fold(!0u32, |c, b| (0..8).fold(c ^ *b as u32, |c, _| c >> 1 ^ if c & 1 == 1 { 0xEDB8_8320 } else { 0 }));
    [&(b.len() as u32).to_be_bytes()[..], &of, &sum.to_be_bytes()].concat()
}

/// What Windows makes of a file, in the order of a PDF: red first, white where one can see through.
fn wanted(path: &Path) -> Vec<u8> {
    let (_, _, px) = crate::preview::decode_image(path, 9999).unwrap();
    px.chunks_exact(4).flat_map(|p| [2, 1, 0].map(|i| p[i] + (255 - p[3]))).collect()
}

/// Pictures that lose nothing do so in the document too.
#[test]
fn every_pixel_of_other_pictures_stays() {
    com();
    let d = Dir::new("exact");
    for (what, b, space, depth) in exact() {
        let (new, sizes, some) = alone(&b).unwrap_or_else(|e| panic!("{what}: {e:?}"));
        assert!(!some && sizes[0] > sizes[1], "{what}");
        let (px, of, deep) = pixels(&new, 0);
        assert_eq!((&of[..], &deep[..]), (space, depth), "{what}");
        let px: Vec<u8> = match (space, depth) {
            (_, "1") => px.iter().flat_map(|b| (0..8).rev().flat_map(move |i| [if b >> i & 1 == 1 { 255 } else { 0 }; 3])).collect(),
            ("/DeviceGray", _) => px.iter().flat_map(|b| [*b; 3]).collect(),
            _ => px,
        };
        assert!(px == wanted(&d.file(what, &b)), "{what}");
        // And the engine finds the same in it.
        let mut s = Shown::open(&d.file("new.pdf", &new)).unwrap();
        let seen = seen(&mut s, 0, 64.0, 32.0);
        for (q, (x, y)) in [(16, 8), (48, 8), (16, 24), (48, 24)].into_iter().enumerate() {
            let p = &px[(y * 64 + x) * 3..][..3];
            assert!(near(seen[q], [p[2], p[1], p[0]]), "{what} {q} {:?} {p:?}", seen[q]);
        }
    }
}

/// Photos of other kinds, and JPEGs that a PDF cannot have, become JPEGs.
#[test]
fn other_photos_look_as_they_did() {
    com();
    let d = Dir::new("photos");
    let ink = quarters(64, 32, [[0, 255, 255, 0], [255, 0, 255, 0], [255, 255, 0, 0], [0, 0, 0, 99]]);
    let mut all = vec![
        ("webp", hex(WEBP[0])),
        ("clear webp", hex(WEBP[1])),
        ("avif", hex(AVIF)),
        ("jpeg of inks", file(&GUID_ContainerFormatJpeg, &[(GUID_WICPixelFormat32bppCMYK, 64, 32, &ink)], &plain)),
        ("heic", file(&GUID_ContainerFormatHeif, &[(GUID_WICPixelFormat32bppBGR, 64, 32, &quarters(64, 32, QUARTERS.map(|c| [c[0], c[1], c[2], 255])))], &plain)),
    ];
    // Red, green and blue as such, which only their names tell.
    let mut rgb = photo(64, 32);
    let i = rgb.windows(2).position(|w| w == b"\xFF\xC0").unwrap();
    let j = rgb.windows(2).position(|w| w == b"\xFF\xDA").unwrap();
    for (k, id) in b"RGB".iter().enumerate() {
        (rgb[i + 10 + 3 * k], rgb[j + 5 + 2 * k]) = (*id, *id);
    }
    all.push(("jpeg of lights", [b"\xFF\xD8", body(&rgb)].concat()));
    for (what, b) in all {
        let (new, _, some) = alone(&b).unwrap_or_else(|e| panic!("{what}: {e:?}"));
        assert!(!some && holds(&new, b"/DCTDecode") && !holds(&new, &b[b.len() / 2..]), "{what}");
        let want = wanted(&d.file(what, &b));
        let mut s = Shown::open(&d.file("new.pdf", &new)).unwrap();
        for (seen, (x, y)) in seen(&mut s, 0, 64.0, 32.0).into_iter().zip([(16, 8), (48, 8), (16, 24), (48, 24)]) {
            let p = &want[(y * 64 + x) * 3..][..3];
            assert!(near(seen, [p[2], p[1], p[0]]), "{what} {seen:?} {p:?}");
        }
    }
    // One colour is as good as three.
    let grey = file(&GUID_ContainerFormatJpeg, &[(GUID_WICPixelFormat8bppGray, 64, 32, &quarters(64, 32, [[0], [90], [255], [7]]))], &plain);
    let (new, ..) = alone(&grey).unwrap();
    assert!(holds(&new, body(&grey)) && holds(&new, b"/ColorSpace/DeviceGray"));
    let mut s = Shown::open(&d.file("new.pdf", &new)).unwrap();
    assert!(seen(&mut s, 0, 64.0, 32.0).into_iter().zip([0, 90, 255, 7]).all(|(a, b)| near(a, [b; 3])));
}

/// 64 x 32 pixels in our four colours, in turns and with marks to restart at, and only with these.
const JPEG: [&str; 2] = [
    "ffd8ffe000104a46494600010100000100010000ffdb0043000302020302020303030304030304050805050404050a070706080c0a0c0c0b0a0b0b0d0e12100d0e110e0b0b1016101113141515150c0f171816141812141514ffdb00430103040405040509050509140d0b0d1414141414141414141414141414141414141414141414141414141414141414141414141414141414141414141414141414ffc20011080020004003012200021101031101ffc400160001010100000000000000000000000000000704ffc4001801010003010000000000000000000000000006070809ffdd00040003ffda000c0301000210031000000196086e920288233cfdffd0c02a7a3e083755b007ffd1b0000fffc40014100100000000000000000000000000000010ffda00080101000105027fffd07fffd17fffd27fffd37fffd47fffd57fffd67fffd77fffd07fffd13fffc40014110100000000000000000000000000000010ffda0008010301013f017fffd07fffd13fffc40014110100000000000000000000000000000010ffda0008010201013f017fffd07fffd13fffc40014100100000000000000000000000000000010ffda0008010100063f027fffd07fffd17fffd27fffd37fffd47fffd57fffd67fffd77fffd07fffd13fffc40014100100000000000000000000000000000010ffda0008010100013f217fffd07fffd17fffd27fffd37fffd47fffd57fffd67fffd77fffd07fffd13fffda000c03010002000300000010ff00ff003fffd0f3efbfffd1000fffc40014110100000000000000000000000000000010ffda0008010301013f107fffd07fffd13fffc40014110100000000000000000000000000000010ffda0008010201013f107fffd07fffd13fffc40014100100000000000000000000000000000010ffda0008010100013f107fffd07fffd17fffd27fffd37fffd47fffd57fffd67fffd77fffd07fffd13fffd9",
    "ffd8ffe000104a46494600010100000100010000ffdb0043000302020302020303030304030304050805050404050a070706080c0a0c0c0b0a0b0b0d0e12100d0e110e0b0b1016101113141515150c0f171816141812141514ffdb00430103040405040509050509140d0b0d1414141414141414141414141414141414141414141414141414141414141414141414141414141414141414141414141414ffc00011080020004003012200021101031101ffc400160001010100000000000000000000000000000805ffc40014100100000000000000000000000000000000ffc400180101000301000000000000000000000000000708090affc40014110100000000000000000000000000000000ffdd00040003ffda000c03010002110311003f009680438d25000510023273f4ffd0c20153d47d0480dd55b00007ffd1b00000007fffd9",
];

/// Whatever its parts are, and with noughts between them.
#[test]
fn jpegs_built_in_another_way_go_in_too() {
    com();
    let d = Dir::new("built");
    for (i, b) in JPEG.map(hex).into_iter().enumerate() {
        let (new, ..) = alone(&b).unwrap();
        assert!(holds(&new, body(&b)), "{i}");
        let mut s = Shown::open(&d.file("new.pdf", &new)).unwrap();
        let colours = seen(&mut s, 0, 64.0, 32.0);
        assert!(colours.iter().zip(QUARTERS).all(|(c, q)| near(*c, q)), "{i} {colours:?}");
        assert!(alone(&[&b[..20], b"\0\0\0", &b[20..]].concat()).unwrap().0 == new, "{i}");
    }
}

/// A profile that calls red what others call green: whoever goes by it shows it so.
fn strange_profile() -> Vec<u8> {
    let mut b = std::fs::read(r"C:\Windows\System32\spool\drivers\color\sRGB Color Space Profile.icm").unwrap();
    let find = |b: &[u8], tag: &[u8]| 132 + 12 * b[132..].chunks(12).position(|t| &t[..4] == tag).unwrap();
    let (r, g) = (find(&b, b"rXYZ"), find(&b, b"gXYZ"));
    b[r..r + 4].copy_from_slice(b"gXYZ");
    b[g..g + 4].copy_from_slice(b"rXYZ");
    b
}

#[test]
fn colours_keep_their_profile() {
    com();
    let d = Dir::new("profile");
    let icc = strange_profile();
    let with = |icc: &[u8], kind: GUID, format, px: &[u8]| {
        let more = |wic: &IWICImagingFactory, page: &IWICBitmapFrameEncode| unsafe {
            let c = wic.CreateColorContext().unwrap();
            c.InitializeFromMemory(icc).unwrap();
            page.SetColorContexts(&[Some(c)]).unwrap();
        };
        file(&kind, &[(format, 64, 32, px)], &more)
    };
    let rgb = quarters(64, 32, QUARTERS);
    for (what, kind) in [("jpeg", GUID_ContainerFormatJpeg), ("png", GUID_ContainerFormatPng), ("tiff", GUID_ContainerFormatTiff)] {
        let (new, ..) = alone(&with(&icc, kind, GUID_WICPixelFormat24bppBGR, &rgb)).unwrap();
        let (mut p, pages) = inside(&new);
        let space = p.at(pages[0].as_bytes(), "Resources.XObject.P.ColorSpace.1");
        let o = p.0.load(reference(space.as_bytes()).unwrap()).unwrap();
        // (Windows' engine draws the colours as if it was not there. MuPDF goes by it.)
        let at = p.0.data(&o).unwrap();
        assert!(p.0.b[at] == icc && p.at(space.as_bytes(), "N") == "3", "{what}");
    }
    // Inks are worked out by theirs: nobody prints a cyan as bright as a screen has it.
    let ink = std::fs::read(r"C:\Windows\System32\spool\drivers\color\RSWOP.icm").unwrap();
    for kind in [GUID_ContainerFormatJpeg, GUID_ContainerFormatTiff] {
        let (new, ..) = alone(&with(&ink, kind, GUID_WICPixelFormat32bppCMYK, &quarters(64, 32, [[255, 0, 0, 0]; 4]))).unwrap();
        let cyan = seen(&mut Shown::open(&d.file("new.pdf", &new)).unwrap(), 0, 64.0, 32.0)[0];
        assert!(cyan[1] < 200 && cyan[2] < 60, "{cyan:?}");
        // (Windows takes this very profile when there is none.) One by which all inks are black:
        let mut black = ink.clone();
        black[628..42_054].fill(0);
        black[42_108..83_534].fill(0);
        let (new, ..) = alone(&with(&black, kind, GUID_WICPixelFormat32bppCMYK, &quarters(64, 32, [[255, 0, 0, 0]; 4]))).unwrap();
        let other = seen(&mut Shown::open(&d.file("new.pdf", &new)).unwrap(), 0, 64.0, 32.0)[0];
        assert!(!near(cyan, other), "{cyan:?}");
    }
    // One for other colours would make them wrong.
    let grey = with(&icc, GUID_ContainerFormatPng, GUID_WICPixelFormat8bppGray, &quarters(64, 32, [[0], [90], [255], [7]]));
    assert!(!holds(&alone(&grey).unwrap().0, b"/ICCBased"));
}

#[test]
fn a_page_is_a_sheet_of_paper() {
    com();
    let d = Dir::new("paper");
    let red = |w: u32, h: u32| file(&GUID_ContainerFormatPng, &[(GUID_WICPixelFormat24bppBGR, w, h, &[0, 0, 255].repeat((w * h) as usize))], &plain);
    // How large it is then, in points: never above one for a pixel.
    for ((w, h), (x, y)) in [((10, 10), (10.0, 10.0)), ((500, 200), (500.0, 200.0)), ((2000, 1000), (841.89, 420.9)), ((1000, 3000), (280.6, 841.89)), ((3000, 3000), (595.28, 595.28)), ((1, 9000), (0.0935, 841.89))] {
        let (new, sizes, _) = alone(&red(w, h)).unwrap();
        let paper = if w > h { [1122.5, 793.7] } else { [793.7, 1122.5] };
        assert!((sizes[0] - paper[0]).abs() < 0.1 && (sizes[1] - paper[1]).abs() < 0.1, "{w} {h}");
        let mut s = Shown::open(&d.file("new.pdf", &new)).unwrap();
        let (cx, cy) = (s.sizes[0] * 0.375, s.sizes[1] * 0.375);
        assert!(s.at(0, cx, cy) != WHITE, "{w} {h}");
        if w > 1 {
            assert_eq!([s.at(0, cx - x / 2.0 + 2.0, cy), s.at(0, cx, cy + y / 2.0 - 2.0)], [RED; 2], "{w} {h}");
        }
        for (dx, dy) in [(x / 2.0 + 2.0, 0.0), (0.0, y / 2.0 + 2.0)] {
            if cx + dx < s.sizes[0] * 0.75 && cy + dy < s.sizes[1] * 0.75 {
                assert_eq!([s.at(0, cx + dx, cy + dy), s.at(0, cx - dx, cy - dy)], [WHITE; 2], "{w} {h}");
            }
        }
    }
}

/// All pages of a TIFF; of what moves only the first picture, and that is told.
#[test]
fn a_tiff_has_pages_and_an_animation_one_picture() {
    com();
    let d = Dir::new("pages");
    let (rgb, bw, grey) = (quarters(64, 32, QUARTERS), bits(32, 64), quarters(64, 32, [[0], [90], [255], [7]]));
    let tiff = file(&GUID_ContainerFormatTiff, &[(GUID_WICPixelFormat24bppBGR, 64, 32, &rgb), (GUID_WICPixelFormatBlackWhite, 32, 64, &bw), (GUID_WICPixelFormat8bppGray, 64, 32, &grey)], &plain);
    assert_eq!(look(&d.file("a.TIFF", &tiff), GO), Ok(3));
    let (new, sizes, some) = alone(&tiff).unwrap();
    assert!(!some && sizes[0] > sizes[1] && sizes[2] < sizes[3] && sizes[4] > sizes[5], "{sizes:?}");
    assert_eq!([0, 1, 2].map(|n| pixels(&new, n).2), ["8", "1", "8"]);
    let mut s = Shown::open(&d.file("new.pdf", &new)).unwrap();
    assert!(s.pages() == 3 && near(seen(&mut s, 0, 64.0, 32.0)[0], QUARTERS[0]) && near(seen(&mut s, 2, 64.0, 32.0)[1], [90; 3]));
    let two = |kind: &GUID, format| file(kind, &[(format, 64, 32, &grey), (format, 64, 32, &grey)], &palette(&[[0, 0, 220, 255]; 256]));
    let mut moves = file(&GUID_ContainerFormatPng, &[(GUID_WICPixelFormat24bppBGR, 64, 32, &rgb)], &plain);
    let i = moves.windows(4).position(|w| w == b"IDAT").unwrap() - 4;
    moves.splice(i..i, chunk(b"acTL", b"\0\0\0\x02\0\0\0\0"));
    for (name, b) in [("a.gif", two(&GUID_ContainerFormatGif, GUID_WICPixelFormat8bppIndexed)), ("a.png", moves), ("a.webp", hex(WEBP[2]))] {
        assert_eq!(look(&d.file(name, &b), GO), Ok(1), "{name}");
        let (new, sizes, some) = alone(&b).unwrap();
        assert!(some && sizes.len() == 2 && inside(&new).1.len() == 1, "{name}");
    }
}

/// Cameras and programs put a small copy behind a picture, which may still show what was cut off since,
/// and some a mask. (It is Windows' decoder that leaves out what is marked so.)
#[test]
fn a_small_copy_in_a_tiff_is_no_page() {
    com();
    let d = Dir::new("copies");
    let (large, small) = (quarters(64, 32, [[0], [90], [255], [7]]), [50; 16 * 8]);
    let (page, mask) = (grey_page(64, 32, &[]), [(254, 4), (256, 64), (257, 32), (258, 1), (259, 1), (262, 4), (277, 1), (278, 32)]);
    let copy = |more: &[(u16, u32)]| grey_page(16, 8, more);
    let bits = bits(64, 32);
    for (kind, only) in [(copy(&[(254, 1)]), 1), (copy(&[(254, 3)]), 1), (copy(&[(255, 2)]), 1), (copy(&[]), 2)] {
        for (pages, n) in [(vec![(&page[..], &large[..]), (&kind, &small)], only), (vec![(&kind, &small), (&page, &large)], only), (vec![(&page, &large), (&kind, &small), (&mask, &bits), (&page, &large), (&kind, &small)], 2 * only)] {
            let b = tiff(&pages);
            assert_eq!(look(&d.file("a.tif", &b), GO), Ok(n), "{kind:?}");
            let (new, sizes, some) = alone(&b).unwrap();
            assert_eq!((sizes.len(), some, inside(&new).1.len()), (2 * n, false, n));
            assert_eq!((0..n).filter(|n| pixels(&new, *n).0 == large).count(), pages.iter().filter(|p| p.1 == &large[..]).count());
        }
    }
}

/// Each time that a JPEG goes over its pixels takes as long as all of them do, though a few bytes say
/// it, and nobody could stop that.
#[test]
fn a_jpeg_that_never_comes_to_its_end_is_refused() {
    com();
    let d = Dir::new("passes");
    let b = hex(JPEG[0]);
    let (end, own) = (b.len() - 2, b.windows(2).filter(|w| *w == b"\xFF\xDA").count());
    let last = b.windows(2).rposition(|w| w == b"\xFF\xDA").unwrap();
    let passes = |n: usize| [&b[..end], &b[last..end].repeat(n - own), &b[end..]].concat();
    let many = large("passes");
    assert!(alone(&passes(100)).is_ok());
    assert_eq!((look(&d.file("a.jpg", &passes(101)), GO), alone(&passes(101)).unwrap_err()), (Err(many), many));
    // What lies behind the picture is not gone over.
    assert!(alone(&[&b[..], &b[last..end].repeat(200)].concat()).is_ok());
    // A mark that stands alone hides nothing. (Inks are read from the file itself.)
    let hidden = [&b[..end], b"\xFF\x01", &b[last..end].repeat(200), &b[end..]].concat();
    assert_eq!(alone(&hidden).unwrap_err(), many);
    // One in a TIFF, whose length a decoder does not believe, and in one of the old kind.
    let page = |jpeg: u32, more: &[(u16, u32)]| [&[(256, 64), (257, 32), (258, 8), (259, jpeg), (262, 6), (277, 3), (278, 32)], more].concat();
    let check = super::super::parts::check;
    for (n, r) in [(100, Ok(())), (101, Err(many))] {
        let data = passes(n);
        let b = tiff(&[(&page(7, &[]), &data)]);
        assert_eq!(check(&b), r, "{n}");
        let mut short = b.clone();
        let i = 10 + 12 * 8;
        assert_eq!(short[i..i + 2], 279u16.to_le_bytes());
        short[i + 8..i + 12].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(check(&short), r, "{n}");
        // Without the lengths, which are the last thing it says.
        short[i..i + 2].copy_from_slice(&280u16.to_le_bytes());
        assert_eq!(check(&short), r, "{n}");
        // The old kind says it at another place, and that is where it is looked for.
        let old = tiff(&[(&page(6, &[(513, 146), (514, 9)]), &data)]);
        assert_eq!((&old[146..148], check(&old)), (&b"\xFF\xD8"[..], r), "{n}");
        assert_eq!(check(&tiff(&[(&page(1, &[]), &data)])), Ok(()));
    }
    // One for many pages, or two places for one.
    let b = tiff(&[(&page(7, &[]), &passes(50))]);
    assert_eq!(check(&b), Ok(()));
    let at = (b.len() as u32).to_le_bytes();
    let next = 10 + 12 * 9;
    let twice = [&b[..next], &at, &b[next + 4..], &b[8..next], &[0; 4]].concat();
    assert_eq!(check(&twice), Err(bad("a cut picture")));
    let mut two = b.clone();
    let i = 10 + 12 * 8;
    two[i..i + 2].copy_from_slice(&273u16.to_le_bytes());
    assert_eq!(check(&two), Err(bad("a cut picture")));
}

/// A HEIC as phones write it: tiles below the picture, which is not the first thing in the file and is
/// to be turned. Whoever reads it anew gets it upright.
#[test]
fn a_photo_of_a_phone_stands_upright_and_whole() {
    com();
    let d = Dir::new("phone");
    let of = |w: u32, h: u32| quarters(w, h, QUARTERS.map(|c| [c[0], c[1], c[2], 255]));
    let (kind, format, some) = (&GUID_ContainerFormatHeif, GUID_WICPixelFormat32bppBGR, of(64, 32));
    let large = file(kind, &[(format, 2100, 1500, &of(2100, 1500))], &plain);
    assert!(holds(&large, b"grid"));
    // To the left, by quarters. (Behind what describes the picture there is some room.)
    for (turn, want) in [(1, [1, 3, 0, 2]), (2, [3, 2, 1, 0]), (3, [2, 0, 3, 1])] {
        let mut b = large.clone();
        let at = |b: &[u8], name: &[u8]| b.windows(4).position(|w| w == name).unwrap() - 4;
        let length = |b: &[u8], i: usize| u32::from_be_bytes(b[i..i + 4].try_into().unwrap()) as usize;
        for (name, more) in [(b"ipco", 9), (b"ipma", 1), (b"iprp", 10), (b"meta", 10), (b"free", -10)] {
            let i = at(&b, name);
            let n = length(&b, i) as i32 + more;
            b[i..i + 4].copy_from_slice(&n.to_be_bytes());
        }
        let (list, whom) = (at(&b, b"ipco"), at(&b, b"ipma"));
        let (mut i, mut n) = (list + 8, 1);
        while i < whom {
            (i, n) = (i + length(&b, i), n + 1);
        }
        // The grid is the last one of those that have something.
        let (mut i, end) = (whom + 16, whom + length(&b, whom) - 1);
        while i + 3 + (b[i + 2] as usize) < end {
            i += 3 + b[i + 2] as usize;
        }
        b[i + 2] += 1;
        b.insert(end, 0x80 | n as u8);
        b.splice(whom..whom, [0, 0, 0, 9, b'i', b'r', b'o', b't', turn]);
        let i = at(&b, b"free");
        b.drain(i + 8..i + 18);
        let (new, sizes, _) = alone(&b).unwrap();
        assert_eq!(sizes[0] < sizes[1], turn != 2);
        let mut s = Shown::open(&d.file("new.pdf", &new)).unwrap();
        let (w, h) = if turn == 2 { (841.0, 595.0) } else { (595.0, 841.0) };
        let colours = seen(&mut s, 0, w * 0.9, h * 0.9);
        // (Windows' encoder makes the green a little lighter.)
        assert!(colours.iter().zip(want).all(|(c, q)| (0..3).all(|i| c[i].abs_diff(QUARTERS[q][i]) < 50)), "{turn} {colours:?}");
    }
    for n in [1, 9, 99, 999, large.len() / 2] {
        assert!(alone(&large[..large.len() - n]).is_err(), "{n}");
    }
    // Which one is the picture is told apart from their order.
    let mut two = file(kind, &[(format, 64, 32, &some), (format, 128, 64, &of(128, 64))], &plain);
    for (n, width) in [(1, b"/Width 64/"), (2, &b"/Width 128"[..10].try_into().unwrap())] {
        let i = two.windows(4).position(|w| w == b"pitm").unwrap();
        two[i + 8..i + 10].copy_from_slice(&[0, n]);
        let (new, _, some) = alone(&two).unwrap();
        assert!(some && holds(&new, width), "{n}");
    }
}

/// All of these pictures: what they are, and what they are cut or damaged from.
fn every() -> Vec<(&'static str, Vec<u8>)> {
    let mut all: Vec<_> = exact().into_iter().map(|e| (e.0, e.1)).collect();
    all.extend([("jpeg", [b"\xFF\xD8", &exif(6)[..], body(&photo(64, 32))].concat()), ("webp", hex(WEBP[0])), ("webp that moves", hex(WEBP[2])), ("avif", hex(AVIF))]);
    all
}

/// Windows would show what is there. (What some formats end with is nothing that one sees.)
#[test]
fn a_cut_picture_is_an_error() {
    com();
    for (what, b) in every() {
        assert!(alone(&b).is_ok(), "{what}");
        let fine: Vec<_> = (0..b.len()).filter(|n| alone(&b[..*n]).is_ok()).collect();
        // Of a texture the first size is all that counts.
        assert!(fine.iter().all(|n| b.len() - n <= 20 || what == "dds in two sizes" && *n >= 1152), "{what} {fine:?}");
        // The list says so at once, where it is cheap to know.
        assert!(!["png", "gif", "jpeg", "tiff by hand"].contains(&what) || super::super::pictures::pages(&b[..b.len() - 5]).is_err(), "{what}");
    }
}

#[test]
fn damage_to_a_picture_is_no_crash() {
    com();
    let (mut r, mut good) = (Rnd(3), 0);
    for (_, b) in every() {
        for _ in 0..200 {
            let mut b = b.clone();
            for _ in 0..=r.below(3) {
                let i = r.below(b.len());
                b[i] = r.below(256) as u8;
            }
            good += alone(&b).is_ok() as usize;
        }
    }
    assert!(good > 1000, "{good}");
}

/// A few bytes that claim to be much, or to have no end.
#[test]
fn a_picture_that_claims_too_much_is_refused_before_there_is_room_for_it() {
    com();
    let d = Dir::new("claims");
    let png = |w: u32, h: u32| {
        let head = [&w.to_be_bytes()[..], &h.to_be_bytes(), &[1, 0, 0, 0, 0]].concat();
        [b"\x89PNG\r\n\x1A\n", &chunk(b"IHDR", &head)[..], &chunk(b"IDAT", &compress_to_vec_zlib(&[0; 999], 6)), &chunk(b"IEND", b"")].concat()
    };
    let mut jpeg = photo(64, 32);
    let i = jpeg.windows(2).position(|w| w == b"\xFF\xC0").unwrap();
    jpeg[i + 5..i + 9].fill(0xFE);
    let mut bmp = file(&GUID_ContainerFormatBmp, &[(GUID_WICPixelFormat24bppBGR, 64, 32, &quarters(64, 32, QUARTERS))], &plain);
    bmp[18..26].copy_from_slice(&[0, 0, 1, 0, 0, 0, 1, 0]);
    let (large, broken) = (large("pixels"), bad("Windows' decoder"));
    for (name, b, why) in [("a.png", png(30_000, 30_000), large), ("b.png", png(1_000_001, 1), broken), ("c.png", png(1, 2_000_000_000), broken), ("a.jpg", jpeg, large), ("a.bmp", bmp, broken)] {
        assert_eq!((look(&d.file(name, &b), GO), alone(&b).unwrap_err()), (Err(why), why), "{name}");
    }
    // One that is as large as it says.
    let zeros = file(&GUID_ContainerFormatPng, &[(GUID_WICPixelFormatBlackWhite, 20_000, 20_000, &vec![0; 2500 * 20_000])], &plain);
    assert!(alone(&zeros).unwrap().0.len() < 100_000);
    // A list of pages that leads to itself.
    let mut tiff = file(&GUID_ContainerFormatTiff, &[(GUID_WICPixelFormat8bppGray, 64, 32, &[9; 2048])], &plain);
    let at = u32::from_le_bytes(tiff[4..8].try_into().unwrap()) as usize;
    let end = at + 2 + 12 * u16::from_le_bytes([tiff[at], tiff[at + 1]]) as usize;
    tiff[end..end + 4].copy_from_slice(&(at as u32).to_le_bytes());
    assert_eq!(look(&d.file("a.tif", &tiff), GO), Err(bad("a cut picture")));
    // And one that says nothing at all.
    assert_eq!(look(&d.file("b.tif", b"II*\0\x08\0\0\0\0\0\x08\0\0\0"), GO), Err(bad("a cut picture")));
}

/// Documents and pictures in one, with what of each stays out.
#[test]
fn pictures_and_documents_make_one_file() {
    com();
    let d = Dir::new("both");
    let pdf = d.file("a.pdf", &document(Kind::Table, &rich(), "/Root 1 0 R"));
    let (jpg, gif) = (d.file("F\u{e9}rie 1.JPG", &photo(640, 480)), d.file("b.gif", &file(&GUID_ContainerFormatGif, &[(GUID_WICPixelFormat8bppIndexed, 9, 9, &[0; 81]), (GUID_WICPixelFormat8bppIndexed, 9, 9, &[1; 81])], &palette(&[[0, 0, 220, 255], [0, 200, 0, 255]]))));
    let made = write(&[jpg.clone(), pdf, gif, jpg.clone()], &d.0.join("new.pdf"), &no_step, GO).unwrap();
    assert_eq!(made.left, [(1, "CO"), (1, "EmbeddedFiles"), (1, "Sig"), (2, "Frames")].into());
    assert_eq!((look(&made.path, GO), look(&jpg, GO)), (Ok(5), Ok(1)));
    let (mut p, pages) = inside(&std::fs::read(&made.path).unwrap());
    for (i, (page, next)) in [(0, "5 0 R"), (1, "6 0 R"), (3, "7 0 R"), (4, "")].into_iter().enumerate() {
        let mark = format!("{} 0 R", 4 + i);
        assert_eq!((p.at(mark.as_bytes(), "Dest.0"), p.at(mark.as_bytes(), "Next")), (pages[page].clone(), next.into()));
    }
    assert_eq!(meant(p.at(b"4 0 R", "Title").as_bytes()), hex("FEFF004600E9007200690065002000310000").split_last().unwrap().1.split_last().unwrap().1);
    // One alone, one that is none, and one that is taken for a document by its name.
    let made = write(&[jpg.clone()], &d.0.join("one.pdf"), &no_step, GO).unwrap();
    assert_eq!((look(&made.path, GO), made.left.len()), (Ok(1), 0));
    let before = d.names();
    for (name, b, why) in [("c.jpg", &b"nothing"[..], "Windows' decoder"), ("d.png", b"", "Windows' decoder"), ("e.pdf", &photo(9, 9), "no header"), ("f.ico", b"", "no header")] {
        let bad_one = d.file(name, b);
        assert_eq!(write(&[jpg.clone(), bad_one.clone()], &d.0.join("bad.pdf"), &no_step, GO).unwrap_err(), (1, bad(why)), "{name}");
        std::fs::remove_file(bad_one).unwrap();
    }
    assert_eq!(d.names(), before);
    assert_eq!(write(&[jpg], &d.0.join("bad.pdf"), &no_step, &|| true).unwrap_err(), (0, Failed::Stopped));
    assert_eq!(d.names(), before);
}

/// It asks every few megabytes, for a photo that goes in as it is and for a picture packed anew.
#[test]
fn a_large_picture_can_be_stopped() {
    com();
    let (w, h) = (3000, 2000);
    for b in [photo(w, h), file(&GUID_ContainerFormatBmp, &[(GUID_WICPixelFormat24bppBGR, w, h, &quarters(w, h, QUARTERS))], &plain)] {
        let asked = std::cell::Cell::new(0);
        let add = |stop: usize| {
            asked.set(0);
            Doc::new(Vec::new(), 1).unwrap().add_picture(&b, 0, "a", &|| asked.replace(asked.get() + 1) + 1 == stop).map(|_| asked.get())
        };
        let all = add(0).unwrap();
        assert!(all > 3, "{all}");
        assert!((1..=all).all(|n| add(n) == Err(Failed::Stopped) && asked.get() == n));
    }
}

/// They hold for the whole document, and a picture says nothing of them.
#[test]
fn no_colours_for_print_beside_a_picture() {
    com();
    let mut b = book();
    b[0] = text("<</Pages 2 0 R/OutputIntents[<</S/GTS_PDFX>>]>>");
    let b = document(Kind::Table, &b, "/Root 1 0 R");
    for between in [false, true] {
        let mut doc = Doc::new(Vec::new(), 2 + between as usize).unwrap();
        doc.add(&mut Pdf::open(b.clone(), GO).unwrap(), 0, "a").unwrap();
        if between {
            doc.add_picture(&photo(64, 32), 1, "b", GO).unwrap();
        }
        doc.add(&mut Pdf::open(b.clone(), GO).unwrap(), 1 + between as usize, "c").unwrap();
        doc.finish().unwrap();
        assert_eq!((inside(&doc.to).0.root("OutputIntents.0.S").is_empty(), doc.left.is_empty()), (between, !between));
    }
}

/// Every word that a merge can leave has a sentence, or nobody would miss anything.
#[test]
fn what_stays_out_is_said_in_words() {
    use super::super::notes::note;
    let source = [include_str!("../../pdfmerge.rs"), include_str!("../forms.rs"), include_str!("../pictures.rs")].concat();
    let words = ["CO", "EmbeddedFiles", "Frames", "NeedAppearances", "OutputIntents", "Sig", "SubmitForm", "URI"];
    // Each place that notes something down names one of them.
    assert_eq!(source.matches("self.left.").count(), 7);
    for word in words {
        assert!(source.contains(&format!("\"{word}\"")), "{word}");
        for n in [1, 5] {
            let said = note(word, n, "„a.pdf“").is_some_and(|s| s.contains("„a.pdf“") && s.ends_with('.') && s.contains("5 souborů") == (n > 1));
            assert_eq!(said, word != "OutputIntents", "{word}");
        }
    }
    assert_eq!(note("Sig", 1, "„a.pdf“").unwrap(), "Podpis v „a.pdf“ po sloučení neplatí, originál zůstal.");
    assert_eq!(note("EmbeddedFiles", 1, "„faktura.pdf“").unwrap(), "Přílohy souboru „faktura.pdf“ se nepřenesly.");
}
