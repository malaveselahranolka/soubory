//! Word, Excel, PowerPoint and OpenDocument read by fm itself, where no preview handler does it:
//! the words and how they are arranged, not how they look. All of it is safe Rust with hard
//! limits, and it runs in a process of its own (host.rs), for the files are from anywhere. Nothing
//! outside the package is ever followed: no linked picture, no address.
use crate::flow::{Doc, Look, Para, Piece, Row, Style, Table};
use crate::xml::Xml;
use crate::zip::{Bad, Zip};
use std::cell::Cell;
use std::collections::HashMap;
use std::io::{Read, Seek};
use std::time::{Duration, Instant};

mod host;
mod odf;
mod sheet;
mod slides;
mod svg;
pub mod wire;
mod word;

pub use host::{BROKEN, Desk, NONE, PASSWORD, READ, answer, child, drawing, old_type, read};
pub use svg::draw;
#[cfg(test)]
pub use host::paragraphs;

pub const LOCKED: &str = "Dokument je chráněný heslem. Otevřete ho v jeho programu.";
pub const DAMAGED: &str = "Dokument nelze přečíst. Může být poškozený.";
pub const NO_TEXT: &str = "V dokumentu není žádný text.";
pub const SIMPLE: &str = "zjednodušený náhled";
pub const MORE: &str = "Náhled tu končí, dokument pokračuje.";

/// What is there after this time is shown.
const TIME: Duration = Duration::from_secs(if cfg!(test) { 300 } else { 3 });
/// One part of the package, unpacked.
const PART: usize = 8 << 20;
const PIECES: usize = 3000;
const TEXT: usize = 512 << 10;
/// So much text is laid out as a whole.
const STRETCH: usize = 4000;
/// Tables in tables, lists, frames in frames: each level is a call in a call, so the text of deeper
/// ones is read as if they were not there.
const DEEP: usize = 8;
/// Columns of a table; [`Row::right`] has a bit for each.
const COLUMNS: usize = 63;

#[derive(Debug)]
enum Fail {
    Zip(Bad),
    /// Windows has no filter for the old type.
    Unknown,
    Empty,
    /// The time was up before there was anything to show.
    Late,
}

impl<E: Into<Bad>> From<E> for Fail {
    fn from(e: E) -> Fail {
        Fail::Zip(e.into())
    }
}

/// How far a document is read. The scanner of each part asks it, so whatever limit was reached,
/// everything just ends as if the text did.
struct Stop<'a> {
    wanted: &'a dyn Fn() -> bool,
    until: Instant,
    pieces: Cell<usize>,
    text: Cell<usize>,
    /// Some limit was reached: nothing more is read.
    cut: Cell<bool>,
    /// The document goes on after what is shown.
    more: Cell<bool>,
}

