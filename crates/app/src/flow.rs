//! What a preview scrolls: text, tables, lines of a listing and pages below one another. A worker
//! makes the [`Doc`], [`crate::preview`] shows it, in Quick Look and in the preview pane.
use crate::fileicons::Own;
use crate::fsys::Entry;
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Dress, Font};
use crate::highlight::Class;
use crate::theme::{Color, Mode, Theme};
use std::ops::Range;
use windows::Win32::Graphics::DirectWrite::{DWRITE_HIT_TEST_METRICS, DWRITE_READING_DIRECTION_RIGHT_TO_LEFT, IDWriteTextLayout};

/// What a reader made of a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Doc {
    pub pieces: Vec<Piece>,
    /// What the rows belong to ([`Row::table`]).
    pub tables: Vec<Table>,
    /// Addresses of the links ([`Style::Link`]), each place in the text with a number of its own,
    /// in reading order. Only http, https and mailto.
    pub links: Vec<String>,
    /// Its tables are sheets that begin at the right: that is where they are shown from.
    pub from_right: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    Text(Para),
    Row(Row),
    File(Line),
    /// A page, by its natural size in DIPs. What stands on it is drawn by whoever has it.
    Page(f32, f32),
    Rule,
}

/// One paragraph, or a stretch of a long text (some 4000 bytes: it is laid out whole, so
/// [`Flow::set`] cuts what has more than [`WHOLE`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Para {
    pub text: String,
    pub look: Look,
    /// Bytes of `text`, in order; styles may overlap (bold and a link), colours may not.
    pub spans: Vec<(Range<usize>, Style)>,
    /// In front of the first line of a list item: "•", "1.1.", "a)".
    pub mark: String,
    /// Steps of indentation.
    pub level: u8,
    /// Depth of quoting: a line at the left for each.
    pub quote: u8,
    /// In a table: how many of the next columns it reaches over. Their own cells are empty.
    pub over: u8,
    /// Read from right to left. None: its first letter that has a direction tells.
    pub rtl: Option<bool>,
}

impl Para {
    pub fn new(look: Look, text: impl Into<String>) -> Para {
        Para { text: text.into(), look, ..Default::default() }
    }

