//! A document on its way from the process that read it (docread/host.rs) to the window. That process
//! may have been taken over by the file, so [`decode`] takes nothing for granted: what [`encode`]
//! would never write is refused as a whole, and so is what flow.rs could stumble over. Nothing in it
//! calls itself, and memory is taken for what is really there, never for a count.
use super::{PIECES, STRETCH};
use crate::flow::{Doc, Look, Para, Piece, Row, Style, Table};

/// The longest answer of the process. A document is far below it: [`super::TEXT`] letters, each with a
/// look of its own, are some 10 MB.
pub const MOST: usize = 16 << 20;
/// Tables stand for rows, which `Stop` counts; those in the cells of others stay without any.
const TABLES: usize = PIECES + 1000;
/// Of a row, [`super::COLUMNS`] and the numbers in front of them.
const CELLS: usize = 64;

const LOOKS: [Look; 5] = [Look::Body, Look::H1, Look::H2, Look::H3, Look::Note];
const STYLES: [Style; 2] = [Style::Bold, Style::Italic];

pub fn encode(d: &Doc) -> Vec<u8> {
    let mut b = vec![d.from_right as u8];
    b.extend((d.tables.len() as u32).to_le_bytes());
    for t in &d.tables {
        b.extend([t.fit as u8, t.widths.len() as u8]);
        t.widths.iter().for_each(|w| b.extend(w.to_le_bytes()));
    }
    for p in &d.pieces {
        match p {
            Piece::Rule => b.push(0),
            Piece::Text(p) => {
                b.push(1);
                para(&mut b, p);
            }
            Piece::Row(r) => {
                b.extend([2, r.head as u8, r.cells.len() as u8]);
                b.extend(r.table.to_le_bytes());
                b.extend(r.right.to_le_bytes());
                r.cells.iter().for_each(|p| para(&mut b, p));
            }
            // No document has a listing or pages.
            p => unreachable!("{p:?}"),
        }
    }
    b
}

fn para(b: &mut Vec<u8>, p: &Para) {
    b.extend([LOOKS.iter().position(|l| *l == p.look).unwrap_or(0) as u8, p.level, p.over, p.rtl.map_or(2, |r| r as u8)]);
    for s in [&p.mark, &p.text] {
        b.extend((s.len() as u32).to_le_bytes());
        b.extend(s.as_bytes());
    }
    b.extend((p.spans.len() as u32).to_le_bytes());
    for (r, style) in &p.spans {
        b.extend((r.start as u32).to_le_bytes());
        b.extend((r.end as u32).to_le_bytes());
        b.push((*style != Style::Bold) as u8);
    }
}

/// None: this is no document.
pub fn decode(b: &[u8]) -> Option<Doc> {
    let (mut b, mut d) = (Bytes(b).within(MOST)?, Doc::default());
    d.from_right = b.yes()?;
    let tables = b.number()?;
    if tables > TABLES {
        return None;
    }
    for _ in 0..tables {
        let (fit, n) = (b.yes()?, b.byte()? as usize);
        let widths: Vec<f32> = (0..n).map(|_| b.width()).collect::<Option<_>>()?;
        if !(1..=CELLS).contains(&n) {
            return None;
        }
        d.tables.push(Table { widths, fit });
    }
    while !b.0.is_empty() {
        // (One more says that the document goes on.)
        if d.pieces.len() > PIECES {
            return None;
        }
        let piece = match b.byte()? {
            0 => Piece::Rule,
            1 => Piece::Text(b.para()?),
            2 => {
                let (head, n, table) = (b.yes()?, b.byte()? as usize, u16::from_le_bytes(b.some()?));
                if d.tables.get(table as usize)?.widths.len() != n {
                    return None;
                }
                let right = u64::from_le_bytes(b.some()?);
                Piece::Row(Row { table, cells: (0..n).map(|_| b.para()).collect::<Option<_>>()?, head, right })
            }
            _ => return None,
        };
        d.pieces.push(piece);
    }
    (!d.pieces.is_empty()).then_some(d)
}

