//! OpenDocument, as LibreOffice writes it: a text, sheets or slides. One part holds everything, and
//! names of styles say what is a heading, a list, hidden or bold.
use super::sheet::{self, Sheet, SheetCell};
use super::slides::Slide;
use super::*;
use crate::xml::Event;

#[derive(Default)]
struct Named {
    parent: Option<String>,
    bold: Option<bool>,
    italic: Option<bool>,
    right: Option<bool>,
    /// A paragraph, or the columns of a table.
    rtl: Option<bool>,
    /// A sheet or a slide that is not shown, letters that are not.
    hidden: bool,
    /// Of a column, in pixels.
    width: f32,
}

struct Odf<'a> {
    stop: &'a Stop<'a>,
    /// By family and name: „paragraph/P1“.
    styles: Names<Named>,
    /// By the name of the list style; "" are the headings.
    lists: Names<Vec<Level>>,
    counts: Names<[Option<i64>; 9]>,
}

/// The item of a list that a paragraph is in.
struct Item {
    style: String,
    /// From 0.
    level: usize,
    /// Its number was not given to a paragraph yet.
    first: bool,
    start: Option<i64>,
}

/// Where the pieces go.
struct Out<'o> {
    pieces: &'o mut Vec<Piece>,
    tables: &'o mut Vec<Table>,
}

pub(super) fn read<F: Read + Seek>(pack: &mut Pack<F>) -> Result<Doc, Fail> {
    let styles = pack.aside(Some("styles.xml"));
    let (text, cut) = pack.part("content.xml")?.ok_or(Bad::Damaged)?;
    let stop = pack.stop;
    stop.more.set(cut);
    let go = || stop.go();
    let mut o = Odf { stop, styles: HashMap::new(), lists: HashMap::new(), counts: HashMap::new() };
    let mut x = Xml::new(&styles, &go);
    while let Some(e) = x.next() {
        // Those for the head and the foot of a page, under the same names as those of the text.
        if let Event::Open(n) = e {
            if matches!(n, "automatic-styles" | "master-styles") { x.skip() } else { o.style(n, &mut x) }
        }
    }
    let mut x = Xml::new(&text, &go);
    let (mut doc, mut sheets, mut slides) = (Doc::default(), Vec::new(), 0);
    let mut known = false;
    while let Some(e) = x.next() {
        let Event::Open(n) = e else { continue };
        match n {
            "text" => {
                known = true;
                o.blocks(&mut x, &mut Out { pieces: &mut doc.pieces, tables: &mut doc.tables }, 0, None);
            }
            "spreadsheet" => known = true,
            "presentation" => known = true,
            "table" if !sheet::enough(&sheets) => sheets.extend(o.sheet(&mut x)),
            "page" => {
                slides += 1;
                stop.took(3, 0);
                o.slide(&mut x, &mut doc.tables).put(slides, &mut doc.pieces);
            }
            _ if known => {}
            n => o.style(n, &mut x),
        }
    }
    if !sheets.is_empty() {
        return Ok(sheet::put_all(sheets, stop));
    }
    if known || stop.cut.get() { Ok(doc) } else { Err(Bad::Damaged.into()) }
}

/// „2.258cm“ in pixels; 0 when it is no length.
fn pixels(s: &str) -> f32 {
    let split = s.find(|c: char| c.is_ascii_alphabetic() || c == '%').unwrap_or(s.len());
    let unit = match &s[split..] {
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        "in" => 96.0,
        "pt" => 96.0 / 72.0,
        "pc" => 16.0,
        "px" => 1.0,
        _ => 0.0,
    };
    s[..split].trim().parse::<f32>().unwrap_or(0.0) * unit
}

/// How many of them: a sheet ends with a million empty rows in one.
fn times(x: &Xml, what: &str) -> usize {
    x.num(what).unwrap_or(1).clamp(1, 1 << 24)
}

/// Not part of the text: notes, comments, changes, forms and what describes a picture.
fn beside(x: &Xml, name: &str) -> bool {
    matches!(name, "note" | "annotation" | "tracked-changes" | "forms" | "desc" | "ruby-text" | "notes" | "event-listeners" | "shapes" | "content-validations" | "named-expressions" | "database-ranges") || name == "title" && x.prefix == "svg" || name.ends_with("-source")
}

