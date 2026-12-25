//! Word: headings, paragraphs, lists with their numbers, tables. The walk through paragraphs and
//! tables serves PowerPoint too.
use super::*;
use crate::xml::Event;
use std::collections::HashSet;
use std::rc::Rc;

/// Text as Word and PowerPoint write it: they differ in what a paragraph says about itself.
pub(super) trait Text {
    /// Reads the paragraph just opened. True: it stands at the right.
    fn paragraph(&mut self, x: &mut Xml, out: &mut Vec<Piece>, tables: &mut Vec<Table>, deep: usize) -> bool;
    fn stop(&self) -> &Stop<'_>;
}

/// Not in the text any more, or what it was like before a recorded change.
fn gone(name: &str) -> bool {
    matches!(name, "del" | "moveFrom" | "rt" | "sectPr" | "sdtPr") || name.ends_with("Change")
}

/// What [`blocks`] learns about a cell.
#[derive(Default)]
pub(super) struct Said {
    right: bool,
    span: usize,
    /// A recorded change took it away.
    gone: bool,
}

/// Paragraphs and tables in the element just opened, whatever they are wrapped in.
pub(super) fn blocks(by: &mut impl Text, x: &mut Xml, out: &mut Vec<Piece>, tables: &mut Vec<Table>, deep: usize) -> Said {
    let (d, mut said) = (x.depth(), Said::default());
    while let Some(e) = x.within(d) {
        match e {
            Event::Open("cellDel") => said.gone = true,
            Event::Open(n) if gone(n) => x.skip(),
            Event::Open("p") => {
                by.stop().took((deep == 0) as usize, 0);
                said.right = by.paragraph(x, out, tables, deep);
            }
            Event::Open("tbl") if deep < DEEP => table(by, x, out, tables, deep),
            Event::Open("gridSpan") => said.span = x.num("val").unwrap_or(1),
            _ => {}
        }
    }
    said
}

pub(super) fn table(by: &mut impl Text, x: &mut Xml, out: &mut Vec<Piece>, tables: &mut Vec<Table>, deep: usize) {
    let mut g = Grid::default();
    let mut row = Cells::default();
    let (mut head, mut lost) = (false, false);
    let d = x.depth();
    while let Some(e) = x.within(d) {
        match e {
            // Said of the row, in front of its cells.
            Event::Open("del" | "moveFrom") => {
                (lost, row) = (true, Cells::default());
                x.skip();
            }
            Event::Open("tc") if lost => x.skip(),
            Event::Open(n) if gone(n) => x.skip(),
            // PowerPoint's; Word says it in the row.
            Event::Open("tblPr") => {
                head = x.attr("firstRow").is_some() && x.on("firstRow");
                g.rtl = x.attr("rtl").is_some() && x.on("rtl");
            }
            Event::Open("bidiVisual") => g.rtl = x.on("val"),
            Event::Open("gridCol") if g.widths.len() < COLUMNS => g.widths.push(x.num("w").unwrap_or(0.0)),
            Event::Open("tr") => {
                by.stop().took(1, 0);
                g.rows.extend((!row.cells.is_empty()).then(|| std::mem::take(&mut row)));
                row.head = head && g.rows.is_empty();
                lost = false;
            }
            Event::Open("tblHeader") => row.head = x.on("val"),
            Event::Open("gridBefore") => row.blank(x.num("val").unwrap_or(0)),
            Event::Open("tc") => {
                // PowerPoint has the covered cells in the file, Word leaves them out.
                if ["hMerge", "vMerge"].iter().any(|n| x.attr(n).is_some() && x.on(n)) {
                    x.skip();
                    row.blank(1);
                    continue;
                }
                let span: usize = x.num("gridSpan").unwrap_or(1);
                let mut cell = Vec::new();
                let said = blocks(by, x, &mut cell, tables, deep + 1);
                if said.gone {
                    continue;
                }
                row.push(cell, span.max(said.span).saturating_sub(1), said.right);
                row.blank(said.span.saturating_sub(1));
            }
            _ => {}
        }
    }
    g.rows.extend((!row.cells.is_empty()).then_some(row));
    g.put(out, tables);
}

#[derive(Default)]
struct Named {
    /// In small letters.
    name: String,
    based: Option<String>,
    has: Has,
}

/// What a paragraph or its style says.
#[derive(Default)]
struct Has {
    style: Option<String>,
    outline: Option<u8>,
    list: Option<String>,
    level: Option<usize>,
    right: bool,
    rtl: Option<bool>,
    /// Its end is not shown: deleted, or hidden.
    gone: Option<bool>,
    run: Run,
}

