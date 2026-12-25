//! Turns the picture of a PNG and leaves the rest of the file as it is: the same depth and kind of
//! colour, the same palette, every other block byte for byte. Only bytes are read and written here;
//! whether the result is the same picture is proved by Windows' reader (`picture.rs`).
use miniz_oxide::deflate::core::{CompressorOxide, TDEFLFlush, TDEFLStatus, compress, create_comp_flags_from_zip_params};
use miniz_oxide::inflate::decompress_slice_iter_to_slice;

#[derive(Debug, PartialEq)]
pub enum No {
    /// An animation.
    Several,
    /// It cannot be done for sure without a loss, or the file is not what it should be.
    Unfit,
    /// There is no memory for it.
    Large,
}

/// So many zeroes. None: there is no memory for them. (`vec!` would end fm, with all its windows and
/// whatever it is just copying.)
pub fn zeroes(n: usize) -> Option<Vec<u8>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).ok()?;
    v.resize(n, 0);
    Some(v)
}

const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
/// Blocks that hang on the picture's data by the letter of the format, and stay right in a turned one.
const FITTING: [&[u8; 4]; 13] = [b"cHRM", b"gAMA", b"iCCP", b"sBIT", b"sRGB", b"bKGD", b"hIST", b"tRNS", b"tIME", b"cICP", b"mDCV", b"cLLI", b"PLTE"];
/// How large the unpacked picture may be. A larger one gets a copy.
const DATA_MAX: usize = 1 << 30;

/// The stored picture: rows of whole bytes, without the filters.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Size {
    pub w: usize,
    pub h: usize,
    /// Bits of a pixel.
    pub bits: usize,
}

impl Size {
    fn row(self) -> usize {
        self.w.saturating_mul(self.bits).div_ceil(8)
    }
    pub fn bytes(self) -> usize {
        self.row().saturating_mul(self.h)
    }
}

/// The size of the picture by the first block of the file, which `head` is what is in.
fn told(head: &[u8]) -> Option<Size> {
    let &[w0, w1, w2, w3, h0, h1, h2, h3, depth, colour, 0, 0, 0] = head else { return None };
    let channels = match (colour, depth) {
        (0, 1 | 2 | 4 | 8 | 16) | (3, 1 | 2 | 4 | 8) => 1,
        (2, 8 | 16) => 3,
        (4, 8 | 16) => 2,
        (6, 8 | 16) => 4,
        _ => return None,
    };
    let [w, h] = [[w0, w1, w2, w3], [h0, h1, h2, h3]].map(|b| u32::from_be_bytes(b) as usize);
    Some(Size { w, h, bits: channels * depth as usize })
}

/// The size of the picture of a file, by its first bytes.
pub fn size(file: &[u8]) -> Option<Size> {
    file.strip_prefix(SIGNATURE)?.get(4..21)?.strip_prefix(b"IHDR").and_then(told)
}

