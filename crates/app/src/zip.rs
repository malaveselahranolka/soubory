//! The members of a ZIP package, for the documents fm reads itself (docread.rs). Archives of the
//! user are listed by libarchive. The files may come from anywhere: every number in them is checked
//! before use, and memory is taken for what really comes out, never for what a header promises.
use miniz_oxide::inflate::TINFLStatus;
use miniz_oxide::inflate::core::{DecompressorOxide, decompress, inflate_flags::*};
use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};

/// The list of members is not read when it is larger.
const LIST_MAX: u64 = 64 << 20;

pub struct Zip<F> {
    file: F,
    /// By name in small letters, as parts of a package are compared.
    members: HashMap<String, Member>,
}

#[derive(Clone, Copy)]
struct Member {
    at: u64,
    packed: u64,
    method: u16,
    locked: bool,
}

#[derive(Debug)]
pub enum Bad {
    Unread(io::Error),
    /// Not a ZIP, cut off, or its data make no sense.
    Damaged,
    Locked,
}

impl From<io::Error> for Bad {
    fn from(e: io::Error) -> Bad {
        // The end of the file came too early: a download cut off, nothing the disk did.
        if e.kind() == io::ErrorKind::UnexpectedEof { Bad::Damaged } else { Bad::Unread(e) }
    }
}

fn number(b: &[u8], at: usize, bytes: usize) -> u64 {
    b.get(at..at + bytes).map_or(0, |b| b.iter().rev().fold(0, |n, &b| n << 8 | b as u64))
}

impl<F: Read + Seek> Zip<F> {
    pub fn open(mut file: F) -> Result<Zip<F>, Bad> {
        let size = file.seek(SeekFrom::End(0))?;
        // The end record is followed only by a comment of at most 64 KB; zip64 puts 20 bytes before it.
        let from = size.saturating_sub(22 + 65535 + 20);
        let tail = read_at(&mut file, from, size - from)?;
        let end = tail.windows(4).rposition(|w| w == b"PK\x05\x06").filter(|e| e + 22 <= tail.len()).ok_or(Bad::Damaged)?;
        let (mut len, mut start) = (number(&tail, end + 12, 4), number(&tail, end + 16, 4));
        let mut end_at = from + end as u64;
        if let Some(l) = end.checked_sub(20).filter(|&l| tail[l..].starts_with(b"PK\x06\x07")) {
            let at = number(&tail, l + 8, 8);
            let big = read_at(&mut file, at, 56)?;
            if !big.starts_with(b"PK\x06\x06") {
                return Err(Bad::Damaged);
            }
            (len, start, end_at) = (number(&big, 40, 8), number(&big, 48, 8), at);
        }
        if len > LIST_MAX || start.checked_add(len).is_none_or(|e| e > end_at) {
            return Err(Bad::Damaged);
        }
        // Something may have been put in front of the package; its own places do not count that.
        let shift = end_at - len - start;
        let list = read_at(&mut file, start + shift, len)?;
        let mut members = HashMap::new();
        let mut rest = &list[..];
        while rest.starts_with(b"PK\x01\x02") && rest.len() >= 46 {
            let (name, extra, comment) = (number(rest, 28, 2) as usize, number(rest, 30, 2) as usize, number(rest, 32, 2) as usize);
            if rest.len() < 46 + name + extra + comment {
                break;
            }
            let (mut packed, mut at) = (number(rest, 20, 4), number(rest, 42, 4));
            let mut x = &rest[46 + name..46 + name + extra];
            while x.len() >= 4 {
                let n = (number(x, 2, 2) as usize).min(x.len() - 4);
                if number(x, 0, 2) == 1 {
                    // Only the fields that did not fit into the record, in this order.
                    let mut k = 4 + if number(rest, 24, 4) == u32::MAX as u64 { 8 } else { 0 };
                    for field in [&mut packed, &mut at] {
                        if *field == u32::MAX as u64 && k + 8 <= 4 + n {
                            *field = number(x, k, 8);
                            k += 8;
                        }
                    }
                }
                x = &x[4 + n..];
            }
            let key = String::from_utf8_lossy(&rest[46..46 + name]).replace('\\', "/").to_lowercase();
            members.entry(key).or_insert(Member { at: at.saturating_add(shift), packed, method: number(rest, 10, 2) as u16, locked: number(rest, 8, 2) & 1 == 1 });
            rest = &rest[46 + name + extra + comment..];
        }
        if members.is_empty() { Err(Bad::Damaged) } else { Ok(Zip { file, members }) }
    }