/// What a run of letters or its style says.
#[derive(Default)]
struct Run {
    style: Option<String>,
    bold: Option<bool>,
    italic: Option<bool>,
    hidden: Option<bool>,
    font: String,
}

fn run(x: &mut Xml) -> Run {
    let (d, mut r) = (x.depth(), Run::default());
    while let Some(e) = x.within(d) {
        match e {
            Event::Open(n) if gone(n) => x.skip(),
            Event::Open("rStyle") => r.style = x.attr("val"),
            Event::Open("b") => r.bold = Some(x.on("val")),
            Event::Open("i") => r.italic = Some(x.on("val")),
            Event::Open("vanish") => r.hidden = Some(x.on("val")),
            Event::Open("rFonts") => r.font = x.attr("ascii").or_else(|| x.attr("hAnsi")).unwrap_or_default(),
            _ => {}
        }
    }
    r
}

fn properties(x: &mut Xml, has: &mut Has) {
    let d = x.depth();
    while let Some(e) = x.within(d) {
        match e {
            // The look of the sign at its end, not of its letters.
            Event::Open("rPr") => {
                let d = x.depth();
                while let Some(e) = x.within(d) {
                    match e {
                        Event::Open("del" | "moveFrom") => has.gone = Some(true),
                        Event::Open("vanish") => has.gone = has.gone.or(Some(x.on("val"))),
                        Event::Open(n) if gone(n) => x.skip(),
                        _ => {}
                    }
                }
            }
            Event::Open(n) if gone(n) => x.skip(),
            Event::Open("pStyle") => has.style = x.attr("val"),
            Event::Open("outlineLvl") => has.outline = x.num("val"),
            Event::Open("numId") => has.list = x.attr("val"),
            Event::Open("ilvl") => has.level = x.num("val"),
            Event::Open("bidi") => has.rtl = Some(x.on("val")),
            // (Of a text read from the right it is the left side.)
            Event::Open("jc") => has.right = matches!(x.attr("val").as_deref(), Some("right" | "end")),
            _ => {}
        }
    }
}

/// A list as the paragraphs name it.
struct List {
    /// The numbers go on through all lists made after one pattern.
    pattern: String,
    /// Shared with its pattern: a file may have a hundred thousand lists after one.
    levels: Vec<Rc<Level>>,
    /// Levels that begin anew with this list.
    anew: Vec<usize>,
}

struct Word<'a> {
    stop: &'a Stop<'a>,
    styles: Names<Named>,
    /// The style of a paragraph that names none.
    usual: Option<String>,
    lists: Names<List>,
    counts: Names<[Option<i64>; 9]>,
    begun: HashSet<String>,
}

pub(super) fn read<F: Read + Seek>(pack: &mut Pack<F>, main: &str, x: &mut Xml) -> Result<Doc, Fail> {
    let links = pack.links(main)?;
    let part = |kind: &str| links.iter().find(|l| l.is(kind)).map(|l| l.target.as_str());
    let (styles, lists) = (pack.aside(part("styles")), pack.aside(part("numbering")));
    let stop = pack.stop;
    let mut w = Word { stop, styles: HashMap::new(), usual: None, lists: HashMap::new(), counts: HashMap::new(), begun: HashSet::new() };
    w.read_styles(&styles);
    w.read_lists(&lists);
    let mut doc = Doc::default();
    while let Some(e) = x.next() {
        if matches!(e, Event::Open("body")) {
            blocks(&mut w, x, &mut doc.pieces, &mut doc.tables, 0);
        }
    }
    Ok(doc)
}

