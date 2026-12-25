//! Markdown for the preview: the parser's events become paragraphs, rows and rules one below the
//! other. Nothing in a file leads anywhere by itself: pictures are only named, HTML is only its
//! text, and of links just web and mail addresses leave this file.
use crate::flow::{Doc, Look, Para, Piece, Row, Style, Table, WHOLE};
use crate::highlight::{cut, pieces};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd};

/// „Prostý text“ has something to switch.
pub const BUILT: bool = true;

/// Lists and quotes nested deeper stand below one another: there would be no room for the text.
const DEEP: usize = 8;

/// None: plain text.
pub fn read(text: &str) -> Option<Doc> {
    let how = Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_FOOTNOTES | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    let mut r = Reader::default();
    for e in Parser::new_ext(text, how) {
        r.event(e);
    }
    r.end(false);
    // Only comments, or a tag without its end: what is written there says more than nothing.
    (!r.long && !r.doc.pieces.is_empty()).then_some(r.doc)
}

#[derive(Default)]
struct Reader {
    doc: Doc,
    /// The paragraph or cell under way.
    para: Para,
    /// Of the item whose text has not come yet.
    mark: String,
    /// The number of the next item, None in a bulleted list.
    lists: Vec<Option<u64>>,
    quotes: usize,
    /// Where a style, a link or a picture began.
    open: Vec<usize>,
    links: Vec<Option<String>>,
    /// A block of code: its language and text.
    code: Option<(String, String)>,
    row: Row,
    /// Longest cells of the columns.
    widths: Vec<usize>,
    /// The element whose content is not for reading (`script`, `style`), and where it began: from
    /// there on the text goes once the element has its end.
    hidden: Option<(&'static str, usize)>,
    /// Emphases inside one another, the slanted and the strong ones: only the outermost is a span.
    deep: [usize; 2],
    /// There was a cell too long, a table too wide, or too many of them.
    long: bool,
}

impl Reader {
    fn event(&mut self, e: Event) {
        match e {
            Event::Start(t) => self.start(t),
            Event::End(t) => self.finish(t),
            Event::Text(s) => match &mut self.code {
                Some(c) => c.1.push_str(&s),
                None => self.text(&s),
            },
            Event::Code(s) => {
                let from = self.para.text.len();
                self.text(&s);
                self.style(from, Style::Code);
            }
            Event::SoftBreak => self.text(" "),
            Event::HardBreak => self.text("\n"),
            Event::Rule => {
                self.end(true);
                self.doc.pieces.push(Piece::Rule);
            }
            // The empty one of the same font: „☐“ is smaller.
            Event::TaskListMarker(done) => self.mark = if done { "☑" } else { "⬜" }.into(),
            Event::FootnoteReference(n) => self.text(&format!("[{n}]")),
            // A block comes line by line, and a tag may go over more of them.
            Event::Html(s) => self.code.get_or_insert_default().1.push_str(&s),
            Event::InlineHtml(s) => self.html(&s, false),
            Event::InlineMath(s) | Event::DisplayMath(s) => self.text(&s),
        }
    }

