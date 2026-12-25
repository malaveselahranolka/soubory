//! PDFs into one new PDF: [`look`] says what a file is, [`write`] makes the document.
//!
//! Objects stay the text they are written in, only the references in them change: nothing is lost by
//! reading it. Files may be made to harm, so every step is paid from the budget of the file
//! ([`Pdf::burn`]), nothing goes deeper than [`DEPTH_MAX`], and an error never quotes the file.
use crate::helper::Child;
use crate::shell::{self, ops};
use Failed::Unfit;
use miniz_oxide::inflate::{TINFLStatus, decompress_to_vec_zlib_with_limit};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque, hash_map::DefaultHasher};
use std::io::{self, BufWriter, Read, Write};
use std::{fs::File, hash::Hasher, ops::Range, os::windows::fs::MetadataExt, path::Path, path::PathBuf, time::Duration};

mod notes;
mod parts;
mod pictures;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Failed {
    Stopped,
    /// This file cannot be used: why, as a list says it, and what exactly is wrong, for a count.
    Unfit(&'static str, &'static str),
    /// Windows' error for the new file. Without rights for its folder it can be moved there later.
    Target(i32),
}

impl From<io::Error> for Failed {
    fn from(e: io::Error) -> Failed {
        Failed::Target(e.raw_os_error().unwrap_or(0))
    }
}

type Res<T> = Result<T, Failed>;
/// Asked again and again during the work; it may wait while the user has it paused.
type Stopped<'s> = &'s dyn Fn() -> bool;

const BAD: &str = "nejde přečíst";
const LARGE: &str = "příliš velké";

fn must(ok: bool, or: Failed) -> Res<()> {
    if ok { Ok(()) } else { Err(or) }
}

const FILE_MAX: usize = 512 << 20;
const ALL_MAX: usize = 1 << 30;
/// What one object is long, and what a table or an object stream unpacks to.
const TEXT_MAX: usize = 64 << 20;
const OBJECTS_MAX: usize = 2_000_000;
const PAGES_MAX: usize = 100_000;
const DEPTH_MAX: usize = 100;

/// How many pages a file makes, for a list. Reads all of it, so on a worker, with COM for pictures.
pub fn look(path: &Path, stopped: Stopped) -> Res<usize> {
    let b = read(path, FILE_MAX, stopped)?;
    if pictures::is_picture(path) { pictures::pages(&b) } else { Ok(Pdf::open(b, stopped)?.pages()?.len()) }
}

/// The new file, and what stays out: the number of the item and a word for [`notes::note`].
#[derive(Debug)]
pub struct Made {
    pub path: PathBuf,
    pub left: BTreeSet<(usize, &'static str)>,
}

/// Makes one document of the items, in their order, under the name of `target` or the next free one:
/// nothing is replaced. It gets its name only when both this reader and Windows' engine find in it
/// the pages of all items; else nothing is left of it. `step` hears before each item how many are
/// done, of how many, and its name. An error comes with the item's number, past the last for the new file.
pub fn write(items: &[PathBuf], target: &Path, step: &dyn Fn(usize, usize, &str), stopped: Stopped) -> Result<Made, (usize, Failed)> {
    let (dir, name, mut at) = (target.parent().unwrap_or(target), ops::name(target), 0);
    let (aside, file) = shell::open_aside(dir, &name).map_err(|e| (items.len(), e.into()))?;
    let work = || {
        let mut windows = engine()?;
        let (mut want, mut all) = (Vec::new(), 0);
        let mut doc = Doc::new(BufWriter::new(file), items.len())?;
        for (i, path) in items.iter().enumerate() {
            at = i;
            step(i, items.len(), &ops::name(path));
            let b = read(path, FILE_MAX, stopped)?;
            all += b.len();
            must(all <= ALL_MAX, Unfit(LARGE, "all files"))?;
            let title = path.file_stem().unwrap_or_default().to_string_lossy();
            want.extend(if pictures::is_picture(path) {
                doc.add_picture(&b, i, &title, stopped)?
            } else {
                doc.add(&mut Pdf::open(b, stopped)?, i, &title)?;
                sizes(&mut windows, path, stopped)?
            });
            must(want.len() == 2 * doc.pages, Unfit(BAD, "Windows sees other pages"))?;
        }
        at = items.len();
        doc.finish()?;
        doc.to.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        let seen = sizes(&mut windows, &aside, stopped)?;
        let ours = Pdf::open(read(&aside, 2 * ALL_MAX, stopped)?, stopped)?.pages()?.len();
        must(ours == doc.pages && seen.len() == want.len() && seen.iter().zip(&want).all(|(a, b)| (a - b).abs() < 0.5), Unfit(BAD, "the new file"))?;
        Ok(Made { path: shell::settle(&aside, dir, &name)?, left: doc.left })
    };
    work().map_err(|e| {
        let _ = std::fs::remove_file(&aside);
        (at, e)
    })
}

/// Windows' own engine, in its process.
fn engine() -> io::Result<Child> {
    #[cfg(test)]
    return Child::start_exe(&crate::helper::fm_beside_tests(), "--read-pdf", Some(2 << 30));
    #[cfg(not(test))]
    Child::start("--read-pdf", Some(2 << 30))
}

/// Width and height of each page, as Windows' engine sees them.
fn sizes(windows: &mut Child, path: &Path, stopped: Stopped) -> Res<Vec<f32>> {
    let m = std::fs::symlink_metadata(path).or(Err(Unfit(BAD, "the disk")))?;
    let lent = windows.lend(path, m.file_size(), m.last_write_time()).or(Err(Unfit(BAD, "the disk")))?;
    let answer = windows.ask(&format!("open {}", lent.handle()), Duration::from_secs(600), || !stopped());
    must(!stopped(), Failed::Stopped)?;
    let b = answer.ok().filter(|a| a.0 == 0).ok_or(Unfit(BAD, "Windows cannot open it"))?.1;
    Ok(b.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())
}

/// The bytes of a file, which is open only here. One that is only online is not fetched.
fn read(path: &Path, max: usize, stopped: Stopped) -> Res<Vec<u8>> {
    must(!crate::fsys::hung(path), Unfit(BAD, "the drive"))?;
    let (f, mut b) = (File::open(path).or(Err(Unfit(BAD, "the disk")))?, Vec::new());
    // The link, if it is one, and the file itself.
    for m in [std::fs::symlink_metadata(path), f.metadata()] {
        let m = m.or(Err(Unfit(BAD, "the disk")))?;
        must(!fm_fs::attrs::is_cloud_placeholder(m.file_attributes()), Unfit("jen v cloudu", "online"))?;
        must(m.len() <= max as u64, Unfit(LARGE, "the file"))?;
        b.try_reserve_exact(m.len() as usize + 1).or(Err(Unfit(LARGE, "memory")))?;
    }
    while b.len() <= max && (&f).take(1 << 20).read_to_end(&mut b).or(Err(Unfit(BAD, "the disk")))? > 0 {
        must(!stopped(), Failed::Stopped)?;
    }
    must(b.len() <= max, Unfit(LARGE, "the file")).map(|_| b)
}

/// Text and the place in it.
struct Lex<'a>(&'a [u8], usize);

