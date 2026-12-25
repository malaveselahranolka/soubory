//! Excel: every visible sheet as a grid. Numbers are stored bare, their formats beside them; the
//! grid itself serves the sheets of OpenDocument too.
use super::*;
use crate::xml::Event;

const SHEETS: usize = 10;
pub(super) const ROWS: usize = 200;
pub(super) const COLS: usize = 30;
/// Longer texts of a cell do not fit into its one line anyway.
const LETTERS: usize = 300;
/// Strings are shared by all sheets, in one part.
pub(super) const STRINGS: usize = if cfg!(test) { 1 << 20 } else { 32 << 20 };

/// A sheet on its way into the preview.
#[derive(Default)]
pub(super) struct Sheet {
    pub name: String,
    pub rows: Vec<SheetRow>,
    /// Pixels by column; the rest have `usual`.
    pub widths: Vec<(std::ops::RangeInclusive<usize>, f32)>,
    pub usual: f32,
    /// Hidden columns, and rows.
    pub hidden: Vec<std::ops::RangeInclusive<usize>>,
    pub hidden_rows: Vec<std::ops::RangeInclusive<usize>>,
    /// Joined cells: row and column of the first one, and how many columns it reaches over.
    pub joined: HashMap<(usize, usize), usize>,
    pub more_rows: bool,
    pub more_cols: bool,
    /// Its first column is at the right.
    pub rtl: bool,
    /// Something is there that a table does not show.
    pub folded: bool,
    pub drawing: bool,
}

/// A row with something in it.
pub(super) struct SheetRow {
    /// From 1.
    pub number: usize,
    pub cells: Vec<SheetCell>,
}

pub(super) struct SheetCell {
    /// From 0.
    pub col: usize,
    pub text: String,
    pub right: bool,
    /// Index of a shared string, which `text` waits for.
    shared: Option<usize>,
}

impl SheetCell {
    pub fn new(col: usize, text: String, right: bool) -> SheetCell {
        SheetCell { col, text: one_line(text), right, shared: None }
    }
}

/// What fits into one line of a cell; a sign tells that there was more.
fn one_line(s: String) -> String {
    let s = if s.contains("_x000D_") { s.replace("_x000D_", "") } else { s };
    let end = s.char_indices().nth(LETTERS).map_or(s.len(), |c| c.0);
    s[..end].trim_end().replace(['\n', '\r', '\t'], " ") + if end < s.len() { "…" } else { "" }
}

/// Adds hidden columns or rows to those before. A sheet may name half a million of them one by one,
/// and each cell asks; the ones between what is shown are among the first.
pub(super) fn hide(all: &mut Vec<std::ops::RangeInclusive<usize>>, more: std::ops::RangeInclusive<usize>) {
    let n = all.len();
    match all.last_mut() {
        Some(o) if o.end().checked_add(1) == Some(*more.start()) => *o = *o.start()..=*more.end(),
        _ if n < 1000 => all.push(more),
        _ => {}
    }
}

impl Sheet {
    /// Adds a row; false when there are enough of them. Only what lies in the shown columns stays.
    pub fn add(&mut self, number: usize, mut cells: Vec<SheetCell>) -> bool {
        self.more_cols |= cells.iter().any(|c| c.col >= COLS && !self.hides(c.col));
        self.folded |= cells.iter().any(|c| self.hides(c.col));
        cells.retain(|c| c.col < COLS && !self.hides(c.col));
        if cells.is_empty() {
            return true;
        }
        if self.rows.len() == ROWS {
            self.more_rows = true;
            return false;
        }
        self.rows.push(SheetRow { number, cells });
        true
    }

    pub fn hides(&self, col: usize) -> bool {
        self.hidden.iter().any(|h| h.contains(&col))
    }