    pub fn from_right(&self) -> bool {
        // Hebrew, Arabic and the scripts beside them, and the invisible marks of a direction.
        let right = |c: char| matches!(c, '\u{590}'..='\u{8FF}' | '\u{200F}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFE}' | '\u{10800}'..='\u{10FFF}' | '\u{1E800}'..='\u{1EFFF}');
        self.rtl.unwrap_or_else(|| self.text.chars().find(|&c| c.is_alphabetic() || matches!(c, '\u{200E}' | '\u{200F}')).is_some_and(right))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Look {
    /// A plain text file: over the whole width.
    Mono,
    /// Code inside a document. Pieces that follow one another are one block.
    Code,
    #[default]
    Body,
    H1,
    H2,
    H3,
    /// What fm itself says about the content („Zobrazeno prvních 8 MB z 12 MB.“).
    Note,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Bold,
    Italic,
    Code,
    /// Index into [`Doc::links`].
    Link(u16),
    Ink(Class),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    /// Index into [`Doc::tables`].
    pub table: u16,
    pub cells: Vec<Para>,
    pub head: bool,
    /// Cells whose text stands at the right, a bit for each; at the end of its line where
    /// [`Para::rtl`] says which end that is.
    pub right: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    /// `fit`: shares of the width, the cells wrap. Otherwise pixels, one line per row, and what is
    /// wider than the view scrolls sideways.
    pub widths: Vec<f32>,
    pub fit: bool,
}

/// An item of a folder or an archive.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub icon: Own,
    pub name: String,
    pub size: String,
    pub level: u8,
}

/// One of each kind, for tests and for a look at them (`FM_FAKE_DOC`).
#[cfg(debug_assertions)]
pub fn sample() -> Doc {
    use crate::fileicons::Cat;
    let set = |look, text: &str, spans: &[(&str, Style)]| {
        let mut p = Para::new(look, text);
        p.spans = spans.iter().map(|(w, s)| (p.text.find(w).map_or(0..0, |i| i..i + w.len()), *s)).collect();
        p
    };
    let item = |mark: &str, level, text| Piece::Text(Para { mark: mark.into(), level, ..set(Look::Body, text, &[]) });
    let row = |table, right, cells: &[&str], head| Piece::Row(Row { table, cells: cells.iter().map(|c| set(Look::Body, c, &[])).collect(), head, right });
    let file = |level, icon, name: &str, size: &str| Piece::File(Line { icon, name: name.into(), size: size.into(), level });
    let mut pieces = vec![
        Piece::Text(set(Look::H1, "Zpráva o měření", &[])),
        Piece::Text(set(
            Look::Body,
            "Odstavec s tučným slovem, kurzívou, kódem let x = 1 a odkazem na návod, dost dlouhý na to, aby se zalomil na další řádek a bylo vidět, jak drží šířku pro čtení.",
            &[("tučným slovem", Style::Bold), ("kurzívou", Style::Italic), ("let x = 1", Style::Code), ("odkazem na návod", Style::Link(0))],
        )),
        Piece::Text(set(Look::H2, "Postup", &[])),
        item("1.", 1, "První krok."),
        item("2.", 1, "Druhý krok, který má delší popis, aby bylo vidět, že další řádky začínají pod prvním písmenem a ne pod číslem."),
        item("•", 2, "Vnořený bod."),
        Piece::Text(Para { quote: 1, ..set(Look::Body, "Citovaný odstavec.", &[]) }),
        Piece::Text(set(Look::Code, "fn main() {\n    println!(\"ahoj\"); // výpis", &[("fn", Style::Ink(Class::Keyword)), ("\"ahoj\"", Style::Ink(Class::Text)), ("// výpis", Style::Ink(Class::Comment))])),
        Piece::Text(set(Look::Code, "}", &[])),
        Piece::Text(set(Look::H3, "Tabulka", &[])),
        row(0, 0b100, &["Položka", "Poznámka", "Cena"], true),
        row(0, 0b100, &["Kabel", "Delší poznámka, která se v buňce zalomí na více řádků.", "120"], false),
        row(0, 0b100, &["Zdroj", "", "1 450"], false),
        Piece::Rule,
        file(0, Own::Folder(None), "Fotky", ""),
        file(1, Own::File(Cat::Image), "obrázek.png", "1,2 MB"),
        file(0, Own::File(Cat::Archive), "záloha.zip", "48 MB"),
    ];
    pieces.extend((1..30).map(|i| row(1, 0b10, &[&format!("A{i}"), &(i * 37).to_string(), "text", "další sloupec", "poslední"], i == 1)));
    pieces.push(Piece::Text(set(Look::Note, "Zobrazeno prvních 30 řádků.", &[])));
    let tables = vec![Table { widths: vec![1.0, 2.0, 0.6], fit: true }, Table { widths: vec![90.0, 90.0, 260.0, 260.0, 260.0], fit: false }];
    Doc { pieces, links: vec!["https://example.test/navod".into()], tables, ..Default::default() }
}

/// Reading width: longer lines are hard to follow.
const COLUMN: f32 = 720.0;
const LINE_H: f32 = 26.0;
/// Between two pages.
const GAP: f32 = 12.0;
const STEP_IN: f32 = 24.0;
/// A row of a table that scrolls sideways.
const ROW_H: f32 = 24.0;
const CELL: (f32, f32) = (8.0, 5.0);
/// Above and below a block of code, inside its ground.
const CODE_PAD: f32 = 10.0;

/// Bytes of a text laid out in one, at most: a megabyte takes DirectWrite half a second, at every new
/// width again.
pub const WHOLE: usize = 8000;
/// Of a name, a size and a mark, which have one line and are laid out in every frame.
const LINE: usize = 1000;
/// Columns of a table: [`Row::right`] has a bit for each.
const COLUMNS: usize = 64;

/// `doc` with nothing in it too long for one layout, whoever made it. Long paragraphs go on in
/// further pieces; what a cell, a line or a table loses is said there.
fn bounded(doc: Doc) -> Doc {
    let line = |s: &mut String| shorten(s, LINE, "…");
    let mut pieces = Vec::with_capacity(doc.pieces.len());
    // The table under way has more columns than are shown.
    let mut wide = None;
    for mut p in doc.pieces {
        if wide.is_some_and(|k| !matches!(&p, Piece::Row(r) if r.table == k)) {
            wide = None;
            pieces.push(Piece::Text(Para::new(Look::Note, format!("Tabulka pokračuje, zobrazeno je prvních {COLUMNS} sloupců."))));
        }
        match &mut p {
            Piece::Text(p) => {
                line(&mut p.mark);
                if p.text.len() > WHOLE {
                    pieces.extend(crate::highlight::cut(std::mem::take(p)));
                    continue;
                }
            }
            Piece::Row(r) => {
                if r.cells.len() > COLUMNS {
                    r.cells.truncate(COLUMNS);
                    wide = Some(r.table);
                }
                for c in r.cells.iter_mut().filter(|c| c.text.len() > WHOLE) {
                    shorten(&mut c.text, WHOLE, "");
                    let end = c.text.len();
                    c.spans.retain_mut(|s| {
                        s.0.end = s.0.end.min(end);
                        !s.0.is_empty()
                    });
                    c.text.push_str(" … (zobrazen jen začátek)");
                }
            }
            Piece::File(l) => {
                line(&mut l.name);
                line(&mut l.size);
            }
            Piece::Page(..) | Piece::Rule => {}
        }
        pieces.push(p);
    }
    if wide.is_some() {
        pieces.push(Piece::Text(Para::new(Look::Note, format!("Tabulka pokračuje, zobrazeno je prvních {COLUMNS} sloupců."))));
    }
    let mut tables = doc.tables;
    tables.iter_mut().for_each(|t| t.widths.truncate(COLUMNS));
    Doc { pieces, tables, ..doc }
}

/// `s` with at most `max` bytes, and `sign` where it was cut.
fn shorten(s: &mut String, max: usize, sign: &str) {
    if s.len() > max {
        s.truncate(s.floor_char_boundary(max));
        s.push_str(sign);
    }
}

/// Cuts a plain text for layout: at line ends, a line too long for one piece wherever it has to be.
pub fn blocks(s: &str) -> Vec<Range<usize>> {
    const MAX: usize = 4000;
    let mut out = Vec::new();
    let mut from = 0;
    while from < s.len() {
        let mut to = (from + MAX).min(s.len());
        while !s.is_char_boundary(to) {
            to -= 1;
        }
        match s[from..to].rfind('\n') {
            // The break itself stands between the two layouts.
            Some(n) if to < s.len() => {
                out.push(from..from + n);
                from += n + 1;
            }
            _ => {
                out.push(from..to);
                from = to;
            }
        }
    }
    out
}

/// A [`Doc`] on screen. A long one is laid out piece by piece: one layout of half a megabyte takes
/// DirectWrite seconds, so only the pieces on screen are made. The place is a piece and the way
/// into it, which stays true whatever the heights of the pieces not laid out yet; those are
/// guessed, and only for the scroll bar.
#[derive(Default)]
pub struct Flow {
    doc: Doc,
    laid: Vec<Laid>,
    /// Of each table whose cells wrap: what the longest word of every column needs.
    least: Vec<Vec<f32>>,
    /// The widest page, and the widest table with fixed columns. Asked for with every piece, so
    /// they are counted once.
    paper: f32,
    grid: f32,
    /// What the heights are for: the width of the view.
    width: f32,
    /// Pages: the enlargement the user chose; None fits the width.
    scale: Option<f32>,
    top: usize,
    off: f32,
    /// Scrolled sideways.
    x: f32,
    /// To do in the next frame, which knows the heights.
    pending: f32,
    go: Option<Go>,
    /// Heights measured, and what had been guessed for the same pieces.
    known: (f32, f32),
    // As painted last:
    view: Rect,
    area: Rect,
    /// Each piece in view: its number, top and height.
    seen: Vec<(usize, f32, f32)>,
    place: (f32, f32),
}

enum Go {
    Start,
    End,
    To(f32),
}

#[derive(Default)]
struct Laid {
    guess: f32,
    height: Option<f32>,
    made: Vec<Set>,
}

/// A text set for drawing, at its place in the piece.
struct Set {
    layout: IDWriteTextLayout,
    at: (f32, f32),
    links: Vec<(u16, Range<u32>)>,
    /// Code within a line has a ground of its own.
    code: Vec<Range<u32>>,
}

impl Set {
    /// Where a stretch of the text is, line by line, from the text's own corner.
    fn rects(&self, r: &Range<u32>) -> Vec<Rect> {
        let mut m = [DWRITE_HIT_TEST_METRICS::default(); 32];
        let mut n = 0;
        unsafe {
            let _ = self.layout.HitTestTextRange(r.start, r.end - r.start, 0.0, 0.0, Some(&mut m), &mut n);
        }
        m.iter().take(n as usize).map(|m| Rect::new(m.left, m.top, m.width, m.height)).collect()
    }
}

/// The styles of `text` with their places as DirectWrite counts them, found in one walk.
fn in_utf16(text: &str, spans: &[(Range<usize>, Style)]) -> Vec<(Range<u32>, Style)> {
    let sane = |p: usize| (0..=p.min(text.len())).rev().find(|&p| text.is_char_boundary(p)).unwrap_or(0);
    let mut at: Vec<usize> = spans.iter().flat_map(|s| [sane(s.0.start), sane(s.0.end)]).collect();
    at.sort_unstable();
    at.dedup();
    let (mut from, mut n) = (0, 0);
    let wide: Vec<u32> = at
        .iter()
        .map(|&p| {
            n += text[from..p].encode_utf16().count() as u32;
            from = p;
            n
        })
        .collect();
    let find = |p: usize| wide[at.binary_search(&sane(p)).unwrap_or(0)];
    spans.iter().map(|(r, s)| (find(r.start)..find(r.end), *s)).filter(|(r, _)| r.start < r.end).collect()
}

/// Whether two pieces are one block of code.
fn one_code(a: &Piece, b: &Piece) -> bool {
    matches!((a, b), (Piece::Text(a), Piece::Text(b)) if a.look == Look::Code && b.look == Look::Code && (a.level, a.quote) == (b.level, b.quote))
}

/// `w` divided by shares, but so that no column breaks its words while others have room to spare.
fn shared(shares: &[f32], least: &[f32], w: f32) -> Vec<f32> {
    let need: f32 = least.iter().sum();
    if need >= w {
        return least.iter().map(|l| l / need * w).collect();
    }
    let mut out = vec![None; shares.len()];
    loop {
        let rest = w - out.iter().flatten().sum::<f32>();
        let sum = shares.iter().zip(&out).filter(|s| s.1.is_none()).map(|s| s.0).sum::<f32>().max(0.01);
        let mut more = false;
        for (o, (share, least)) in out.iter_mut().zip(shares.iter().zip(least)) {
            if o.is_none() && share / sum * rest < *least {
                (*o, more) = (Some(*least), true);
            }
        }
        if !more {
            return out.iter().zip(shares).map(|(o, share)| o.unwrap_or(share / sum * rest)).collect();
        }
    }
}

fn one_table(a: Option<&Piece>, b: &Row) -> bool {
    matches!(a, Some(Piece::Row(a)) if a.table == b.table)
}

impl Flow {
    /// Shows `doc`. The place stays: it may be the same file, changed on the disk.
    pub fn set(&mut self, doc: Doc) {
        if doc.from_right && self.laid.is_empty() {
            // As far as there is something.
            self.x = 1e6;
        }
        let doc = bounded(doc);
        self.paper = doc.pieces.iter().map(|p| if let Piece::Page(w, _) = p { *w } else { 0.0 }).fold(0.0, f32::max);
        self.grid = doc.tables.iter().filter(|t| !t.fit).map(|t| t.widths.iter().sum()).fold(0.0, f32::max);
        self.laid = doc.pieces.iter().map(|_| Laid::default()).collect();
        self.least = doc.tables.iter().map(|t| vec![0.0; if t.fit { t.widths.len() } else { 0 }]).collect();
        for p in &doc.pieces {
            let Piece::Row(r) = p else { continue };
            // (A cell over several columns says nothing about one of them.)
            for (c, least) in r.cells.iter().zip(self.least.get_mut(r.table as usize).into_iter().flatten()).filter(|c| c.0.over == 0) {
                // Wide letters of 13 px. A very long word may break: it would leave nothing to the others.
                let word = c.text.split_whitespace().map(|w| w.chars().count()).max().unwrap_or(0).min(20);
                *least = least.max(word as f32 * 7.2 + 2.0 * CELL.0);
            }
        }
        self.doc = doc;
        self.width = 0.0;
        self.seen.clear();
        self.place = (0.0, 0.0);
    }

    /// Lets go of everything made for a device, a theme or a scale.
    pub fn forget(&mut self) {
        self.laid.iter_mut().for_each(|l| l.made.clear());
    }

    pub fn by(&mut self, dx: f32, dy: f32) {
        self.pending += dy;
        self.x += dx;
    }

    /// One view up or down; a line stays to go on from.
    pub fn page(&mut self, down: bool) {
        let d = (self.view.h - 20.0).max(20.0);
        self.pending += if down { d } else { -d };
    }

    pub fn to_start(&mut self) {
        (self.go, self.pending) = (Some(Go::Start), 0.0);
    }

    pub fn to_end(&mut self) {
        (self.go, self.pending) = (Some(Go::End), 0.0);
    }

    /// To a place of the scroll bar ([`Flow::place`]).
    pub fn to(&mut self, pos: f32) {
        (self.go, self.pending) = (Some(if pos <= 0.0 { Go::Start } else if pos + self.view.h >= self.place.1 - 0.5 { Go::End } else { Go::To(pos) }), 0.0);
    }

    pub fn to_x(&mut self, x: f32) {
        self.x = x;
    }