impl<'a> Lex<'a> {
    /// A bracket, a string, a name, a number or a word, as it is written; empty at the end.
    fn token(&mut self) -> &'a [u8] {
        let (b, white) = (self.0, |c: u8| c == 0 || c.is_ascii_whitespace());
        let pass = |i: usize, over: &dyn Fn(u8) -> bool| b[i..].iter().position(|c| !over(*c)).map_or(b.len(), |n| i + n);
        let mut i = pass(self.1.min(b.len()), &white);
        while b.get(i) == Some(&b'%') {
            i = pass(pass(i, &|c| c != b'\n' && c != b'\r'), &white);
        }
        let from = i;
        match b[i..] {
            [] => {}
            [b'<', b'<', ..] | [b'>', b'>', ..] => i += 2,
            [b'<', ..] => i = pass(i, &|c| c != b'>') + 1,
            [b'(', ..] => {
                let (mut depth, mut plain) = (0, true);
                let end = |c: &u8| {
                    depth += if plain { (*c == b'(') as i64 - (*c == b')') as i64 } else { 0 };
                    plain = *c != b'\\' || !plain;
                    depth == 0
                };
                i = b[i..].iter().position(end).map_or(b.len(), |n| i + n + 1);
            }
            [b'[' | b']' | b'>' | b')' | b'{' | b'}', ..] => i += 1,
            _ => i = pass(i + 1, &|c| !white(c) && !b"[]<>(){}/%".contains(&c)),
        }
        self.1 = i.min(b.len());
        &b[from..self.1]
    }

    /// The same, with `12 0 R` as one.
    fn item(&mut self) -> &'a [u8] {
        let t = self.token();
        let end = self.1;
        if int(t).is_some() && int(self.token()).is_some() && self.token() == b"R" {
            return &self.0[end - t.len()..self.1];
        }
        self.1 = end;
        t
    }

    /// One whole value.
    fn value(&mut self) -> Option<&'a [u8]> {
        let (mut open, mut from) = (Vec::new(), None);
        loop {
            let t = self.item();
            let from = *from.get_or_insert(self.1 - t.len());
            match t {
                b"<<" | b"[" if open.len() < DEPTH_MAX => open.push(t[0]),
                b">>" => (open.pop() == Some(b'<')).then_some(())?,
                b"]" => (open.pop() == Some(b'[')).then_some(())?,
                b"true" | b"false" | b"null" | [b'/' | b'+' | b'-' | b'.' | b'0'..=b'9', ..] | [b'<', .., b'>'] | [b'(', .., b')'] => {}
                _ => return None,
            }
            if open.is_empty() {
                return Some(&self.0[from..self.1]);
            }
        }
    }
}

fn int(raw: &[u8]) -> Option<u64> {
    std::str::from_utf8(raw).ok()?.parse().ok()
}

fn reference(raw: &[u8]) -> Option<u32> {
    int(Lex(raw.strip_suffix(b"R")?, 0).token()).map(|n| n as u32)
}

/// A name without its slash. `/A#42` is `/AB`.
fn name(raw: &[u8]) -> Vec<u8> {
    let (mut out, mut rest) = (Vec::new(), raw.strip_prefix(b"/").unwrap_or(raw));
    while let [c, after @ ..] = rest {
        let code = after.get(..2).filter(|_| *c == b'#').and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        out.push(code.unwrap_or(*c));
        rest = &after[if code.is_some() { 2 } else { 0 }..];
    }
    out
}

/// What a string or a name stands for: `(\101)`, `<41>` and `/#41` are one.
fn meant(raw: &[u8]) -> Vec<u8> {
    if let [b'<', hex @ .., b'>'] = raw {
        let hex: Vec<_> = hex.iter().filter_map(|c| (*c as char).to_digit(16)).collect();
        return hex.chunks(2).map(|h| (h[0] << 4 | h.get(1).unwrap_or(&0)) as u8).collect();
    }
    let [b'(', rest @ .., b')'] = raw else { return name(raw) };
    let (mut out, mut rest) = (Vec::new(), rest);
    while let [c, after @ ..] = rest {
        let octal = after.iter().take(3).take_while(|d| (b'0'..=b'7').contains(d)).count();
        let (b, used) = match (c, after) {
            (b'\\', _) if octal > 0 => (Some(after[..octal].iter().fold(0, |n: u8, d| n << 3 | (d - b'0'))), octal),
            (b'\\', [b'\r' | b'\n', ..]) => (None, 1 + after.starts_with(b"\r\n") as usize),
            (b'\\', [d, ..]) => (Some(b"nrtbf".iter().position(|k| k == d).map_or(*d, |i| b"\n\r\t\x08\x0C"[i])), 1),
            (b'\r', _) => (Some(b'\n'), after.starts_with(b"\n") as usize),
            _ => (Some(*c), 0),
        };
        out.extend(b);
        rest = &after[used..];
    }
    out
}