impl Word<'_> {
    fn read_styles(&mut self, text: &str) {
        let go = || self.stop.go();
        let mut x = Xml::new(text, &go);
        while let Some(e) = x.next() {
            if !matches!(e, Event::Open("style")) {
                continue;
            }
            let Some(id) = x.attr("styleId") else { continue };
            if x.attr("type").as_deref() == Some("paragraph") && x.attr("default").is_some() && x.on("default") {
                self.usual = Some(id.clone());
            }
            let (d, mut s) = (x.depth(), Named::default());
            while let Some(e) = x.within(d) {
                match e {
                    Event::Open("name") => s.name = x.attr("val").unwrap_or_default().to_lowercase(),
                    Event::Open("basedOn") => s.based = x.attr("val"),
                    Event::Open("pPr") => properties(&mut x, &mut s.has),
                    Event::Open("rPr") => s.has.run = run(&mut x),
                    // How parts of a table with this style look.
                    Event::Open("tblStylePr") => x.skip(),
                    _ => {}
                }
            }
            self.styles.insert(id, s);
        }
    }

    fn read_lists(&mut self, text: &str) {
        #[derive(Default)]
        struct Pattern {
            levels: Vec<Rc<Level>>,
            /// A list style: the pattern that is it, and those that only name it.
            is: Option<String>,
            like: Option<String>,
        }
        let go = || self.stop.go();
        let mut x = Xml::new(text, &go);
        let mut patterns: Names<Pattern> = HashMap::new();
        while let Some(e) = x.next() {
            let Event::Open(what @ ("abstractNum" | "num")) = e else { continue };
            let Some(id) = x.attr(if what == "num" { "numId" } else { "abstractNumId" }) else { continue };
            let d = x.depth();
            let (mut p, mut l) = (Pattern::default(), List { pattern: String::new(), levels: Vec::new(), anew: Vec::new() });
            let mut at = 0;
            while let Some(e) = x.within(d) {
                match e {
                    Event::Open("abstractNumId") => {
                        l.pattern = x.attr("val").unwrap_or_default();
                        let of = patterns.get(&l.pattern);
                        let of = of.and_then(|p| p.like.as_ref()).and_then(|n| patterns.values().find(|p| p.is.as_ref() == Some(n))).or(of);
                        l.levels = of.map(|p| p.levels.clone()).unwrap_or_default();
                    }
                    Event::Open("styleLink") => p.is = x.attr("val"),
                    Event::Open("numStyleLink") => p.like = x.attr("val"),
                    Event::Open("lvlOverride") => at = x.num::<usize>("ilvl").unwrap_or(0),
                    Event::Open("startOverride") => {
                        if let Some(v) = l.levels.get_mut(at) {
                            Rc::make_mut(v).start = x.num("val").unwrap_or(1);
                            l.anew.push(at);
                        }
                    }
                    Event::Open("lvl") => {
                        let k = x.num::<usize>("ilvl").unwrap_or(0).min(8);
                        let levels = if what == "num" { &mut l.levels } else { &mut p.levels };
                        if levels.len() <= k {
                            levels.resize(k + 1, Rc::default());
                        }
                        levels[k] = Rc::new(level(&mut x));
                    }
                    _ => {}
                }
            }
            if what == "num" {
                self.lists.insert(id, l);
            } else {
                patterns.insert(id, p);
            }
        }
    }

    /// The style and those it is based on.
    fn chain<'s>(&'s self, id: Option<&'s String>) -> impl Iterator<Item = (&'s String, &'s Named)> {
        std::iter::successors(id.and_then(|i| self.styles.get_key_value(i)), |s| self.styles.get_key_value(s.1.based.as_ref()?)).take(20)
    }

    /// Bold, italic and hidden by a style.
    fn dress(&self, style: Option<&String>) -> (bool, bool, bool) {
        let by = |f: fn(&Run) -> Option<bool>| self.chain(style).find_map(|s| f(&s.1.has.run)).unwrap_or(false);
        (by(|r| r.bold), by(|r| r.italic), by(|r| r.hidden))
    }

    /// The depth of a heading, from 1. By the name of the style: its id is in the language of the
    /// Word that made it („Nadpis1“), the name is not.
    fn heading(&self, has: &Has, style: Option<&String>) -> Option<u8> {
        match has.outline {
            Some(n) => (n < 9).then_some(n + 1),
            None => self.chain(style).find_map(|(_, s)| match s.name.strip_prefix("heading ") {
                _ if s.name == "title" => Some(1),
                Some(n) => n.trim().parse().ok(),
                None => s.has.outline.filter(|&n| n < 9).map(|n| n + 1),
            }),
        }
    }

    /// The mark of a list item and its steps of indentation.
    fn item(&mut self, has: &Has, style: Option<&String>) -> Option<(String, usize)> {
        let of = self.chain(style).find(|s| s.1.has.list.is_some());
        let id = has.list.clone().or_else(|| of?.1.has.list.clone())?;
        let list = self.lists.get(&id)?;
        // A level of the list may be tied to a style; that counts more than what the style says.
        let tied = || of.and_then(|o| list.levels.iter().position(|l| l.style.as_ref() == Some(o.0)).or(o.1.has.level));
        let level = has.level.or_else(|| tied().filter(|_| has.list.is_none())).unwrap_or(0).min(8);
        let count = self.counts.entry(list.pattern.clone()).or_default();
        if !list.anew.is_empty() && self.begun.insert(id) {
            list.anew.iter().for_each(|&k| count[k.min(8)] = None);
        }
        Some((number(&list.levels, count, level), list.levels.get(level)?.steps(level + 1)))
    }
}