/// The file `file` with its picture turned right by `quarters`.
pub fn turn(file: &[u8], quarters: u8) -> Result<Vec<u8>, No> {
    let mut rest = file.strip_prefix(SIGNATURE).ok_or(No::Unfit)?;
    let (mut blocks, mut pieces) = (Vec::<(&[u8], &[u8])>::new(), Vec::<&[u8]>::new());
    while blocks.last().is_none_or(|b| b.0 != b"IEND") {
        let long = rest.first_chunk().map(|b| u32::from_be_bytes(*b) as usize).ok_or(No::Unfit)?;
        let block = rest.get(4..).and_then(|r| r.get(..long.checked_add(8)?)).ok_or(No::Unfit)?;
        let ((name, data), sum) = (block[..4 + long].split_at(4), &block[4 + long..]);
        if sum != crc(&[name, data]).to_be_bytes() {
            return Err(No::Unfit);
        }
        rest = &rest[12 + long..];
        // A file of nothing but empty blocks has millions of them.
        if blocks.try_reserve(1).is_err() || pieces.try_reserve(1).is_err() {
            return Err(No::Large);
        }
        match name {
            b"acTL" | b"fcTL" | b"fdAT" => return Err(No::Several),
            // The pieces of the data follow each other; the first one keeps the place.
            b"IDAT" => {
                pieces.push(data);
                if blocks.last().is_none_or(|b| b.0 != b"IDAT") {
                    blocks.push((name, &[]));
                }
            }
            // Where Apple's reader may start in the old data.
            b"iDOT" => {}
            // The format marks by a small last letter what may be kept beside other data.
            _ if FITTING.iter().any(|k| *k == name) || matches!(name, b"IHDR" | b"IEND") || name[0] & 32 != 0 && name[3] & 32 != 0 => blocks.push((name, data)),
            _ => return Err(No::Unfit),
        }
    }
    let Some(old) = blocks.first().filter(|b| b.0 == b"IHDR").and_then(|b| told(b.1)) else { return Err(No::Unfit) };
    let all = old.bytes().saturating_add(old.h);
    if old.w == 0 || old.h == 0 || all > DATA_MAX || blocks.iter().filter(|b| b.0 == b"IDAT").count() != 1 {
        return Err(No::Unfit);
    }
    let mut data = zeroes(all).ok_or(No::Large)?;
    if decompress_slice_iter_to_slice(&mut data, pieces.into_iter().filter(|p| !p.is_empty()), true, false) != Ok(all) {
        return Err(No::Unfit);
    }
    let (new, px) = turn_pixels(old, &plain(old, data)?, quarters).ok_or(No::Large)?;
    // Filters pay off between shades, not between numbers of a palette.
    let packed = filtered(new, &px, blocks[0].1[9] != 3 && blocks[0].1[8] >= 8).and_then(|rows| deflated(&rows)).ok_or(No::Large)?;
    drop(px);
    let mut out = Vec::new();
    out.try_reserve_exact(file.len() + packed.len()).or(Err(No::Large))?;
    out.extend(SIGNATURE);
    for (name, data) in blocks {
        let mut few = [0; 13];
        let data = match name {
            b"IHDR" => {
                few.copy_from_slice(data);
                few[..4].copy_from_slice(&(new.w as u32).to_be_bytes());
                few[4..8].copy_from_slice(&(new.h as u32).to_be_bytes());
                &few
            }
            b"IDAT" => &packed[..],
            // Dots per metre across and down.
            b"pHYs" if data.len() == 9 && quarters % 2 == 1 => {
                few[..9].copy_from_slice(data);
                few[..8].rotate_left(4);
                &few[..9]
            }
            _ => data,
        };
        out.extend((data.len() as u32).to_be_bytes());
        out.extend(name);
        out.extend(data);
        out.extend(crc(&[name, data]).to_be_bytes());
    }
    // Whatever follows the end belongs to somebody.
    out.extend(rest);
    Ok(out)
}

/// Whether the file holds more pictures than the one Windows' reader sees.
pub fn animated(file: &[u8]) -> bool {
    let mut rest = file.strip_prefix(SIGNATURE).unwrap_or_default();
    while let (Some(long), Some(name)) = (rest.first_chunk(), rest.get(4..8)) {
        match name {
            b"acTL" => return true,
            b"IDAT" => return false,
            _ => rest = rest.get(12 + u32::from_be_bytes(*long) as usize..).unwrap_or_default(),
        }
    }
    false
}

/// Turns stored pixels right by `quarters`. None: there is no memory for them.
pub fn turn_pixels(s: Size, px: &[u8], quarters: u8) -> Option<(Size, Vec<u8>)> {
    let q = quarters % 4;
    let to = if q % 2 == 1 { Size { w: s.h, h: s.w, ..s } } else { s };
    let (row, new_row) = (s.row(), to.row());
    let mut out = zeroes(to.bytes())?;
    for y in 0..to.h {
        let line = &mut out[y * new_row..][..new_row];
        for x in 0..to.w {
            let (from_x, from_y) = match q {
                0 => (x, y),
                1 => (y, s.h - 1 - x),
                2 => (s.w - 1 - x, s.h - 1 - y),
                _ => (s.w - 1 - y, x),
            };
            if s.bits >= 8 {
                let n = s.bits / 8;
                line[x * n..][..n].copy_from_slice(&px[from_y * row + from_x * n..][..n]);
            } else {
                // The first pixel lies in the highest bits.
                let v = px[from_y * row + from_x * s.bits / 8] >> (8 - s.bits - from_x * s.bits % 8) & ((1 << s.bits) - 1) as u8;
                line[x * s.bits / 8] |= v << (8 - s.bits - x * s.bits % 8);
            }
        }
    }
    Some((to, out))
}

/// What a filter foretells of a byte from the ones to the left, above and above left.
fn foretold(filter: u8, a: u8, b: u8, c: u8) -> u8 {
    match filter {
        1 => a,
        2 => b,
        3 => ((a as u16 + b as u16) / 2) as u8,
        4 => {
            let p = a as i16 + b as i16 - c as i16;
            let [pa, pb, pc] = [a, b, c].map(|v| (p - v as i16).abs());
            if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
        }
        _ => 0,
    }
}