/// What is left of the answer.
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn within(self, most: usize) -> Option<Bytes<'a>> {
        (self.0.len() <= most).then_some(self)
    }

    fn some<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (some, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(*some)
    }

    fn byte(&mut self) -> Option<u8> {
        self.some::<1>().map(|b| b[0])
    }

    fn yes(&mut self) -> Option<bool> {
        self.byte().filter(|b| *b < 2).map(|b| b == 1)
    }

    fn number(&mut self) -> Option<usize> {
        self.some().map(|b| u32::from_le_bytes(b) as usize)
    }

    fn width(&mut self) -> Option<f32> {
        self.some().map(f32::from_le_bytes).filter(|w| (0.0..=1e9).contains(w))
    }

    /// Short enough to be laid out whole.
    fn text(&mut self) -> Option<String> {
        let n = self.number()?;
        let (s, rest) = self.0.split_at_checked(n).filter(|_| n <= STRETCH)?;
        self.0 = rest;
        Some(std::str::from_utf8(s).ok()?.into())
    }

    fn para(&mut self) -> Option<Para> {
        let [look, level, over, rtl] = self.some()?;
        let rtl = [Some(false), Some(true), None].get(rtl as usize)?;
        let (mark, text) = (self.text()?, self.text()?);
        let mut p = Para { mark, text, look: *LOOKS.get(look as usize)?, level: Some(level).filter(|l| *l < 10)?, over, rtl: *rtl, ..Default::default() };
        let styles = self.number()?;
        // Every letter may have each style once. More of them would only keep the window busy.
        if styles > STYLES.len() * p.text.len() {
            return None;
        }
        for _ in 0..styles {
            let (from, to, style) = (self.number()?, self.number()?, *STYLES.get(self.byte()? as usize)?);
            let fits = from <= to && p.text.is_char_boundary(from) && p.text.is_char_boundary(to);
            if !fits || p.spans.last().is_some_and(|s| s.0.start > from) {
                return None;
            }
            p.spans.push((from..to, style));
        }
        Some(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One of everything a document can have.
    fn doc() -> Doc {
        let text = |s: &str| Para { text: s.into(), ..Default::default() };
        let full = Para { text: "ěšč tučně a kurzívou".into(), spans: vec![(0..6, Style::Bold), (4..4, Style::Bold), (7..12, Style::Italic), (7..23, Style::Bold)], mark: "1.1.".into(), level: 2, ..Default::default() };
        let row = |table, n: usize, head| Piece::Row(Row { table, cells: (0..n).map(|k| Para { over: k as u8, ..text(&"x".repeat(k)) }).collect(), head, right: 1 << 63 | 5 });
        let pieces = vec![Piece::Text(Para { look: Look::H1, rtl: Some(true), ..text("Nadpis") }), Piece::Text(Para { rtl: Some(false), ..full }), row(0, 3, true), row(1, 64, false), Piece::Rule, Piece::Text(Para::new(Look::Note, "konec"))];
        Doc { pieces, tables: vec![Table { widths: vec![0.1 + 0.2, 1e6, 0.0], fit: true }, Table { widths: vec![64.0; 64], fit: false }], from_right: true, ..Default::default() }
    }

    #[test]
    fn what_was_sent_arrives() {
        assert_eq!(decode(&encode(&doc())), Some(doc()));
        let many = |n| Doc { pieces: vec![Piece::Rule; n], ..Default::default() };
        assert_eq!(decode(&encode(&many(PIECES + 1))), Some(many(PIECES + 1)));
        assert_eq!(decode(&encode(&many(PIECES + 2))), None);
        assert_eq!(decode(&encode(&many(0))), None);
        let long = |n| Doc { pieces: vec![Piece::Text(Para::new(Look::Body, "a".repeat(n)))], ..Default::default() };
        assert!(decode(&encode(&long(STRETCH))).is_some() && decode(&encode(&long(STRETCH + 1))).is_none());
        // Each letter bold and italic by itself, which is as many styles as there can be.
        let styled = |n| Doc { pieces: vec![Piece::Text(Para { spans: (0..n).map(|i| (i / 2..i / 2 + 1, STYLES[i % 2])).collect(), ..Para::new(Look::Body, "a".repeat(n / 2)) })], ..Default::default() };
        assert_eq!(decode(&encode(&styled(2000))), Some(styled(2000)));
        let mut more = styled(2000);
        if let Piece::Text(p) = &mut more.pieces[0] {
            p.spans.push((999..1000, Style::Bold));
        }
        assert_eq!(decode(&encode(&more)), None);
    }

    /// Whatever a process that was taken over sends, it is a document flow.rs can show, or none.
    #[test]
    fn a_wrong_answer_is_refused_and_does_no_harm() {
        let b = encode(&doc());
        let sane = |d: &Doc| {
            let para = |p: &Para| p.text.len() <= STRETCH && p.mark.len() <= STRETCH && p.spans.iter().all(|s| p.text.get(s.0.clone()).is_some());
            assert!(d.tables.iter().all(|t| (1..=64).contains(&t.widths.len()) && t.widths.iter().all(|w| w.is_finite() && *w >= 0.0)));
            assert!(d.pieces.iter().all(|p| match p {
                Piece::Text(p) => para(p),
                Piece::Row(r) => d.tables[r.table as usize].widths.len() == r.cells.len() && r.cells.iter().all(para),
                _ => true,
            }));
        };
        for i in 0..b.len() {
            // The end of a piece is an end; anywhere else nothing is made of it.
            if let Some(d) = decode(&b[..i]) {
                assert!(doc().pieces.starts_with(&d.pieces));
            }
            for v in [0, 1, 2, 9, 0x7F, 0x80, 0xFF, b[i] ^ 0x20] {
                let mut b = b.clone();
                b[i] = v;
                if let Some(d) = decode(&b) {
                    sane(&d);
                }
            }
            // Counts that promise more than there is.
            if i + 4 <= b.len() {
                let mut b = b.clone();
                b[i..i + 4].fill(0xFF);
                if let Some(d) = decode(&b) {
                    sane(&d);
                }
            }
        }
        assert_eq!(decode(&vec![0; MOST + 1]), None);
    }
}