impl<'a> Stop<'a> {
    fn new(wanted: &'a dyn Fn() -> bool, time: Duration) -> Stop<'a> {
        Stop { wanted, until: Instant::now() + time, pieces: Cell::new(0), text: Cell::new(0), cut: Cell::new(false), more: Cell::new(false) }
    }

    fn go(&self) -> bool {
        if self.pieces.get() > PIECES || self.text.get() > TEXT || Instant::now() >= self.until || !(self.wanted)() {
            self.cut.set(true);
        }
        !self.cut.get()
    }

    /// So much more goes into the preview.
    fn took(&self, pieces: usize, text: usize) {
        self.pieces.set(self.pieces.get() + pieces);
        self.text.set(self.text.get().saturating_add(text));
        // One text that is larger than all that is shown was cut ([`Line::push`]), and nothing may
        // follow it that would be asked for.
        if text > TEXT {
            self.more.set(true);
        }
    }
}

/// The package, whatever its file is called: a renamed document is read as what it is.
fn document(file: impl Read + Seek, stop: &Stop) -> Result<Doc, Fail> {
    let mut pack = Pack { zip: Zip::open(file)?, stop };
    if pack.aside(Some("META-INF/manifest.xml")).contains("encryption-data") {
        return Err(Bad::Locked.into());
    }
    let doc = if pack.zip.has("content.xml") {
        odf::read(&mut pack)?
    } else {
        let main = pack.links("")?.into_iter().find(|l| l.is("officeDocument")).ok_or(Bad::Damaged)?.target;
        let (text, cut) = pack.part(&main)?.ok_or(Bad::Damaged)?;
        let go = || stop.go();
        let mut x = Xml::new(&text, &go);
        let root = loop {
            match x.next() {
                Some(crate::xml::Event::Open(n)) => break n,
                Some(_) => {}
                None => return Err(if stop.cut.get() { Fail::Late } else { Bad::Damaged.into() }),
            }
        };
        let doc = match root {
            "document" => word::read(&mut pack, &main, &mut x)?,
            "workbook" => sheet::read(&mut pack, &main, &mut x)?,
            "presentation" => slides::read(&mut pack, &main, &mut x)?,
            _ => return Err(Bad::Damaged.into()),
        };
        stop.more.set(stop.more.get() || cut);
        doc
    };
    ended(doc, stop)
}

/// The document as far as it was read, and whether it goes on.
fn ended(mut doc: Doc, stop: &Stop) -> Result<Doc, Fail> {
    if doc.pieces.len() > PIECES {
        doc.pieces.truncate(PIECES);
        stop.more.set(true);
    }
    if doc.pieces.is_empty() {
        return Err(if stop.cut.get() { Fail::Late } else { Fail::Empty });
    }
    if stop.cut.get() || stop.more.get() {
        doc.pieces.push(Piece::Text(Para::new(Look::Note, MORE)));
    }
    Ok(doc)
}

/// How a file of the old format starts, whatever wrote it.
const OLD: &[u8] = &[0xD0, 0xCF, 0x11, 0xE0];

/// What is in a file of the old format, by the names in its directory: the extension of an old
/// document, "" for a new one with a password, which Office puts into such a file.
fn old_kind(mut file: impl Read + Seek) -> Option<&'static str> {
    const KINDS: [(&str, &str); 5] = [("EncryptedPackage", ""), ("WordDocument", "doc"), ("Workbook", "xls"), ("Book", "xls"), ("PowerPoint Document", "ppt")];
    let mut at = |place: u64, n: usize| {
        let mut b = vec![0; n];
        file.seek(std::io::SeekFrom::Start(place)).and_then(|_| file.read_exact(&mut b)).ok().map(|_| b)
    };
    let u32_in = |b: &[u8], i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let head = at(0, 512).filter(|h| h.starts_with(OLD))?;
    let size = if head[0x1E] == 12 { 4096 } else { 512 };
    let place = |sector: u32| (sector as u64 + 1) * size as u64;
    let mut sector = u32_in(&head, 0x30);
    for _ in 0..64 {
        for e in at(place(sector), size)?.chunks(128) {
            let name: Vec<u16> = e[..64].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
            if let Some(k) = KINDS.iter().find(|k| k.0.encode_utf16().eq(name.iter().copied())) {
                return Some(k.1);
            }
        }
        // Where the next sector of the directory is, the table of sectors says; where that is, the head.
        let (table, i) = (sector as usize / (size / 4), sector as usize % (size / 4));
        sector = u32_in(&at(place(u32_in(head.get(0x4C + 4 * table..)?.first_chunk::<4>()?, 0)), size)?, 4 * i);
    }
    None
}

struct Pack<'a, F> {
    zip: Zip<F>,
    stop: &'a Stop<'a>,
}

/// A relationship: how one part names another.
struct Link {
    id: String,
    kind: String,
    target: String,
}

impl Link {
    /// By the end of its type; what stands before it differs between the two editions of the norm.
    fn is(&self, kind: &str) -> bool {
        self.kind.rsplit('/').next() == Some(kind)
    }
}