    /// `all`: whatever it has was read.
    pub fn put(self, doc: &mut Doc, all: bool) {
        doc.pieces.push(Piece::Text(Para::new(Look::H2, one_line(self.name.clone()))));
        let note = |s: String| Piece::Text(Para::new(Look::Note, s));
        if self.rows.is_empty() {
            let why = match () {
                _ if !all || self.more_rows => return,
                _ if self.more_cols => format!("V prvních {COLS} sloupcích není nic vidět, list pokračuje."),
                _ if self.drawing => "V listu je jen graf nebo obrázek.".into(),
                _ if self.folded => "Obsah listu je skrytý.".into(),
                _ => "List je prázdný.".into(),
            };
            return doc.pieces.push(note(why));
        }
        let last = self.rows.iter().flat_map(|r| &r.cells).map(|c| c.col).max().unwrap_or(0);
        let cols: Vec<usize> = (0..=last).filter(|&c| !self.hides(c)).collect();
        // Letters of 12 px are some 6.5 px wide, digits too.
        let need = |s: &str| s.chars().count() as f32 * 6.6 + 18.0;
        let mut widths: Vec<f32> = cols.iter().map(|c| self.widths.iter().find(|w| w.0.contains(c)).map_or(self.usual, |w| w.1).clamp(28.0, 420.0)).collect();
        let mut lines = Vec::new();
        let mut before = 0;
        for r in &self.rows {
            // A short gap looks as in the sheet, a long one only shows in the numbers.
            if before > 0 && r.number - before <= 4 {
                lines.extend((before + 1..r.number).filter(|n| !self.hidden_rows.iter().any(|h| h.contains(n))).map(|n| (n, vec![Para::default(); cols.len()], 0)));
            }
            before = r.number;
            let mut cells = vec![Para::default(); cols.len()];
            let mut right = 0;
            let at: Vec<(usize, &SheetCell)> = r.cells.iter().filter_map(|c| Some((cols.binary_search(&c.col).ok()?, c))).collect();
            for (i, &(k, c)) in at.iter().enumerate() {
                cells[k].text = c.text.clone();
                right |= (c.right as u64) << (k + 1);
                let free = at.get(i + 1).map_or(cols.len(), |n| n.0) - k - 1;
                if let Some(&n) = self.joined.get(&(r.number, c.col)) {
                    let end = cols.partition_point(|&o| o <= c.col + n);
                    cells[k].over = (end - k - 1).min(free) as u8;
                } else if c.right {
                    // A number cut in two would be another number.
                    widths[k] = widths[k].max(need(&c.text));
                } else {
                    // A text goes on over empty cells; beside a full one its column gets wider.
                    let wants = need(&c.text);
                    if free == 0 {
                        widths[k] = widths[k].max(wants.min(220.0));
                    }
                    let mut have = widths[k];
                    while have < wants && (cells[k].over as usize) < free {
                        cells[k].over += 1;
                        have += widths[k + cells[k].over as usize];
                    }
                }
            }
            lines.push((r.number, cells, right));
        }
        let table = doc.tables.len() as u16;
        let first = need(&before.to_string()).max(36.0);
        let mut widths: Vec<f32> = std::iter::once(first).chain(widths).collect();
        if self.rtl {
            widths.reverse();
        }
        doc.from_right |= self.rtl && doc.tables.is_empty();
        doc.tables.push(Table { widths, fit: false });
        let mut row = |name: String, mut cells: Vec<Para>, right, head| {
            cells.insert(0, Para { text: name, ..Default::default() });
            let row = Row { table, cells, head, right };
            doc.pieces.push(Piece::Row(if self.rtl { mirrored(row) } else { row }));
        };
        row(String::new(), cols.iter().map(|&c| Para { text: letters(c), ..Default::default() }).collect(), 0, true);
        // (Where columns begin at the right, so do the texts in them.)
        lines.into_iter().for_each(|(n, cells, right)| row(n.to_string(), cells, if self.rtl { u64::MAX } else { right | 1 }, false));
        let more = match (self.more_rows, self.more_cols) {
            (true, true) => format!("prvních {ROWS} řádků a {COLS} sloupců"),
            (true, false) => format!("prvních {ROWS} řádků"),
            (false, true) => format!("prvních {COLS} sloupců"),
            _ => return,
        };
        doc.pieces.push(note(format!("List pokračuje, zobrazeno je {more}.")));
    }
}

/// The sheets of a book, as many of them as are shown.
pub(super) fn put_all(sheets: Vec<Sheet>, stop: &Stop) -> Doc {
    let (mut doc, mut left) = (Doc::default(), TEXT);
    if sheets.len() > SHEETS {
        stop.more.set(true);
    }
    for mut s in sheets.into_iter().take(SHEETS) {
        let n = s.rows.len();
        s.rows.retain(|r| {
            left = left.saturating_sub(r.cells.iter().map(|c| c.text.len()).sum());
            left > 0
        });
        let cut = s.rows.len() < n;
        s.put(&mut doc, !cut && !stop.cut.get());
        if cut {
            stop.more.set(true);
            break;
        }
    }
    doc
}

/// Whether another sheet is worth reading: one more than shown tells that there are more.
pub(super) fn enough(sheets: &[Sheet]) -> bool {
    sheets.len() > SHEETS
}