    /// How far it is scrolled, the length of it all (guessed for what was never in view), and of
    /// what is in view.
    pub fn place(&self) -> (f32, f32, f32) {
        (self.place.0, self.place.1, self.view.h)
    }

    /// The same sideways.
    pub fn across(&self) -> (f32, f32, f32) {
        (self.x, self.wide(), self.view.w)
    }

    /// Where it was painted last, with the margins.
    pub fn area(&self) -> Rect {
        self.area
    }

    /// There is more than fits into the view.
    pub fn scrolls(&self) -> bool {
        self.place.1 > self.view.h + 0.5 || self.wide() > self.view.w + 0.5
    }

    /// The pieces in view.
    pub fn shown(&self) -> Range<usize> {
        self.seen.first().map_or(0, |s| s.0)..self.seen.last().map_or(0, |s| s.0 + 1)
    }

    // ---- pages ---------------------------------------------------------------------------------

    pub fn zooms(&self) -> bool {
        self.paper > 0.0
    }

    /// The enlargement that fits the width, at most twice the natural size.
    fn fitting(&self) -> f32 {
        (self.view.w / self.paper.max(1.0)).clamp(0.01, 2.0)
    }

    /// Of the natural size.
    pub fn scale(&self) -> f32 {
        self.scale.unwrap_or_else(|| self.fitting())
    }

    /// `k` times larger; the point `at` stays where it is (None: the middle).
    pub fn zoom(&mut self, k: f32, at: Option<(f32, f32)>) {
        let fit = self.fitting();
        self.enlarge((self.scale() * k).clamp(fit.min(0.25), 8.0), at);
    }

    pub fn fit(&mut self) {
        self.enlarge(self.fitting(), None);
        self.scale = None;
    }

    fn enlarge(&mut self, to: f32, at: Option<(f32, f32)>) {
        if !self.zooms() || self.view.w <= 0.0 {
            return;
        }
        let (now, v) = (self.scale(), self.view);
        let (px, py) = at.unwrap_or((v.cx(), v.cy()));
        let high = |i: usize| if let Piece::Page(_, h) = self.doc.pieces[i] { h * now } else { 0.0 };
        // The page under the point, and how far down it that is; the gap below does not grow.
        let (mut i, mut y) = (self.top, v.y - self.off);
        while i + 1 < self.laid.len() && y + high(i) + GAP <= py {
            y += high(i) + GAP;
            i += 1;
        }
        let into = py - y;
        let on_page = into.clamp(0.0, high(i));
        let left = self.left(self.paper * now);
        let across = (px - left) / now;
        self.scale = Some(to);
        self.laid.iter_mut().for_each(|l| l.height = None);
        self.known = (0.0, 0.0);
        self.top = i;
        self.off = on_page / now * to + (into - on_page) - (py - v.y);
        self.x = across * to - (px - v.x);
        self.hold_x();
    }

    /// Of the pages in view the one that fills most of it, and how many there are.
    pub fn page_now(&self) -> Option<(usize, usize)> {
        if !self.zooms() {
            return None;
        }
        let part = |s: &&(usize, f32, f32)| (s.1 + s.2).min(self.view.b()) - s.1.max(self.view.y);
        let best = self.seen.iter().rev().max_by(|a, b| part(a).total_cmp(&part(b)))?;
        Some((best.0 + 1, self.laid.len()))
    }

    // ---- places --------------------------------------------------------------------------------

    /// The width of what scrolls sideways: pages, and tables with fixed columns.
    fn wide(&self) -> f32 {
        self.grid.max(self.paper * self.scale())
    }

    fn hold_x(&mut self) {
        self.x = self.x.min(self.wide() - self.view.w).max(0.0);
    }

    /// The left edge of something `w` wide that scrolls sideways once it does not fit.
    fn left(&self, w: f32) -> f32 {
        if w <= self.view.w { self.view.cx() - w / 2.0 } else { self.view.x - self.x }
    }

    /// Where text stands: a column in the middle, as wide as a table that needs more. A plain text
    /// takes the whole width, and so does the note at its end.
    fn column(&self) -> Rect {
        let v = self.view;
        if matches!(self.doc.pieces.first(), Some(Piece::Text(p)) if p.look == Look::Mono) {
            return v;
        }
        let w = self.grid.max(COLUMN).min(v.w);
        Rect::new(v.cx() - w / 2.0, v.y, w, v.h)
    }

    /// The columns of a table: left edges and the right end, scrolled.
    fn edges(&self, k: u16) -> Vec<f32> {
        let Some(t) = self.doc.tables.get(k as usize) else { return Vec::new() };
        let sum: f32 = t.widths.iter().sum::<f32>().max(0.01);
        let col = self.column();
        // From the right all begin where the widest one does.
        let more = if self.doc.from_right { self.wide() - sum } else { 0.0 };
        let (x, w) = if t.fit { (col.x, col.w) } else if sum <= self.view.w { (if self.doc.from_right { col.x + col.w - sum } else { col.x }, sum) } else { (self.view.x - self.x + more, sum) };
        let mut at = x;
        let mut v = vec![x];
        let wide = if t.fit { shared(&t.widths, &self.least[k as usize], w) } else { t.widths.iter().map(|share| share / sum * w).collect() };
        for w in wide {
            at += w;
            v.push(at);
        }
        v
    }

    // ---- layout --------------------------------------------------------------------------------

    fn guess(&self, i: usize) -> f32 {
        // Letters of 12 to 14 px: some 7 px wide, lines some 17 px high.
        let text = |p: &Para, w: f32| {
            let lines = 1 + p.text.bytes().filter(|&b| b == b'\n').count();
            (lines as f32).max((p.text.len() as f32 * 7.0 / w.max(50.0)).ceil()) * 17.0
        };
        let col = self.column().w;
        match &self.doc.pieces[i] {
            Piece::Text(p) => text(p, if p.look == Look::Mono { self.view.w } else { col }) + if p.look == Look::Mono { 0.0 } else { 10.0 },
            Piece::Row(r) => match self.doc.tables.get(r.table as usize) {
                Some(t) if t.fit => r.cells.iter().map(|c| text(c, col / r.cells.len() as f32)).fold(17.0, f32::max) + 2.0 * CELL.1,
                _ => ROW_H,
            },
            Piece::File(_) => LINE_H,
            Piece::Page(_, h) => h * self.scale() + GAP,
            Piece::Rule => 25.0,
        }
    }

    fn height(&mut self, c: &Canvas, t: &Theme, i: usize) -> f32 {
        let text = matches!(self.doc.pieces[i], Piece::Text(_) | Piece::Row(_));
        if let Some(h) = self.laid[i].height.filter(|_| !text || !self.laid[i].made.is_empty()) {
            return h;
        }
        let (made, h) = self.lay(c, t, i);
        let l = &mut self.laid[i];
        if l.height.is_none() {
            self.known.0 += h;
            self.known.1 += l.guess;
        }
        (l.made, l.height) = (made, Some(h));
        h
    }