impl<F: Read + Seek> Pack<'_, F> {
    /// The text of a part, at most [`PART`] of it. True: there would be more.
    fn part(&mut self, name: &str) -> Result<Option<(String, bool)>, Bad> {
        self.long_part(name, PART)
    }

    fn long_part(&mut self, name: &str, max: usize) -> Result<Option<(String, bool)>, Bad> {
        let Some((b, cut)) = self.zip.read(name, max, &|| self.stop.go())? else { return Ok(None) };
        Ok(Some((crate::preview::decode_text(&b).ok_or(Bad::Damaged)?, cut)))
    }

    /// A part the document can be read without.
    fn aside(&mut self, name: Option<&str>) -> String {
        name.and_then(|n| self.part(n).ok()?).map_or(String::new(), |p| p.0)
    }

    /// What `part` names inside the package ("" is the package itself).
    fn links(&mut self, part: &str) -> Result<Vec<Link>, Bad> {
        let (dir, file) = part.rsplit_once('/').unwrap_or(("", part));
        let name = format!("{dir}/_rels/{file}.rels");
        let Some((text, _)) = self.part(name.trim_start_matches('/'))? else { return Ok(Vec::new()) };
        let go = || self.stop.go();
        let mut x = Xml::new(&text, &go);
        let mut v = Vec::new();
        while let Some(e) = x.next() {
            if matches!(e, crate::xml::Event::Open("Relationship")) && x.attr("TargetMode").as_deref() != Some("External") {
                let (Some(id), Some(kind), Some(to)) = (x.attr("Id"), x.attr("Type"), x.attr("Target")) else { continue };
                v.push(Link { id, kind, target: resolve(dir, &to) });
            }
        }
        Ok(v)
    }
}

/// `to` as a part in the folder `dir` names another.
fn resolve(dir: &str, to: &str) -> String {
    let mut v: Vec<&str> = if to.starts_with('/') { Vec::new() } else { dir.split('/').collect() };
    for s in to.split('/') {
        match s {
            "" | "." => {}
            ".." => drop(v.pop()),
            s => v.push(s),
        }
    }
    v.retain(|s| !s.is_empty());
    v.join("/")
}

/// A paragraph while its pieces of text come in.
#[derive(Default)]
struct Line {
    text: String,
    spans: Vec<(std::ops::Range<usize>, Style)>,
}

impl Line {
    fn push(&mut self, s: &str, bold: bool, italic: bool) {
        let from = self.text.len();
        // A little more than a whole document may have, so that `Stop` ends it with this paragraph.
        let s = &s[..s.floor_char_boundary((TEXT + 4).saturating_sub(from))];
        self.text.push_str(if from == 0 { s.trim_start() } else { s });
        for style in [bold.then_some(Style::Bold), italic.then_some(Style::Italic)].into_iter().flatten() {
            // Word cuts a sentence into many runs.
            match self.spans.iter_mut().rev().find(|o| o.1 == style && o.0.end == from) {
                Some(o) => o.0.end = self.text.len(),
                None => self.spans.push((from..self.text.len(), style)),
            }
        }
    }

    /// A line break or a tab, never in front of the first letter.
    fn space(&mut self, c: char) {
        if !self.text.is_empty() {
            self.text.push(c);
        }
    }

    /// `head`: the depth of a heading, from 1. Its letters are heavy already.
    fn para(mut self, head: Option<u8>, mark: String, level: usize) -> Para {
        let mark = short(mark);
        self.text.truncate(self.text.trim_end().len());
        let end = self.text.len();
        self.spans.retain_mut(|s| {
            s.0.end = s.0.end.min(end);
            s.0.start < s.0.end && head.is_none()
        });
        let look = head.map_or(Look::Body, |n| [Look::H1, Look::H2, Look::H3][(n.clamp(1, 3) - 1) as usize]);
        let mut p = Para { text: self.text, look, spans: self.spans, mark, level: level.min(6) as u8, ..Default::default() };
        // The mark stands in the steps of indentation. What has none, or is wider („Článek 1“),
        // goes in front of the text.
        if p.level == 0 || p.mark.chars().count() * 6 > p.level as usize * 24 + 6 {
            into_text(&mut p);
        }
        p
    }
}

