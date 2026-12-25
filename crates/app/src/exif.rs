//! Which way up a JPEG is shown (EXIF, tag 274) and how to change that without touching the picture:
//! only bytes are read and written here. The files are foreign, so every place is checked first.
use std::ops::Range;

/// What of the file has to change.
#[derive(Debug, PartialEq)]
pub enum Change {
    /// It says already how it is held: this one byte.
    Byte(usize, u8),
    /// It does not say it yet: these bytes give way to a new block.
    Block(Range<usize>, Vec<u8>),
}

#[derive(Debug, PartialEq)]
pub enum No {
    /// The bytes end before the picture begins: they may be only the start of the file.
    Cut,
    /// The change would harm something else in the file, or the file is not what it should be.
    Unfit,
}

const ORIENTATION: u16 = 274;
const EXIF: &[u8] = b"Exif\0";
/// A block holds its own length in two bytes.
const BLOCK_MAX: usize = 0xFFFF;

/// The orientation `n` turned right by `quarters` more. The first row holds what comes of each of the
/// eight turned once: 2, 4, 5 and 7 are mirrored and go round the other way.
pub fn turned(n: u8, quarters: u8) -> u8 {
    let n = if (1..=8).contains(&n) { n } else { 1 };
    (0..quarters % 4).fold(n, |n, _| [6, 7, 8, 5, 2, 3, 4, 1][n as usize - 1])
}

/// What turns the picture of the JPEG that `file` is, or begins with, right by `quarters`.
pub fn turn(file: &[u8], quarters: u8) -> Result<Change, No> {
    let (mut fresh, mut linked) = (2, false);
    let mut at = 2;
    if file.get(..2).ok_or(No::Cut)? != [0xFF, 0xD8] {
        return Err(No::Unfit);
    }
    loop {
        let from = at;
        // A marker may have more than one FF before it.
        while *file.get(at + 1).ok_or(No::Cut)? == 0xFF && file[at] == 0xFF {
            at += 1;
        }
        let marker = file[at + 1];
        if file[at] != 0xFF || matches!(marker, 0 | 1 | 0xD0..=0xD9) {
            return Err(No::Unfit);
        }
        if marker == 0xDA {
            break;
        }
        let long = u16::from_be_bytes(file.get(at + 2..at + 4).ok_or(No::Cut)?.try_into().unwrap()) as usize;
        let block = at + 4..at + 2 + long;
        if long < 2 {
            return Err(No::Unfit);
        }
        let data = file.get(block.clone()).ok_or(No::Cut)?;
        match marker {
            0xE1 if data.starts_with(EXIF) && data.len() > EXIF.len() => {
                let tiff = block.start + EXIF.len() + 1;
                return match look(&file[tiff..block.end]).ok_or(No::Unfit)? {
                    Found::Here(i, n) => Ok(Change::Byte(tiff + i, turned(n, quarters))),
                    // The places of further pictures behind this one are counted from the block MPF.
                    Found::Not(_) if linked => Err(No::Unfit),
                    Found::Not(t) => segment(&t.with(turned(1, quarters))).map(|b| Change::Block(from..block.end, b)),
                };
            }
            0xE2 if data.starts_with(b"MPF\0") => linked = true,
            // Its own place is right after the JFIF block, which has to be the first.
            0xE0 if fresh == from => fresh = block.end,
            _ => {}
        }
        at = block.end;
    }
    let tiff = [b"II*\0\x08\0\0\0\x01\0", &entry(turned(1, quarters), true)[..], &[0; 4]].concat();
    segment(&tiff).map(|b| Change::Block(fresh..fresh, b))
}

/// The whole block with this TIFF text in it.
fn segment(tiff: &[u8]) -> Result<Vec<u8>, No> {
    let long = 2 + EXIF.len() + 1 + tiff.len();
    if long > BLOCK_MAX {
        return Err(No::Unfit);
    }
    Ok([&[0xFF, 0xE1], &(long as u16).to_be_bytes()[..], EXIF, &[0], tiff].concat())
}

/// A directory entry with the orientation.
fn entry(n: u8, little: bool) -> [u8; 12] {
    if little { [0x12, 1, 3, 0, 1, 0, 0, 0, n, 0, 0, 0] } else { [1, 0x12, 0, 3, 0, 0, 0, 1, 0, n, 0, 0] }
}

enum Found<'a> {
    /// The place of the byte, and what it says.
    Here(usize, u8),
    Not(Tiff<'a>),
}

struct Tiff<'a> {
    text: &'a [u8],
    little: bool,
    /// Where the entries of the first directory lie.
    entries: Range<usize>,
}