/// Keys and values as they are written, no more than fit in memory; nothing when it is no dictionary.
fn dict(raw: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut l = Lex(raw.strip_prefix(b"<<").unwrap_or_default(), 0);
    std::iter::from_fn(|| Some((l.token(), l.value()?)).filter(|e| e.0.starts_with(b"/"))).take(OBJECTS_MAX).collect()
}

fn array(raw: &[u8]) -> Vec<&[u8]> {
    let mut l = Lex(raw.strip_prefix(b"[").unwrap_or_default(), 0);
    std::iter::from_fn(|| l.value()).take(OBJECTS_MAX).collect()
}

/// What a dictionary says under a key. Empty when it says nothing: that is no value of any kind.
fn get<'a>(raw: &'a [u8], key: &str) -> &'a [u8] {
    dict(raw).into_iter().rfind(|e| name(e.0) == key.as_bytes()).map(|e| e.1).filter(|v| *v != b"null").unwrap_or_default()
}

/// The object stream it is in, or 0 and its place in the file. None: free.
type Place = Option<(u32, u64)>;
/// Its text, and where the data of a stream begin.
type Object = (Vec<u8>, Option<usize>);

struct Pdf<'s> {
    b: Vec<u8>,
    /// What stands before the header, when the tables do not count it.
    shift: u64,
    table: HashMap<u32, Place>,
    from_streams: HashMap<u32, Vec<u8>>,
    budget: usize,
    stopped: Stopped<'s>,
    catalog: Vec<u8>,
}

impl<'s> Pdf<'s> {
    fn open(b: Vec<u8>, stopped: Stopped<'s>) -> Res<Pdf<'s>> {
        let last = |from: usize, to: usize, w: &[u8]| b[from..to.min(b.len())].windows(w.len()).rposition(|x| x == w).map(|i| from + i);
        let head = last(0, 1024, b"%PDF-").ok_or(Unfit(BAD, "no header"))?;
        let end = last(b.len().saturating_sub(2048), b.len(), b"startxref").ok_or(Unfit(BAD, "no startxref"))?;
        let start = int(Lex(&b, end + 9).token()).ok_or(Unfit(BAD, "no startxref"))?;
        let budget = (1 << 30) + 2 * b.len();
        let mut p = Pdf { b, shift: 0, table: HashMap::new(), from_streams: HashMap::new(), budget, stopped, catalog: Vec::new() };
        if head > 0 && p.section(start).is_err() {
            p.shift = head as u64;
        }
        // The newest table first: what stands there counts.
        let (mut next, mut seen, mut newest, mut hidden) = (Some(start), HashSet::new(), None, (None, HashMap::new()));
        while let Some(at) = next.filter(|at| seen.insert(*at)) {
            let (trailer, own) = p.section(at)?;
            must(get(&trailer, "Encrypt").is_empty(), Unfit("zabezpečené", "Encrypt"))?;
            let other = |key| Some(get(&trailer, key)).filter(|v| !v.is_empty()).map(|v| int(v).ok_or(Unfit(BAD, "a table"))).transpose();
            next = other("Prev")?;
            // In a file for old readers too the table calls free, or leaves out, what only a stream
            // knows. One that programs copied with the trailer belongs to the oldest that names it.
            let (stream, mut newer) = (other("XRefStm")?, HashMap::new());
            if stream != hidden.0 {
                let rows = stream.map(|at| p.section(at)).transpose()?.unwrap_or_default().1;
                newer = std::mem::replace(&mut hidden, (stream, rows.into_iter().filter(|r| r.1.is_some()).collect())).1;
            }
            for (n, place) in newer.into_iter().chain(own.into_iter().filter(|r| r.1.is_some() || !hidden.1.contains_key(&r.0))) {
                p.table.entry(n).or_insert(place);
            }
            must(p.table.len() + hidden.1.len() <= OBJECTS_MAX, Unfit(LARGE, "objects"))?;
            newest.get_or_insert(trailer);
        }
        for (n, place) in hidden.1 {
            p.table.entry(n).or_insert(place);
        }
        // Neither the streams that objects lie in nor their lengths lie in one again.
        for stream in p.table.values().flatten().map(|at| at.0).filter(|n| *n > 0).collect::<BTreeSet<_>>() {
            let o = p.load(stream)?;
            let (text, first, count) = (p.unpack(&o)?, int(&p.find(&o.0, "First")?).unwrap_or(0), int(&p.find(&o.0, "N")?));
            let mut head = Lex(&text, 0);
            for _ in 0..count.unwrap_or(0) {
                let Some((n, from)) = int(head.token()).zip(int(head.token())) else { break };
                if p.table.get(&(n as u32)) == Some(&Some((stream, 0))) {
                    let mut l = Lex(&text, first.saturating_add(from).min(text.len() as u64) as usize);
                    let (at, v) = (l.1, l.value().ok_or(Unfit(BAD, "an object in a stream"))?);
                    // Also for the blanks before it: many may begin with the same.
                    p.burn(l.1 - at)?;
                    p.from_streams.insert(n as u32, v.to_vec());
                }
            }
        }
        p.catalog = p.find(&newest.unwrap_or_default(), "Root")?;
        must(get(&p.catalog, "NeedsRendering") != b"true", Unfit("dynamický formulář", "NeedsRendering"))?;
        must(get(&p.catalog, "Collection").is_empty(), Unfit("portfolio", "Collection"))?;
        Ok(p)
    }

    /// Pays for work with `n` bytes, and asks about every megabyte whether to go on.
    fn burn(&mut self, n: usize) -> Res<()> {
        let left = self.budget.checked_sub(n + 100).ok_or(Unfit(LARGE, "too much work"))?;
        let ask = left >> 20 != std::mem::replace(&mut self.budget, left) >> 20;
        must(!ask || !(self.stopped)(), Failed::Stopped)
    }

    fn lex(&self, at: u64) -> Lex<'_> {
        Lex(&self.b, at.saturating_add(self.shift).min(self.b.len() as u64) as usize)
    }