/// What the file writes once and many others name: a format, the mark of a list. Office has none
/// that is longer, and a copy of it is made for each of them.
fn short(mut s: String) -> String {
    if let Some((i, _)) = s.char_indices().nth(255) {
        s.truncate(i);
    }
    s
}

/// Puts the mark of a list item in front of its text.
fn into_text(p: &mut Para) {
    if p.mark.is_empty() {
        return;
    }
    let mark = std::mem::take(&mut p.mark) + " ";
    p.text.insert_str(0, &mark);
    p.spans.iter_mut().for_each(|s| s.0 = s.0.start + mark.len()..s.0.end + mark.len());
}

/// Adds a paragraph, in stretches short enough to be laid out whole.
fn put(out: &mut Vec<Piece>, mut p: Para) {
    while p.text.len() > STRETCH {
        let mut at = (0..=STRETCH).rev().find(|&i| p.text.is_char_boundary(i)).unwrap_or(0);
        at = p.text[..at].rfind(char::is_whitespace).filter(|&i| i > STRETCH / 2).unwrap_or(at);
        // The rest may begin with a word of the other direction.
        let mut rest = Para { rtl: Some(p.from_right()), text: p.text.split_off(at), mark: String::new(), ..p.clone() };
        rest.spans = p.spans.iter().filter(|s| s.0.end > at).map(|s| (s.0.start.max(at) - at..s.0.end - at, s.1)).collect();
        p.spans.retain(|s| s.0.start < at);
        p.spans.iter_mut().for_each(|s| s.0.end = s.0.end.min(at));
        let gap = rest.text.len() - rest.text.trim_start().len();
        rest.text.drain(..gap);
        rest.spans.retain(|s| s.0.end > gap);
        rest.spans.iter_mut().for_each(|s| s.0 = s.0.start.saturating_sub(gap)..s.0.end - gap);
        out.push(Piece::Text(std::mem::replace(&mut p, rest)));
    }
    if !p.text.is_empty() || !p.mark.is_empty() {
        out.push(Piece::Text(p));
    }
}

/// A table of a text while its rows come in.
#[derive(Default)]
struct Grid {
    widths: Vec<f32>,
    rows: Vec<Cells>,
    /// Its first column is at the right.
    rtl: bool,
}

#[derive(Default)]
struct Cells {
    cells: Vec<Vec<Piece>>,
    /// Further columns a cell reaches over.
    over: Vec<usize>,
    right: u64,
    head: bool,
}

impl Cells {
    /// `over`: further columns it reaches over. They have cells of their own, which are empty.
    fn push(&mut self, cell: Vec<Piece>, over: usize, right: bool) {
        if self.cells.len() < COLUMNS {
            self.right |= (right as u64) << self.cells.len();
            self.over.push(over.min(COLUMNS));
            self.cells.push(cell);
        }
    }

    fn blank(&mut self, n: usize) {
        (0..n.min(COLUMNS)).for_each(|_| self.push(Vec::new(), 0, false));
    }
}

