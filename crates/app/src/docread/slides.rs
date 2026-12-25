//! PowerPoint: the texts of the slides in the order of the presentation.
use super::word::{Text, blocks, table};
use super::*;
use crate::xml::Event;

/// A slide of a presentation, as PowerPoint and OpenDocument have it.
#[derive(Default)]
pub(super) struct Slide {
    pub hidden: bool,
    pub title: Vec<Piece>,
    pub body: Vec<Piece>,
}

impl Slide {
    /// `n` from 1.
    pub fn put(mut self, n: usize, out: &mut Vec<Piece>) {
        if n > 1 {
            out.push(Piece::Rule);
        }
        out.push(Piece::Text(Para::new(Look::Note, if self.hidden { format!("Snímek {n} (skrytý)") } else { format!("Snímek {n}") })));
        let title = flat(self.title);
        if self.body.is_empty() && title.text.is_empty() {
            self.body.push(Piece::Text(Para::new(Look::Note, "Snímek bez textu")));
        }
        put(out, Para { text: title.text.replace('\n', " "), look: Look::H2, rtl: title.rtl, ..Default::default() });
        out.append(&mut self.body);
    }
}

struct Slides<'a> {
    stop: &'a Stop<'a>,
    /// In a frame for points: a paragraph has one unless it says otherwise.
    points: bool,
    /// The numbers reached on each level, and what they are made after.
    count: [(String, i64); 9],
}

pub(super) fn read<F: Read + Seek>(pack: &mut Pack<F>, main: &str, x: &mut Xml) -> Result<Doc, Fail> {
    let links = pack.links(main)?;
    let (mut doc, mut n, stop) = (Doc::default(), 0, pack.stop);
    while let Some(e) = x.next() {
        if !matches!(e, Event::Open("sldId")) {
            continue;
        }
        let Some(link) = x.rel().and_then(|id| links.iter().find(|l| l.id == id)) else { continue };
        n += 1;
        // One that is damaged does not take the others with it.
        let Ok(Some((text, cut))) = pack.part(&link.target) else {
            Slide { body: vec![Piece::Text(Para::new(Look::Note, "Snímek nelze přečíst."))], ..Default::default() }.put(n, &mut doc.pieces);
            continue;
        };
        stop.more.set(stop.more.get() || cut);
        stop.took(3, 0);
        if !stop.go() {
            break;
        }
        slide(&text, stop, &mut doc.tables).put(n, &mut doc.pieces);
    }
    Ok(doc)
}

fn slide(text: &str, stop: &Stop, tables: &mut Vec<Table>) -> Slide {
    let go = || stop.go();
    let mut x = Xml::new(text, &go);
    let (mut s, mut by) = (Slide::default(), Slides { stop, points: false, count: Default::default() });
    let mut frame = String::new();
    while let Some(e) = x.next() {
        match e {
            Event::Open("sld") => s.hidden = x.attr("show").is_some() && !x.on("show"),
            Event::Open("sp") => (frame, by.points, by.count) = (String::new(), false, Default::default()),
            Event::Open("ph") => {
                frame = x.attr("type").unwrap_or_default();
                by.points = matches!(frame.as_str(), "" | "obj");
            }
            // The number of the slide, the date and the foot stand on all of them.
            Event::Open("txBody") if matches!(frame.as_str(), "sldNum" | "dt" | "ftr" | "hdr") => x.skip(),
            Event::Open("txBody") => _ = blocks(&mut by, &mut x, if matches!(frame.as_str(), "title" | "ctrTitle") { &mut s.title } else { &mut s.body }, tables, 0),
            Event::Open("tbl") => {
                by.points = false;
                table(&mut by, &mut x, &mut s.body, tables, 0);
            }
            _ => {}
        }
    }
    s
}

impl Text for Slides<'_> {
    fn stop(&self) -> &Stop<'_> {
        self.stop
    }

    fn paragraph(&mut self, x: &mut Xml, out: &mut Vec<Piece>, _: &mut Vec<Table>, _: usize) -> bool {
        let d = x.depth();
        let (mut line, mut level, mut right) = (Line::default(), 0, false);
        let mut mark = self.points.then(|| "•".to_string());
        let (mut auto, mut rtl) = (None, None);
        let mut look = (false, false);
        while let Some(e) = x.within(d) {
            match e {
                Event::Open("pPr") => {
                    level = x.num::<usize>("lvl").unwrap_or(0).min(8);
                    rtl = x.attr("rtl").map(|_| x.on("rtl"));
                    // The end of its lines.
                    right = x.attr("algn").as_deref() == Some(if rtl == Some(true) { "l" } else { "r" });
                    let mut font = String::new();
                    let d = x.depth();
                    while let Some(e) = x.within(d) {
                        match e {
                            Event::Open("buFont") => font = x.attr("typeface").unwrap_or_default(),
                            Event::Open("buNone") => mark = None,
                            Event::Open("buChar") => mark = x.attr("char").map(|c| point(&c, &font)),
                            Event::Open("buBlip") => mark = Some("•".into()),
                            Event::Open("buAutoNum") => auto = Some((x.attr("type").unwrap_or_default(), x.num("startAt").unwrap_or(1))),
                            _ => {}
                        }
                    }
                }
                Event::Open("r" | "fld") => look = (false, false),
                Event::Open("rPr") => {
                    look = (x.attr("b").is_some() && x.on("b"), x.attr("i").is_some() && x.on("i"));
                    x.skip();
                }
                Event::Open("t") => {
                    let d = x.depth();
                    while let Some(e) = x.within(d) {
                        if let Event::Text(t) = e {
                            line.push(&t, look.0, look.1);
                        }
                    }
                }
                Event::Open("br") => line.space('\n'),
                _ => {}
            }
        }
        self.stop.took(0, line.text.len());
        // An empty paragraph shows no point and takes no number.
        if line.text.trim().is_empty() {
            return right;
        }
        let mut depth = level + mark.is_some() as usize;
        self.count[level + 1..].fill(Default::default());
        if let Some((kind, start)) = auto {
            let c = &mut self.count[level];
            *c = if c.0 == kind { (kind, c.1 + 1) } else { (kind, start) };
            let l = numbered(&c.0);
            mark = Some(l.text.replace("%1", &in_format(c.1, &l.format)));
            depth = l.steps(level + 1);
        } else {
            self.count[level] = Default::default();
        }
        put(out, Para { rtl, ..line.para(None, mark.unwrap_or_default(), depth) });
        right
    }
}

/// The sign of a point. PowerPoint writes signs of Wingdings as the plain letters under them.
fn point(c: &str, font: &str) -> String {
    match c.chars().next() {
        Some(ch) if font.starts_with("Wingdings") || font == "Symbol" => symbol(ch as u32 & 0xFF, font).to_string(),
        Some('o') if font == "Courier New" => "◦".into(),
        _ => symbols(c, font),
    }
}

/// „arabicPeriod“, „alphaLcParenR“, „romanUcParenBoth“.
fn numbered(kind: &str) -> Level {
    let starts = [("alphaLc", "lowerLetter"), ("alphaUc", "upperLetter"), ("romanLc", "lowerRoman"), ("romanUc", "upperRoman")];
    let ends = [("ParenBoth", "(%1)"), ("ParenR", "%1)"), ("Plain", "%1")];
    let format = starts.iter().find(|s| kind.starts_with(s.0)).map_or("", |s| s.1).into();
    Level { format, text: ends.iter().find(|e| kind.ends_with(e.0)).map_or("%1.", |e| e.1).into(), ..Default::default() }
}