    /// One table, and the dictionary that belongs to it.
    fn section(&mut self, at: u64) -> Res<(Vec<u8>, Vec<(u32, Place)>)> {
        let (mut l, mut all) = (self.lex(at), Vec::new());
        let from = l.1;
        if l.token() == b"xref" {
            let mut t = l.token();
            while t != b"trailer" {
                let (first, count) = int(t).zip(int(l.token())).ok_or(Unfit(BAD, "a table"))?;
                for n in 0..count {
                    let (at, _, kind) = (int(l.token()).ok_or(Unfit(BAD, "a table"))?, l.token(), l.token());
                    all.push((first.wrapping_add(n) as u32, (kind == b"n" && at > 0).then_some((0, at))));
                    must(all.len() <= OBJECTS_MAX, Unfit(LARGE, "objects"))?;
                }
                t = l.token();
            }
            let trailer = l.value().ok_or(Unfit(BAD, "a trailer"))?.to_vec();
            return self.burn(l.1 - from).map(|_| (trailer, all));
        }
        let (_, o) = self.object_at(at)?;
        let (d, b) = (&o.0, self.unpack(&o)?);
        let numbers = |key| array(get(d, key)).into_iter().filter_map(int).collect::<Vec<_>>();
        let [a, v, c] = numbers("W")[..] else { return Err(Unfit(BAD, "a table without widths")) };
        let (a, v, c) = (a.min(8) as usize, v.min(8) as usize, c.min(8) as usize);
        let parts = Some(numbers("Index")).filter(|p| !p.is_empty()).unwrap_or_else(|| vec![0, int(get(d, "Size")).unwrap_or(0)]);
        let numbers = parts.chunks_exact(2).flat_map(|p| (0..p[1]).map(|n| p[0].wrapping_add(n) as u32));
        let number = |b: &[u8]| b.iter().fold(0u64, |n, b| n << 8 | *b as u64);
        let rows = b.chunks_exact((a + v + c).max(1)).take(OBJECTS_MAX + 1);
        all.extend(numbers.zip(rows).map(|(n, row)| match (if a == 0 { 1 } else { number(&row[..a]) }, number(row.get(a..a + v).unwrap_or_default())) {
            (1, at) => (n, Some((0, at))),
            (2, stream) => (n, Some((stream as u32, 0))),
            _ => (n, None),
        }));
        Ok((o.0, all))
    }

    fn object_at(&mut self, at: u64) -> Res<(u64, Object)> {
        let mut l = self.lex(at);
        let (from, n, _, word) = (l.1, int(l.token()), l.token(), l.token());
        let n = n.filter(|_| word == b"obj").ok_or(Unfit(BAD, "an object is not where the table says"))?;
        let text = l.value().ok_or(Unfit(BAD, "an object"))?;
        must(text.len() <= TEXT_MAX, Unfit(LARGE, "an object"))?;
        let line_end = |b: &[u8]| if b.starts_with(b"\r\n") { 2 } else { b.starts_with(b"\n") as usize };
        let data = (l.token() == b"stream").then(|| l.1 + line_end(&self.b[l.1..]));
        let found = (n, (text.to_vec(), data));
        self.burn(l.1 - from).map(|_| found)
    }

    /// Null when no table knows it, as the format wants it.
    fn load(&mut self, n: u32) -> Res<Object> {
        if let Some(Some((0, at))) = self.table.get(&n) {
            let (m, o) = self.object_at(*at)?;
            return must(m == n as u64, Unfit(BAD, "another object is where the table says")).map(|_| o);
        }
        must(self.from_streams.contains_key(&n) || self.table.get(&n).copied().flatten().is_none(), Unfit(BAD, "an object is not in its stream"))?;
        let text = self.from_streams.get(&n).cloned().unwrap_or(b"null".to_vec());
        self.burn(text.len()).map(|_| (text, None))
    }

    /// The value, fetched when only a reference to it is written.
    fn real(&mut self, raw: &[u8]) -> Res<Vec<u8>> {
        let mut v = raw.to_vec();
        for _ in 0..8 {
            let Some(n) = reference(&v) else { return Ok(v) };
            v = self.load(n)?.0;
        }
        Err(Unfit(BAD, "a reference goes round"))
    }

    /// [`get`] and [`Pdf::real`].
    fn find(&mut self, raw: &[u8], key: &str) -> Res<Vec<u8>> {
        self.real(get(raw, key))
    }

    fn data(&mut self, o: &Object) -> Res<Range<usize>> {
        let at = o.1.ok_or(Unfit(BAD, "no stream"))?;
        let len = int(&self.find(&o.0, "Length")?);
        let end = len.and_then(|n| at.checked_add(n as usize)).filter(|e| *e <= self.b.len()).ok_or(Unfit(BAD, "a stream without its length"))?;
        let after = &self.b[end..self.b.len().min(end + 20)];
        must(Lex(after, 0).token().starts_with(b"endstream"), Unfit(BAD, "a stream of another length")).map(|_| at..end)
    }