impl Grid {
    /// Puts the table after what is in `out`; `tables` are the document's.
    fn put(mut self, out: &mut Vec<Piece>, tables: &mut Vec<Table>) {
        // One cell is a frame around a part of the page, not a table.
        if let [row] = &mut self.rows[..]
            && let [cell] = &mut row.cells[..]
        {
            return out.append(cell);
        }
        let empty = |c: &Vec<Piece>| c.is_empty();
        if self.rows.iter().all(|r| r.cells.iter().all(empty)) {
            return;
        }
        let n = self.rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
        let known = |w: f32| w.is_finite() && w > 0.0;
        self.widths.resize(n, 0.0);
        let (sum, have) = self.widths.iter().filter(|w| known(**w)).fold((0.0, 0), |(s, k), w| (s + w.min(1e6), k + 1));
        let mean = if have == 0 { 1.0 } else { sum / have as f32 };
        // A column with words is never so narrow that each letter would stand alone.
        let words = |k: usize| self.rows.iter().any(|r| r.cells.get(k).is_some_and(|c| !c.is_empty()));
        let mut widths: Vec<f32> = self.widths.iter().enumerate().map(|(k, &w)| if known(w) { w.min(1e6).max(if words(k) { mean / 4.0 } else { mean / 40.0 }) } else { mean }).collect();
        if self.rtl {
            widths.reverse();
        }
        tables.push(Table { widths, fit: true });
        let table = (tables.len() - 1).min(u16::MAX as usize) as u16;
        for mut r in self.rows {
            // A cell is laid out whole too: a long one goes on in further rows.
            let mut rows = vec![vec![Para::default(); n]];
            for (k, cell) in r.cells.into_iter().enumerate() {
                let (mut parts, p) = (Vec::new(), flat(cell));
                if p.text.len() > STRETCH && p.rtl.is_none() && p.from_right() {
                    // `put` says so by `rtl` in what follows, and then the right is where lines begin.
                    r.right &= !(1 << k);
                }
                put(&mut parts, p);
                rows.resize(rows.len().max(parts.len()), vec![Para::default(); n]);
                for (row, part) in rows.iter_mut().zip(parts) {
                    if let Piece::Text(p) = part {
                        row[k] = p;
                    }
                }
            }
            for mut cells in rows {
                cells.iter_mut().zip(&r.over).for_each(|(c, &over)| c.over = over as u8);
                let row = Row { table, cells, head: r.head, right: r.right };
                out.push(Piece::Row(if self.rtl { mirrored(row) } else { row }));
            }
        }
    }
}

/// The row of a table that begins at the right. A cell that reaches over others starts where they end.
fn mirrored(r: Row) -> Row {
    let n = r.cells.len();
    let mut m = Row { cells: vec![Para::default(); n], right: 0, ..r };
    for (k, p) in r.cells.into_iter().enumerate().filter(|c| !c.1.text.is_empty()) {
        let at = n - 1 - (k + p.over as usize).min(n - 1);
        m.right |= (r.right >> k & 1) << at;
        m.cells[at] = p;
    }
    m
}

/// What stands in one cell as one paragraph.
fn flat(cell: Vec<Piece>) -> Para {
    let mut all = Para::default();
    let mut add = |p: Para, gap: &str| {
        let mut p = p;
        into_text(&mut p);
        if !all.text.is_empty() {
            all.text.push_str(gap);
        }
        let at = all.text.len();
        if at == 0 {
            all.rtl = p.rtl;
        }
        if matches!(p.look, Look::H1 | Look::H2 | Look::H3) {
            p.spans = vec![(0..p.text.len(), Style::Bold)];
        }
        all.spans.extend(p.spans.into_iter().map(|s| (s.0.start + at..s.0.end + at, s.1)));
        all.text.push_str(&p.text);
    };
    for piece in cell {
        match piece {
            Piece::Text(p) => add(p, "\n"),
            // A table in a table: its rows as lines.
            Piece::Row(r) => r.cells.into_iter().filter(|c| !c.text.is_empty()).enumerate().for_each(|(k, c)| add(c, if k == 0 { "\n" } else { "\t" })),
            _ => {}
        }
    }
    all
}

/// One level of a list.
#[derive(Clone, Default)]
struct Level {
    start: i64,
    /// `numFmt` of Word: decimal, lowerLetter, bullet, …
    format: String,
    /// „%1.%2.“, or the bullet.
    text: String,
    /// All numbers in it are plain ones, whatever their own levels say.
    plain: bool,
    /// The paragraph style it belongs to.
    style: Option<String>,
}

impl Level {
    /// The steps of indentation for an item `depth` deep (from 1): as many as its longest mark
    /// needs, so that all items of a list begin at the same place.
    fn steps(&self, depth: usize) -> usize {
        // Its other numbers have mostly one digit.
        let own = if self.format.ends_with("Roman") { 3 } else if self.format.ends_with("Letter") { 1 } else { 2 };
        let long = if self.format == "bullet" { 1 } else { (self.text.chars().count() + own).saturating_sub(self.text.matches('%').count() + 1) };
        let steps = (long * 5 + 6).div_ceil(24);
        depth.max(if steps > 3 { 1 } else { steps })
    }
}