    pub fn has(&self, name: &str) -> bool {
        self.members.contains_key(&name.to_lowercase())
    }

    /// A member's data, at most `max` bytes of it; `wanted` is asked now and then. True: there is
    /// more, or the rest is damaged. None: there is no such member.
    pub fn read(&mut self, name: &str, max: usize, wanted: &dyn Fn() -> bool) -> Result<Option<(Vec<u8>, bool)>, Bad> {
        let Some(&m) = self.members.get(&name.to_lowercase()) else { return Ok(None) };
        if m.locked {
            return Err(Bad::Locked);
        }
        // The sizes in the member's own header may be missing, its name and extra data may not.
        let head = read_at(&mut self.file, m.at, 30)?;
        if !head.starts_with(b"PK\x03\x04") {
            return Err(Bad::Damaged);
        }
        self.file.seek(SeekFrom::Start(m.at.saturating_add(30 + number(&head, 26, 2) + number(&head, 28, 2))))?;
        let mut packed = (&mut self.file).take(m.packed);
        let (mut out, cut) = match m.method {
            0 => {
                let mut out = Vec::new();
                packed.take(max as u64 + 1).read_to_end(&mut out)?;
                let short = (out.len() as u64) < m.packed;
                (out, short)
            }
            8 => unpack(&mut packed, max, wanted)?,
            _ => return Err(Bad::Damaged),
        };
        let cut = cut || out.len() > max;
        out.truncate(max);
        // Broken from its first byte on: nothing to show, and nothing to say it with.
        if out.is_empty() && cut { Err(Bad::Damaged) } else { Ok(Some((out, cut))) }
    }
}

fn read_at(f: &mut (impl Read + Seek), at: u64, len: u64) -> Result<Vec<u8>, Bad> {
    f.seek(SeekFrom::Start(at))?;
    let mut b = Vec::new();
    if (f.take(len).read_to_end(&mut b)? as u64) < len { Err(Bad::Damaged) } else { Ok(b) }
}

/// Inflates until the end, `max`, or the first error; what came out before that counts.
fn unpack(from: &mut impl Read, max: usize, wanted: &dyn Fn() -> bool) -> Result<(Vec<u8>, bool), Bad> {
    /// A step of output; the 32 KB before it stay in front, the unpacker looks back into them.
    const STEP: usize = 256 << 10;
    const BACK: usize = 32 << 10;
    let mut state = Box::new(DecompressorOxide::new());
    let mut input = vec![0; 64 << 10];
    let (mut have, mut used) = (0, 0);
    let mut out = Vec::new();
    let mut window = vec![0; BACK + STEP];
    let mut at = 0;
    loop {
        if used == have {
            (have, used) = (from.read(&mut input)?, 0);
        }
        let flags = TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF | if have == 0 { 0 } else { TINFL_FLAG_HAS_MORE_INPUT };
        let (status, took, gave) = decompress(&mut state, &input[used..have], &mut window, at, flags);
        used += took;
        out.extend_from_slice(&window[at..at + gave]);
        at += gave;
        match status {
            TINFLStatus::Done => return Ok((out, false)),
            TINFLStatus::NeedsMoreInput if have > 0 => {}
            TINFLStatus::HasMoreOutput => {
                window.copy_within(at - BACK..at, 0);
                at = BACK;
            }
            _ => return Ok((out, true)),
        }
        if out.len() > max || !wanted() {
            return Ok((out, true));
        }
    }
}