/// „A“, „AB“.
pub(super) fn letters(mut col: usize) -> String {
    let mut v = Vec::new();
    loop {
        v.push(b'A' + (col % 26) as u8);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    v.iter().rev().map(|&b| b as char).collect()
}

/// „AB12“: column from 0, row from 1.
fn place(s: &str) -> Option<(usize, usize)> {
    let s = s.trim_start_matches('$');
    let split = s.find(|c: char| !c.is_ascii_alphabetic())?;
    let col = s[..split].bytes().take(4).fold(0, |n, b| n * 26 + (b.to_ascii_uppercase() - b'A') as usize + 1);
    Some((col.checked_sub(1)?, s[split..].trim_start_matches('$').parse().ok().filter(|&r| r > 0)?))
}

/// How the cells' numbers are written.
pub(super) struct Formats {
    /// The number of the format for each style, and the codes of those the book has of its own.
    pub styles: Vec<u32>,
    own: HashMap<u32, String>,
    /// Days are counted from 1904.
    mac: bool,
}

impl Formats {
    pub fn code(&self, style: usize) -> &str {
        self.styles.get(style).map_or("", |id| self.own.get(id).map_or_else(|| known(*id), |c| c))
    }
}

pub(super) fn read<F: Read + Seek>(pack: &mut Pack<F>, main: &str, x: &mut Xml) -> Result<Doc, Fail> {
    let links = pack.links(main)?;
    let part = |kind: &str| links.iter().find(|l| l.is(kind)).map(|l| l.target.as_str());
    let styles = pack.aside(part("styles"));
    let stop = pack.stop;
    let mut formats = formats(&styles, stop);
    let mut sheets: Vec<Sheet> = Vec::new();
    while let Some(e) = x.next() {
        match e {
            Event::Open("workbookPr") => formats.mac = x.attr("date1904").is_some() && x.on("date1904"),
            Event::Open("sheet") if !matches!(x.attr("state").as_deref(), Some("hidden" | "veryHidden")) && !enough(&sheets) => {
                let Some(link) = x.rel().and_then(|id| links.iter().find(|l| l.id == id)) else { continue };
                let mut s = Sheet { name: x.attr("name").unwrap_or_default(), usual: 64.0, ..Default::default() };
                // A sheet that is one chart has no cells. One past the last shown is only counted.
                if link.is("worksheet") && sheets.len() < SHEETS {
                    let (text, cut) = pack.part(&link.target)?.ok_or(Bad::Damaged)?;
                    cells(&text, &formats, &mut s, stop);
                    if cut && !s.more_rows {
                        stop.more.set(true);
                        s.more_rows = s.rows.is_empty();
                    }
                } else if link.is("chartsheet") {
                    s.rows.push(SheetRow { number: 1, cells: vec![SheetCell::new(0, "[graf]".into(), false)] });
                }
                sheets.push(s);
            }
            _ => {}
        }
    }
    let all = || sheets.iter().flat_map(|s| &s.rows).flat_map(|r| &r.cells);
    if let Some(last) = all().filter_map(|c| c.shared).max() {
        let needed: std::collections::HashSet<usize> = all().filter_map(|c| c.shared).collect();
        let (text, cut) = match part("sharedStrings").map(|name| pack.long_part(name, STRINGS)) {
            Some(Err(e @ Bad::Unread(_))) => return Err(e.into()),
            // Damaged or not there: the numbers can still be shown.
            p => p.and_then(|p| p.ok()?).unwrap_or_default(),
        };
        let found = strings(&text, last, &needed, stop);
        stop.more.set(stop.more.get() || cut && found.len() < needed.len());
        for c in sheets.iter_mut().flat_map(|s| &mut s.rows).flat_map(|r| &mut r.cells) {
            if let Some(n) = c.shared {
                // Out of reach: the cell is not empty.
                c.text = found.get(&n).cloned().unwrap_or_else(|| "…".into());
            }
        }
    }
    // Strings that turned out empty.
    sheets.iter_mut().flat_map(|s| &mut s.rows).for_each(|r| r.cells.retain(|c| !c.text.is_empty()));
    sheets.iter_mut().for_each(|s| s.rows.retain(|r| !r.cells.is_empty()));
    Ok(put_all(sheets, stop))
}

/// The text of a string, which may be in stretches of different look.
fn string(x: &mut Xml) -> String {
    let (d, mut s) = (x.depth(), String::new());
    while let Some(e) = x.within(d) {
        match e {
            // How it is read aloud, in Japanese.
            Event::Open("rPh") => x.skip(),
            Event::Open("t") => {
                let d = x.depth();
                while let Some(e) = x.within(d) {
                    if let Event::Text(t) = e {
                        s += &t;
                    }
                }
            }
            _ => {}
        }
    }
    s
}

fn strings(text: &str, last: usize, needed: &std::collections::HashSet<usize>, stop: &Stop) -> HashMap<usize, String> {
    let go = || stop.go();
    let mut x = Xml::new(text, &go);
    let (mut n, mut found) = (0, HashMap::new());
    while let Some(e) = x.next() {
        if !matches!(e, Event::Open("si")) {
            continue;
        }
        if needed.contains(&n) {
            found.insert(n, one_line(string(&mut x)));
        } else {
            x.skip();
        }
        n += 1;
        if n > last {
            break;
        }
    }
    found
}

fn cells(text: &str, f: &Formats, s: &mut Sheet, stop: &Stop) {
    // The joined cells stand behind all the others.
    if let Some((_, end)) = text.split_once("</sheetData>") {
        let go = || stop.go();
        let mut x = Xml::new(end, &go);
        while let Some(e) = x.next() {
            if let Event::Open("mergeCell") = e
                && let Some((a, b)) = x.attr("ref").as_deref().and_then(|r| r.split_once(':'))
                && let (Some(a), Some(b)) = (place(a), place(b))
            {
                s.joined.insert((a.1, a.0), b.0.saturating_sub(a.0));
            }
        }
    }
    let go = || stop.go();
    let mut x = Xml::new(text, &go);
    // Widths are in digits of the book's font.
    let pixels = |w: f32| w * 7.0 + 5.0;
    let mut row = 0usize;
    while let Some(e) = x.next() {
        match e {
            Event::Open("drawing") => s.drawing = true,
            Event::Open("sheetView") => s.rtl = x.attr("rightToLeft").is_some() && x.on("rightToLeft"),
            Event::Open("sheetFormatPr") => s.usual = x.num("defaultColWidth").map_or(64.0, pixels),
            Event::Open("col") => {
                let Some(from) = x.num::<usize>("min").and_then(|c| c.checked_sub(1)) else { continue };
                let cols = from..=x.num::<usize>("max").map_or(from, |c| c.saturating_sub(1));
                if x.attr("hidden").is_some() && x.on("hidden") {
                    hide(&mut s.hidden, cols);
                } else if let Some(w) = x.num("width") {
                    s.widths.push((cols, pixels(w)));
                }
            }
            Event::Open("row") => {
                row = x.num("r").filter(|&r| r > row).unwrap_or(row.saturating_add(1));
                if x.attr("hidden").is_some() && x.on("hidden") {
                    hide(&mut s.hidden_rows, row..=row);
                    let d = x.depth();
                    while let Some(e) = x.within(d) {
                        s.folded |= matches!(e, Event::Open("v" | "is"));
                    }
                    continue;
                }
                let (d, mut v, mut col) = (x.depth(), Vec::new(), 0);
                while let Some(e) = x.within(d) {
                    if let Event::Open("c") = e {
                        col = x.attr("r").and_then(|r| place(&r)).map_or(col, |p| p.0);
                        v.extend(cell(&mut x, f, col));
                        col += 1;
                    }
                }
                if !s.add(row, v) {
                    return;
                }
            }
            _ => {}
        }
    }
}

fn cell(x: &mut Xml, f: &Formats, col: usize) -> Option<SheetCell> {
    let (kind, style) = (x.attr("t").unwrap_or_default(), x.num::<usize>("s").unwrap_or(0));
    let (d, mut value, mut formula, mut own) = (x.depth(), String::new(), String::new(), None);
    while let Some(e) = x.within(d) {
        let to = match e {
            Event::Open("v") => &mut value,
            Event::Open("f") => &mut formula,
            Event::Open("is") => {
                own = Some(string(x));
                continue;
            }
            _ => continue,
        };
        let d = x.depth();
        while let Some(e) = x.within(d) {
            if let Event::Text(t) = e {
                *to += &t;
            }
        }
    }
    let number = value.trim().parse::<f64>().ok().filter(|n| n.is_finite());
    let (text, right) = match (kind.as_str(), number) {
        ("inlineStr", _) => (own.unwrap_or(value), false),
        // A program that wrote the formula did not count it: better than an empty cell. One whose
        // result is an empty text says so.
        _ if value.is_empty() && !formula.is_empty() && kind != "str" => (format!("={formula}"), false),
        ("s", _) => return value.trim().parse().ok().map(|n| SheetCell { shared: Some(n), ..SheetCell::new(col, String::new(), false) }),
        ("b", Some(n)) => (if n == 0.0 { "NEPRAVDA" } else { "PRAVDA" }.into(), false),
        ("" | "n", Some(n)) => (shown(n, f.code(style), f.mac), true),
        _ => (value, kind == "d"),
    };
    (!text.trim().is_empty()).then(|| SheetCell::new(col, text, right))
}

pub(super) fn formats(text: &str, stop: &Stop) -> Formats {
    let go = || stop.go();
    let mut x = Xml::new(text, &go);
    let mut f = Formats { styles: Vec::new(), own: HashMap::new(), mac: false };
    while let Some(e) = x.next() {
        match e {
            Event::Open("numFmt") => {
                if let (Some(id), Some(code)) = (x.num::<u32>("numFmtId"), x.attr("formatCode")) {
                    f.own.insert(id, short(code));
                }
            }
            Event::Open("cellXfs") => {
                let d = x.depth();
                while let Some(e) = x.within(d) {
                    if let Event::Open("xf") = e {
                        f.styles.push(x.num("numFmtId").unwrap_or(0));
                    }
                }
                // Behind them come the formats of tables and conditions, with numbers of their own.
                break;
            }
            _ => {}
        }
    }
    f
}

/// Formats that have only a number in the file. The dates are the Czech ones, as Excel shows them.
fn known(id: u32) -> &'static str {
    match id {
        1 => "0",
        2 => "0.00",
        3 | 37 | 38 => "#,##0",
        4 | 39 | 40 => "#,##0.00",
        5 | 6 => "#,##0\\ \"Kč\"",
        7 | 8 => "#,##0.00\\ \"Kč\"",
        9 => "0%",
        10 => "0.00%",
        11 => "0.00E+00",
        14 | 27..=31 | 36 | 50..=54 | 57 | 58 => "d.m.yyyy",
        15 => "d.mmm.yy",
        16 => "d.mmm",
        17 | 55 | 56 => "mmm.yy",
        18 => "h:mm AM/PM",
        19 => "h:mm:ss AM/PM",
        20 | 32 | 34 => "h:mm",
        21 | 33 | 35 => "h:mm:ss",
        22 => "d.m.yyyy h:mm",
        41 | 42 => "#,##0",
        43 | 44 => "#,##0.00",
        45 => "mm:ss",
        46 => "[h]:mm:ss",
        47 => "mm:ss.0",
        48 => "##0.0E+0",
        _ => "",
    }
}