    fn start(&mut self, t: Tag) {
        match t {
            Tag::Heading { level, .. } => {
                // An item without blank lines has no paragraph of its own.
                self.end(false);
                self.para.look = match level {
                    HeadingLevel::H1 => Look::H1,
                    HeadingLevel::H2 => Look::H2,
                    _ => Look::H3,
                }
            }
            Tag::BlockQuote(_) => {
                self.end(false);
                self.quotes += 1;
            }
            Tag::CodeBlock(kind) => {
                self.end(true);
                let info = if let CodeBlockKind::Fenced(s) = kind { s.to_ascii_lowercase() } else { String::new() };
                // „rust,ignore“, „js {1,3}“, „{.python}“
                let lang = info.split(|c: char| c.is_whitespace() || ",{}".contains(c)).find(|s| !s.is_empty()).unwrap_or("");
                self.code = Some((lang.trim_start_matches('.').into(), String::new()));
            }
            Tag::MetadataBlock(_) => self.code = Some(("yaml".into(), String::new())),
            Tag::HtmlBlock => self.end(true),
            Tag::List(first) => {
                self.end(true);
                self.lists.push(first);
            }
            Tag::Item => {
                self.mark = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{}.", *n - 1)
                    }
                    _ => "•".into(),
                }
            }
            Tag::FootnoteDefinition(n) => {
                self.end(false);
                self.text(&format!("[{n}] "));
            }
            Tag::Table(columns) => {
                self.end(true);
                // More columns have not even the width of a letter.
                self.long |= columns.len() > 64 || self.doc.tables.len() == u16::MAX as usize;
                self.widths = vec![0; columns.len()];
                self.row = Row { table: self.doc.tables.len() as u16, ..Default::default() };
                self.row.right = columns.iter().take(64).enumerate().filter(|c| *c.1 == Alignment::Right).map(|c| 1 << c.0).sum();
            }
            Tag::TableHead => self.row.head = true,
            Tag::Emphasis | Tag::Strong => {
                self.deep[(t == Tag::Strong) as usize] += 1;
                self.open.push(self.para.text.len());
            }
            Tag::Link { link_type, dest_url, .. } => {
                self.open.push(self.para.text.len());
                self.links.push(address(&dest_url, link_type == LinkType::Email));
            }
            Tag::Image { .. } => {
                self.open.push(self.para.text.len());
                self.text("[obrázek: ");
            }
            _ => {}
        }
    }

    fn finish(&mut self, t: TagEnd) {
        match t {
            TagEnd::Paragraph | TagEnd::Heading(_) => self.end(false),
            TagEnd::BlockQuote(_) => {
                self.end(false);
                self.quotes = self.quotes.saturating_sub(1);
            }
            TagEnd::CodeBlock | TagEnd::MetadataBlock(_) => {
                let (lang, text) = self.code.take().unwrap_or_default();
                let mut v = pieces(Look::Code, &lang, text.strip_suffix('\n').unwrap_or(&text));
                let (level, quote) = self.depth();
                for p in &mut v {
                    let Piece::Text(p) = p else { continue };
                    (p.level, p.quote) = (level, quote);
                }
                // Two blocks one after the other would be drawn as one.
                if matches!((self.doc.pieces.last(), v.first()), (Some(Piece::Text(a)), Some(Piece::Text(b))) if a.look == Look::Code && (a.level, a.quote) == (b.level, b.quote)) {
                    self.doc.pieces.push(Piece::Text(Para::new(Look::Note, "")));
                }
                self.doc.pieces.extend(v);
            }
            TagEnd::HtmlBlock => {
                let (_, text) = self.code.take().unwrap_or_default();
                let low = text.trim_start().to_ascii_lowercase();
                // Without its end such a block takes the rest of the file with it. More likely somebody
                // writes about the tag: it is shown as it stands there.
                if [("<script", "</script"), ("<style", "</style"), ("<!--", "-->"), ("<![cdata[", "]]>"), ("<!", ">")].iter().any(|(tag, end)| low.starts_with(tag) && !low.contains(end)) {
                    self.text(text.trim());
                } else {
                    self.html(&text, true);
                    // Without an end it goes to the end of the block, as in a browser.
                    self.unveil();
                }
                self.end(false);
            }
            TagEnd::List(_) => {
                self.lists.pop();
            }
            // Also one without any text.
            TagEnd::Item => self.end(true),
            TagEnd::FootnoteDefinition => self.end(false),
            TagEnd::TableCell => {
                self.hidden = None;
                let mut p = std::mem::take(&mut self.para);
                p.spans.sort_by_key(|s| s.0.start);
                // No table to read.
                self.long |= p.text.len() > WHOLE;
                if let Some(w) = self.widths.get_mut(self.row.cells.len()) {
                    *w = (*w).max(p.text.chars().count());
                }
                self.row.cells.push(p);
            }
            TagEnd::TableHead | TagEnd::TableRow => {
                let next = Row { table: self.row.table, right: self.row.right, ..Default::default() };
                self.doc.pieces.push(Piece::Row(std::mem::replace(&mut self.row, next)));
            }
            // By the longest cells, but no column too narrow to read or so wide that others are.
            TagEnd::Table => self.doc.tables.push(Table { widths: self.widths.iter().map(|&w| w.clamp(6, 40) as f32).collect(), fit: true }),
            TagEnd::Emphasis | TagEnd::Strong => {
                let from = self.open.pop().unwrap_or(0);
                let strong = t == TagEnd::Strong;
                let deep = &mut self.deep[strong as usize];
                *deep = deep.saturating_sub(1);
                if *deep == 0 {
                    self.style(from, if strong { Style::Bold } else { Style::Italic });
                }
            }
            TagEnd::Link => {
                let from = self.open.pop().unwrap_or(0);
                if let Some(Some(a)) = self.links.pop()
                    && from < self.para.text.len()
                    && self.doc.links.len() < u16::MAX as usize
                {
                    self.style(from, Style::Link(self.doc.links.len() as u16));
                    self.doc.links.push(a);
                }
            }
            TagEnd::Image => {
                let from = self.open.pop().unwrap_or(0);
                self.picture(from);
            }
            _ => {}
        }
    }

    /// The end of what is said about a picture: „[obrázek: popis]“, or „[obrázek]“.
    fn picture(&mut self, from: usize) {
        if self.para.text.get(from..).is_some_and(|s| s.trim_end() == "[obrázek:") {
            self.para.text.truncate(from + "[obrázek".len());
        }
        self.text("]");
    }

    fn text(&mut self, s: &str) {
        self.para.text.push_str(s);
    }

    /// The end of what is [`Reader::hidden`]: it goes, with its tag.
    fn unveil(&mut self) {
        let Some((_, from)) = self.hidden.take() else { return };
        self.para.text.truncate(from);
        self.para.spans.retain_mut(|s| {
            s.0.end = s.0.end.min(from);
            !s.0.is_empty()
        });
        // An emphasis or a link that began in it and has not ended goes on here.
        self.open.iter_mut().for_each(|o| *o = (*o).min(from));
    }

    fn style(&mut self, from: usize, s: Style) {
        if from < self.para.text.len() {
            self.para.spans.push((from..self.para.text.len(), s));
        }
    }

    /// Of lists and of quotes.
    fn depth(&self) -> (u8, u8) {
        (self.lists.len().min(DEEP) as u8, self.quotes.min(DEEP) as u8)
    }

    /// The paragraph is complete. `item`: something else follows, so the mark of an item stands
    /// for itself when there was no text. A `<script>` without an end is a word like any other.
    fn end(&mut self, item: bool) {
        let mut p = std::mem::take(&mut self.para);
        self.hidden = None;
        let len = p.text.trim_end().len();
        p.text.truncate(len);
        p.spans.iter_mut().for_each(|s| s.0.end = s.0.end.min(len));
        p.spans.retain(|s| !s.0.is_empty());
        if p.text.is_empty() && !(item && !self.mark.is_empty()) {
            return;
        }
        p.mark = std::mem::take(&mut self.mark);
        (p.level, p.quote) = self.depth();
        p.spans.sort_by_key(|s| s.0.start);
        self.doc.pieces.extend(if p.text.len() > WHOLE { cut(p) } else { vec![Piece::Text(p)] });
    }

    /// The text in HTML. In a `block` its elements are paragraphs, as in a browser.
    fn html(&mut self, mut s: &str, block: bool) {
        loop {
            let tag = s.match_indices('<').map(|m| m.0).find(|&i| s[i + 1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!'));
            for c in plain(&s[..tag.unwrap_or(s.len())]).chars() {
                // Line ends and spaces are one space.
                if !c.is_ascii_whitespace() {
                    self.text(c.encode_utf8(&mut [0; 4]));
                } else if !self.para.text.is_empty() && !self.para.text.ends_with([' ', '\n']) {
                    self.text(" ");
                }
            }
            let Some(i) = tag else { return };
            s = &s[i..];
            let end = if s.starts_with("<!--") { s.find("-->").map(|n| n + 3) } else { closing(s) };
            // A tag without its end takes the rest with it.
            let Some(end) = end else { return };
            let (t, rest) = s.split_at(end);
            s = rest;
            let name = t.trim_start_matches(['<', '/']).split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or("").to_ascii_lowercase();
            match name.as_str() {
                name if let Some((hidden, _)) = self.hidden => {
                    if t.starts_with("</") && hidden == name {
                        self.unveil();
                    }
                }
                "script" | "style" if !t.starts_with("</") => {
                    self.hidden = Some((if name == "script" { "script" } else { "style" }, self.para.text.len()));
                    self.text(t);
                }
                "br" => self.text("\n"),
                "img" => {
                    let from = self.para.text.len();
                    self.text(&format!("[obrázek: {}", plain(alt(t).unwrap_or(""))));
                    self.picture(from);
                }
                "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "li" | "ul" | "ol" | "dt" | "dd" | "tr" | "table" | "summary" | "details" | "blockquote" | "center" | "pre" | "section" | "hr" if block => self.end(false),
                _ => {}
            }
        }
    }
}

/// Behind the `>` of a tag: one inside quotes is not it.
fn closing(tag: &str) -> Option<usize> {
    let mut quote = None;
    for (i, c) in tag.char_indices() {
        match (c, quote) {
            ('>', None) => return Some(i + 1),
            ('"' | '\'', None) => quote = Some(c),
            (c, Some(q)) if c == q => quote = None,
            _ => {}
        }
    }
    None
}

/// The description of a picture.
fn alt(tag: &str) -> Option<&str> {
    let i = tag.to_ascii_lowercase().replace(['\n', '\r', '\t'], " ").find(" alt=")? + 5;
    let v = &tag[i..];
    match v.chars().next()? {
        q @ ('"' | '\'') => v[1..].split(q).next(),
        _ => v.split([' ', '>']).next(),
    }
}

/// The signs HTML writes as names.
fn plain(s: &str) -> String {
    let names = [("&nbsp;", "\u{a0}"), ("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&copy;", "©"), ("&amp;", "&")];
    names.iter().fold(s.into(), |s, (name, c)| if s.contains('&') { s.replace(name, c) } else { s })
}

/// An address a click may open. Others are no links at all: a file must not lead to a program, a
/// server or a place on the disk. Neither may it hide in the address what it is.
fn address(url: &str, mail: bool) -> Option<String> {
    let url = if mail { format!("mailto:{url}") } else { url.to_string() };
    let low = url.to_ascii_lowercase();
    let odd = |c: char| c.is_control() || c.is_whitespace() || crate::listing::turns(c) || matches!(c, '"' | '<' | '>' | '\\' | '\u{200B}'..='\u{200D}' | '\u{2060}'..='\u{206F}');
    // Longer ones Windows does not open.
    (["http://", "https://", "mailto:"].iter().any(|s| low.starts_with(s)) && url.len() <= 2083 && !url.contains(odd)).then_some(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::Style::*;
    use crate::highlight::Class;

    /// The pieces in a line each: look, quote, level, mark and text; styles as `text{style}`.
    fn lines(text: &str) -> Vec<String> {
        let d = read(text).unwrap();
        let para = |p: &Para| {
            let look = format!("{:?}", p.look);
            let at = [">".repeat(p.quote as usize), "  ".repeat(p.level as usize), p.mark.clone()].concat();
            let styles: String = p.spans.iter().map(|(r, s)| format!(" {{{} {}}}", &p.text[r.clone()], match s { Link(n) => d.links[*n as usize].clone(), s => format!("{s:?}") })).collect();
            format!("{look} {at}|{}{styles}", p.text)
        };
        d.pieces.iter().map(|p| match p {
            Piece::Text(p) => para(p),
            Piece::Row(r) => format!("{}{}", if r.head { "Head " } else { "Row " }, r.cells.iter().map(|c| c.text.clone()).collect::<Vec<_>>().join(" | ")),
            p => format!("{p:?}"),
        }).collect()
    }

    #[track_caller]
    fn is(text: &str, want: &[&str]) {
        assert_eq!(lines(text), want);
    }

    #[test]
    fn paragraphs_have_their_looks_and_styles() {
        is(
            "# Nadpis\nVěta s **tučným *a šikmým*** a `kódem`\nna druhém řádku  \na třetím.\n\nDruhý\n---\n### Třetí\n\n***\n",
            &["H1 |Nadpis", "Body |Věta s tučným a šikmým a kódem na druhém řádku\na třetím. {tučným a šikmým Bold} {a šikmým Italic} {kódem Code}", "H2 |Druhý", "H3 |Třetí", "Rule"],
        );
    }

    #[test]
    fn lists_and_quotes_go_as_deep_as_they_are() {
        is(
            "- a\n- b\n  1. c\n  2. d\n\n     druhý odstavec\n- [x] hotovo\n- [ ] zbývá\n-\n\n> citace\n> > uvnitř\n> - položka\n",
            &["Body   •|a", "Body   •|b", "Body     1.|c", "Body     2.|d", "Body     |druhý odstavec", "Body   ☑|hotovo", "Body   ⬜|zbývá", "Body   •|", "Body >|citace", "Body >>|uvnitř", "Body >  •|položka"],
        );
        is("7. a\n8. b\n", &["Body   7.|a", "Body   8.|b"]);
        is("- a\n  # b\n", &["Body   •|a", "H1   |b"]);
        is("- a\n  [^1]: b\n", &["Body   •|a", "Body   |[1] b"]);
        is("- [^1]: b\n- c", &["Body   •|[1] b", "Body   •|c"]);
        // Too deep for the window.
        assert!(lines(&(0..60).map(|n| format!("{}- a\n", "  ".repeat(n))).collect::<String>()).contains(&format!("Body {}•|a", "  ".repeat(DEEP))));
        is(&format!("{}a", "> ".repeat(400)), &[&format!("Body {}|a", ">".repeat(DEEP))]);
    }

    #[test]
    fn code_has_the_colours_of_its_language() {
        let d = read("- text\n\n  ```Rust,ignore\n  let a;\n  ```\n\n```\nlet\n```\n```js\nlet\n").unwrap();
        let Piece::Text(p) = &d.pieces[1] else { panic!() };
        assert_eq!((p.look, p.level, p.text.as_str(), &p.spans[..]), (Look::Code, 1, "let a;", &[(0..3, Ink(Class::Keyword))][..]));
        is("```rs\r\nlet a;\r\nb\r\n```\r\nc\r\nd\r\n", &["Code |let a;\nb {let Ink(Keyword)}", "Body |c d"]);
        // Without a language, two in a row stay two, and one that is not closed goes to the end.
        is("```\nlet\n```\n```js\nlet\n", &["Code |let", "Note |", "Code |let {let Ink(Keyword)}"]);
        is("---\na: 1\n---\nb", &["Code |a: 1 {a Ink(Key)} {1 Ink(Number)}", "Body |b"]);
    }

    #[test]
    fn a_table_gives_room_to_its_longest_cells() {
        let text = "| Co | Kolik |\n|:--|--:|\n| velmi dlouhé slovo v buňce | 1 |\n| **b** |\n| c | 2 | navíc |\n";
        is(text, &["Head Co | Kolik", "Row velmi dlouhé slovo v buňce | 1", "Row b | ", "Row c | 2"]);
        let d = read(text).unwrap();
        assert_eq!(d.tables, [Table { widths: vec![26.0, 6.0], fit: true }]);
        let Piece::Row(r) = &d.pieces[2] else { panic!() };
        assert_eq!((r.right, r.table, &r.cells[0].spans[..]), (0b10, 0, &[(0..1, Bold)][..]));
        // Laid out whole, a giant cell would stop the window.
        assert_eq!(read(&format!("|a|\n|-|\n|{}|\n", "x".repeat(WHOLE + 1))), None);
        assert_eq!([64, 65].map(|n| read(&format!("{}|\n{}|\n", "|a".repeat(n), "|-".repeat(n))).is_some()), [true, false]);
    }

    #[test]
    fn a_picture_is_named_and_html_is_its_text() {
        is("![Schéma *zapojení*](a.png) a ![](b.png)", &["Body |[obrázek: Schéma zapojení] a [obrázek] {zapojení Italic}"]);
        is(
            "<div align=\"center\">\n<h1>Název &amp; <b>popis</b></h1>\n<img src=x\n alt=\"Logo > 1\">\n<!-- nic\n<p> -->\n<script>alert(1)</script>\n<style>p{}</style>\n</div>\n\nSlovo <kbd>Ctrl</kbd> 1 < 2<br>řádek <script>alert(2)</script> konec\n\n<details>\n<summary>Víc</summary>\n\n**text**\n\n</details>\n",
            &["Body |Název & popis", "Body |[obrázek: Logo > 1]", "Body |Slovo Ctrl 1 < 2\nřádek  konec", "Body |Víc", "Body |text {text Bold}"],
        );
        assert_eq!(read("<img src=\"https://a.b/c.png\" onerror=\"x()\"><iframe src=\"file:///c:/\"></iframe>").unwrap().links, [""; 0]);
        assert_eq!((read("<div a='b"), read("<!-- a -->"), read("")), (None, None, None));
    }

    /// Written as a word, `<script>` has no end: nothing after it goes with it.
    #[test]
    fn a_tag_without_an_end_hides_nothing() {
        is("|a|b|\n|-|-|\n|<script>|x|\n|c|d|\n\nkonec\n", &["Head a | b", "Row <script> | x", "Row c | d", "Body |konec"]);
        is("Značka <style> **je** slovo.\n\nkonec", &["Body |Značka <style> je slovo. {je Bold}", "Body |konec"]);
        is("a *b <script>c* d</script> e", &["Body |a b  e {b  Italic}"]);
        is("<div><script>\nlet a;\n</div>\n\nkonec", &["Body |konec"]);
        // At the start of a line everything up to the end of the file belongs to it, by the rules of
        // Markdown: shown as it is written.
        is("úvod\n\n<script> vloží skript.\n\n# Další\n\n- konec\n", &["Body |úvod", "Body |<script> vloží skript.\n\n# Další\n\n- konec"]);
        is("<STYLE>\na\n", &["Body |<STYLE>\na"]);
        for all in ["<!-- začíná komentář.\n\nkonec", "<!DOCTYPE uvozuje stránku.\n\nkonec", "<![CDATA[ > a\n\nkonec", "<?php začíná kód."] {
            is(all, &[&format!("Body |{all}")]);
        }
        is("<script>\nlet a;\n</script>\n<!-- b -->\n\nkonec", &["Body |konec"]);
        // What began in it goes on behind it.
        is("a <script>dlouhý *b</script> žluťoučký kůň* c", &["Body |a  žluťoučký kůň c { žluťoučký kůň Italic}"]);
    }

    /// Each emphasis inside another of its kind says the same again; tens of thousands of them, cut
    /// with the text into its pieces, would be a span for every one in every piece.
    #[test]
    fn emphases_in_one_another_are_one() {
        is("*a **b *c **d** e* f** g*", &["Body |a b c d e f g {a b c d e f g Italic} {b c d e f Bold}"]);
        is("*a* *b*", &["Body |a b {a Italic} {b Italic}"]);
        for n in [100, 60_000] {
            let d = read(&format!("{}a{}", "*a ".repeat(n), "*".repeat(n))).unwrap();
            let spans: usize = d.pieces.iter().map(|p| if let Piece::Text(p) = p { p.spans.len() } else { 0 }).sum();
            assert!(spans <= d.pieces.len(), "{n}: {spans} in {} pieces", d.pieces.len());
        }
    }

    /// Only what a click may open is a link; the rest is text.
    #[test]
    fn only_web_and_mail_addresses_are_links() {
        is(
            "[a](https://x.cz/%C4%8D?b=1#c) [b][r] <http://y.cz> <jan@z.cz> [d](MAILTO:e@f.cz)\n\n[r]: HTTPS://r.cz \"titul\"\n",
            &["Body |a b http://y.cz jan@z.cz d {a https://x.cz/%C4%8D?b=1#c} {b HTTPS://r.cz} {http://y.cz http://y.cz} {jan@z.cz mailto:jan@z.cz} {d MAILTO:e@f.cz}"],
        );
        for to in [
            "javascript:alert(1)", "JaVaScRiPt:alert(1)", "file:///C:/Windows/notepad.exe", "FILE:///x", "\\\\\\\\server\\\\a", "//server/a", "../a.md", "a.exe", "#kotva", "/a", "C:/a.exe", "ms-settings:about", "data:text/html,a", "vbscript:a", "search-ms:a",
            "&#1;javascript:a", "&#9;https://x.cz", "&#1;https://x.cz", "java&#10;script:a", "https:x", "http:/x", "https&#58;", "<https://x.cz/ a>", "<https://x.cz/&quot;a>", "https://x.cz/&#x202E;gpj.exe", "https://x.cz\\\\a",
        ] {
            let d = read(&format!("[text]({to}) a")).unwrap();
            assert_eq!(d.links, [""; 0], "{to}");
            assert!(matches!(&d.pieces[0], Piece::Text(p) if p.spans.is_empty()), "{to}: {d:?}");
        }
        // Without a text there is nothing to click, and in a table a link is one too.
        assert_eq!(read("[](https://x.cz) a").unwrap().links, [""; 0]);
        assert_eq!(read("|a|\n|-|\n|[b](https://x.cz)|\n").unwrap().links, ["https://x.cz"]);
    }

    #[test]
    fn a_long_paragraph_is_cut_with_its_styles() {
        let d = read(&format!("**{}** [odkaz](https://x.cz)", "slovo ".repeat(2000).trim())).unwrap();
        assert!(d.pieces.len() > 2 && d.pieces.iter().all(|p| matches!(p, Piece::Text(p) if !p.text.starts_with(' ') && (p.text.ends_with("slovo") || p.text.ends_with("odkaz")))));
        assert!(matches!(&read(&"a ".repeat(3900)).unwrap().pieces[..], [Piece::Text(_)]));
        let bold: usize = d.pieces.iter().map(|p| if let Piece::Text(p) = p { p.spans.iter().filter(|s| s.1 == Bold).map(|s| s.0.len()).sum() } else { 0 }).sum();
        assert!((11_990..12_000).contains(&bold), "but for the spaces cut at: {bold}");
        assert!(matches!(d.pieces.last(), Some(Piece::Text(p)) if p.spans.iter().any(|s| s.1 == Link(0) && &p.text[s.0.clone()] == "odkaz")));
    }

    /// Nothing gets out of hand on what no person writes. Times are measured, not asserted, in
    /// `how_long_half_a_megabyte_takes`.
    #[test]
    fn any_text_is_read() {
        let bits = ["[", "]", "(", ")", "![", "<", ">", "</", "<!--", "-->", "`", "```", "*", "**", "_", "|", "|-|\n", "\n", "\n\n", "- ", "1. ", "> ", "#", " ", "a", "ž", "\\", "&amp;", "<script>", "<img alt=\"", "\"", "https://a.b", "---\n", "\t", "    ", "[^1]", "[^1]: "];
        let mut seed = 11u32;
        for _ in 0..20_000 {
            let text: String = (0..14).map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                bits[(seed >> 16) as usize % bits.len()]
            }).collect();
            let Some(d) = read(&text) else { continue };
            for p in &d.pieces {
                let paras = match p { Piece::Text(p) => std::slice::from_ref(p), Piece::Row(r) => &r.cells[..], _ => &[] };
                for p in paras {
                    assert!(p.spans.iter().all(|(r, s)| r.start < r.end && p.text.get(r.clone()).is_some() && if let Link(n) = s { (*n as usize) < d.links.len() } else { true }), "{text:?}: {p:?}");
                    assert!(p.spans.is_sorted_by_key(|s| s.0.start), "{text:?}: {p:?}");
                }
            }
        }
    }

    #[test]
    #[ignore = "a measurement"]
    fn how_long_half_a_megabyte_takes() {
        for (a, b) in [("*a ", "*"), ("**a ", "**"), ("*a **b ", "***"), ("_a *b ", "*_")] {
            let n = (512 << 10) / (a.len() + b.len());
            let text = format!("{}x{}", a.repeat(n), b.repeat(n));
            let t = std::time::Instant::now();
            let d = read(&text).unwrap_or_default();
            let spans: usize = d.pieces.iter().map(|p| if let Piece::Text(p) = p { p.spans.len() } else { 0 }).sum();
            println!("{n} of {a:?} in one another: {} pieces, {spans} spans, {:?}", d.pieces.len(), t.elapsed());
        }
        for bit in ["[", "![", "[a](", "<a ", "<", "<!--", "*a ", "**a", "`", "- ", "> ", "|a", "a|b\n-|-\n", "<p>a</p>\n", "[a](https://b.cz) ", "\\", "&", "[^1]", "a|\n-|\n\n", "*a* "] {
            // Four times as much should not take sixteen times as long.
            for size in [128 << 10, 512 << 10] {
                let text = bit.repeat(size / bit.len());
                let t = std::time::Instant::now();
                let n = read(&text).map_or(0, |d| d.pieces.len());
                println!("{size} of {bit:?}: {n} pieces, {:?}", t.elapsed());
            }
        }
    }
}