/// The rows without their filters, which `data` has a number of before each.
fn plain(s: Size, mut data: Vec<u8>) -> Result<Vec<u8>, No> {
    let (row, n) = (s.row(), s.bits.div_ceil(8));
    for y in 0..s.h {
        // Row by row to the front: the place written to never passes the one read from.
        let from = y * (row + 1);
        let filter = data[from];
        if filter > 4 {
            return Err(No::Unfit);
        }
        data.copy_within(from + 1..from + 1 + row, y * row);
        let (above, line) = data.split_at_mut(y * row);
        let above = above.len().checked_sub(row).map(|i| &above[i..]);
        for x in 0..row {
            let up = |x: usize| above.map_or(0, |r| r[x]);
            let (a, c) = if x < n { (0, 0) } else { (line[x - n], up(x - n)) };
            line[x] = line[x].wrapping_add(foretold(filter, a, up(x), c));
        }
    }
    data.truncate(row * s.h);
    Ok(data)
}

/// The rows, each with the filter that leaves the smallest numbers (or none) and its number.
fn filtered(s: Size, px: &[u8], pays: bool) -> Option<Vec<u8>> {
    let (row, n) = (s.row(), s.bits.div_ceil(8));
    let mut out = Vec::new();
    out.try_reserve_exact((row + 1) * s.h).ok()?;
    let mut tried = vec![0; row];
    for (y, line) in px.chunks_exact(row).enumerate() {
        let above = (y > 0).then(|| &px[(y - 1) * row..][..row]);
        let up = |x: usize| above.map_or(0, |r| r[x]);
        let at = out.len();
        out.push(0);
        out.extend(line);
        let mut least = if pays { line.iter().map(|&v| (v as i8).unsigned_abs() as u64).sum() } else { 0u64 };
        for filter in 1..=4 {
            if least == 0 {
                break;
            }
            for x in 0..row {
                let (a, c) = if x < n { (0, 0) } else { (line[x - n], up(x - n)) };
                tried[x] = line[x].wrapping_sub(foretold(filter, a, up(x), c));
            }
            let sum = tried.iter().map(|&v| (v as i8).unsigned_abs() as u64).sum();
            if sum < least {
                least = sum;
                out[at] = filter;
                out[at + 1..].copy_from_slice(&tried);
            }
        }
    }
    Some(out)
}

/// As `compress_to_vec_zlib` of the library does it, which takes the memory for granted.
fn deflated(mut rows: &[u8]) -> Option<Vec<u8>> {
    let mut c = CompressorOxide::new(create_comp_flags_from_zip_params(6, 1, 0));
    let (mut out, mut at) = (zeroes(rows.len() / 2 + 64)?, 0);
    loop {
        let (status, taken, given) = compress(&mut c, rows, &mut out[at..], TDEFLFlush::Finish);
        (rows, at) = (&rows[taken..], at + given);
        match status {
            TDEFLStatus::Done => break,
            TDEFLStatus::Okay if at + 64 > out.len() => {
                let more = out.len();
                out.try_reserve_exact(more).ok()?;
                out.resize(2 * more, 0);
            }
            TDEFLStatus::Okay => {}
            _ => return None,
        }
    }
    out.truncate(at);
    Some(out)
}