/// A piece of a format code.
#[derive(Clone, PartialEq, Debug)]
enum Bit {
    /// Stands there as it is.
    Say(String),
    /// A sign with a meaning, and how many times it follows itself.
    Sign(char, usize),
    /// „[h]“: all hours, also past 24.
    All(char),
    /// „[>=1000]“: the numbers its section is for.
    When(String, f64),
}

/// The sections of a code: for positive numbers, negative ones, zero, or as they say themselves.
fn sections(code: &str) -> Vec<Vec<Bit>> {
    let mut all = vec![Vec::new()];
    let mut c = code.chars().peekable();
    while let Some(ch) = c.next() {
        let out = all.last_mut().unwrap();
        let mut say = |s: String| match out.last_mut() {
            Some(Bit::Say(o)) => o.push_str(&s),
            _ => out.push(Bit::Say(s)),
        };
        match ch {
            '"' => say(c.by_ref().take_while(|&c| c != '"').collect()),
            '\\' => say(c.next().map_or(String::new(), String::from)),
            // As wide as the letter behind it, and what fills the cell.
            '_' => say(c.next().map_or(String::new(), |_| " ".into())),
            '*' => _ = c.next(),
            '[' => {
                let s: String = c.by_ref().take_while(|&c| c != ']').collect();
                match s.chars().next().map(|c| c.to_ascii_lowercase()) {
                    // „[$Kč-405]“ is a currency, the rest are colours.
                    Some('$') => say(s[1..].split('-').next().unwrap_or("").into()),
                    Some(h @ ('h' | 'm' | 's')) if s.chars().all(|c| c.to_ascii_lowercase() == h) => out.push(Bit::All(h)),
                    Some('<' | '=' | '>') => {
                        let (op, n) = s.split_at(s.find(|c| !"<=>".contains(c)).unwrap_or(s.len()));
                        out.extend(n.trim().parse().ok().map(|n| Bit::When(op.into(), n)));
                    }
                    _ => {}
                }
            }
            ';' => all.push(Vec::new()),
            '0' | '#' | '?' | '.' | ',' | '%' | '@' | '/' => out.push(Bit::Sign(ch, 1)),
            'E' | 'e' if matches!(c.peek(), Some('+' | '-')) => {
                c.next();
                out.push(Bit::Sign('E', 1));
            }
            'A' | 'a' if c.clone().take(4).collect::<String>().eq_ignore_ascii_case("M/PM") => {
                c.nth(3);
                out.push(Bit::Sign('A', 1));
            }
            'G' | 'g' if c.clone().take(6).collect::<String>().eq_ignore_ascii_case("eneral") => {
                c.nth(5);
                out.push(Bit::Sign('@', 1));
            }
            _ if "ymdhsYMDHS".contains(ch) => {
                let ch = ch.to_ascii_lowercase();
                match out.last_mut() {
                    Some(Bit::Sign(o, n)) if *o == ch => *n += 1,
                    _ => out.push(Bit::Sign(ch, 1)),
                }
            }
            _ => say(ch.into()),
        }
    }
    all
}

