//! What a PDF takes from the bytes of a JPEG and of a PNG.
use super::*;

pub const CUT: Failed = Unfit(BAD, "a cut picture");
/// So often a JPEG may go over its pixels; programs do it some ten times. Each time takes a tenth of a
/// second with the largest picture, also when nothing is told, and the decoder cannot be stopped.
const PASSES_MAX: usize = 100;

/// Refuses what Windows' decoders would show as far as it goes, and what would hold them up.
pub fn check(b: &[u8]) -> Res<()> {
    let passes = match b {
        [0xFF, 0xD8, ..] => jpeg(b).map(|j| j.2),
        [0x89, b'P', ..] => png(b, |_| ()).map(|_| 0),
        [b'G', b'I', b'F', ..] => gif(b).map(|_| 0),
        [b'I', b'I', 42, 0, ..] | [b'M', b'M', 0, 42, ..] => tiff(b),
        _ => Some(0),
    };
    must(passes.ok_or(CUT)? <= PASSES_MAX, Unfit(LARGE, "passes"))
}

/// The picture in a JPEG, the number of its colours, 0 when a PDF cannot have it as it is, and how often
/// it goes over its pixels. What a camera or a program noted down, or put behind it as another picture,
/// stays out. None: it is cut.
pub fn jpeg(b: &[u8]) -> Option<(Vec<u8>, u8, usize)> {
    let (mut out, mut n, mut adobe, mut odd, mut passes) = (vec![0xFF, 0xD8], 0, false, false, 0);
    // The next mark: no restart, no FF among the data and none of several.
    let next = |at: usize| b.get(at..)?.windows(2).position(|w| w[0] == 0xFF && !matches!(w[1], 0 | 0xD0..=0xD8 | 0xFF)).map(|i| at + i);
    let mut at = next(0)?;
    while b[at + 1] != 0xD9 {
        let mut end = at + 2 + u16::from_be_bytes(*b[at + 2..].first_chunk()?) as usize;
        match b.get(at + 1..end)? {
            [0xEE, _, _, b'A', b'd', b'o', b'b', b'e', ..] => adobe = true,
            [0xE0..=0xEF | 0xFE, ..] => at = end,
            // Eight bits, one or three colours. Red, green and blue as such are the exception.
            [0xC0..=0xC2, _, _, 8, _, _, _, _, k @ (1 | 3), ids @ ..] if n == 0 => (n, odd) = (*k, odd || !adobe && matches!(ids, [b'R', _, _, b'G', _, _, b'B', ..])),
            [0xDA, ..] => (end, passes) = (next(end)?, passes + 1),
            part => odd |= !matches!(part[0], 0xC4 | 0xDB | 0xDD),
        }
        out.extend(&b[at..end]);
        at = next(end)?;
    }
    out.extend([0xFF, 0xD9]);
    Some((out, if odd { 0 } else { n }, passes))
}

/// The data of a PNG, piece by piece: there may be more of them than fit in memory. None: it is cut.
pub fn png<'a>(b: &'a [u8], mut data: impl FnMut(&'a [u8])) -> Option<()> {
    let mut at = 8;
    while b.get(at + 4..at + 8)? != b"IEND" {
        let part = b[at + 8..].get(..u32::from_be_bytes(*b[at..].first_chunk()?) as usize)?;
        if &b[at + 4..at + 8] == b"IDAT" {
            data(part);
        }
        at += part.len() + 12;
    }
    Some(())
}

/// Whether the first picture of a GIF is there to its end. None: it is not.
fn gif(b: &[u8]) -> Option<()> {
    let colours = |flags: u8| if flags & 0x80 != 0 { 6 << (flags & 7) } else { 0 };
    let mut at = 13 + colours(*b.get(10)?);
    loop {
        let kind = *b.get(at)?;
        at += match kind {
            b',' => 11 + colours(*b.get(at + 9)?),
            b'!' => 2,
            _ => 0,
        };
        // Its data, in pieces that say how long they are.
        while *b.get(at)? > 0 {
            at += 1 + b[at] as usize;
        }
        at += 1;
        if kind == b',' {
            return Some(());
        }
    }
}

/// Whether the data of all pages of a TIFF are there, and how often a JPEG in it goes over its pixels.
/// None: they are not, or the pages have no end.
fn tiff(b: &[u8]) -> Option<usize> {
    let number = |at: usize, len: usize| {
        let (part, add) = (b.get(at..at + len)?, |n: usize, c: &u8| n << 8 | *c as usize);
        Some(if b[0] == b'M' { part.iter().fold(0, add) } else { part.iter().rev().fold(0, add) })
    };
    let (mut at, mut left, mut inside, mut passes) = (number(4, 4)?, b.len(), b.len(), 0);
    while at > 0 {
        // Where it says where the strips or tiles begin and how long they are, for how many, and in how
        // many bytes each. They are read where they stand: a list of them would be longer than the file.
        let (count, mut lists, mut is_jpeg) = (number(at, 2)?, [(0, 0, 0); 2], false);
        for tag in (0..count).map(|i| at + 2 + 12 * i) {
            let which = match number(tag, 2)? {
                259 => {
                    is_jpeg = matches!(number(tag + 8, 2)?, 6 | 7);
                    continue;
                }
                273 | 324 => 0,
                279 | 325 => 1,
                _ => continue,
            };
            let (size, n) = (if number(tag + 2, 2)? == 3 { 2 } else { 4 }, number(tag + 4, 4)?);
            left = left.checked_sub(n)?;
            let list = if n * size > 4 { number(tag + 8, 4)? } else { tag + 8 };
            b.get(list..list + n * size)?;
            lists[which] = (list, n, size);
        }
        let [from, long] = lists;
        for i in 0..from.1.min(long.1) {
            let [from, long] = [from, long].map(|l| number(l.0 + i * l.2, l.2).unwrap_or(0));
            let data = b.get(from..from + long)?;
            if is_jpeg {
                // No two pages share these, or little could keep us here for long.
                inside = inside.checked_sub(long)?;
                passes = passes.max(data.windows(2).filter(|w| *w == b"\xFF\xDA").count());
            }
        }
        left = left.checked_sub(count + 1)?;
        at = number(at + 2 + 12 * count, 4)?;
    }
    Some(passes)
}

/// Undoes PNG's filters: each row says how it differs from the one above.
pub fn unfilter(b: &[u8], row: usize, pixel: usize) -> Vec<u8> {
    let mut out = vec![0; row];
    for line in b.chunks_exact(row + 1) {
        for (i, v) in line[1..].iter().enumerate() {
            let (up, left) = (out[out.len() - row], if i < pixel { 0 } else { out[out.len() - pixel] });
            let corner = if i < pixel { 0 } else { out[out.len() - row - pixel] };
            let nearest = [left, up, corner].into_iter().min_by_key(|v| (left as i32 + up as i32 - corner as i32 - *v as i32).abs());
            let add = [0, left, up, ((left as u16 + up as u16) / 2) as u8, nearest.unwrap_or(0)];
            out.push(v.wrapping_add(add.get(line[0] as usize).copied().unwrap_or(0)));
        }
    }
    out.split_off(row)
}