/// The check sum of a block.
fn crc(parts: &[&[u8]]) -> u32 {
    const TABLE: [u32; 256] = {
        let (mut t, mut i) = ([0; 256], 0);
        while i < 256 {
            let (mut c, mut k) = (i as u32, 0);
            while k < 8 {
                c = if c & 1 == 1 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    !parts.iter().flat_map(|p| p.iter()).fold(!0, |c, &b| TABLE[(c as u8 ^ b) as usize] ^ (c >> 8))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use miniz_oxide::{deflate::compress_to_vec_zlib, inflate::decompress_to_vec_zlib_with_limit};

    pub fn block(name: &[u8], data: &[u8]) -> Vec<u8> {
        [&(data.len() as u32).to_be_bytes()[..], name, data, &crc(&[name, data]).to_be_bytes()].concat()
    }

    /// Pixels with no order in them, but always the same ones; what lies behind a row's end is 0.
    pub fn pixels(s: Size) -> Vec<u8> {
        let mut seed = 7u32;
        let mut px: Vec<u8> = (0..s.row() * s.h).map(|i| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            // Half of it smooth, so that every filter has its rows.
            if i / s.row() % 3 == 0 { (seed >> 16) as u8 } else { (i % s.row() * 3 + i / s.row()) as u8 }
        }).collect();
        let over = s.row() * 8 - s.w * s.bits;
        px.chunks_exact_mut(s.row()).for_each(|r| *r.last_mut().unwrap() &= !(((1u16 << over) - 1) as u8));
        px
    }

    /// The file of these pixels: `before` and `after` are whole blocks around the data, which comes
    /// in two pieces with a different filter for each row.
    pub fn file(s: Size, depth: u8, colour: u8, px: &[u8], before: &[u8], after: &[u8]) -> Vec<u8> {
        let (row, n) = (s.row(), s.bits.div_ceil(8));
        let mut rows = Vec::new();
        for (y, line) in px.chunks_exact(row).enumerate() {
            let filter = (y % 5) as u8;
            rows.push(filter);
            let up = |x: usize| if y > 0 { px[(y - 1) * row + x] } else { 0 };
            rows.extend((0..row).map(|x| line[x].wrapping_sub(if x < n { foretold(filter, 0, up(x), 0) } else { foretold(filter, line[x - n], up(x), up(x - n)) })));
        }
        let packed = compress_to_vec_zlib(&rows, 6);
        let (one, two) = packed.split_at(packed.len() / 2);
        let head = [&(s.w as u32).to_be_bytes()[..], &(s.h as u32).to_be_bytes(), &[depth, colour, 0, 0, 0]].concat();
        [SIGNATURE, &block(b"IHDR", &head), before, &block(b"IDAT", one), &block(b"IDAT", two), after, &block(b"IEND", b"")].concat()
    }

    pub fn blocks(mut f: &[u8]) -> Vec<(String, Vec<u8>)> {
        f = &f[8..];
        let mut out = Vec::new();
        while out.last().is_none_or(|b: &(String, Vec<u8>)| b.0 != "IEND") {
            let long = u32::from_be_bytes(*f.first_chunk().unwrap()) as usize;
            out.push((String::from_utf8_lossy(&f[4..8]).into(), f[8..8 + long].to_vec()));
            f = &f[12 + long..];
        }
        out
    }

    /// Every kind of colour and depth the format knows.
    pub const KINDS: [(u8, u8, usize); 15] = [(0, 1, 1), (0, 2, 2), (0, 4, 4), (0, 8, 8), (0, 16, 16), (3, 1, 1), (3, 2, 2), (3, 4, 4), (3, 8, 8), (2, 8, 24), (2, 16, 48), (4, 8, 16), (4, 16, 32), (6, 8, 32), (6, 16, 64)];

    #[test]
    fn pixels_go_where_they_belong() {
        // 1 2 3      4 1
        // 4 5 6  ->  5 2
        //            6 3
        let s = Size { w: 3, h: 2, bits: 8 };
        assert_eq!(turn_pixels(s, &[1, 2, 3, 4, 5, 6], 1), Some((Size { w: 2, h: 3, bits: 8 }, vec![4, 1, 5, 2, 6, 3])));
        assert_eq!(turn_pixels(s, &[1, 2, 3, 4, 5, 6], 2), Some((s, vec![6, 5, 4, 3, 2, 1])));
        assert_eq!(turn_pixels(s, &[1, 2, 3, 4, 5, 6], 3), Some((Size { w: 2, h: 3, bits: 8 }, vec![3, 6, 2, 5, 1, 4])));
        // The same picture with four bits for a pixel.
        assert_eq!(turn_pixels(Size { bits: 4, ..s }, &[0x12, 0x30, 0x45, 0x60], 1).unwrap().1, [0x41, 0x52, 0x63]);
    }

    #[test]
    fn every_kind_of_picture_is_turned_and_turned_back() {
        for (colour, depth, bits) in KINDS {
            let s = Size { w: 13, h: 9, bits };
            let px = pixels(s);
            let f = file(s, depth, colour, &px, &[], &[]);
            let (mut now, mut was) = (f.clone(), (s, px));
            for _ in 0..4 {
                now = turn(&now, 1).unwrap();
                was = turn_pixels(was.0, &was.1, 1).unwrap();
                let b = blocks(&now);
                let data = decompress_to_vec_zlib_with_limit(&b.iter().find(|b| b.0 == "IDAT").unwrap().1, 1 << 20).unwrap();
                assert_eq!(plain(was.0, data).unwrap(), was.1, "colour {colour}, depth {depth}");
                assert_eq!(b[0].1, [&(was.0.w as u32).to_be_bytes()[..], &(was.0.h as u32).to_be_bytes(), &[depth, colour, 0, 0, 0]].concat());
            }
            assert_eq!(now, turn(&f, 0).unwrap());
        }
    }

    #[test]
    fn every_other_block_stays_as_it_is() {
        let s = Size { w: 5, h: 4, bits: 8 };
        let before = [
            block(b"gAMA", &[0, 0, 0xB1, 0x8F]),
            block(b"iCCP", b"name\0\0what is in it matters to others"),
            block(b"PLTE", &(0..=255).flat_map(|v| [v, 255 - v, 7]).collect::<Vec<_>>()),
            block(b"tRNS", &[0, 128]),
            block(b"pHYs", &[0, 0, 0, 1, 0, 0, 0, 2, 1]),
            block(b"tEXt", b"Title\0A"),
        ].concat();
        let after = [block(b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0<x/>"), block(b"eXIf", b"II*\0"), block(b"prVt", b"mine")].concat();
        let mut f = file(s, 8, 3, &pixels(s), &before, &after);
        f.extend(b"behind the end");
        let new = turn(&f, 1).unwrap();
        let without = |f: &[u8]| blocks(f).into_iter().filter(|b| !matches!(&*b.0, "IDAT" | "IHDR" | "pHYs")).collect::<Vec<_>>();
        assert_eq!(without(&new), without(&f));
        assert_eq!(blocks(&new).iter().map(|b| &*b.0).collect::<Vec<_>>(), ["IHDR", "gAMA", "iCCP", "PLTE", "tRNS", "pHYs", "tEXt", "IDAT", "iTXt", "eXIf", "prVt", "IEND"]);
        assert_eq!(blocks(&new)[5].1, [0, 0, 0, 2, 0, 0, 0, 1, 1]);
        assert_eq!(blocks(&turn(&f, 2).unwrap())[5].1, [0, 0, 0, 1, 0, 0, 0, 2, 1]);
        assert!(new.ends_with(b"IEND\xAE\x42\x60\x82behind the end"));
    }

    #[test]
    fn what_cannot_be_done_for_sure_is_refused() {
        let s = Size { w: 5, h: 4, bits: 8 };
        let with = |b: Vec<u8>| turn(&file(s, 8, 0, &pixels(s), &b, &[]), 1);
        assert!(with(block(b"iDOT", &[0; 28])).is_ok_and(|f| blocks(&f).iter().all(|b| b.0 != "iDOT")));
        assert_eq!(with(block(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0])), Err(No::Several));
        // Unknown ones that hang on the data (a signature of it), or without which it cannot be read.
        assert_eq!(with(block(b"caBX", b"signed")), Err(No::Unfit));
        assert_eq!(with(block(b"CgBI", &[0; 4])), Err(No::Unfit));
        // Two pictures' data, a second head's fields, an interlaced one.
        assert_eq!(with([block(b"IDAT", b""), block(b"tEXt", b"")].concat()), Err(No::Unfit));
        for (at, v) in [(8, 3), (9, 5), (10, 1), (11, 1), (12, 1), (3, 0), (3, 6), (3, 4), (0, 0x7F)] {
            let mut f = file(s, 8, 0, &pixels(s), &[], &[]);
            f[16 + at] = v;
            let sum = crc(&[&f[12..29]]).to_be_bytes();
            f[29..33].copy_from_slice(&sum);
            assert_eq!(turn(&f, 1), Err(No::Unfit), "byte {at} of the head is {v}");
        }
    }

    #[test]
    fn where_there_is_no_memory_nothing_is_made() {
        assert_eq!((zeroes(3), zeroes(isize::MAX as usize)), (Some(vec![0; 3]), None));
        assert_eq!(turn_pixels(Size { w: 1 << 40, h: 1 << 20, bits: 8 }, &[], 1), None);
        // What does not get smaller, and next to nothing, are packed as the library does it.
        let mut seed = 1u32;
        let noise: Vec<u8> = (0..300_000).map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        }).collect();
        for rows in [&noise[..], &[0; 300_000], &noise[..1], &[]] {
            assert!(deflated(rows).unwrap() == compress_to_vec_zlib(rows, 6));
        }
    }

    #[test]
    fn cut_and_broken_files_are_no_danger() {
        let s = Size { w: 5, h: 4, bits: 8 };
        let f = file(s, 8, 0, &pixels(s), &block(b"tEXt", b"a\0b"), &[]);
        assert!(turn(&f, 1).is_ok());
        for cut in 0..f.len() {
            assert_eq!(turn(&f[..cut], 1), Err(No::Unfit));
        }
        // Every block has its sum: no broken byte goes unseen.
        for at in 0..f.len() {
            for v in [0, 0x7F, 0xFF] {
                if f[at] != v {
                    let mut bad = f.clone();
                    bad[at] = v;
                    assert_eq!(turn(&bad, 1), Err(No::Unfit), "byte {at}");
                }
            }
        }
    }
}