    /// The data of a table or an object stream.
    fn unpack(&mut self, o: &Object) -> Res<Vec<u8>> {
        let at = self.data(o)?;
        self.burn(at.len())?;
        // Either may be a list of one.
        let mut one = |key| self.find(&o.0, key).and_then(|v| self.real(array(&v).first().unwrap_or(&&v[..])));
        let (filter, how) = (one("Filter")?, one("DecodeParms")?);
        let why = |s| if s == TINFLStatus::HasMoreOutput { Unfit(LARGE, "an unpacked stream") } else { Unfit(BAD, "packed data") };
        let b = match &name(&filter)[..] {
            b"" => self.b[at].to_vec(),
            b"FlateDecode" => decompress_to_vec_zlib_with_limit(&self.b[at], TEXT_MAX.min(self.budget)).map_err(|e| why(e.status))?,
            _ => return Err(Unfit(BAD, "a filter")),
        };
        // What it unpacks to stays in memory, so it costs more.
        self.burn(4 * b.len())?;
        let of = |key, or| int(get(&how, key)).unwrap_or(or);
        let pixel = of("Colors", 1).saturating_mul(of("BitsPerComponent", 8));
        let row = of("Columns", 1).saturating_mul(pixel).div_ceil(8);
        match of("Predictor", 1) {
            1 => Ok(b),
            10..=15 if (1..=b.len() as u64).contains(&row) => Ok(unfilter(&b, row as usize, (pixel / 8).max(1) as usize)),
            _ => Err(Unfit(BAD, "a predictor")),
        }
    }

    /// What a value says with all that it leads to, whatever the numbers of the objects, as one number.
    fn print(&mut self, raw: &[u8]) -> Res<u64> {
        let (mut all, mut met, mut next) = (DefaultHasher::new(), HashMap::new(), vec![raw.to_vec()]);
        while let Some(text) = next.pop() {
            let mut l = Lex(&text, 0);
            while let part @ [_, ..] = l.item() {
                let (new, n) = (met.len(), reference(part));
                let before = n.map_or(new, |n| *met.entry(n).or_insert(new));
                all.write(&if n.is_some() { before.to_le_bytes().to_vec() } else { [part, b" "].concat() });
                let Some(o) = n.filter(|_| before == new).map(|n| self.load(n)).transpose()? else { continue };
                let data = o.1.map(|_| self.data(&o)).transpose()?.unwrap_or(0..0);
                self.burn(data.len())?;
                all.write(&self.b[data]);
                next.push(o.0);
            }
        }
        Ok(all.finish())
    }

    /// The ends of a tree in their order: each as it is named in it, and what it says.
    fn leaves(&mut self, top: &[u8]) -> Res<Vec<(Vec<u8>, Vec<u8>)>> {
        let (mut all, mut seen, mut next) = (Vec::new(), HashSet::new(), vec![top.to_vec()]);
        while let Some(raw) = next.pop() {
            let o = self.real(&raw)?;
            let kids = self.find(&o, "Kids")?;
            self.burn(raw.len() + kids.len())?;
            must(kids.is_empty() || seen.insert(raw.clone()), Unfit(BAD, "a tree goes round"))?;
            next.extend(array(&kids).into_iter().rev().map(<[u8]>::to_vec));
            all.extend(kids.is_empty().then_some((raw, o)));
            must(next.len() + all.len() <= PAGES_MAX, Unfit(LARGE, "pages"))?;
        }
        Ok(all)
    }

    fn pages(&mut self) -> Res<Vec<u32>> {
        let leaves = self.leaves(&get(&self.catalog, "Pages").to_vec())?;
        let pages: Vec<_> = leaves.iter().filter(|l| l.1.starts_with(b"<<")).filter_map(|l| reference(&l.0)).collect();
        // The new tree refers to the root of this one.
        must(!pages.is_empty() && reference(get(&self.catalog, "Pages")).is_some(), Unfit(BAD, "no pages")).map(|_| pages)
    }
}