/// The section for `v`, and the number it shows: one that is only for negative ones says itself how
/// they look. None: no section is for it.
fn section(all: &[Vec<Bit>], v: f64) -> Option<(&[Bit], f64)> {
    let when = |k: usize| all[k].iter().find_map(|b| if let Bit::When(op, n) = b { Some((op.as_str(), *n)) } else { None });
    // (The fourth is for texts.)
    let last = all.len().min(3) - 1;
    let k = (0..=last).find(|&k| match when(k) {
        Some(("<", n)) => v < n,
        Some(("<=", n)) => v <= n,
        Some((">", n)) => v > n,
        Some((">=", n)) => v >= n,
        Some(("=", n)) => v == n,
        Some((_, n)) => v != n,
        None if k == last => true,
        None => if k == 0 { v > 0.0 || last == 1 && v == 0.0 } else { v < 0.0 },
    })?;
    let minus = match when(k) {
        Some(("<", n)) => n <= 0.0,
        Some(("<=" | "=", n)) => n < 0.0,
        Some(_) => false,
        None => k == 1 && (last == 2 || matches!(when(0), None | Some((">=", ..=0.0)))),
    };
    Some((&all[k], if minus { v.abs() } else { v }))
}

/// A number as its format shows it.
pub(super) fn shown(v: f64, code: &str, mac: bool) -> String {
    let all = sections(code);
    let Some((bits, v)) = section(&all, v) else { return general(v) };
    let has = |f: fn(&Bit) -> bool| bits.iter().any(f);
    if has(|b| matches!(b, Bit::All(_) | Bit::Sign('y' | 'm' | 'd' | 'h' | 's', _))) {
        return date(v, bits, mac).unwrap_or_else(|| general(v));
    }
    if has(|b| matches!(b, Bit::Sign('0' | '#' | '?', _))) && !has(|b| *b == Bit::Sign('/', 1)) {
        return decimal(v, bits);
    }
    // Without any digit it is general, whole or with something around it; „;;;“ hides the number.
    if code.is_empty() || has(|b| matches!(b, Bit::Sign(..))) {
        let s: String = bits.iter().map(|b| if let Bit::Say(s) = b { s.clone() } else if *b == Bit::Sign('@', 1) { general(v) } else { String::new() }).collect();
        return if s.trim().is_empty() || !has(|b| *b == Bit::Sign('@', 1)) { general(v) } else { s.trim().into() };
    }
    bits.iter().map(|b| if let Bit::Say(s) = b { s.trim() } else { "" }).collect()
}

