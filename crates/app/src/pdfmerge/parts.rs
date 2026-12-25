//! What a PDF takes from the bytes of a JPEG and of a PNG.
use super::*;

pub const CUT: Failed = Unfit(BAD, "a cut picture");
/// So often a JPEG may go over its pixels; programs do it some ten times. Each time takes a tenth of a
/// second with the largest picture, also when nothing is told, and the decoder cannot be stopped.
const PASSES_MAX: usize = 100;

/// Refuses what Windows' decoders would show as far as it goes, and what would hold them up.
pub fn check(b: &[u8]) -> Res<()> {
    let most = match b {
        [0xFF, 0xD8, ..] => Some(passes(b)).filter(|p| p.1.is_some()).map(|p| p.0),
        [0x89, b'P', ..] => png(b, |_| ()).map(|_| 0),
        [b'G', b'I', b'F', ..] => gif(b).map(|_| 0),
        [b'I', b'I', 42, 0, ..] | [b'M', b'M', 0, 42, ..] => tiff(b),
        _ => Some(0),
    };
    must(most.ok_or(CUT)? <= PASSES_MAX, Unfit(LARGE, "passes"))
}

/// The parts of a JPEG to its end, which is one too (0xD9), or to where it is cut: the mark of each and
/// where it lies, a pass over the pixels with all its data.
fn marks(b: &[u8]) -> impl Iterator<Item = (u8, Range<usize>)> {
    // The next one: none that stands alone, no FF among the data and none of several.
    let next = |at: usize| b.get(at..)?.windows(2).position(|w| w[0] == 0xFF && !matches!(w[1], 0 | 1 | 0xD0..=0xD8 | 0xFF)).map(|i| at + i);
    let mut mark = next(0);
    std::iter::from_fn(move || {
        let at = mark.take()?;
        if b[at + 1] == 0xD9 {
            return Some((0xD9, at..at + 2));
        }
        let mut end = at + 2 + u16::from_be_bytes(*b[at + 2..].first_chunk()?) as usize;
        b.get(at..end)?;
        if b[at + 1] == 0xDA {
            end = next(end)?;
        }
        mark = next(end);
        Some((b[at + 1], at..end))
    })
}

/// How often a JPEG goes over its pixels, and where it ends, if it does.
fn passes(b: &[u8]) -> (usize, Option<usize>) {
    marks(b).fold((0, None), |n, (mark, at)| (n.0 + (mark == 0xDA) as usize, (mark == 0xD9).then_some(at.end)))
}

/// The picture in a JPEG and the number of its colours, 0 when a PDF cannot have it as it is. What a
/// camera or a program noted down, or put behind it as another picture, stays out. None: it is cut.
pub fn jpeg(b: &[u8]) -> Option<(Vec<u8>, u8)> {
    let (mut out, mut n, mut adobe, mut odd, mut end) = (vec![0xFF, 0xD8], 0, false, false, false);
    for (mark, at) in marks(b) {
        match &b[at.start + 1..at.end] {
            [0xEE, _, _, b'A', b'd', b'o', b'b', b'e', ..] => adobe = true,
            [0xE0..=0xEF | 0xFE, ..] => continue,
            // Eight bits, one or three colours. Red, green and blue as such are the exception.
            [0xC0..=0xC2, _, _, 8, _, _, _, _, k @ (1 | 3), ids @ ..] if n == 0 => (n, odd) = (*k, odd || !adobe && matches!(ids, [b'R', _, _, b'G', _, _, b'B', ..])),
            _ => odd |= !matches!(mark, 0xC4 | 0xD9 | 0xDA | 0xDB | 0xDD),
        }
        out.extend(&b[at]);
        end = mark == 0xD9;
    }
    end.then_some((out, if odd { 0 } else { n }))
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
    let (mut at, mut left, mut inside, mut most) = (number(4, 4)?, b.len(), b.len(), 0);
    // A decoder goes on to the end of a JPEG, however long it is said to be. No two pages share one, or
    // little could keep us here for long.
    let mut look = |from: usize| {
        let (n, end) = passes(b.get(from..)?);
        inside = inside.checked_sub(end.unwrap_or(b.len() - from))?;
        most = most.max(n);
        Some(())
    };
    while at > 0 {
        // Where it says where the strips or tiles begin and how long they are, for how many, and in how
        // many bytes each. They are read where they stand: a list of them would be longer than the file.
        let (count, mut lists, mut is_jpeg) = (number(at, 2)?, [(0, 0, 0); 2], false);
        for tag in (0..count).map(|i| at + 2 + 12 * i) {
            let (size, n) = (if number(tag + 2, 2)? == 3 { 2 } else { 4 }, number(tag + 4, 4)?);
            let which = match number(tag, 2)? {
                273 | 324 => 0,
                279 | 325 => 1,
                kind => {
                    is_jpeg |= kind == 259 && number(tag + 8, size)? == 7;
                    if kind == 513 {
                        look(number(tag + 8, size)?)?;
                    }
                    continue;
                }
            };
            left = left.checked_sub(n)?;
            (lists[which].1 == 0).then_some(())?;
            lists[which] = (if n * size > 4 { number(tag + 8, 4)? } else { tag + 8 }, n, size);
        }
        let [from, long] = lists;
        for i in 0..from.1 {
            let begin = number(from.0 + i * from.2, from.2)?;
            if i < long.1 {
                b.get(begin..begin + number(long.0 + i * long.2, long.2)?)?;
            }
            if is_jpeg {
                look(begin)?;
            }
        }
        left = left.checked_sub(count + 1)?;
        at = number(at + 2 + 12 * count, 4)?;
    }
    Some(most)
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
