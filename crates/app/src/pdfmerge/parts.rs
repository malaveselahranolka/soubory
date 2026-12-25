//! What a PDF takes from the bytes of a JPEG and of a PNG.

/// Windows' decoders show such a picture as far as it goes.
pub fn is_cut(b: &[u8]) -> bool {
    match b {
        [0xFF, 0xD8, ..] => jpeg(b).is_none(),
        [0x89, b'P', ..] => png(b).is_none(),
        [b'G', b'I', b'F', ..] => gif(b).is_none(),
        [b'I', b'I', 42, 0, ..] | [b'M', b'M', 0, 42, ..] => tiff(b).is_none(),
        _ => false,
    }
}

/// The picture in a JPEG and the number of its colours, 0 when a PDF cannot have it as it is. What a
/// camera or a program noted down, or put behind it as another picture, stays out. None: it is cut.
pub fn jpeg(b: &[u8]) -> Option<(Vec<u8>, u8)> {
    let (mut out, mut n, mut adobe, mut odd) = (vec![0xFF, 0xD8], 0, false, false);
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
            [0xDA, ..] => end = next(end)?,
            part => odd |= !matches!(part[0], 0xC4 | 0xDB | 0xDD),
        }
        out.extend(&b[at..end]);
        at = next(end)?;
    }
    out.extend([0xFF, 0xD9]);
    Some((out, if odd { 0 } else { n }))
}

/// The data of a PNG, in their pieces. None: it is cut.
pub fn png(b: &[u8]) -> Option<Vec<&[u8]>> {
    let (mut at, mut data) = (8, Vec::new());
    while b.get(at + 4..at + 8)? != b"IEND" {
        let part = b[at + 8..].get(..u32::from_be_bytes(*b[at..].first_chunk()?) as usize)?;
        data.extend((&b[at + 4..at + 8] == b"IDAT").then_some(part));
        at += part.len() + 12;
    }
    Some(data)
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

/// Whether the data of all pages of a TIFF are there. None: they are not, or the pages have no end.
fn tiff(b: &[u8]) -> Option<()> {
    let number = |at: usize, len: usize| {
        let (part, add) = (b.get(at..at + len)?, |n: usize, c: &u8| n << 8 | *c as usize);
        Some(if b[0] == b'M' { part.iter().fold(0, add) } else { part.iter().rev().fold(0, add) })
    };
    let (mut at, mut left) = (number(4, 4)?, b.len());
    while at > 0 {
        let (count, mut from, mut long) = (number(at, 2)?, Vec::new(), Vec::new());
        for tag in (0..count).map(|i| at + 2 + 12 * i) {
            // Where the strips or tiles begin, and how long they are.
            let to = match number(tag, 2)? {
                273 | 324 => &mut from,
                279 | 325 => &mut long,
                _ => continue,
            };
            let (size, n) = (if number(tag + 2, 2)? == 3 { 2 } else { 4 }, number(tag + 4, 4)?);
            left = left.checked_sub(n)?;
            let list = if n * size > 4 { number(tag + 8, 4)? } else { tag + 8 };
            *to = (0..n).map(|i| number(list + i * size, size)).collect::<Option<_>>()?;
        }
        from.iter().zip(&long).all(|(from, long)| from + long <= b.len()).then_some(())?;
        left = left.checked_sub(count + 1)?;
        at = number(at + 2 + 12 * count, 4)?;
    }
    Some(())
}