/// Fifteen digits are what Excel keeps, eleven what it shows: 0.1 + 0.2 is 0.3.
fn general(v: f64) -> String {
    if v != 0.0 && !(1e-9..1e15).contains(&v.abs()) {
        let s = format!("{v:.5e}");
        let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
        let m = if m.contains('.') { m.trim_end_matches('0').trim_end_matches('.') } else { m };
        return format!("{}E{}{e}", m.replace('.', ","), if e.starts_with('-') { "" } else { "+" });
    }
    let digits = if v.fract() == 0.0 { 15 } else { 10 };
    let v: f64 = format!("{v:.digits$e}").parse().unwrap_or(v);
    // (Zero may be a negative one.)
    if v == 0.0 { "0".into() } else { v.to_string().replace('.', ",") }
}

fn decimal(v: f64, bits: &[Bit]) -> String {
    let digit = |b: &Bit| matches!(b, Bit::Sign('0' | '#' | '?', _));
    let (Some(first), Some(last)) = (bits.iter().position(digit), bits.iter().rposition(digit)) else { return general(v) };
    let dot = bits.iter().position(|b| *b == Bit::Sign('.', 1)).unwrap_or(usize::MAX);
    let whole = bits[..dot.min(last + 1)].iter().rposition(digit).unwrap_or(first);
    let grouped = bits[first..=whole.max(first)].contains(&Bit::Sign(',', 1));
    // Commas behind the digits: in thousands.
    let thousands = bits[whole..].iter().filter(|b| **b == Bit::Sign(',', 1)).count();
    let hundreds = bits.iter().filter(|b| **b == Bit::Sign('%', 1)).count();
    let v = v * 100f64.powi(hundreds.min(3) as i32) / 1000f64.powi(thousands.min(5) as i32);
    let mut out = String::new();
    for b in &bits[..first] {
        say(b, &mut out);
    }
    let places: Vec<char> = bits.iter().skip(dot).filter_map(|b| if let Bit::Sign(c @ ('0' | '#' | '?'), _) = b { Some(*c) } else { None }).take(30).collect();
    let exact = bits.iter().position(|b| *b == Bit::Sign('E', 1));
    if let Some(e) = exact {
        // (A number has no more places, and Rust gives up on 65536 of them.)
        let n = bits[..e].iter().skip(dot).filter(|b| digit(b)).count().min(30);
        let s = format!("{v:.n$e}");
        let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
        let (sign, e) = e.strip_prefix('-').map_or(('+', e), |e| ('-', e));
        return format!("{out}{}E{sign}{e:0>2}", m.replace('.', ",")).trim().into();
    }
    // Fifteen digits of a number are known. What would follow is noise, and Excel has zeros there.
    let sure = (14.0 - v.abs().log10().floor().max(-20.0)).clamp(0.0, 30.0) as usize;
    // Halves go up, as on paper; the number itself may lie a hair below one.
    let s = if places.len() < sure { format!("{:.*}", places.len(), v.abs() * (1.0 + 1e-15)) } else { format!("{:.sure$}", v.abs()) };
    let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
    let frac = format!("{frac:0<wide$}", wide = places.len());
    let minus = v < 0.0 && s.bytes().any(|b| (b'1'..=b'9').contains(&b));
    // From the right: each place takes a digit, the first one all that are left.
    let mut digits: Vec<char> = if int == "0" { Vec::new() } else { int.chars().collect() };
    let (mut back, mut n) = (Vec::new(), 0);
    let mut one = |c: char, back: &mut Vec<char>| {
        if grouped && n > 0 && n % 3 == 0 {
            back.push('\u{a0}');
        }
        n += 1;
        back.push(c);
    };
    if dot > first {
        for (i, b) in bits[first..=whole].iter().enumerate().rev() {
            match b {
                Bit::Sign(c @ ('0' | '#' | '?'), _) => {
                    match digits.pop() {
                        Some(d) => one(d, &mut back),
                        None if *c == '0' => one('0', &mut back),
                        None => {}
                    }
                    if i == 0 {
                        while let Some(d) = digits.pop() {
                            one(d, &mut back);
                        }
                    }
                }
                // A phone number or a post code: only between digits that are there.
                Bit::Say(s) if !digits.is_empty() || bits[first..first + i].contains(&Bit::Sign('0', 1)) => back.extend(s.chars().rev()),
                _ => {}
            }
        }
    } else {
        back.extend(int.chars().rev());
    }
    if minus {
        out.insert(0, '-');
    }
    out.extend(back.iter().rev());
    // Places marked # show only digits that are something.
    let keep = places.iter().rposition(|&c| c == '0').map_or(0, |i| i + 1).max(frac.trim_end_matches('0').len());
    if keep > 0 {
        if back.is_empty() {
            out.push('0');
        }
        out.push(',');
        out.push_str(&frac[..keep.min(frac.len())]);
    }
    for b in &bits[last + 1..] {
        say(b, &mut out);
    }
    // Zero without a place that shows it is what stands around it („-“ in bookkeeping), or a zero.
    if out.trim().is_empty() { "0".into() } else { out.trim().into() }
}