/// A package for tests, with the members as [`crate::docread`]'s tests name them.
#[cfg(test)]
pub fn pack(members: &[(&str, &[u8])]) -> Vec<u8> {
    let (mut out, mut list) = (Vec::new(), Vec::new());
    for (name, data) in members {
        let packed = miniz_oxide::deflate::compress_to_vec(data, 6);
        let at = out.len() as u32;
        // As Office writes it, with no sizes in front of the data (flag 8).
        out.extend_from_slice(b"PK\x03\x04\x14\0\x08\0\x08\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0");
        out.extend_from_slice(&[(name.len() as u16).to_le_bytes(), [0; 2]].concat());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&packed);
        list.extend_from_slice(b"PK\x01\x02\x14\0\x14\0\x08\0\x08\0\0\0\0\0\0\0\0\0");
        list.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        list.extend_from_slice(&(data.len() as u32).to_le_bytes());
        list.extend_from_slice(&(name.len() as u16).to_le_bytes());
        list.extend_from_slice(&[0; 12]);
        list.extend_from_slice(&at.to_le_bytes());
        list.extend_from_slice(name.as_bytes());
    }
    let (at, n) = (out.len() as u32, members.len() as u16);
    out.extend_from_slice(&list);
    out.extend_from_slice(b"PK\x05\x06\0\0\0\0");
    out.extend_from_slice(&[n.to_le_bytes(), n.to_le_bytes()].concat());
    out.extend_from_slice(&[(list.len() as u32).to_le_bytes(), at.to_le_bytes()].concat());
    out.extend_from_slice(&[0; 2]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn open(b: &[u8]) -> Result<Zip<Cursor<Vec<u8>>>, Bad> {
        Zip::open(Cursor::new(b.to_vec()))
    }

    fn noise(n: usize) -> Vec<u8> {
        let mut x = 1u32;
        (0..n)
            .map(|i| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                if i % 3 == 0 { b'a' } else { (x >> 24) as u8 }
            })
            .collect()
    }

    #[test]
    fn members_are_read_as_far_as_wanted() {
        let long = noise(900_000);
        let z = pack(&[("[Content_Types].xml", b"<a/>"), ("word/Document.xml", &long), ("prazdny", b"")]);
        let mut z = open(&z).unwrap();
        assert!(z.has("word/document.xml") && !z.has("word"));
        assert_eq!(z.read("[content_types].xml", 100, &|| true).unwrap().unwrap(), (b"<a/>".to_vec(), false));
        assert_eq!(z.read("word/document.xml", 1 << 20, &|| true).unwrap().unwrap(), (long.clone(), false));
        assert_eq!(z.read("word/document.xml", 900_000, &|| true).unwrap().unwrap(), (long.clone(), false));
        assert_eq!(z.read("word/document.xml", 500_001, &|| true).unwrap().unwrap(), (long[..500_001].to_vec(), true));
        assert_eq!(z.read("prazdny", 10, &|| true).unwrap().unwrap(), (Vec::new(), false));
        assert!(z.read("neni", 10, &|| true).unwrap().is_none());
        // Nobody waits any more: it ends after a step.
        assert!(z.read("word/document.xml", 1 << 20, &|| false).unwrap().unwrap().0.len() < 600_000);
    }

    #[test]
    fn a_bomb_stops_at_its_limit() {
        let b = pack(&[("bomba", &vec![b' '; 200 << 20])]);
        assert!(b.len() < 1 << 20);
        let (data, cut) = open(&b).unwrap().read("bomba", 1 << 20, &|| true).unwrap().unwrap();
        assert!(cut && data.len() == 1 << 20 && data.capacity() < 4 << 20);
    }

    /// The same package as zip64, with the sizes and places in the extra data.
    fn big(data: &[u8]) -> Vec<u8> {
        let packed = miniz_oxide::deflate::compress_to_vec(data, 6);
        let mut out = b"PK\x03\x04\x2d\0\0\0\x08\0\0\0\0\0\0\0\0\0\xff\xff\xff\xff\xff\xff\xff\xff\x01\0\x14\0a".to_vec();
        out.extend_from_slice(b"\x01\0\x10\0");
        out.extend_from_slice(&[(data.len() as u64).to_le_bytes(), (packed.len() as u64).to_le_bytes()].concat());
        out.extend_from_slice(&packed);
        let list = out.len() as u64;
        out.extend_from_slice(b"PK\x01\x02\x2d\0\x2d\0\0\0\x08\0\0\0\0\0\0\0\0\0\xff\xff\xff\xff\xff\xff\xff\xff\x01\0\x1c\0\0\0\0\0\0\0\0\0\0\0\xff\xff\xff\xffa");
        out.extend_from_slice(b"\x01\0\x18\0");
        out.extend_from_slice(&[(data.len() as u64).to_le_bytes(), (packed.len() as u64).to_le_bytes(), 0u64.to_le_bytes()].concat());
        let end = out.len() as u64;
        out.extend_from_slice(b"PK\x06\x06\x2c\0\0\0\0\0\0\0\x2d\0\x2d\0\0\0\0\0\0\0\0\0");
        out.extend_from_slice(&[1u64.to_le_bytes(), 1u64.to_le_bytes(), (end - list).to_le_bytes(), list.to_le_bytes()].concat());
        out.extend_from_slice(b"PK\x06\x07\0\0\0\0");
        out.extend_from_slice(&end.to_le_bytes());
        out.extend_from_slice(b"\x01\0\0\0PK\x05\x06\0\0\0\0\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\0\0");
        out
    }

    #[test]
    fn zip64_and_something_in_front() {
        let data = noise(5000);
        let b = big(&data);
        assert_eq!(open(&b).unwrap().read("a", 1 << 20, &|| true).unwrap().unwrap(), (data, false));
        let z = [b"MZ neco pred tim".to_vec(), pack(&[("a", b"obsah")])].concat();
        assert_eq!(open(&z).unwrap().read("A", 100, &|| true).unwrap().unwrap().0, b"obsah");
    }

    #[test]
    fn damaged_and_locked_packages_are_told_apart() {
        let z = pack(&[("a", &noise(3000)), ("b", b"b")]);
        for cut in [0, 3, 21, 100, z.len() / 2, z.len() - 1] {
            assert!(matches!(open(&z[..cut]), Err(Bad::Damaged)), "{cut}");
        }
        assert!(matches!(open(&noise(100_000)), Err(Bad::Damaged)));
        // The flag of a password stands in the list.
        let mut locked = z.clone();
        let list = locked.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        locked[list + 8] |= 1;
        assert!(matches!(open(&locked).unwrap().read("a", 100, &|| true), Err(Bad::Locked)));
        // Data that end too early: what came before is there, and it is said to be cut.
        let mut short = z.clone();
        short[list + 20..list + 24].copy_from_slice(&1500u32.to_le_bytes());
        let (data, cut) = open(&short).unwrap().read("a", 1 << 20, &|| true).unwrap().unwrap();
        assert!(cut && data.len() > 1000 && data.len() < 3000 && noise(3000).starts_with(&data));
        // Any byte wrong, in any place: an answer comes, whatever it is.
        for i in 0..z.len() {
            for v in [0x00, 0xff, z[i] ^ 0x10] {
                let mut b = z.clone();
                b[i] = v;
                if let Ok(mut z) = open(&b) {
                    let _ = z.read("a", 1 << 16, &|| true);
                }
            }
        }
        let b = big(b"abc");
        for i in 0..b.len() {
            for v in [0x00, 0x7f, 0xff] {
                let mut b = b.clone();
                b[i] = v;
                if let Ok(mut z) = open(&b) {
                    let _ = z.read("a", 1 << 16, &|| true);
                }
            }
        }
    }
}