impl Odf<'_> {
    /// Takes in the style that was just opened, if it is one.
    fn style(&mut self, name: &str, x: &mut Xml) {
        let d = x.depth();
        let id = x.attr("name").unwrap_or_default();
        match name {
            "style" => {
                let family = x.attr("family").unwrap_or_default();
                let mut s = Named { parent: x.attr("parent-style-name").map(|p| format!("{family}/{p}")), ..Default::default() };
                while let Some(e) = x.within(d) {
                    if let Event::Open("paragraph-properties" | "table-properties") = e {
                        // („page“ says nothing.)
                        s.rtl = x.attr("writing-mode").and_then(|w| if w.starts_with("rl") { Some(true) } else { w.starts_with("lr").then_some(false) });
                    }
                    match e {
                        Event::Open("text-properties") => {
                            s.bold = x.attr("font-weight").map(|w| w == "bold" || w.parse::<u32>().is_ok_and(|n| n >= 600));
                            s.italic = x.attr("font-style").map(|w| w != "normal");
                            s.hidden |= x.attr("display").as_deref() == Some("none");
                        }
                        // The end of its lines.
                        Event::Open("paragraph-properties") => s.right = x.attr("text-align").map(|a| a == "end" || a == if s.rtl == Some(true) { "left" } else { "right" }),
                        Event::Open("table-properties") => s.hidden = x.attr("display").as_deref() == Some("false"),
                        Event::Open("drawing-page-properties") => s.hidden = x.attr("visibility").as_deref() == Some("hidden"),
                        Event::Open("table-column-properties") => s.width = x.attr("column-width").map_or(0.0, |w| pixels(&w)),
                        _ => {}
                    }
                }
                self.styles.insert(format!("{family}/{id}"), s);
            }
            "list-style" | "outline-style" => {
                let mut levels: Vec<Level> = Vec::new();
                while let Some(e) = x.within(d) {
                    let Event::Open(kind @ ("list-level-style-number" | "outline-level-style" | "list-level-style-bullet" | "list-level-style-image")) = e else { continue };
                    let n = x.num::<usize>("level").unwrap_or(1).clamp(1, 9);
                    let mut l = Level { start: x.num("start-value").unwrap_or(1), ..Default::default() };
                    let (before, after) = (x.attr("num-prefix").unwrap_or_default(), x.attr("num-suffix").unwrap_or_default());
                    if kind.ends_with("bullet") || kind.ends_with("image") {
                        l.format = "bullet".into();
                        l.text = x.attr("bullet-char").map_or("•".into(), |c| short(symbols(&c, "")));
                    } else {
                        l.format = match x.attr("num-format").as_deref() {
                            Some("a") => "lowerLetter",
                            Some("A") => "upperLetter",
                            Some("i") => "lowerRoman",
                            Some("I") => "upperRoman",
                            Some("") | None => "none",
                            _ => "decimal",
                        }
                        .into();
                        let from = (n + 1).saturating_sub(x.num::<usize>("display-levels").unwrap_or(1)).max(1);
                        let numbers = if l.format == "none" { String::new() } else { (from..=n).map(|k| format!("%{k}")).collect::<Vec<_>>().join(".") };
                        l.text = short(before + &numbers + &after);
                    }
                    if levels.len() < n {
                        levels.resize(n, Level::default());
                    }
                    levels[n - 1] = l;
                }
                self.lists.insert(if name == "list-style" { id } else { String::new() }, levels);
            }
            _ => {}
        }
    }

    /// The style and those it is based on.
    fn chain(&self, family: &str, name: Option<String>) -> impl Iterator<Item = (&String, &Named)> {
        let first = name.and_then(|n| self.styles.get_key_value(&format!("{family}/{n}")));
        std::iter::successors(first, |s| self.styles.get_key_value(s.1.parent.as_ref()?)).take(20)
    }

    fn dress(&self, family: &str, name: Option<String>) -> (Option<bool>, Option<bool>, bool) {
        let all: Vec<&Named> = self.chain(family, name).map(|s| s.1).collect();
        (all.iter().find_map(|s| s.bold), all.iter().find_map(|s| s.italic), all.iter().any(|s| s.hidden))
    }

    /// Paragraphs, lists, tables and frames in the element just opened. True: the last paragraph
    /// stands at the right.
    fn blocks(&mut self, x: &mut Xml, out: &mut Out, deep: usize, mut item: Option<Item>) -> bool {
        let (d, mut right) = (x.depth(), false);
        while let Some(e) = x.within(d) {
            let Event::Open(n) = e else { continue };
            match n {
                _ if beside(x, n) => x.skip(),
                "p" | "h" => right = self.paragraph(x, n == "h", out, deep, item.as_mut()),
                "list" if deep < DEEP => self.list(x, out, deep + 1, item.as_ref()),
                "table" if deep < DEEP => self.table(x, out, deep + 1),
                "frame" if deep < DEEP => {
                    if self.frame(x, out, deep + 1) {
                        out.pieces.push(Piece::Text(Para::new(Look::Body, "[obrázek]")));
                    }
                }
                _ => {}
            }
        }
        right
    }

    /// True: it holds a picture. The same one may be there in more forms, and as a likeness of a
    /// table or a chart.
    fn frame(&mut self, x: &mut Xml, out: &mut Out, deep: usize) -> bool {
        let (d, mut picture, mut table) = (x.depth(), false, false);
        while let Some(e) = x.within(d) {
            let Event::Open(n) = e else { continue };
            match n {
                _ if beside(x, n) => x.skip(),
                "image" => {
                    picture = true;
                    x.skip();
                }
                "object" | "object-ole" => x.skip(),
                "table" => {
                    table = true;
                    self.table(x, out, deep);
                }
                "text-box" => _ = self.blocks(x, out, deep, None),
                _ => {}
            }
        }
        picture && !table
    }

    fn list(&mut self, x: &mut Xml, out: &mut Out, deep: usize, outer: Option<&Item>) {
        let level = outer.map_or(0, |o| o.level + 1).min(8);
        let style = x.attr("style-name").or_else(|| Some(outer?.style.clone())).unwrap_or_default();
        if x.attr("continue-list").is_none() && !(x.attr("continue-numbering").is_some() && x.on("continue-numbering")) {
            self.counts.entry(style.clone()).or_default()[level..].fill(None);
        }
        let d = x.depth();
        while let Some(e) = x.within(d) {
            if let Event::Open(n @ ("list-item" | "list-header")) = e {
                let item = Item { style: style.clone(), level, first: n == "list-item", start: x.num("start-value") };
                self.blocks(x, out, deep, Some(item));
            }
        }
    }

    fn paragraph(&mut self, x: &mut Xml, head: bool, out: &mut Out, deep: usize, item: Option<&mut Item>) -> bool {
        self.stop.took(1, 0);
        let (d, style) = (x.depth(), x.attr("style-name"));
        let outline = head.then(|| x.num::<u8>("outline-level").unwrap_or(1).clamp(1, 9));
        let numbered = !(x.attr("is-list-header").is_some() && x.on("is-list-header"));
        let title = self.chain("paragraph", style.clone()).any(|s| s.0 == "paragraph/Title");
        let right = self.chain("paragraph", style.clone()).find_map(|s| s.1.right).unwrap_or(false);
        let rtl = self.chain("paragraph", style.clone()).find_map(|s| s.1.rtl);
        let by = self.dress("paragraph", style);
        let hidden = by.2;
        // Where a stretch with a style of its own began, and what was before it.
        let mut within: Vec<(usize, (bool, bool, bool))> = vec![(0, (by.0.unwrap_or(false), by.1.unwrap_or(false), by.2))];
        let mut line = Line::default();
        // White space of the file counts as one space; more of them are written as an element.
        let mut space = true;
        let mut frames = Vec::new();
        let mut side = Out { pieces: &mut frames, tables: &mut *out.tables };
        while let Some(e) = x.within(d) {
            while within.last().is_some_and(|w| w.0 > x.depth()) {
                within.pop();
            }
            let look = within.last().map_or((false, false, false), |w| w.1);
            match e {
                Event::Open(n) if beside(x, n) => x.skip(),
                Event::Open("span") => {
                    let own = self.dress("text", x.attr("style-name"));
                    within.push((x.depth(), (own.0.unwrap_or(look.0), own.1.unwrap_or(look.1), own.2 || look.2)));
                }
                Event::Open("frame") if deep < DEEP => {
                    if self.frame(x, &mut side, deep + 1) {
                        line.push("[obrázek]", false, false);
                        space = false;
                    }
                }
                // In a shape that is anchored here.
                Event::Open(n @ ("p" | "h")) if deep < DEEP => _ = self.paragraph(x, n == "h", &mut side, deep + 1, None),
                Event::Open("list") if deep < DEEP => self.list(x, &mut side, deep + 1, None),
                _ if look.2 => {}
                Event::Open("s") => line.push(&" ".repeat(times(x, "c").min(100)), look.0, look.1),
                Event::Open("tab") => line.space('\t'),
                Event::Open("line-break") => line.space('\n'),
                Event::Text(t) => {
                    let mut s = String::with_capacity(t.len());
                    for c in t.chars() {
                        let white = matches!(c, ' ' | '\t' | '\r' | '\n');
                        if !white || !space {
                            s.push(if white { ' ' } else { c });
                        }
                        space = white;
                    }
                    line.push(&s, look.0, look.1);
                }
                _ => {}
            }
        }
        self.stop.took(0, line.text.len());
        // Nothing of it is shown, so it takes no number either.
        if hidden && line.text.trim().is_empty() {
            out.pieces.append(&mut frames);
            return right;
        }
        let head = outline.or(title.then_some(1)).filter(|_| !line.text.trim().is_empty());
        let (mark, level) = match item {
            Some(i) => {
                let bare = [Level { format: "bullet".into(), text: "•".into(), ..Default::default() }];
                let known = self.lists.get(&i.style).filter(|l| l.len() > i.level);
                let count = self.counts.entry(i.style.clone()).or_default();
                let depth = i.level + 1;
                // Of more paragraphs in an item the first has the number.
                let mark = match known {
                    _ if !std::mem::take(&mut i.first) => String::new(),
                    Some(l) => {
                        if let Some(n) = i.start {
                            count[i.level] = Some(n.saturating_sub(1));
                        }
                        number(l, count, i.level)
                    }
                    None => bare[0].text.clone(),
                };
                (mark, known.map_or(depth, |l| l[i.level].steps(depth)))
            }
            None => match (outline.filter(|_| head.is_some() && numbered), self.lists.get("")) {
                (Some(n), Some(l)) => (number(l, self.counts.entry(String::new()).or_default(), n as usize - 1), 0),
                _ => (String::new(), 0),
            },
        };
        put(out.pieces, Para { rtl, ..line.para(head, mark, if head.is_some() { 0 } else { level }) });
        out.pieces.append(&mut frames);
        right
    }

    fn width(&self, x: &Xml) -> f32 {
        x.attr("style-name").and_then(|s| self.styles.get(&format!("table-column/{s}"))).map_or(0.0, |s| s.width)
    }

    /// A table within a text or on a slide.
    fn table(&mut self, x: &mut Xml, out: &mut Out, deep: usize) {
        let rtl = self.chain("table", x.attr("style-name")).find_map(|s| s.1.rtl).unwrap_or(false);
        let (mut g, mut row) = (Grid { rtl, ..Default::default() }, Cells::default());
        let (d, mut head) = (x.depth(), None);
        while let Some(e) = x.within(d) {
            if head.is_some_and(|h| h > x.depth()) {
                head = None;
            }
            match e {
                Event::Open("table-column") => {
                    let n = times(x, "number-columns-repeated").min(COLUMNS - g.widths.len().min(COLUMNS));
                    g.widths.extend(std::iter::repeat_n(self.width(x), n));
                }
                Event::Open("table-header-rows") => head = Some(x.depth()),
                Event::Open("table-row") => {
                    self.stop.took(1, 0);
                    g.rows.extend((!row.cells.is_empty()).then(|| std::mem::take(&mut row)));
                    row.head = head.is_some();
                }
                Event::Open("table-cell") => {
                    let (over, n) = (times(x, "number-columns-spanned") - 1, times(x, "number-columns-repeated").min(COLUMNS));
                    let mut cell = Vec::new();
                    let right = self.blocks(x, &mut Out { pieces: &mut cell, tables: &mut *out.tables }, deep, None);
                    // What is written once counts as often as it is shown.
                    let size = |p: &Piece| match p {
                        Piece::Text(p) => p.text.len(),
                        Piece::Row(r) => r.cells.iter().map(|c| c.text.len()).sum(),
                        _ => 0,
                    };
                    let size = cell.iter().map(size).sum();
                    for k in 0..n {
                        if k > 0 {
                            self.stop.took(0, size);
                            if !self.stop.go() {
                                break;
                            }
                        }
                        row.push(cell.clone(), over, right);
                    }
                }
                Event::Open("covered-table-cell") => {
                    row.blank(times(x, "number-columns-repeated"));
                    x.skip();
                }
                _ => {}
            }
        }
        g.rows.extend((!row.cells.is_empty()).then_some(row));
        g.put(out.pieces, out.tables);
    }

    /// None: a hidden one.
    fn sheet(&mut self, x: &mut Xml) -> Option<Sheet> {
        if self.chain("table", x.attr("style-name")).any(|s| s.1.hidden) {
            x.skip();
            return None;
        }
        let rtl = self.chain("table", x.attr("style-name")).find_map(|s| s.1.rtl).unwrap_or(false);
        let mut s = Sheet { name: x.attr("name").unwrap_or_default(), usual: 85.0, rtl, ..Default::default() };
        let folded = |x: &Xml| matches!(x.attr("visibility").as_deref(), Some("collapse" | "filter"));
        let (d, mut cols, mut row) = (x.depth(), 0, 0);
        while let Some(e) = x.within(d) {
            match e {
                Event::Open("shapes") => {
                    s.drawing = true;
                    x.skip();
                }
                Event::Open(n) if beside(x, n) => x.skip(),
                Event::Open("table-column") => {
                    let all = cols..=cols + times(x, "number-columns-repeated") - 1;
                    cols = all.end() + 1;
                    if folded(x) {
                        sheet::hide(&mut s.hidden, all);
                    } else if let w @ 1.0.. = self.width(x) {
                        s.widths.push((all, w));
                    }
                }
                Event::Open("table-row") => {
                    let n = times(x, "number-rows-repeated");
                    let first = row + 1;
                    row += n;
                    if folded(x) {
                        sheet::hide(&mut s.hidden_rows, first..=row);
                        let d = x.depth();
                        while let Some(e) = x.within(d) {
                            s.folded |= matches!(e, Event::Open("p"));
                        }
                        continue;
                    }
                    let cells = self.cells(x, first, &mut s);
                    // As many as are shown and one more, which tells that there are more.
                    for k in 0..n.min(sheet::ROWS + 1) {
                        let same = cells.iter().map(|c| SheetCell::new(c.col, c.text.clone(), c.right)).collect::<Vec<_>>();
                        if same.is_empty() {
                            break;
                        }
                        if !s.add(first + k, same) {
                            while x.within(d).is_some() {}
                            return Some(s);
                        }
                    }
                }
                _ => {}
            }
        }
        Some(s)
    }

    fn cells(&mut self, x: &mut Xml, row: usize, s: &mut Sheet) -> Vec<SheetCell> {
        let (d, mut col, mut v) = (x.depth(), 0, Vec::new());
        // A row is one piece of the preview, and `sheet::put_all` counts what it shows of it.
        let took = (self.stop.pieces.get(), self.stop.text.get());
        while let Some(e) = x.within(d) {
            let Event::Open(n @ ("table-cell" | "covered-table-cell")) = e else { continue };
            let (n, covered) = (times(x, "number-columns-repeated"), n != "table-cell");
            let right = matches!(x.attr("value-type").as_deref(), Some("float" | "percentage" | "currency" | "date" | "time"));
            if let over @ 1.. = times(x, "number-columns-spanned") - 1 {
                s.joined.insert((row, col), over);
            }
            if covered {
                x.skip();
            } else if col >= sheet::COLS {
                // Only whether there are more columns than are shown.
                let (d, seen) = (x.depth(), !s.hides(col));
                while let Some(e) = x.within(d) {
                    s.more_cols |= seen && matches!(e, Event::Open("p"));
                }
            } else {
                let (mut cell, mut tables) = (Vec::new(), Vec::new());
                self.blocks(x, &mut Out { pieces: &mut cell, tables: &mut tables }, DEEP - 1, None);
                let text = flat(cell).text;
                if !text.is_empty() {
                    v.extend((0..n.min(sheet::COLS + 1)).map(|k| SheetCell::new(col + k, text.clone(), right)));
                }
            }
            col += n;
            self.stop.pieces.set(took.0);
            self.stop.text.set(took.1);
        }
        v
    }

    fn slide(&mut self, x: &mut Xml, tables: &mut Vec<Table>) -> Slide {
        let hidden = self.chain("drawing-page", x.attr("style-name")).any(|s| s.1.hidden);
        let mut s = Slide { hidden, ..Default::default() };
        let d = x.depth();
        while let Some(e) = x.within(d) {
            let Event::Open(n) = e else { continue };
            match n {
                _ if beside(x, n) => x.skip(),
                "frame" => {
                    let class = x.attr("class").unwrap_or_default();
                    if matches!(class.as_str(), "page-number" | "date-time" | "footer" | "header") {
                        x.skip();
                        continue;
                    }
                    self.frame(x, &mut Out { pieces: if class == "title" { &mut s.title } else { &mut s.body }, tables }, 1);
                }
                "p" => _ = self.paragraph(x, false, &mut Out { pieces: &mut s.body, tables }, 1, None),
                "list" => self.list(x, &mut Out { pieces: &mut s.body, tables }, 1, None),
                _ => {}
            }
        }
        s
    }
}