/// None: the block makes no sense, or says it in a way that only a program that reads it could know
/// the meaning of (twice, as another type).
fn look(text: &[u8]) -> Option<Found<'_>> {
    let little = match text.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let two = |at: usize| text.get(at..at + 2).map(|b| if little { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) });
    let head: [u8; 4] = text.get(4..8)?.try_into().ok()?;
    let dir = if little { u32::from_le_bytes(head) } else { u32::from_be_bytes(head) } as usize;
    let entries = dir.checked_add(2)?..dir + 2 + 12 * two(dir)? as usize;
    // The place of the next directory follows the entries.
    text.get(entries.start..entries.end + 4)?;
    let mut ours = entries.clone().step_by(12).filter(|&e| two(e) == Some(ORIENTATION));
    let Some(e) = ours.next() else { return Some(Found::Not(Tiff { text, little, entries })) };
    let n = u8::try_from(two(e + 8)?).ok()?;
    (ours.next().is_none() && text[e..e + 8] == entry(0, little)[..8]).then_some(Found::Here(e + 9 - little as usize, n))
}

impl Tiff<'_> {
    /// The text with a new first directory at its end, which also says the orientation. Everything
    /// else stays in its place: the maker's own notes hold offsets that nobody else knows of.
    fn with(&self, n: u8) -> Vec<u8> {
        let Tiff { text, little, entries } = self;
        let number = |e: &[u8]| if *little { u16::from_le_bytes([e[0], e[1]]) } else { u16::from_be_bytes([e[0], e[1]]) };
        let mut all: Vec<&[u8]> = text[entries.clone()].chunks_exact(12).collect();
        let ours = entry(n, *little);
        all.insert(all.iter().position(|e| number(e) > ORIENTATION).unwrap_or(all.len()), &ours);
        let mut out = text.to_vec();
        out.resize(text.len().next_multiple_of(2), 0);
        let (at, count) = (out.len() as u32, all.len() as u16);
        out[4..8].copy_from_slice(&if *little { at.to_le_bytes() } else { at.to_be_bytes() });
        out.extend(if *little { count.to_le_bytes() } else { count.to_be_bytes() });
        out.extend(all.concat());
        out.extend(&text[entries.end..entries.end + 4]);
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn apply(file: &[u8], c: &Change) -> Vec<u8> {
        let mut f = file.to_vec();
        match c {
            Change::Byte(at, n) => f[*at] = *n,
            Change::Block(r, b) => drop(f.splice(r.clone(), b.iter().copied())),
        }
        f
    }

    /// A JPEG as far as this reader goes: these blocks, then the picture.
    fn jpeg(blocks: &[(u8, &[u8])]) -> Vec<u8> {
        let mut f = vec![0xFF, 0xD8];
        for (m, data) in blocks {
            f.extend([0xFF, *m]);
            f.extend((data.len() as u16 + 2).to_be_bytes());
            f.extend(*data);
        }
        f.extend(b"\xFF\xDA\0\x04ab picture \xFF\xD9 and what follows it");
        f
    }

    /// Exif with a camera (tag 271, its name behind the directory), this orientation and an
    /// exposure (tag 33434), in either order of bytes.
    fn exif(n: Option<u8>, little: bool) -> Vec<u8> {
        let two = |v: u16| if little { v.to_le_bytes() } else { v.to_be_bytes() };
        let four = |v: u32| if little { v.to_le_bytes() } else { v.to_be_bytes() };
        let count = 2 + n.is_some() as u16;
        let end = 8 + 2 + 12 * count as u32 + 4;
        let mut t = Vec::new();
        t.extend(if little { *b"II*\0" } else { *b"MM\0*" });
        t.extend(four(8));
        t.extend(two(count));
        t.extend([&two(271)[..], &two(2), &four(5), &four(end)].concat());
        t.extend(n.iter().flat_map(|&n| entry(n, little)));
        t.extend([&two(33434)[..], &two(5), &four(1), &four(end + 6)].concat());
        t.extend(four(0));
        t.extend(b"Nikon\0\x01\0\0\0\x02\0\0\0!");
        [b"Exif\0\0", &t[..]].concat()
    }

    const JFIF: (u8, &[u8]) = (0xE0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0");

    #[test]
    fn turning_goes_round_and_back() {
        for n in 1..=8 {
            assert_eq!(turned(n, 4), n);
            assert_eq!(turned(turned(n, 1), 3), n);
            assert_eq!(turned(turned(n, 1), 1), turned(n, 2));
            assert!((1..4).all(|q| turned(n, q) != n && [2, 4, 5, 7].contains(&turned(n, q)) == [2, 4, 5, 7].contains(&n)));
        }
        assert_eq!((turned(1, 1), turned(0, 1), turned(200, 3)), (6, 6, 8));
    }

    #[test]
    fn where_the_orientation_is_said_one_byte_changes() {
        for little in [true, false] {
            for n in 0..=9 {
                let f = jpeg(&[JFIF, (0xE1, &exif(Some(n), little)), (0xE2, b"MPF\0 and pictures behind"), (0xDB, &[7; 60])]);
                let c = turn(&f, 1).unwrap();
                let Change::Byte(at, to) = c else { panic!("{c:?}") };
                assert_eq!((f[at], to), (n, turned(n, 1)), "little {little}, {n}");
                assert_eq!(turn(&apply(&f, &c), 3).unwrap(), Change::Byte(at, if n == 0 || n == 9 { 1 } else { n }));
            }
        }
    }

    #[test]
    fn a_block_without_it_gets_a_new_directory_and_keeps_every_other_byte() {
        for little in [true, false] {
            let old = exif(None, little);
            let f = jpeg(&[JFIF, (0xE1, &old), (0xE2, b"MPF\0 behind it"), (0xDB, &[7; 60])]);
            let c = turn(&f, 1).unwrap();
            let Change::Block(r, b) = &c else { panic!("{c:?}") };
            assert_eq!(*r, 20..20 + 4 + old.len());
            // What the entries point to lies where it did.
            assert_eq!((&b[4..14], &b[18..4 + old.len()]), (&old[..10], &old[14..]));
            let new = apply(&f, &c);
            assert_eq!((&new[..20], &new[20 + b.len()..]), (&f[..20], &f[r.end..]));
            let Some(Found::Here(at, 6)) = look(&b[10..]) else { panic!() };
            let dir = at - 8 - !little as usize - 12;
            // In order, as the format asks: the camera, the orientation, the exposure.
            assert_eq!((&b[10 + dir..][..12], &b[10 + dir + 24..][..16]), (&old[16..28], &old[28..44]));
            assert_eq!(b[10 + dir - 2..][..2], if little { [3, 0] } else { [0, 3] });
            assert!(matches!(turn(&new, 3), Ok(Change::Byte(_, 1))));
        }
    }

    /// Windows may see it turned already: only a copy made by Windows is sure to look the same.
    #[test]
    fn one_that_says_it_twice_or_wrongly_is_left_alone() {
        let base = exif(Some(6), true);
        assert!(turn(&jpeg(&[(0xE1, &base)]), 1).is_ok());
        let (mut twice, mut high, mut long, mut lost) = (base.clone(), base.clone(), base.clone(), base.clone());
        twice.copy_within(28..40, 40);
        high[37] = 1;
        long[30] = 4;
        lost[10] = 200;
        for (what, e) in [("twice", twice), ("a high byte", high), ("another type", long), ("no directory", lost)] {
            assert_eq!(turn(&jpeg(&[(0xE1, &e)]), 1), Err(No::Unfit), "{what}");
        }
    }

    #[test]
    fn a_file_without_the_block_gets_one_after_jfif() {
        let jfxx: (u8, &[u8]) = (0xE0, b"JFXX\0\x10small");
        let xmp: (u8, &[u8]) = (0xE1, b"http://ns.adobe.com/xap/1.0/\0<x/>");
        for (blocks, at) in [(vec![JFIF, xmp], 20), (vec![JFIF, jfxx, (0xE2, b"MPF\0 behind")], 35), (vec![xmp, JFIF], 2), (vec![], 2)] {
            let f = jpeg(&blocks);
            let c = turn(&f, 3).unwrap();
            assert!(matches!(&c, Change::Block(r, b) if *r == (at..at) && b.len() == 36), "{c:?}");
            let new = apply(&f, &c);
            assert_eq!((&new[..at], &new[at + 36..]), (&f[..at], &f[at..]));
            assert!(matches!(turn(&new, 0), Ok(Change::Byte(_, 8))));
        }
    }

    #[test]
    fn what_cannot_be_done_without_harm_is_refused() {
        // A longer block would move the pictures away from where MPF says they are.
        let f = jpeg(&[(0xE2, b"MPF\0 pictures"), (0xE1, &exif(None, true))]);
        assert_eq!(turn(&f, 1), Err(No::Unfit));
        // One byte moves nothing.
        assert!(matches!(turn(&jpeg(&[(0xE2, b"MPF\0 pictures"), (0xE1, &exif(Some(1), true))]), 1), Ok(Change::Byte(..))));
        // No room in the block for a second directory.
        let full = [&exif(None, true)[..], &vec![1; 65_460]].concat();
        assert_eq!(turn(&jpeg(&[(0xE1, &full)]), 1), Err(No::Unfit));
        assert_eq!(turn(b"\x89PNG\r\n\x1a\n and more", 1), Err(No::Unfit));
    }

    /// Whatever the bytes are, there is an answer, and a change lies inside the file.
    #[test]
    fn cut_and_broken_files_are_no_danger() {
        for little in [true, false] {
            for n in [None, Some(3)] {
                let f = jpeg(&[JFIF, (0xE1, &exif(n, little)), (0xDB, &[7; 20])]);
                let sos = f.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
                let full = turn(&f, 1);
                for cut in 0..f.len() {
                    let r = turn(&f[..cut], 1);
                    assert!(r == Err(No::Cut) || r == full, "cut at {cut} of {sos}: {r:?}");
                }
                for at in 0..sos {
                    for v in [0, 1, 0x7F, 0xFF] {
                        let mut bad = f.clone();
                        bad[at] = v;
                        match turn(&bad, 1) {
                            Ok(Change::Byte(i, _)) => assert!(i < f.len()),
                            Ok(Change::Block(r, _)) => assert!(r.start <= r.end && r.end <= f.len()),
                            Err(_) => {}
                        }
                    }
                }
            }
        }
    }
}