    fn lay(&self, c: &Canvas, t: &Theme, i: usize) -> (Vec<Set>, f32) {
        let (pieces, col) = (&self.doc.pieces, self.column());
        let (before, after) = (i.checked_sub(1).map(|k| &pieces[k]), pieces.get(i + 1));
        match &pieces[i] {
            Piece::Text(p) if p.look == Look::Mono => {
                // A block of blank lines or an empty one is still a line high.
                let (set, h) = dress(c, t, if p.text.is_empty() { " " } else { &p.text }, &p.spans, Font::Mono, Align::Start, false, false, self.view.w, (0.0, 0.0));
                (set.into_iter().collect(), h)
            }
            // Only parts what would be one: two blocks of code in a row.
            Piece::Text(p) if p.look == Look::Note && p.text.is_empty() => (Vec::new(), 0.0),
            Piece::Text(p) => {
                let quote = p.quote as f32 * 16.0;
                let inset = quote + p.level as f32 * STEP_IN;
                // Code is read from the left even when it begins with a Hebrew word.
                let rtl = p.look != Look::Code && p.from_right();
                let narrow = col.w < 400.0;
                let (font, above, below) = match p.look {
                    Look::H1 => (Font::Label(if narrow { 20 } else { 26 }), 20.0, 10.0),
                    Look::H2 => (Font::Label(if narrow { 17 } else { 20 }), 18.0, 8.0),
                    Look::H3 => (Font::Label(15), 14.0, 6.0),
                    Look::Code => (Font::Mono, if before.is_some_and(|b| one_code(b, &pieces[i])) { 0.0 } else { CODE_PAD }, if after.is_some_and(|a| one_code(&pieces[i], a)) { 0.0 } else { CODE_PAD + 12.0 }),
                    Look::Note => (Font::Small, 6.0, 6.0),
                    _ if narrow => (Font::Body, 0.0, 8.0),
                    _ => (Font::Side, 0.0, 10.0),
                };
                let above = if before.is_none() && p.look != Look::Code { 0.0 } else { above };
                let pad = if p.look == Look::Code { 12.0 } else { 0.0 };
                let (set, h) = dress(c, t, if p.text.is_empty() { " " } else { &p.text }, &p.spans, font, Align::Start, false, rtl, (col.w - inset - 2.0 * pad).max(40.0), (if rtl { quote } else { inset } + pad, above));
                let mut v: Vec<Set> = set.into_iter().collect();
                if !p.mark.is_empty() {
                    // A long one („100.“) may stand out into the margin.
                    let w = (inset - 6.0).max(12.0) + 12.0;
                    let x = if rtl { quote + col.w + 12.0 - w } else { -12.0 };
                    v.extend(dress(c, t, &p.mark, &[], font, Align::End, true, rtl, w, (x, above)).0);
                }
                // Items of one list stand closer than paragraphs.
                let list = |q: Option<&Piece>| matches!(q, Some(Piece::Text(q)) if q.level > 0 && !q.mark.is_empty());
                let below = if p.level > 0 && p.look == Look::Body && list(after) { 4.0 } else { below };
                (v, above + h + below)
            }
            Piece::Row(r) => {
                let edges = self.edges(r.table);
                let fit = self.doc.tables.get(r.table as usize).is_some_and(|t| t.fit);
                let mut v = Vec::new();
                let mut high = 17.0f32;
                for (k, p) in r.cells.iter().enumerate().take(edges.len().saturating_sub(1)) {
                    let end = (k + 1 + p.over as usize).min(edges.len() - 1);
                    let (x, w) = (edges[k] - edges[0], edges[end] - edges[k]);
                    let font = match (r.head, fit) {
                        (true, true) => Font::BodyStrong,
                        (false, true) => Font::Body,
                        _ => Font::Small,
                    };
                    let rtl = p.from_right();
                    let align = if r.right >> k.min(63) & 1 == 1 { if rtl && p.rtl.is_none() { Align::Start } else { Align::End } } else if r.head && !fit { Align::Center } else { Align::Start };
                    let (set, h) = dress(c, t, &p.text, &p.spans, font, align, !fit, rtl, (w - 2.0 * CELL.0).max(8.0), (x + CELL.0, if fit { CELL.1 } else { 4.0 }));
                    high = high.max(h);
                    v.extend(set);
                }
                let below = if one_table(after, r) { 0.0 } else { 14.0 };
                (v, if fit { high + 2.0 * CELL.1 } else { ROW_H } + below)
            }
            Piece::File(_) => (Vec::new(), LINE_H),
            Piece::Page(_, h) => (Vec::new(), h * self.scale() + if after.is_some() { GAP } else { 0.0 }),
            Piece::Rule => (Vec::new(), 25.0),
        }
    }

    // ---- painting ------------------------------------------------------------------------------

    /// Paints what is in view. `page` draws the page with that number into its place.
    pub fn draw(&mut self, c: &mut Canvas, t: &Theme, area: Rect, pad: (f32, f32), page: &mut dyn FnMut(&mut Canvas, usize, Rect)) {
        self.area = area;
        self.view = area.inset(pad.0, pad.1);
        self.seen.clear();
        let Some(last) = self.laid.len().checked_sub(1) else { return };
        let view = self.view;
        // The same file reloaded shorter: back within the content.
        self.top = self.top.min(last);
        if self.width != view.w {
            // Lines break elsewhere now: the same share of the top piece stays above the view.
            let part = self.laid[self.top].height.map_or(0.0, |h| self.off / h.max(1.0));
            let fresh = self.width == 0.0;
            self.width = view.w;
            self.known = (0.0, 0.0);
            for i in 0..=last {
                self.laid[i] = Laid { guess: self.guess(i), ..Default::default() };
            }
            if !fresh {
                self.off = part * self.height(c, t, self.top);
            }
        }
        match self.go.take() {
            Some(Go::Start) => (self.top, self.off) = (0, 0.0),
            // From the last piece upwards: nothing before it has to be laid out.
            Some(Go::End) => (self.top, self.off) = (last, self.height(c, t, last)),
            Some(Go::To(pos)) => {
                let mut left = pos;
                self.top = last;
                for i in 0..=last {
                    let h = self.about(i);
                    if left < h {
                        self.top = i;
                        break;
                    }
                    left -= h;
                }
                let h = self.about(self.top);
                self.off = left / h.max(1.0) * self.height(c, t, self.top);
            }
            None => {}
        }
        self.off += std::mem::take(&mut self.pending);
        while self.off < 0.0 && self.top > 0 {
            self.top -= 1;
            self.off += self.height(c, t, self.top);
        }
        self.off = self.off.max(0.0);
        while self.top < last && self.off >= self.height(c, t, self.top) {
            self.off -= self.height(c, t, self.top);
            self.top += 1;
        }
        // Not past the end: the last piece's end stays at the bottom.
        let mut below = -self.off;
        let mut i = self.top;
        while i <= last && below < view.h {
            below += self.height(c, t, i);
            i += 1;
        }
        let mut back = view.h - below;
        while back > 0.0 {
            if self.off >= back {
                self.off -= back;
                break;
            }
            back -= self.off;
            self.off = 0.0;
            if self.top == 0 {
                break;
            }
            self.top -= 1;
            self.off = self.height(c, t, self.top);
        }
        self.hold_x();
        let mut y = view.y - self.off;
        for i in self.top..=last {
            if y >= area.b() {
                break;
            }
            let h = self.height(c, t, i);
            self.seen.push((i, y, h));
            y += h;
        }
        self.grounds(c, t);
        for k in 0..self.seen.len() {
            self.paint(c, t, k, page);
        }
        // Pieces far behind are let go: a long read must not end up holding all of them.
        let near = self.top.saturating_sub(8)..self.shown().end + 64;
        self.laid.iter_mut().enumerate().filter(|(i, _)| !near.contains(i)).for_each(|(_, l)| l.made.clear());
        let sum = |r: Range<usize>| r.map(|i| self.about(i)).sum::<f32>();
        let above = sum(0..self.top);
        self.place = (above + self.off, above + sum(self.top..last + 1));
    }

    /// A piece's height, or a guess corrected by how wrong the others were.
    fn about(&self, i: usize) -> f32 {
        let l = &self.laid[i];
        l.height.unwrap_or(l.guess * if self.known.1 > 0.0 { self.known.0 / self.known.1 } else { 1.0 })
    }

    /// The ground of each block of code, in one piece whatever number of pieces it was cut into.
    fn grounds(&self, c: &mut Canvas, t: &Theme) {
        let mut k = 0;
        while k < self.seen.len() {
            let (i, y, h) = self.seen[k];
            let Piece::Text(p) = &self.doc.pieces[i] else { k += 1; continue };
            if p.look != Look::Code {
                k += 1;
                continue;
            }
            let mut b = y + h;
            while let Some(&(_, y, h)) = self.seen.get(k + 1).filter(|n| one_code(&self.doc.pieces[i], &self.doc.pieces[n.0])) {
                b = y + h;
                k += 1;
            }
            // The room below belongs to the block only at its end.
            let more = self.doc.pieces.get(self.seen[k].0 + 1).is_some_and(|n| one_code(&self.doc.pieces[i], n));
            // Cut off where it goes on out of view.
            let above = if i > 0 && one_code(&self.doc.pieces[i - 1], &self.doc.pieces[i]) { 20.0 } else { 0.0 };
            let inset = p.quote as f32 * 16.0 + p.level as f32 * STEP_IN;
            let col = self.column();
            let r = Rect::new(col.x + inset, y - above, col.w - inset, b - y + above - if more { 0.0 } else { 12.0 }).snap(c.scale);
            c.round(r, 6.0, t.field);
            if t.mode == Mode::HighContrast {
                c.round_stroke(r, 6.0, t.edge, 0.0);
            }
            k += 1;
        }
    }