fn level(x: &mut Xml) -> Level {
    let (d, mut l) = (x.depth(), Level::default());
    let (mut font, mut picture) = (String::new(), false);
    while let Some(e) = x.within(d) {
        match e {
            Event::Open("start") => l.start = x.num("val").unwrap_or(0),
            Event::Open("numFmt") => l.format = short(x.attr("val").unwrap_or_default()),
            Event::Open("lvlText") => l.text = short(x.attr("val").unwrap_or_default()),
            Event::Open("pStyle") => l.style = x.attr("val").map(short),
            Event::Open("isLgl") => l.plain = x.on("val"),
            Event::Open("lvlPicBulletId") => picture = true,
            Event::Open("rPr") => font = run(x).font,
            _ => {}
        }
    }
    if l.format == "bullet" {
        l.text = match l.text.as_str() {
            _ if picture => "•".into(),
            // Word's hollow circle is this letter in Courier.
            "o" => "◦".into(),
            t => symbols(t, &font),
        };
    }
    l
}

impl Text for Word<'_> {
    fn stop(&self) -> &Stop<'_> {
        self.stop
    }

    fn paragraph(&mut self, x: &mut Xml, out: &mut Vec<Piece>, tables: &mut Vec<Table>, deep: usize) -> bool {
        let d = x.depth();
        let (mut has, mut r, mut line) = (Has::default(), Run::default(), Line::default());
        let mut by = self.dress(self.usual.as_ref());
        let mut look = by;
        // Frames with text of their own, which stand somewhere beside the paragraph.
        let mut frames = Vec::new();
        while let Some(e) = x.within(d) {
            match e {
                Event::Open(n) if gone(n) => x.skip(),
                Event::Open("pPr") => {
                    properties(x, &mut has);
                    by = self.dress(has.style.as_ref().or(self.usual.as_ref()));
                    look = by;
                }
                Event::Open("r") => (r, look) = (Run::default(), by),
                Event::Open("rPr") => {
                    r = run(x);
                    let own = r.style.as_ref().map_or((false, false, false), |s| self.dress(Some(s)));
                    // Bold letters in a bold paragraph stand out by being light.
                    look = (r.bold.unwrap_or(by.0 ^ own.0), r.italic.unwrap_or(by.1 ^ own.1), r.hidden.unwrap_or(by.2 ^ own.2));
                }
                Event::Open("txbxContent") if deep < DEEP => _ = blocks(self, x, &mut frames, tables, deep + 1),
                _ if look.2 => {}
                Event::Open("t") => {
                    let d = x.depth();
                    while let Some(e) = x.within(d) {
                        if let Event::Text(t) = e {
                            line.push(&symbols(&t, &r.font), look.0, look.1);
                        }
                    }
                }
                Event::Open("tab") => line.space('\t'),
                Event::Open("br" | "cr") => line.space('\n'),
                Event::Open("noBreakHyphen") => line.push("\u{2011}", false, false),
                Event::Open("sym") => {
                    let c = x.attr("char").and_then(|c| char::from_u32(u32::from_str_radix(&c, 16).ok()?)).unwrap_or('•');
                    line.push(&symbols(&c.to_string(), &x.attr("font").unwrap_or_default()), false, false);
                }
                Event::Open("pic" | "imagedata" | "relIds") => line.push("[obrázek]", false, false),
                Event::Open("chart") => line.push("[graf]", false, false),
                _ => {}
            }
        }
        self.stop.took(0, line.text.len());
        // Nothing of it is shown, so it takes no number either.
        if line.text.trim().is_empty() && has.gone.unwrap_or(by.2) {
            out.append(&mut frames);
            return has.right;
        }
        let style = has.style.clone().or_else(|| self.usual.clone());
        let head = self.heading(&has, style.as_ref()).filter(|_| !line.text.trim().is_empty());
        let (mark, level) = self.item(&has, style.as_ref()).unwrap_or_default();
        let rtl = has.rtl.or_else(|| self.chain(style.as_ref()).find_map(|s| s.1.has.rtl));
        put(out, Para { rtl, ..line.para(head, mark, if head.is_some() { 0 } else { level }) });
        out.append(&mut frames);
        has.right
    }
}