fn say(b: &Bit, out: &mut String) {
    match b {
        Bit::Say(s) => out.push_str(s),
        Bit::Sign('%', _) => out.push('%'),
        _ => {}
    }
}

/// A day number and a part of the day. None: there is no such date.
fn date(v: f64, bits: &[Bit], mac: bool) -> Option<String> {
    if !(0.0..2_958_466.0).contains(&v) {
        return None;
    }
    // Tenths of a second are shown at most.
    let tenth = bits.windows(2).any(|w| w[0] == Bit::Sign('.', 1) && matches!(w[1], Bit::Sign('0', _)));
    let steps = if tenth { 10.0 } else { 1.0 };
    let total = (v * 86400.0 * steps).round() as i64;
    let (seconds, part) = (total / steps as i64, total % steps as i64);
    let (day, second) = (seconds / 86400, seconds % 86400);
    // Excel believes that there was a 29 February 1900.
    let (y, m, d) = match day + if mac { 1462 } else { 0 } {
        60 => (1900, 2, 29),
        0 => (1900, 1, 0),
        n => civil(n - if n < 60 { 25568 } else { 25569 }),
    };
    let week = (day + if mac { 1462 } else { 0 } + 6) % 7;
    const MONTHS: [&str; 12] = ["leden", "únor", "březen", "duben", "květen", "červen", "červenec", "srpen", "září", "říjen", "listopad", "prosinec"];
    const SHORT: [&str; 12] = ["led", "úno", "bře", "dub", "kvě", "čvn", "čvc", "srp", "zář", "říj", "lis", "pro"];
    const DAYS: [&str; 7] = ["neděle", "pondělí", "úterý", "středa", "čtvrtek", "pátek", "sobota"];
    let hour = second / 3600;
    let half = bits.contains(&Bit::Sign('A', 1));
    let time = |b: Option<&Bit>, c: char| matches!(b, Some(Bit::Sign(o, _) | Bit::All(o)) if *o == c);
    let meant: Vec<&Bit> = bits.iter().filter(|b| matches!(b, Bit::Sign('y' | 'm' | 'd' | 'h' | 's', _) | Bit::All(_))).collect();
    let (mut out, mut k) = (String::new(), 0usize);
    let two = |n: i64, len: usize| if len > 1 { format!("{n:02}") } else { n.to_string() };
    for (i, b) in bits.iter().enumerate() {
        // An m beside hours or seconds are minutes.
        let minutes = time(k.checked_sub(1).map(|k| meant[k]), 'h') || time(meant.get(k + 1).copied(), 's');
        k += meant.get(k).is_some_and(|m| std::ptr::eq(*m, b)) as usize;
        match b {
            Bit::Say(s) => out += s,
            Bit::All('h') => out += &(seconds / 3600).to_string(),
            Bit::All('m') => out += &(seconds / 60).to_string(),
            Bit::All(_) => out += &seconds.to_string(),
            Bit::Sign('y', n) => out += &if *n > 2 { y.to_string() } else { format!("{:02}", y % 100) },
            Bit::Sign('m', n) if minutes => out += &two(second / 60 % 60, *n),
            Bit::Sign('m', 3) => out += SHORT[m as usize - 1],
            Bit::Sign('m', 4) => out += MONTHS[m as usize - 1],
            Bit::Sign('m', 5) => out.extend(MONTHS[m as usize - 1].chars().next()),
            Bit::Sign('m', n) => out += &two(m, *n),
            Bit::Sign('d', 3) => out.extend(DAYS[week as usize].chars().take(2)),
            Bit::Sign('d', n) if *n > 3 => out += DAYS[week as usize],
            Bit::Sign('d', n) => out += &two(d, *n),
            Bit::Sign('h', n) => out += &two(if half { (hour + 11) % 12 + 1 } else { hour }, *n),
            Bit::Sign('s', n) => out += &two(second % 60, *n),
            Bit::Sign('A', _) => out += if hour < 12 { "AM" } else { "PM" },
            Bit::Sign('.', _) if tenth && matches!(bits.get(i + 1), Some(Bit::Sign('0', _))) => out += &format!(",{part}"),
            Bit::Sign('0', _) | Bit::When(..) => {}
            Bit::Sign(c, _) => out.push(*c),
        }
    }
    Some(out.trim().into())
}

/// Year, month and day of a day counted from 1 January 1970 (Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (m <= 2) as i64, m, doy - (153 * mp + 2) / 5 + 1)
}