    fn paint(&mut self, c: &mut Canvas, t: &Theme, k: usize, page: &mut dyn FnMut(&mut Canvas, usize, Rect)) {
        let (i, y, h) = self.seen[k];
        let col = self.column();
        let sets = |c: &mut Canvas, x: f32, ink: Color| {
            for s in &self.laid[i].made {
                let (x, y) = (x + s.at.0, y + s.at.1);
                for r in s.code.iter().flat_map(|r| s.rects(r)) {
                    c.round(r.offset(x, y).inset(-2.0, 0.0), 3.0, t.field);
                }
                c.draw_layout(&s.layout, x, y, ink);
            }
        };
        match &self.doc.pieces[i] {
            Piece::Text(p) => {
                for q in 0..p.quote {
                    // Through the space below only to what is quoted too.
                    let on = matches!(self.doc.pieces.get(i + 1), Some(Piece::Text(n)) if n.quote > q);
                    c.fill(Rect::new(col.x + q as f32 * 16.0, y, 3.0, h - if on { 0.0 } else { 8.0 }), t.ink4);
                }
                let ink = match p.look {
                    Look::Note => t.ink2,
                    _ if p.quote > 0 => t.ink2,
                    _ => t.ink,
                };
                sets(c, if p.look == Look::Mono { self.view.x } else { col.x }, ink);
            }
            Piece::Row(r) => {
                let edges = self.edges(r.table);
                let (Some(&x), Some(&end)) = (edges.first(), edges.last()) else { return };
                let before = i.checked_sub(1).and_then(|k| self.doc.pieces.get(k));
                let row = Rect::new(x, y, end - x, h - if one_table(self.doc.pieces.get(i + 1), r) { 0.0 } else { 14.0 });
                if r.head {
                    c.fill(row, t.field);
                }
                if !one_table(before, r) {
                    c.hline(x, end, row.y, t.edge);
                }
                c.hline(x, end, row.b() - 1.0 / c.scale, t.edge);
                if self.doc.tables.get(r.table as usize).is_some_and(|t| !t.fit) {
                    let mut next = 0;
                    for (k, &x) in edges.iter().enumerate().filter(|e| e.0 <= r.cells.len()) {
                        if k >= next {
                            c.vline(x, row.y, row.b(), t.edge);
                            next = k + 1 + r.cells.get(k).map_or(0, |p| p.over as usize);
                        }
                    }
                }
                sets(c, x, t.ink);
            }
            Piece::File(l) => {
                let r = Rect::new(col.x, y, col.w, h);
                let x = r.x + l.level as f32 * 20.0;
                let none = Entry { name: String::new(), is_dir: false, size: 0, modified: 0, created: 0, attrs: 0, full: None, shell: None, origin: None, sized: false, label: None };
                crate::fileicons::draw(c, t, l.icon, &none, Rect::new(x, r.y + (h - 18.0) / 2.0, 18.0, 18.0), None, 1.0);
                let (name, size) = name_and_size(r.cut_left(x + 26.0 - r.x), &l.size, &|s| c.measure(s, Font::Small).ceil());
                if let Some((size, r)) = size {
                    c.text(size, r, Font::Small, t.ink2, Align::End);
                }
                c.text(&l.name, name, Font::Body, t.ink, Align::Start);
            }
            Piece::Page(w, h) => {
                let z = self.scale();
                page(c, i, Rect::new(self.left(self.paper * z) + (self.paper - w) * z / 2.0, y, w * z, h * z).snap(c.scale));
            }
            Piece::Rule => c.hline(col.x, col.r(), y + 12.0, t.edge),
        }
    }

    // ---- what is where -------------------------------------------------------------------------

    /// The place of each link in view, line by line, in reading order.
    pub fn links_shown(&self) -> Vec<(u16, Vec<Rect>)> {
        let mut v: Vec<(u16, Vec<Rect>)> = Vec::new();
        for &(i, y, _) in &self.seen {
            let x = match &self.doc.pieces[i] {
                Piece::Text(p) if p.look == Look::Mono => self.view.x,
                Piece::Row(r) => self.edges(r.table).first().copied().unwrap_or_default(),
                _ => self.column().x,
            };
            for s in &self.laid[i].made {
                for (n, r) in &s.links {
                    let r = s.rects(r).into_iter().map(|r| r.offset(x + s.at.0, y + s.at.1)).filter(|r| r.intersects(&self.area)).collect::<Vec<_>>();
                    if r.is_empty() {
                        continue;
                    }
                    match v.last_mut() {
                        // A paragraph was cut within it (highlight.rs): it is one link all the same.
                        Some(l) if l.0 == *n => l.1.extend(r),
                        _ => v.push((*n, r)),
                    }
                }
            }
        }
        v
    }

    pub fn link_at(&self, x: f32, y: f32) -> Option<u16> {
        self.links_shown().into_iter().find(|l| l.1.iter().any(|r| r.contains(x, y))).map(|l| l.0)
    }

    /// The words that are a link, of one in view.
    pub fn link_text(&self, n: u16) -> String {
        let of = |p: &Para| Some(p.text.get(p.spans.iter().find(|s| s.1 == Style::Link(n))?.0.clone())?.to_string());
        let r = self.shown();
        // One that was cut with its paragraph may go on in the piece before or behind those in view.
        let near = self.doc.pieces.iter().take(r.end + 1).skip(r.start.saturating_sub(1));
        let all = near.filter_map(|p| match p {
            Piece::Text(p) => of(p),
            Piece::Row(r) => r.cells.iter().find_map(of),
            _ => None,
        });
        // (The space between them was cut away.)
        all.collect::<Vec<_>>().join(" ")
    }

    /// The address of a link.
    pub fn link(&self, n: u16) -> Option<&str> {
        self.doc.links.get(n as usize).map(String::as_str)
    }