/// The number, or the mark, of the next item on `level`. `count` are the numbers reached so far.
fn number<L: std::borrow::Borrow<Level>>(levels: &[L], count: &mut [Option<i64>; 9], level: usize) -> String {
    let get = |k: usize| -> Option<&Level> { Some(levels.get(k)?.borrow()) };
    let Some(l) = get(level) else { return String::new() };
    let level = level.min(8);
    count[level] = Some(count[level].map_or(l.start, |n| n.saturating_add(1)));
    count[level + 1..].fill(None);
    if l.format == "bullet" {
        return l.text.clone();
    }
    let mut out = String::new();
    let mut rest = l.text.as_str();
    while let Some((before, after)) = rest.split_once('%') {
        out += before;
        rest = after;
        let Some(k) = after.chars().next().and_then(|c| c.to_digit(10)).filter(|k| (1..=9).contains(k)).map(|k| k as usize - 1) else {
            out.push('%');
            continue;
        };
        rest = &after[1..];
        // A level above that has had no item yet counts as begun.
        let Some(of) = get(k) else { continue };
        out += &in_format(*count[k].get_or_insert(of.start), if l.plain { "" } else { &of.format });
    }
    out + rest
}

fn in_format(n: i64, format: &str) -> String {
    let letters = |a: u8| if n < 1 { String::new() } else { ((a + ((n - 1) % 26) as u8) as char).to_string().repeat((((n - 1) / 26) as usize + 1).min(5)) };
    match format {
        "none" => String::new(),
        "lowerLetter" => letters(b'a'),
        "upperLetter" => letters(b'A'),
        "lowerRoman" => roman(n).to_lowercase(),
        "upperRoman" => roman(n),
        "decimalZero" => format!("{n:02}"),
        "ordinal" => format!("{n}."),
        _ => n.to_string(),
    }
}

fn roman(mut n: i64) -> String {
    if !(1..4000).contains(&n) {
        return n.to_string();
    }
    let mut out = String::new();
    for (v, s) in [(1000, "M"), (900, "CM"), (500, "D"), (400, "CD"), (100, "C"), (90, "XC"), (50, "L"), (40, "XL"), (10, "X"), (9, "IX"), (5, "V"), (4, "IV"), (1, "I")] {
        while n >= v {
            out += s;
            n -= v;
        }
    }
    out
}

/// Letters of the fonts Symbol and Wingdings stand in the file under numbers of their own: the
/// nearest usual ones.
fn symbols(s: &str, font: &str) -> String {
    s.chars().map(|c| if ('\u{E000}'..='\u{F8FF}').contains(&c) { symbol(c as u32 & 0xFF, font) } else { c }).collect()
}

fn symbol(n: u32, font: &str) -> char {
    if font == "Symbol" {
        let greek = |from, all: &str| all.chars().nth((n - from) as usize).unwrap_or('•');
        return match n {
            0x41..=0x5A => greek(0x41, "ΑΒΧΔΕΦΓΗΙϑΚΛΜΝΟΠΘΡΣΤΥςΩΞΨΖ"),
            0x61..=0x7A => greek(0x61, "αβχδεφγηιϕκλμνοπθρστυϖωξψζ"),
            0x20..=0x3F => n as u8 as char,
            0xA3 => '≤',
            0xAE => '→',
            0xB0 => '°',
            0xB1 => '±',
            0xB3 => '≥',
            0xB4 => '×',
            0xB9 => '≠',
            _ => '•',
        };
    }
    match n {
        0x20 => ' ',
        0x2D => '–',
        0x4F | 0xFB => '✗',
        0x50 | 0xFC => '✓',
        0x52 | 0xFE => '☑',
        0x53 | 0xFD => '☒',
        0x6F | 0x71 | 0x72 | 0xA3 | 0xA8 => '☐',
        0x6E | 0xA7 => '▪',
        0xD8 => '➢',
        0xE0 => '→',
        _ => '•',
    }
}

type Names<T> = HashMap<String, T>;

#[cfg(test)]
pub mod tests;