/// Undoes PNG's filters: each row says how it differs from the one above.
fn unfilter(b: &[u8], row: usize, pixel: usize) -> Vec<u8> {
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

/// Object 1 is the catalog, 2 the page tree, 3 the bookmarks; those of the files follow, then the
/// fields above their forms.
struct Doc<W: Write> {
    to: W,
    at: u64,
    /// Where each object begins, by its number; 0 when there is none.
    places: Vec<u64>,
    files: usize,
    trees: String,
    pages: usize,
    forms: String,
    /// By name, with their [`Pdf::print`], for viewers look for those of all fields in one place.
    fonts: BTreeMap<Vec<u8>, (Vec<u8>, u64)>,
    /// From which page on the pages are numbered how, and whether that is more than 1 to the last.
    labels: (BTreeMap<usize, Vec<u8>>, bool),
    /// What the catalog says of colours for print, and the print of that while all files say the same, or 0.
    colours: (Vec<u8>, u64),
    /// All forms want their fields drawn anew by the viewer, which does it for all or none.
    fill: bool,
    /// All, those not to be seen, and rules by which some are seen only on paper.
    layers: [Vec<u8>; 3],
    left: BTreeSet<(usize, &'static str)>,
    /// Of the file being copied: its number, its pages, also in their order, and places by strings and by names.
    file: usize,
    own: HashSet<u32>,
    order: Vec<u32>,
    names: [HashMap<Vec<u8>, Vec<u8>>; 2],
    /// What fonts of its form are called now, when another font had their name.
    called: HashMap<Vec<u8>, Vec<u8>>,
    /// Its objects' new numbers. True: a page, a note on it, a field, a bookmark or a list of them.
    new: HashMap<u32, (u32, bool)>,
    queue: VecDeque<u32>,
    /// What an object says in the new document instead.
    more: HashMap<u32, Vec<u8>>,
}

impl<W: Write> Doc<W> {
    fn new(to: W, files: usize) -> Res<Doc<W>> {
        let (left, file, own, order, names, called, new, queue, more, layers, fonts, labels) = Default::default();
        let mut d = Doc { to, at: 0, places: vec![0; 4 + 2 * files], files, trees: String::new(), pages: 0, forms: String::new(), fonts, labels, colours: Default::default(), fill: true, layers, left, file, own, order, names, called, new, queue, more };
        d.write(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n").map(|_| d)
    }

    fn write(&mut self, b: &[u8]) -> Res<()> {
        self.at += b.len() as u64;
        Ok(self.to.write_all(b)?)
    }

    fn put(&mut self, n: u32, parts: &[&[u8]]) -> Res<()> {
        self.places[n as usize] = self.at;
        self.write(format!("{n} 0 obj\n").as_bytes())?;
        parts.iter().try_for_each(|p| self.write(p))?;
        self.write(b"\nendobj\n")
    }

    /// The new number of an object, which will be copied.
    fn refer(&mut self, old: u32, linked: bool) -> u32 {
        // A link may lead to a page before its tree does.
        let (linked, next) = (linked || self.own.contains(&old), self.places.len() as u32);
        let e = self.new.entry(old).or_insert((next, linked));
        e.1 |= linked;
        if e.0 == next {
            self.places.push(0);
            self.queue.push_back(old);
        }
        e.0
    }

    /// A value with the new numbers.
    fn value(&mut self, raw: &[u8], linked: bool) -> Vec<u8> {
        let (mut t, mut l) = (Vec::new(), Lex(raw, 0));
        while let part @ [_, ..] = l.item() {
            t.push(b' ');
            match reference(part) {
                Some(old) => t.extend(format!("{} 0 R", self.refer(old, linked)).bytes()),
                None => t.extend(part),
            }
        }
        t
    }

    /// The same for an object, or for what stands where a page, a note, a field or a bookmark, or a
    /// list of them, may stand written out.
    fn whole(&mut self, pdf: &mut Pdf, raw: &[u8], more: &[u8], linked: bool) -> Res<Vec<u8>> {
        if raw.starts_with(b"<<") {
            return self.entries(pdf, raw, more, linked);
        }
        let Some(list) = raw.strip_prefix(b"[").filter(|_| linked) else { return Ok(self.value(raw, linked)) };
        let (mut t, mut l) = (b"[".to_vec(), Lex(list, 0));
        while let Some(v) = l.value() {
            t.extend(self.whole(pdf, v, more, true)?);
        }
        t.push(b']');
        pdf.burn(raw.len()).map(|_| t)
    }

    /// A dictionary with the new numbers. What `more` says counts instead, and null leaves it out.
    fn entries(&mut self, pdf: &mut Pdf, raw: &[u8], more: &[u8], linked: bool) -> Res<Vec<u8>> {
        pdf.burn(raw.len())?;
        let more = [b"<<", more, b">>"].concat();
        let (instead, mut t, mut l) = (dict(&more), b"<<".to_vec(), Lex(raw.strip_prefix(b"<<").unwrap_or_default(), 0));
        while let Some(k) = Some(l.token()).filter(|k| !matches!(*k, b">>" | b"")) {
            let v = l.value().filter(|_| k.starts_with(b"/")).ok_or(Unfit(BAD, "a dictionary"))?;
            let v = match &name(k)[..] {
                key if instead.iter().any(|m| name(m.0) == key) => continue,
                // Scripts, the structure and threads of the whole document.
                b"AA" | b"SE" | b"B" | b"StructParent" | b"StructParents" if linked => continue,
                b"A" if linked => {
                    let a = pdf.real(v)?;
                    let does = name(&pdf.find(&a, "S")?);
                    // For all fields of a document: there are those of other files now.
                    if [&b"SubmitForm"[..], b"ResetForm", b"ImportData"].contains(&&does[..]) {
                        self.left.insert((self.file, "SubmitForm"));
                        continue;
                    }
                    // Another file has places of its own.
                    let to = if does == b"GoTo" { [b"/D", &self.dest(pdf, get(&a, "D"))?[..]].concat() } else { Vec::new() };
                    self.entries(pdf, &a, &[b"/Next null/JS null/SD null", &to[..]].concat(), false)?
                }
                b"Dest" if linked => self.dest(pdf, v)?,
                // A signature holds for one file as it was.
                b"V" if linked && !get(&pdf.real(v)?, "ByteRange").is_empty() => {
                    self.left.insert((self.file, "Sig"));
                    continue;
                }
                b"DA" if linked && !self.called.is_empty() => {
                    let text = meant(&pdf.real(v)?);
                    let mut l = Lex(&text, 0);
                    let words = std::iter::from_fn(|| Some(l.token()).filter(|t| !t.is_empty()));
                    let new = words.flat_map(|t| [self.called.get(&name(t)).filter(|_| t[0] == b'/').map_or(t, |n| n), b" "].concat());
                    format!("<{}>", new.map(|b| format!("{b:02X}")).collect::<String>()).into()
                }
                b"Annots" | b"Kids" | b"Parent" | b"Popup" | b"IRT" | b"First" | b"Last" | b"Next" | b"Prev" if linked => self.whole(pdf, v, b"", true)?,
                _ => self.value(v, false),
            };
            t.extend([k, &v].concat());
        }
        t.extend(&more[2..]);
        Ok(t)
    }

    /// A place by its page, for two files may use one name.
    fn dest(&mut self, pdf: &mut Pdf, raw: &[u8]) -> Res<Vec<u8>> {
        let mut v = pdf.real(raw)?;
        pdf.burn(v.len())?;
        if !matches!(v[..], [] | [b'[', ..] | [b'<', b'<', ..]) {
            // Strings and names have a list each, but viewers look in the other one too.
            let (key, own) = (meant(&v), v.starts_with(b"/") as usize);
            v = pdf.real(self.names[own].get(&key).or(self.names[1 - own].get(&key)).map_or(b"null", |v| &v[..]))?;
            pdf.burn(v.len())?;
        }
        v = if v.starts_with(b"<<") { pdf.find(&v, "D")? } else { v };
        let mut l = Lex(&v, v.starts_with(b"[") as usize);
        let first = l.item();
        // Some programs write the number of the page.
        let page = reference(first).filter(|p| self.own.contains(p)).or_else(|| self.order.get(int(first)? as usize).copied());
        v = page.map_or(b"null".to_vec(), |p| [format!("[{p} 0 R").as_bytes(), &v[l.1..]].concat());
        Ok(self.value(&v, false))
    }

    /// So many pages join in a tree, counted from 1. Gives back what the bookmark says, which leads to the first.
    fn join(&mut self, i: usize, title: &str, tree: u32, pages: usize, first: u32) -> String {
        self.trees += &format!("{tree} 0 R ");
        self.labels.0.insert(self.pages, b"<</S/D>>".to_vec());
        self.pages += pages;
        let near = |key, to: Option<usize>| to.filter(|i| *i < self.files).map_or(String::new(), |i| format!("/{key} {} 0 R", 4 + i));
        let title: String = title.encode_utf16().map(|c| format!("{c:04X}")).collect();
        format!("/Title<FEFF{title}>/Parent 3 0 R/Dest[{first} 0 R/XYZ null null null]{}{}", near("Prev", i.checked_sub(1)), near("Next", Some(i + 1)))
    }

    /// Copies a document.
    fn add(&mut self, pdf: &mut Pdf, i: usize, title: &str) -> Res<()> {
        let (pages, root) = (pdf.pages()?, pdf.catalog.clone());
        (self.file, self.own, self.order, self.called, self.new, self.more) = (i, pages.iter().copied().collect(), pages.clone(), HashMap::new(), HashMap::new(), HashMap::new());
        self.names = [HashMap::new(), dict(&pdf.find(&root, "Dests")?).into_iter().map(|(k, v)| (name(k), v.to_vec())).collect()];
        let names = pdf.find(&root, "Names")?;
        for (_, leaf) in pdf.leaves(get(&names, "Dests"))? {
            self.names[0].extend(array(&pdf.find(&leaf, "Names")?).chunks_exact(2).map(|p| (meant(p[0]), p[1].to_vec())));
            must(self.names[0].len() <= OBJECTS_MAX, Unfit(LARGE, "names"))?;
        }
        // Its own tree stays, with all that its pages inherit.
        let tree = reference(get(&root, "Pages")).ok_or(Unfit(BAD, "no pages"))?;
        let (n, first) = (self.refer(tree, true), self.refer(pages[0], true));
        self.more.insert(tree, b"/Parent 2 0 R".to_vec());
        let (before, mark) = (self.pages, self.join(i, title, n, pages.len(), first));
        for (_, leaf) in pdf.leaves(get(&root, "PageLabels"))? {
            for p in array(&pdf.find(&leaf, "Nums")?).chunks_exact(2) {
                let how = pdf.real(p[1])?;
                let Some(n) = int(p[0]).filter(|n| *n < pages.len() as u64 && how.starts_with(b"<<")) else { continue };
                self.labels.1 |= pdf.find(&how, "S")? != b"/D" || !meant(&pdf.find(&how, "P")?).is_empty() || int(&pdf.find(&how, "St")?).unwrap_or(1) != n + 1;
                let how = self.value(p[1], false);
                self.labels.0.insert(before + n as usize, how);
            }
        }
        let intents = pdf.find(&root, "OutputIntents")?;
        let print = if intents.is_empty() { 0 } else { pdf.print(&intents)? };
        self.colours.1 = if i == 0 || print == self.colours.1 { print } else { 0 };
        self.colours.0 = if self.colours.1 != 0 && i + 1 == self.files { [&b"/OutputIntents"[..], &self.value(&intents, false)].concat() } else { Vec::new() };
        // Below the bookmark for the file stand its own ones.
        let marks = pdf.find(&root, "Outlines")?;
        self.new.extend(reference(get(&root, "Outlines")).map(|old| (old, (4 + i as u32, true))));
        let count = if get(&marks, "First").is_empty() { 0 } else { int(get(&marks, "Count")).unwrap_or(1).max(1) };
        let mark = self.entries(pdf, &marks, format!("{mark}/Type null/Count -{count}").as_bytes(), true)?;
        self.put(4 + i as u32, &[&mark])?;
        let form = pdf.find(&root, "AcroForm")?;
        // Two copies of one form would share what is filled in: each gets a field above its own.
        let (above, mut kids, fields) = ((4 + self.files + i) as u32, Vec::new(), pdf.find(&form, "Fields")?);
        let parent = format!("/Parent {above} 0 R").into_bytes();
        let fonts = if array(&fields).is_empty() { Vec::new() } else { pdf.find(&form, "DR").and_then(|r| pdf.find(&r, "Font"))? };
        for (k, v) in dict(&fonts) {
            // Fonts that every viewer has are known by their names, which is worth more than how they are coded.
            let font = pdf.real(v)?;
            let known = get(&font, "Subtype") == b"/Type1" && get(&font, "FontDescriptor").is_empty();
            let (was, print) = (name(k), pdf.print(if known { get(&font, "BaseFont") } else { v })?);
            pdf.burn(100 * self.fonts.len())?;
            let end = (1..).map(|n| if n == 1 { String::new() } else { format!("-{n}") }).find(|end| self.fonts.get(&[&was, end.as_bytes()].concat()).is_none_or(|f| f.1 == print)).unwrap_or_default();
            let (new, v) = ([k, end.as_bytes()].concat(), self.value(v, false));
            self.fonts.entry(name(&new)).or_insert(([&new[..], &v].concat(), print));
            self.called.extend((!end.is_empty()).then_some((was, new)));
        }
        for f in array(&fields) {
            let (mut top, mut up) = (Vec::new(), f.to_vec());
            // Some lists name what lies below another field too, whose words count for it.
            for _ in 0..DEPTH_MAX {
                let o = pdf.real(&up)?;
                if !o.starts_with(b"<<") || get(&o, "Type").starts_with(b"/Page") {
                    break;
                }
                (top, up) = (up, get(&o, "Parent").to_vec());
            }
            match reference(&top) {
                Some(n) if self.more.insert(n, parent.clone()).is_some() => {}
                _ => kids.extend(self.whole(pdf, &top, &parent, true)?),
            }
        }
        if !kids.is_empty() {
            let more = [format!("/XFA null/SigFlags null/CO null/DR null/NeedAppearances null/Fields null/T({above})/Kids[").as_bytes(), &kids, b"]"].concat();
            let t = self.entries(pdf, &form, &more, true)?;
            self.put(above, &[&t])?;
            self.forms += &format!("{above} 0 R ");
            let anew = pdf.find(&form, "NeedAppearances")? == b"true";
            self.fill &= anew;
            self.left.extend(anew.then_some((i, "NeedAppearances")));
        }
        let layers = pdf.find(&root, "OCProperties")?;
        let (all, view) = (pdf.find(&layers, "OCGs")?, pdf.find(&layers, "D")?);
        // All may be off but those that are on.
        let but = get(&view, "BaseState") == b"/OFF";
        let on: HashSet<_> = array(&pdf.find(&view, if but { "ON" } else { "" })?).into_iter().map(reference).collect();
        let lists = [all.clone(), if but { all } else { pdf.find(&view, "OFF")? }, pdf.find(&view, "AS")?];
        for (i, list) in lists.iter().enumerate() {
            for v in array(list).into_iter().filter(|v| i != 1 || !on.contains(&reference(v))) {
                let v = self.value(v, false);
                self.layers[i].extend(v);
            }
        }
        while let Some(old) = self.queue.pop_front() {
            must(self.new.len() <= OBJECTS_MAX, Unfit(LARGE, "objects"))?;
            let ((n, linked), o) = (self.new[&old], pdf.load(old)?);
            let data = o.1.map(|_| pdf.data(&o)).transpose()?.unwrap_or(0..0);
            let more = o.1.map(|_| format!("/Length {}", data.len()).into()).or(self.more.remove(&old)).unwrap_or_default();
            // An action may have led to a note before its page did.
            let t = self.whole(pdf, &o.0, &more, linked || !get(&o.0, "Rect").is_empty())?;
            pdf.burn(data.len())?;
            let (begin, end) = if o.1.is_some() { ("stream\n", "\nendstream") } else { ("", "") };
            self.put(n, &[&t, begin.as_bytes(), &pdf.b[data], end.as_bytes()])?;
        }
        let files = pdf.leaves(get(&names, "EmbeddedFiles"))?.iter().any(|l| !matches!(get(&l.1, "Names"), b"" | b"[]" | b"[ ]"));
        self.left.extend((files || !get(&root, "AF").is_empty()).then_some((i, "EmbeddedFiles")));
        let base = pdf.find(&root, "URI").and_then(|u| pdf.find(&u, "Base"))?;
        self.left.extend([("OutputIntents", &intents), ("URI", &base)].iter().filter(|w| !meant(w.1).is_empty()).map(|w| (i, w.0)));
        Ok(())
    }

    fn finish(&mut self) -> Res<()> {
        let Doc { files, trees, pages, forms, fonts, labels, colours, fill, layers, left, .. } = &mut *self;
        left.retain(|l| !(*fill && l.1 == "NeedAppearances" || !colours.0.is_empty() && l.1 == "OutputIntents"));
        let (tree, marks) = (format!("<</Type/Pages/Count {pages}/Kids[{trees}]>>"), format!("<</Type/Outlines/Count {files}/First 4 0 R/Last {} 0 R>>", 3 + *files));
        let mut root = [&b"<</Type/Catalog/Pages 2 0 R/Outlines 3 0 R"[..], &colours.0].concat();
        let list: Vec<u8> = labels.0.iter().flat_map(|(n, how)| [format!(" {n}").as_bytes(), how].concat()).collect();
        root.extend(if labels.1 { [b"/PageLabels<</Nums[", &list[..], b"]>>"].concat() } else { Vec::new() });
        root.extend(format!("/AcroForm<</NeedAppearances {}/Fields[{forms}]/DR<</Font<<", *fill && !forms.is_empty()).bytes());
        fonts.values().for_each(|f| root.extend(&f.0));
        root.extend([b">>>>>>/OCProperties<</OCGs[", &layers[0][..], b"]/D<</Order[", &layers[0], b"]/OFF[", &layers[1], b"]/AS[", &layers[2], b"]>>>>>>"].concat());
        self.put(1, &[&root])?;
        self.put(2, &[tree.as_bytes()])?;
        self.put(3, &[marks.as_bytes()])?;
        let table: String = self.places.iter().map(|at| format!("{at:010} {} \n", if *at > 0 { "00000 n" } else { "65535 f" })).collect();
        self.write(format!("xref\n0 {0}\n{table}trailer\n<</Size {0}/Root 1 0 R>>\nstartxref\n{1}\n%%EOF\n", self.places.len(), self.at).as_bytes())
    }
}