    /// The text from the first piece in view on, at most `max` bytes of it.
    pub fn words(&self, max: usize) -> String {
        let mut s = String::new();
        for p in self.doc.pieces.iter().skip(self.top) {
            let line = match p {
                Piece::Text(p) if p.mark.is_empty() => p.text.clone(),
                Piece::Text(p) => format!("{} {}", p.mark, p.text),
                Piece::Row(r) => r.cells.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join("\t"),
                Piece::File(l) if l.size.is_empty() => l.name.clone(),
                Piece::File(l) => format!("{}, {}", l.name, l.size),
                Piece::Page(..) | Piece::Rule => continue,
            };
            let room = max - s.len();
            let cut = (0..=line.len().min(room)).rev().find(|&k| line.is_char_boundary(k)).unwrap_or(0);
            s += &line[..cut];
            if s.len() + 1 >= max {
                break;
            }
            s.push('\n');
        }
        s
    }
}

/// Where the name of a [`Line`] stands in `r`, and what is said at its right end. Deep in an archive
/// a narrow pane has no room for both: which one it is comes before how large, so of „3 soubory,
/// 1,2 MB“ first the size alone stays, then nothing.
fn name_and_size<'a>(r: Rect, size: &'a str, wide: &dyn Fn(&str) -> f32) -> (Rect, Option<(&'a str, Rect)>) {
    const NAME: f32 = 90.0;
    let short = size.rsplit(", ").next().unwrap_or("");
    let fits = [size, short].into_iter().map(|s| (s, wide(s))).find(|(s, w)| !s.is_empty() && r.w - w - 16.0 >= NAME);
    match fits {
        Some((s, w)) => (r.cut_right(w + 16.0), Some((s, r.right(w)))),
        None => (r.cut_right(16.0), None),
    }
}

/// A text set at `at`, with its height. `rtl`: it starts at the right.
#[allow(clippy::too_many_arguments)]
fn dress(c: &Canvas, t: &Theme, text: &str, spans: &[(Range<usize>, Style)], font: Font, align: Align, one: bool, rtl: bool, width: f32, at: (f32, f32)) -> (Option<Set>, f32) {
    let spans = in_utf16(text, spans);
    let hc = t.mode == Mode::HighContrast;
    let mut parts = Vec::new();
    let mut inks: Vec<(Color, Dress)> = Vec::new();
    let mut ink = |col: Color| {
        if let Some(d) = inks.iter().find(|i| i.0 == col) {
            return Some(d.1.clone());
        }
        let d = Dress::Ink(c.ink(col)?);
        inks.push((col, d.clone()));
        Some(d)
    };
    for (r, s) in &spans {
        let mut put = |d: Option<Dress>| parts.extend(d.map(|d| (r.clone(), d)));
        match s {
            Style::Bold => put(Some(Dress::Strong)),
            Style::Italic => put(Some(Dress::Slanted)),
            Style::Code => put(Some(Dress::Mono)),
            Style::Link(_) => {
                put(Some(Dress::Under));
                put(ink(t.accent_glyph));
            }
            // High contrast has one colour for text: keywords stand out by weight.
            Style::Ink(Class::Keyword) if hc => put(Some(Dress::Strong)),
            Style::Ink(_) if hc => {}
            Style::Ink(class) => put(ink(t.code(*class))),
        }
    }
    let made = c.g.dressed_layout(text, font, align, one, width, &parts);
    if let Some(m) = made.as_ref().filter(|_| rtl) {
        let _ = unsafe { m.0.SetReadingDirection(DWRITE_READING_DIRECTION_RIGHT_TO_LEFT) };
    }
    let h = made.as_ref().map_or(0.0, |m| m.1);
    let of = |f: &dyn Fn(&Style) -> bool| spans.iter().filter(|s| f(&s.1)).cloned().collect::<Vec<_>>();
    let links = of(&|s| matches!(s, Style::Link(_))).into_iter().map(|(r, s)| (if let Style::Link(n) = s { n } else { 0 }, r)).collect();
    let code = of(&|s| *s == Style::Code).into_iter().map(|s| s.0).collect();
    (made.map(|m| Set { layout: m.0, at, links, code }), h)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::theme::AccentPalette;

    /// Paints frames of a view `w` by `h`; `f` sees the flow after each.
    /// Markdown that is cut (highlight.rs) at the space before „programu“, with another link behind.
    pub fn link_over_a_cut() -> String {
        format!("{}[Dokumentace k instalaci programu](https://a.cz) {}[další](https://b.cz)", "slovo ".repeat(662), "slovo ".repeat(800))
    }

    struct Stage {
        g: crate::gfx::Gfx,
        t: Theme,
        out: std::path::PathBuf,
    }

    impl Stage {
        fn new(name: &str) -> Stage {
            let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
            Stage { g: crate::gfx::Gfx::new().unwrap(), t: Theme::light(&AccentPalette::default()), out: std::env::temp_dir().join(format!("fm-flow-{name}-{}.png", std::process::id())) }
        }
        fn draw(&self, f: &mut Flow, w: f32, h: f32) {
            self.g.render_png(&self.out, w, h, 1.0, |c| f.draw(c, &self.t, Rect::new(0.0, 0.0, w, h), (12.0, 12.0), &mut |_, _, _| {})).unwrap();
        }
    }

    impl Drop for Stage {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.out);
        }
    }

    fn text(s: &str) -> Doc {
        Doc { pieces: blocks(s).into_iter().map(|r| Piece::Text(Para::new(Look::Mono, &s[r]))).collect(), ..Default::default() }
    }

    fn lines(n: usize) -> String {
        (0..n).map(|i| format!("řádek {i}\n")).collect()
    }

    fn made(f: &Flow) -> usize {
        f.laid.iter().filter(|l| !l.made.is_empty()).count()
    }

    #[test]
    fn long_text_is_cut_into_blocks_without_losing_any() {
        let lines = lines(3000);
        let b = blocks(&lines);
        assert!(b.len() > 5 && b.iter().all(|r| r.len() <= 4000));
        let back: Vec<&str> = b.iter().map(|r| &lines[r.clone()]).collect();
        assert_eq!(back.join("\n"), lines.trim_end_matches('\n').to_string() + if lines.ends_with('\n') && b.last().unwrap().end == lines.len() { "\n" } else { "" });
        // One line without an end, of two-byte letters: cut at letters, nothing dropped.
        let one = "ž".repeat(9000);
        assert_eq!(blocks(&one).iter().map(|r| &one[r.clone()]).collect::<String>(), one);
        assert_eq!(blocks("\n\n\n"), vec![0..3]);
        assert!(blocks("").is_empty());
    }

    #[test]
    fn a_long_text_scrolls_from_its_top_to_its_end_and_back() {
        let s = Stage::new("ends");
        let mut f = Flow::default();
        f.set(text(&lines(200_000)));
        let n = f.laid.len();
        s.draw(&mut f, 500.0, 400.0);
        assert_eq!((f.shown().start, f.place().0), (0, 0.0));
        f.by(0.0, -50.0);
        s.draw(&mut f, 500.0, 400.0);
        assert_eq!(f.place().0, 0.0, "not above the top");
        f.to_end();
        s.draw(&mut f, 500.0, 400.0);
        let (pos, len, view) = f.place();
        assert_eq!(f.shown().end, n);
        assert!((pos + view - len).abs() < 1.0, "{pos} {len} {view}");
        assert!(f.words(64 << 10).trim_end().ends_with("řádek 199999"));
        // Two thousand kilobytes, of which a few pieces are laid out.
        assert!(n > 500 && made(&f) < 90, "{n} {}", made(&f));
        f.page(false);
        s.draw(&mut f, 500.0, 400.0);
        assert!((f.place().0 - (pos - view + 20.0)).abs() < 1.0);
        f.by(0.0, 1e6);
        s.draw(&mut f, 500.0, 400.0);
        assert!((f.place().0 - pos).abs() < 1.0, "not past the end");
        // The scroll bar in the middle comes to the middle.
        let len = f.place().1;
        f.to(len / 2.0);
        s.draw(&mut f, 500.0, 400.0);
        assert!((f.place().0 / f.place().1 - 0.5).abs() < 0.02, "{:?}", f.place());
        assert!((n / 2 - 20..n / 2 + 20).contains(&f.shown().start), "{:?} of {n}", f.shown());
        f.to_start();
        s.draw(&mut f, 500.0, 400.0);
        assert_eq!((f.shown().start, f.place().0), (0, 0.0));
    }

    #[test]
    fn a_column_is_as_wide_as_its_longest_word() {
        assert_eq!(shared(&[1.0, 3.0], &[10.0, 10.0], 100.0), [25.0, 75.0]);
        assert_eq!(shared(&[1.0, 8.0, 1.0], &[30.0, 40.0, 10.0], 100.0), [30.0, 60.0, 10.0]);
        // Too narrow for all of them.
        assert_eq!(shared(&[1.0, 1.0], &[150.0, 50.0], 100.0), [75.0, 25.0]);
        assert_eq!(shared(&[], &[], 100.0), [0.0; 0]);
        assert_eq!(shared(&[0.0, 0.0], &[16.0, 16.0], 100.0), [16.0, 16.0]);
    }

    #[test]
    fn code_takes_the_colours_of_a_new_theme() {
        let mut s = Stage::new("colours");
        let doc = Doc { pieces: crate::highlight::pieces(Look::Mono, "rs", "fn a() -> u8 { 7 } // b\nlet c = \"d\";"), ..Default::default() };
        let mut shown = |f: &mut Flow, t: Theme| {
            s.t = t;
            s.draw(f, 400.0, 100.0);
            std::fs::read(&s.out).unwrap()
        };
        let [light, dark] = [Theme::light, Theme::dark].map(|t| t(&AccentPalette::default()));
        let (mut open, mut fresh) = (Flow::default(), Flow::default());
        open.set(doc.clone());
        fresh.set(doc);
        let before = shown(&mut open, light);
        open.forget();
        let after = shown(&mut open, dark.clone());
        assert!(after != before && after == shown(&mut fresh, dark));
    }

    #[test]
    fn the_place_survives_another_width_and_a_shorter_file() {
        let s = Stage::new("place");
        let mut f = Flow::default();
        let long: String = (0..2000).map(|i| format!("{i} {}\n", "slovo ".repeat(30))).collect();
        f.set(text(&long));
        s.draw(&mut f, 900.0, 400.0);
        f.to(f.place().1 * 0.4);
        s.draw(&mut f, 900.0, 400.0);
        let (top, part) = (f.top, f.off / f.laid[f.top].height.unwrap());
        s.draw(&mut f, 300.0, 400.0);
        assert_eq!(f.top, top);
        assert!((f.off / f.laid[f.top].height.unwrap() - part).abs() < 0.01);
        s.draw(&mut f, 900.0, 400.0);
        assert!(f.top == top && (f.off / f.laid[f.top].height.unwrap() - part).abs() < 0.01);
        // Nor does another theme or device, which takes the layouts, move it.
        let at = f.place();
        f.forget();
        assert_eq!((made(&f), f.place()), (0, at));
        s.draw(&mut f, 900.0, 400.0);
        assert!(made(&f) > 0 && f.place() == at);
        // The same file grew: the reader stays where they are.
        f.set(text(&(long.clone() + "konec\n")));
        s.draw(&mut f, 900.0, 400.0);
        assert!(f.top == top && (f.off / f.laid[f.top].height.unwrap() - part).abs() < 0.01);
        // And shorter: back within the text.
        f.set(text("jen\ntři\nřádky"));
        s.draw(&mut f, 900.0, 400.0);
        assert_eq!((f.shown(), f.place().0, f.scrolls()), (0..1, 0.0, false));
        f.set(Doc::default());
        s.draw(&mut f, 900.0, 400.0);
        assert_eq!(f.shown(), 0..0);
    }

    /// Where a text begins, by what the document says or its first letter; the mark of an item goes
    /// with it, code and plain text do not.
    #[test]
    fn hebrew_and_arabic_begin_at_the_right() {
        let s = Stage::new("rtl");
        let (he, cs) = ("שלום, Praha 2026.", "Praha שלום.");
        let p = |text: &str, rtl| Para { rtl, ..Para::new(Look::Body, text) };
        let all = [(p(he, None), true), (p(cs, None), false), (p("12. مرحبا", None), true), (p("\u{200F}Praha", None), true), (p(cs, Some(true)), true), (p(he, Some(false)), false), (p("2026", None), false), (Para::new(Look::Code, he), false), (Para::new(Look::H1, he), true)];
        let mut f = Flow::default();
        let item = Para { mark: "1.".into(), level: 1, ..p(he, None) };
        let row = Row { cells: vec![p("שלום", None), p("ano", None), p("שלום", None), p("שלום", Some(true)), p("ano", None)], right: 0b11100, ..Default::default() };
        f.set(Doc { pieces: all.iter().map(|a| Piece::Text(a.0.clone())).chain([Piece::Text(item), Piece::Row(row)]).collect(), tables: vec![Table { widths: vec![1.0; 5], fit: true }], ..Default::default() });
        s.draw(&mut f, 900.0, 900.0);
        // Left and right end of what was set, within the column.
        let ends = |set: &Set| {
            let r = set.rects(&(0..1000));
            (set.at.0 + r.iter().map(|r| r.x).fold(f32::MAX, f32::min), set.at.0 + r.iter().map(|r| r.x + r.w).fold(0.0, f32::max))
        };
        let w = f.column().w;
        for (i, (p, right)) in all.iter().enumerate() {
            let (from, to) = ends(&f.laid[i].made[0]);
            assert!(if *right { to > w - 13.0 && from > 100.0 } else { from < 13.0 && to < w - 100.0 }, "{p:?}: {from} {to} of {w}");
        }
        let (words, mark) = (ends(&f.laid[all.len()].made[0]), ends(&f.laid[all.len()].made[1]));
        assert!(words.1 <= w - STEP_IN + 1.0 && mark.0 > words.1 && mark.0 < words.1 + 13.0 && mark.1 <= w + 1.0, "{words:?} {mark:?}");
        // At the left side of its cell, at the right one.
        let sides: Vec<(bool, bool)> = f.laid[all.len() + 1].made.iter().map(ends).enumerate().map(|(k, e)| (e.0 - w / 5.0 * (k as f32) < 20.0, w / 5.0 * (k as f32 + 1.0) - e.1 < 20.0)).collect();
        assert_eq!(sides, [(false, true), (true, false), (false, true), (true, false), (false, true)]);
        // A plain text is read as an editor shows it.
        let mut f = Flow::default();
        f.set(text(he));
        s.draw(&mut f, 900.0, 900.0);
        assert!(ends(&f.laid[0].made[0]).0 < 1.0);
        // A sheet that begins at the right is shown from there.
        let mut f = Flow::default();
        let sheet = |table, n| Piece::Row(Row { table, cells: vec![p("a", None); n], ..Default::default() });
        let table = |n| Table { widths: vec![200.0; n], fit: false };
        f.set(Doc { pieces: vec![sheet(0, 9), sheet(1, 5), sheet(2, 2)], tables: vec![table(9), table(5), table(2)], from_right: true, ..Default::default() });
        s.draw(&mut f, 900.0, 300.0);
        assert_eq!(f.across(), (1800.0 - 876.0, 1800.0, 876.0));
        // Each of its sheets, however wide the others are.
        let ends = |f: &Flow| [0, 1, 2].map(|k| (f.edges(k)[0], *f.edges(k).last().unwrap()));
        assert_eq!(ends(&f), [(888.0 - 1800.0, 888.0), (888.0 - 1000.0, 888.0), (888.0 - 400.0, 888.0)]);
        // The end at the left is that of the widest; a narrower one has gone out at the right by then.
        f.by(-9999.0, 0.0);
        s.draw(&mut f, 900.0, 300.0);
        assert_eq!((f.across().0, ends(&f)[0], ends(&f)[1]), (0.0, (12.0, 1812.0), (812.0, 1812.0)));
    }

    /// A long paragraph, and it was cut within the words of a link: that is one link all the same.
    #[test]
    fn a_link_over_two_pieces_is_one() {
        let s = Stage::new("link");
        let mut f = Flow::default();
        f.set(crate::markdown::read(&link_over_a_cut()).unwrap());
        assert!(f.doc.pieces.len() > 2);
        s.draw(&mut f, 900.0, 3000.0);
        let v = f.links_shown();
        assert_eq!(v.iter().map(|l| l.0).collect::<Vec<_>>(), [0, 1]);
        // The end of a line, the next one, and the first of the next piece.
        assert!(v[0].1.len() > 1 && v[0].1.is_sorted_by(|a, b| a.y < b.y), "{v:?}");
        assert_eq!((f.link_text(0).as_str(), f.link_text(1).as_str()), ("Dokumentace k instalaci programu", "další"));
        assert!(v[0].1.iter().all(|r| f.link_at(r.cx(), r.cy()) == Some(0)));
        // Its whole name also when only the end of it is in view.
        s.draw(&mut f, 900.0, 60.0);
        f.to(v[0].1.last().unwrap().y - 12.0);
        s.draw(&mut f, 900.0, 60.0);
        assert_eq!((f.shown(), f.links_shown()[0].0, f.link_text(0).as_str()), (1..2, 0, "Dokumentace k instalaci programu"));
    }

    /// Every kind of piece, a view at a time: each comes into view, only what is seen is laid out,
    /// and the end is where the bar says.
    #[test]
    fn a_document_of_all_kinds_scrolls_through() {
        let s = Stage::new("kinds");
        for w in [260.0, 420.0, 900.0] {
            let mut f = Flow::default();
            f.set(sample());
            s.draw(&mut f, w, 500.0);
            let (mut next, n) = (0, f.laid.len());
            for _ in 0..40 {
                let r = f.shown();
                assert!(r.start <= next && f.seen.windows(2).all(|p| (p[0].1 + p[0].2 - p[1].1).abs() < 0.01), "{w}: {r:?} after {next}");
                next = next.max(r.end);
                f.page(true);
                s.draw(&mut f, w, 500.0);
            }
            let (pos, len, view) = f.place();
            assert!(next == n && (pos + view - len).abs() < 1.0, "{w}: {next} of {n}, {pos} {len} {view}");
            // Sideways as far as the widest table goes, and only the table moves.
            f.to_start();
            s.draw(&mut f, w, 500.0);
            let link = f.links_shown();
            f.by(5000.0, 0.0);
            s.draw(&mut f, w, 500.0);
            assert_eq!((f.across(), f.links_shown()), ((960.0 - (w - 24.0), 960.0, w - 24.0), link));
            assert!((f.edges(1).last().unwrap() - (w - 12.0)).abs() < 0.01 && (f.edges(0)[0] - f.column().x).abs() < 0.01);
            f.by(-9999.0, 0.0);
            s.draw(&mut f, w, 500.0);
            assert_eq!(f.across().0, 0.0);
        }
        let mut f = Flow::default();
        f.set(sample());
        s.draw(&mut f, 900.0, 500.0);
        assert!(made(&f) < f.laid.len() / 2);
        // The link is where its words are; a screen reader gets the same text.
        let (n, r) = f.links_shown().remove(0);
        assert_eq!((n, r.len(), f.link_at(r[0].cx(), r[0].cy()), f.link_at(r[0].x - 3.0, r[0].cy())), (0, 1, Some(0), None));
        assert_eq!((f.link_text(0).as_str(), f.link(0)), ("odkazem na návod", Some("https://example.test/navod")));
        let words = f.words(64 << 10);
        assert!(words.starts_with("Zpráva o měření\n") && ["1. První krok.\n", "Kabel\tDelší poznámka", "obrázek.png, 1,2 MB\n", "\nA29\t1073\t"].iter().all(|w| words.contains(w)), "{words}");
        assert!(f.words(100).len() <= 100);
        // On two lines it has two places.
        s.draw(&mut f, 300.0, 500.0);
        assert!(f.links_shown()[0].1.len() <= 2);
    }

    /// The styles of a cell go where its text went, and what is said about the rest is no part of a link.
    #[test]
    fn a_cut_cell_keeps_the_styles_of_what_is_left() {
        let s = Stage::new("cut");
        let text = "ž".repeat(1 << 20);
        let mut spans: Vec<_> = (0..1 << 18).map(|n| (n * 8..n * 8 + 4, Style::Bold)).collect();
        spans.push((8..text.len(), Style::Link(0)));
        let cell = Para { spans, ..Para::new(Look::Body, text) };
        let mut f = Flow::default();
        f.set(Doc { pieces: vec![Piece::Row(Row { cells: vec![cell], ..Default::default() })], tables: vec![Table { widths: vec![1.0], fit: true }], links: vec!["https://example.test/".into()], ..Default::default() });
        s.draw(&mut f, 700.0, 500.0);
        assert_eq!(f.link_text(0), "ž".repeat(WHOLE / 2 - 4));
        let Piece::Row(r) = &f.doc.pieces[0] else { panic!() };
        assert!(r.cells[0].spans.iter().all(|s| s.0.start < s.0.end && s.0.end <= WHOLE) && r.cells[0].spans.len() == WHOLE / 8 + 1);
    }

    /// What this thread had of the processor: other programs do not count.
    fn worked() -> std::time::Duration {
        use windows::Win32::{Foundation::FILETIME, System::Threading::{GetCurrentThread, GetThreadTimes}};
        let mut t = [FILETIME::default(); 4];
        let [made, ended, kernel, user] = &mut t;
        unsafe { GetThreadTimes(GetCurrentThread(), made, ended, kernel, user).unwrap() };
        std::time::Duration::from_nanos(t[2..].iter().map(|t| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64).sum::<u64>() * 100)
    }

    /// Whatever a reader or a helper process gives: the window's thread takes it in and paints it at
    /// two widths, at both ends, in a time that grows no faster than the document.
    #[test]
    fn no_document_is_too_big_for_the_window() {
        let s = Stage::new("big");
        let long = "slovo ".repeat((8 << 20) / 6);
        let row = |table, cells: Vec<Para>| Piece::Row(Row { table, cells, ..Default::default() });
        let cell = |t: &str| Para::new(Look::Body, t);
        let table = |fit| Table { widths: vec![1.0; 2], fit };
        let of = |pieces| Doc { pieces, ..Default::default() };
        let grids = |fit| Doc { tables: vec![table(fit); 50_000], ..of((0..50_000).map(|n| row(n, vec![cell("a"), cell("b")])).collect()) };
        let one = |look| of(vec![Piece::Text(Para::new(look, long.as_str()))]);
        let docs: [(&str, Doc); 11] = [
            ("200 000 pages", of(vec![Piece::Page(600.0, 800.0); 200_000])),
            ("50 000 tables", grids(true)),
            ("50 000 grids", grids(false)),
            ("a table of 200 000 columns", Doc { tables: vec![Table { widths: vec![1.0; 200_000], fit: true }], ..of(vec![row(0, vec![cell("a"); 200_000]); 3]) }),
            ("a long heading", one(Look::H1)),
            ("a long paragraph", one(Look::Body)),
            ("a long line", one(Look::Mono)),
            ("a long note", one(Look::Note)),
            ("a long cell", Doc { tables: vec![table(true)], ..of(vec![row(0, vec![cell(&long), cell("b")])]) }),
            ("a long cell in a grid", Doc { tables: vec![table(false)], ..of(vec![row(0, vec![cell(&long), cell("b")])]) }),
            ("a long name, number and mark", of(vec![Piece::File(Line { icon: Own::Folder(None), name: long.clone(), size: long.clone(), level: 0 }), Piece::Text(Para { mark: long.clone(), level: 1, ..cell("a") })])),
        ];
        for (name, doc) in docs {
            let start = worked();
            let mut f = Flow::default();
            f.set(doc);
            // No text is long, and nothing is left out without a word about it.
            let (mut letters, mut said) = (0, false);
            for p in &f.doc.pieces {
                let texts: Vec<&String> = match p {
                    Piece::Text(p) => vec![&p.text, &p.mark],
                    Piece::Row(r) => r.cells.iter().map(|c| &c.text).collect(),
                    Piece::File(l) => vec![&l.name, &l.size],
                    _ => Vec::new(),
                };
                for t in texts {
                    assert!(t.len() < 8100, "{name}: {}", t.len());
                    letters += t.bytes().filter(|&b| b != b' ' && b != b'\n').count();
                    said |= t.ends_with('…') || t.ends_with("jen začátek)") || t.contains("prvních 64 sloupců");
                }
            }
            let all = if name.contains("columns") { 200_000 } else if name.contains("long") { long.len() / 6 * 5 } else { 0 };
            assert!(said || letters >= all, "{name}: {letters}");
            for w in [300.0, 700.0] {
                f.to_start();
                s.draw(&mut f, w, 500.0);
                f.to_end();
                s.draw(&mut f, w, 500.0);
                f.links_shown();
            }
            let took = worked() - start;
            eprintln!("{name}: {took:?}");
            // Under half a second; with one walk through all pieces for each of them, minutes.
            assert!(took.as_secs() < 30, "{name}: {took:?}");
        }
    }

    #[test]
    fn a_cell_reaches_over_the_next_ones() {
        let s = Stage::new("over");
        let cell = |text: &str, over| Para { text: text.into(), over, ..Default::default() };
        let mut heights = [0.0; 2];
        for (k, over) in [0, 9].into_iter().enumerate() {
            let mut f = Flow::default();
            let row = Row { cells: vec![cell("Nadpis přes celou šířku tabulky", over), cell("", 0), cell("", 0)], ..Default::default() };
            f.set(Doc { pieces: vec![Piece::Row(row)], tables: vec![Table { widths: vec![1.0, 1.0, 1.0], fit: true }], ..Default::default() });
            s.draw(&mut f, 324.0, 300.0);
            heights[k] = f.seen[0].2;
        }
        // On one line instead of three; more columns than there are count as the rest of them.
        assert!(heights[0] > heights[1] + 20.0, "{heights:?}");
        // Its long word does not widen the column it starts in.
        let mut f = Flow::default();
        let rows = [vec![cell("Nejneobhospodařovávatelnějšími", 1), cell("", 0)], vec![cell("a", 0), cell("b", 0)]];
        f.set(Doc { pieces: rows.map(|cells| Piece::Row(Row { cells, ..Default::default() })).to_vec(), tables: vec![Table { widths: vec![1.0, 1.0], fit: true }], ..Default::default() });
        assert!(f.least[0][0] == f.least[0][1], "{:?}", f.least);
    }

    #[test]
    fn pages_are_enlarged_around_a_point() {
        let s = Stage::new("pages");
        let mut f = Flow::default();
        // Upright and across, of two sizes.
        f.set(Doc { pieces: (0..9).map(|i| if i % 3 == 1 { Piece::Page(800.0, 500.0) } else { Piece::Page(500.0, 800.0) }).collect(), ..Default::default() });
        let mut at = Vec::new();
        let mut draw = |f: &mut Flow| {
            at.clear();
            s.g.render_png(&s.out, 424.0, 600.0, 1.0, |c| f.draw(c, &s.t, Rect::new(0.0, 0.0, 424.0, 600.0), (12.0, 12.0), &mut |_, n, r| at.push((n, r)))).unwrap();
            at.clone()
        };
        // The widest fills the view, the others stand in the middle, 12 px between them.
        let p = draw(&mut f);
        assert_eq!((f.scale(), f.page_now()), (0.5, Some((1, 9))));
        assert_eq!(&p[..2], [(0, Rect::new(87.0, 12.0, 250.0, 400.0)), (1, Rect::new(12.0, 424.0, 400.0, 250.0))]);
        assert!(p.len() == 2, "{p:?}");
        f.by(0.0, 1000.0);
        let mut now = draw(&mut f);
        for (k, x, y) in [(1.5, 200.0, 300.0), (1.25, 60.0, 500.0), (1.7, 390.0, 40.0), (0.6, 200.0, 300.0)] {
            let (n, r) = now.iter().copied().find(|(_, r)| r.contains(x, y)).unwrap_or(now[0]);
            let point = ((x - r.x) / r.w, (y - r.y) / r.h);
            f.zoom(k, Some((x, y)));
            now = draw(&mut f);
            let r = now.iter().find(|p| p.0 == n).unwrap().1;
            let to = (r.x + point.0 * r.w, r.y + point.1 * r.h);
            // Sideways it can only stay where there is enough to scroll.
            assert!((to.1 - y).abs() < 1.5 && (f.across().0 <= 0.0 || f.across().0 >= f.across().1 - f.across().2 - 0.5 || (to.0 - x).abs() < 1.5), "{k} at {x},{y}: {to:?}, across {:?}", f.across());
        }
        for (k, to) in [(100.0, 8.0), (0.001, 0.25)] {
            f.zoom(k, None);
            draw(&mut f);
            assert_eq!(f.scale(), to);
        }
        f.fit();
        draw(&mut f);
        assert_eq!((f.scale(), f.across().0), (0.5, 0.0));
        // Small paper is not blown up past twice its size.
        f.set(Doc { pieces: vec![Piece::Page(100.0, 100.0)], ..Default::default() });
        assert_eq!((draw(&mut f), f.scale(), f.scrolls()), (vec![(0, Rect::new(112.0, 12.0, 200.0, 200.0))], 2.0, false));
    }

    /// Five levels down in the pane, where a closed folder says the most about itself.
    #[test]
    fn a_name_keeps_its_room() {
        // As wide as in the pane: 6 px a letter.
        let place = |level: f32, size: &'static str| {
            let r = Rect::new(20.0 * level + 26.0, 0.0, 255.0 - 20.0 * level - 26.0, 26.0);
            let (name, size) = name_and_size(r, size, &|s| s.chars().count() as f32 * 6.0);
            assert!(name.x == r.x && size.is_none_or(|s| s.1.x >= name.r() + 16.0 - 0.01 && s.1.r() == r.r()), "{name:?} {size:?}");
            (name.w, size.map(|s| s.0))
        };
        assert_eq!(place(4.0, "345 souborů, 12,3 MB"), (91.0, Some("12,3 MB")));
        assert_eq!(place(4.0, "345 souborů, 12,34 MB"), (133.0, None));
        assert_eq!(place(4.0, "12,3 MB"), (91.0, Some("12,3 MB")));
        assert_eq!(place(1.0, "345 souborů, 12,3 MB"), (151.0, Some("12,3 MB")));
        assert_eq!(place(0.0, "345 souborů, 1 MB"), (111.0, Some("345 souborů, 1 MB")));
        assert_eq!(place(0.0, ""), (213.0, None));
    }

    #[test]
    fn styles_are_counted_in_utf16() {
        let text = "Žluťoučký 🐴 kůň";
        let at = |s: &str| text.find(s).unwrap()..text.find(s).unwrap() + s.len();
        let spans = vec![(at("Žluťoučký"), Style::Bold), (at("🐴"), Style::Italic), (at("🐴 kůň"), Style::Link(0)), (at("kůň"), Style::Code)];
        let wide: Vec<u16> = text.encode_utf16().collect();
        let got = in_utf16(text, &spans);
        let words: Vec<String> = got.iter().map(|(r, _)| String::from_utf16(&wide[r.start as usize..r.end as usize]).unwrap()).collect();
        assert_eq!(words, ["Žluťoučký", "🐴", "🐴 kůň", "kůň"]);
        // A reader's mistake inside a letter or past the end costs a style, not the window.
        assert_eq!(in_utf16("ž", &[(1..2, Style::Bold), (0..9, Style::Italic)]), vec![(0..1, Style::Bold), (0..1, Style::Italic)]);
    }
}
