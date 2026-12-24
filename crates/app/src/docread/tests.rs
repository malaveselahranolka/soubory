//! Documents as Word, Excel, PowerPoint and LibreOffice write them, cut down to what matters.
use super::*;
use crate::zip::pack;
use std::io::Cursor;

/// No test waits for the clock: a loaded machine can stop for minutes.
const LONG: Duration = Duration::from_secs(3600);

const HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\r\n";
const RELS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

/// Relationships: id, type, target.
fn rels(all: &[(&str, &str, &str)]) -> String {
    let all: String = all.iter().map(|(id, kind, to)| format!("<Relationship Id=\"{id}\" Type=\"{RELS}/{kind}\" Target=\"{to}\"/>")).collect();
    format!("{HEAD}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">{all}</Relationships>")
}

fn package(members: &[(&str, &str)]) -> Vec<u8> {
    pack(&members.iter().map(|m| (m.0, m.1.as_bytes())).collect::<Vec<_>>())
}

fn open(b: Vec<u8>) -> Result<Doc, Fail> {
    document(Cursor::new(b), &Stop::new(&|| true, LONG))
}

/// A document in a form that is easy to compare: a line for each piece.
fn lines(d: &Doc) -> Vec<String> {
    let para = |p: &Para| {
        let mut s = p.text.replace('\n', "⏎").replace('\t', "→");
        // From behind, so that places before stay true; the end of one stands before a new one.
        let mut at: Vec<(usize, char)> = d_spans(p);
        at.reverse();
        at.sort_by_key(|a| std::cmp::Reverse(a.0));
        let wide = |i: usize| p.text[..i].chars().count();
        for (i, c) in at {
            let i = s.char_indices().nth(wide(i)).map_or(s.len(), |c| c.0);
            s.insert(i, c);
        }
        s
    };
    let one = |p: &Piece| match p {
        Piece::Text(p) => {
            let look = match p.look {
                Look::H1 => "# ",
                Look::H2 => "## ",
                Look::H3 => "### ",
                Look::Note => "! ",
                _ => "",
            };
            let mark = if p.mark.is_empty() { String::new() } else { format!("{} ", p.mark) };
            format!("{look}{}{mark}{}", ">".repeat(p.level as usize), para(p))
        }
        Piece::Row(r) => {
            let cell = |(k, c): (usize, &Para)| format!("{}{}{}", para(c), if r.right >> k & 1 == 1 { "»" } else { "" }, if c.over > 0 { format!("+{}", c.over) } else { String::new() });
            format!("{}{}|{}", if r.head { "H" } else { "" }, r.table, r.cells.iter().enumerate().map(cell).collect::<Vec<_>>().join("|"))
        }
        Piece::Rule => "---".into(),
        p => panic!("{p:?}"),
    };
    d.pieces.iter().map(one).collect()
}

fn d_spans(p: &Para) -> Vec<(usize, char)> {
    p.spans.iter().flat_map(|(r, s)| [(r.start, if *s == Style::Bold { '*' } else { '/' }), (r.end, if *s == Style::Bold { '*' } else { '/' })]).collect()
}

fn read_lines(b: Vec<u8>) -> Vec<String> {
    lines(&open(b).unwrap())
}

// ---- Word ----------------------------------------------------------------------------------------

/// As a Czech Word writes them: ids in Czech, names in English.
const STYLES: &str = r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:docDefaults><w:rPrDefault><w:rPr><w:sz w:val="22"/></w:rPr></w:rPrDefault><w:pPrDefault/></w:docDefaults>
<w:style w:type="paragraph" w:default="1" w:styleId="Normln"><w:name w:val="Normal"/><w:qFormat/></w:style>
<w:style w:type="paragraph" w:styleId="Nadpis1"><w:name w:val="heading 1"/><w:basedOn w:val="Normln"/><w:next w:val="Normln"/><w:pPr><w:keepNext/><w:numPr><w:numId w:val="3"/></w:numPr><w:outlineLvl w:val="0"/></w:pPr><w:rPr><w:b/><w:sz w:val="32"/></w:rPr></w:style>
<w:style w:type="paragraph" w:styleId="Nadpis2"><w:name w:val="heading 2"/><w:basedOn w:val="Normln"/><w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="3"/></w:numPr><w:outlineLvl w:val="1"/></w:pPr></w:style>
<w:style w:type="paragraph" w:styleId="Nzev"><w:name w:val="Title"/><w:basedOn w:val="Normln"/></w:style>
<w:style w:type="paragraph" w:customStyle="1" w:styleId="Kapitola"><w:name w:val="Kapitola"/><w:basedOn w:val="Nadpis1"/><w:pPr><w:numPr><w:numId w:val="0"/></w:numPr></w:pPr></w:style>
<w:style w:type="paragraph" w:customStyle="1" w:styleId="Osnova"><w:name w:val="Moje osnova"/><w:basedOn w:val="Normln"/><w:pPr><w:outlineLvl w:val="2"/></w:pPr></w:style>
<w:style w:type="paragraph" w:styleId="Nadpisobsahu"><w:name w:val="TOC Heading"/><w:basedOn w:val="Kapitola"/><w:pPr><w:outlineLvl w:val="9"/></w:pPr></w:style>
<w:style w:type="paragraph" w:styleId="Tun"><w:name w:val="Tučný odstavec"/><w:rPr><w:b/></w:rPr></w:style>
<w:style w:type="paragraph" w:styleId="Seznamsodrkami"><w:name w:val="List Bullet"/><w:basedOn w:val="Normln"/><w:pPr><w:numPr><w:numId w:val="2"/></w:numPr></w:pPr></w:style>
<w:style w:type="character" w:styleId="Siln"><w:name w:val="Strong"/><w:rPr><w:b/><w:bCs/></w:rPr></w:style>
<w:style w:type="character" w:styleId="Zdraznn"><w:name w:val="Emphasis"/><w:rPr><w:i/></w:rPr></w:style>
</w:styles>"#;

fn lists() -> String {
    let lvl = |k: usize, fmt: &str, text: &str, more: &str| format!(r#"<w:lvl w:ilvl="{k}" w:tplc="0405000F"><w:start w:val="1"/><w:numFmt w:val="{fmt}"/>{more}<w:lvlText w:val="{text}"/><w:lvlJc w:val="left"/><w:pPr><w:ind w:left="720" w:hanging="360"/></w:pPr></w:lvl>"#);
    let bullet = |k: usize, text: &str, font: &str| format!(r#"<w:lvl w:ilvl="{k}"><w:start w:val="1"/><w:numFmt w:val="bullet"/><w:lvlText w:val="{text}"/><w:lvlJc w:val="left"/><w:rPr><w:rFonts w:ascii="{font}" w:hAnsi="{font}" w:hint="default"/></w:rPr></w:lvl>"#);
    let a = [
        // 0: 1. / 1.1. / a)
        lvl(0, "decimal", "%1.", "") + &lvl(1, "decimal", "%1.%2.", "") + &lvl(2, "lowerLetter", "%3)", ""),
        bullet(0, "\u{F0B7}", "Symbol") + &bullet(1, "o", "Courier New") + &bullet(2, "\u{F0A7}", "Wingdings"),
        lvl(0, "decimal", "%1", r#"<w:pStyle w:val="Nadpis1"/>"#) + &lvl(1, "decimal", "%1.%2", r#"<w:pStyle w:val="Nadpis2"/>"#),
        lvl(0, "upperRoman", "Čl. %1", "") + &lvl(1, "decimal", "(%1.%2)", "<w:isLgl/>") + &lvl(2, "lowerRoman", "(%3)", ""),
    ];
    let a: String = a.iter().enumerate().map(|(i, l)| format!(r#"<w:abstractNum w:abstractNumId="{i}"><w:nsid w:val="0A"/><w:multiLevelType w:val="multilevel"/>{l}</w:abstractNum>"#)).collect();
    format!(
        r#"{HEAD}<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{a}<w:abstractNum w:abstractNumId="9"><w:styleLink w:val="MujSeznam"/>{}</w:abstractNum><w:abstractNum w:abstractNumId="10"><w:numStyleLink w:val="MujSeznam"/></w:abstractNum><w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num><w:num w:numId="2"><w:abstractNumId w:val="1"/></w:num><w:num w:numId="3"><w:abstractNumId w:val="2"/></w:num><w:num w:numId="4"><w:abstractNumId w:val="3"/></w:num><w:num w:numId="5"><w:abstractNumId w:val="0"/><w:lvlOverride w:ilvl="0"><w:startOverride w:val="7"/></w:lvlOverride></w:num><w:num w:numId="6"><w:abstractNumId w:val="10"/></w:num></w:numbering>"#,
        lvl(0, "decimalZero", "%1", "")
    )
}

/// A Word document with this body. Its main part has a name of its own, as from some programs.
fn docx(body: &str) -> Vec<u8> {
    let text = format!(
        r#"{HEAD}<w:document xmlns:wpc="http://schemas.microsoft.com/office/word/2010/wordprocessingCanvas" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" mc:Ignorable="w14"><w:body>{body}<w:sectPr w:rsidR="00"><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#
    );
    let own = rels(&[("rId1", "styles", "styles.xml"), ("rId2", "numbering", "/word/numbering.xml"), ("rId9", "hyperlink", "https://example.test")]);
    package(&[
        ("[Content_Types].xml", "<Types/>"),
        ("_rels/.rels", &rels(&[("rId3", "extended-properties", "docProps/app.xml"), ("rId1", "officeDocument", "word/document2.xml")])),
        ("word/document2.xml", &text),
        ("word/_rels/document2.xml.rels", &own),
        ("word/styles.xml", STYLES),
        ("word/numbering.xml", &lists()),
    ])
}

/// A paragraph of a style and a list.
fn p(style: &str, list: Option<(u8, u8)>, text: &str) -> String {
    let style = if style.is_empty() { String::new() } else { format!(r#"<w:pStyle w:val="{style}"/>"#) };
    let list = list.map_or(String::new(), |(id, l)| format!(r#"<w:numPr><w:ilvl w:val="{l}"/><w:numId w:val="{id}"/></w:numPr>"#));
    format!(r#"<w:p w:rsidR="00A1" w:rsidRDefault="00A1"><w:pPr>{style}{list}<w:rPr><w:b/></w:rPr></w:pPr><w:r w:rsidRPr="00"><w:t>{text}</w:t></w:r></w:p>"#)
}

#[test]
fn word_headings_and_letters() {
    let r = |props: &str, text: &str| format!(r#"<w:r><w:rPr>{props}</w:rPr><w:t xml:space="preserve">{text}</w:t></w:r>"#);
    let body = [
        p("Nzev", None, "Smlouva o dílo"),
        p("Nadpis1", None, "Předmět"),
        p("Nadpis2", None, "Rozsah"),
        p("Nadpis2", None, "Cena"),
        p("Nadpis1", None, "Závěr"),
        p("Nadpis2", None, "Podpisy"),
        p("Kapitola", None, "Bez čísla"),
        p("Osnova", None, "Vlastní styl"),
        p("Nadpisobsahu", None, "Obsah"),
        // A sentence in many runs, one style over two of them.
        format!("<w:p>{}{}{}{}{}</w:p>", r("", "Je to "), r("<w:b/><w:bCs/>", "hod"), r("<w:rStyle w:val=\"Siln\"/>", "ně &amp; "), r("<w:rStyle w:val=\"Zdraznn\"/>", "důležité"), r("<w:b w:val=\"0\"/><w:i w:val=\"false\"/>", " tady. ")),
        format!("<w:p><w:pPr><w:pStyle w:val=\"Tun\"/></w:pPr>{}{}</w:p>", r("", "Tučný "), r("<w:rStyle w:val=\"Siln\"/>", "a obyčejný")),
        // Changes: what was deleted or moved away is not there, what came is.
        format!("<w:p><w:del w:id=\"1\"><w:r><w:delText>staré</w:delText></w:r></w:del><w:ins w:id=\"2\">{}</w:ins><w:moveFrom>{}</w:moveFrom>{}</w:p>", r("<w:rPrChange><w:rPr><w:b/></w:rPr></w:rPrChange>", "nové"), r("", "pryč"), r("<w:vanish/>", "skryté")),
        // A field, a link, a checkbox, signs, breaks.
        r#"<w:p><w:r><w:br w:type="page"/></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText>HYPERLINK "x"</w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:hyperlink r:id="rId9"><w:r><w:t>odkaz</w:t></w:r></w:hyperlink><w:r><w:tab/><w:t>12</w:t><w:br/><w:sym w:font="Wingdings" w:char="F0FE"/><w:t>ano</w:t><w:noBreakHyphen/><w:sym w:font="Symbol" w:char="F061"/></w:r></w:p>"#.into(),
        "<w:p/><w:p><w:r><w:t xml:space=\"preserve\">   </w:t></w:r></w:p>".into(),
    ];
    let want = [
        "# Smlouva o dílo", "# 1 Předmět", "## 1.1 Rozsah", "## 1.2 Cena", "# 2 Závěr", "## 2.1 Podpisy", "# Bez čísla", "### Vlastní styl", "# Obsah",
        "Je to *hodně & */důležité/ tady.", "*Tučný *a obyčejný", "nové", "odkaz→12⏎☑ano\u{2011}α",
    ];
    assert_eq!(read_lines(docx(&body.concat())), want);
}

#[test]
fn word_lists_have_the_numbers_of_the_page() {
    let i = |n: u8, l: u8, t: &str| p("Odstavecseseznamem", Some((n, l)), t);
    let body = [
        i(1, 0, "první"),
        i(1, 1, "první první"),
        i(1, 1, "první druhý"),
        i(1, 2, "písmeno"),
        i(1, 2, "písmeno"),
        i(1, 0, "druhý"),
        i(1, 1, "od začátku"),
        p("", None, "Mezi nimi."),
        i(1, 0, "třetí"),
        i(5, 0, "znovu od sedmi"),
        i(5, 0, "osm"),
        i(2, 0, "bod"),
        i(2, 1, "kolečko"),
        i(2, 2, "čtvereček"),
        p("Seznamsodrkami", None, "bod stylem"),
        i(4, 0, "článek"),
        i(4, 0, "článek"),
        i(4, 1, "odstavec"),
        i(4, 2, "pododstavec"),
        i(6, 0, "stylem seznamu"),
        i(0, 0, "bez seznamu"),
        i(77, 0, "seznam, který není"),
    ];
    let want = [
        ">1. první", ">>1.1. první první", ">>1.2. první druhý", ">>>a) písmeno", ">>>b) písmeno", ">2. druhý", ">>2.1. od začátku", "Mezi nimi.", ">3. třetí", ">7. znovu od sedmi", ">8. osm", ">• bod", ">>◦ kolečko", ">>>▪ čtvereček",
        ">• bod stylem", ">>Čl. I článek", ">>Čl. II článek", ">>(2.1) odstavec", ">>>(i) pododstavec", ">01 stylem seznamu", "bez seznamu", "seznam, který není",
    ];
    assert_eq!(read_lines(docx(&body.concat())), want);
    assert_eq!([1, 4, 26, 27, 28, 53].map(|n| in_format(n, "lowerLetter")), ["a", "d", "z", "aa", "bb", "aaa"]);
    assert_eq!([4, 1994, 0].map(|n| in_format(n, "upperRoman")), ["IV", "MCMXCIV", "0"]);
}

#[test]
fn word_tables_frames_and_pictures() {
    let c = |props: &str, inner: &str| format!("<w:tc><w:tcPr><w:tcW w:w=\"100\" w:type=\"dxa\"/>{props}</w:tcPr>{inner}</w:tc>");
    let t = |text: &str| p("", None, text);
    let right = |text: &str| format!("<w:p><w:pPr><w:jc w:val=\"right\"/></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>");
    let table = |grid: &[u32], rows: &str| format!("<w:tbl><w:tblPr><w:tblStyle w:val=\"Mkatabulky\"/><w:tblLook w:val=\"04A0\" w:firstRow=\"1\"/></w:tblPr><w:tblGrid>{}</w:tblGrid>{rows}</w:tbl>", grid.iter().map(|w| format!("<w:gridCol w:w=\"{w}\"/>")).collect::<String>());
    let rows = [
        format!("<w:tr><w:trPr><w:tblHeader/></w:trPr>{}{}{}</w:tr>", c("", &t("Položka")), c("", &t("Popis")), c("", &t("Cena"))),
        format!("<w:tr>{}{}{}</w:tr>", c("<w:vMerge w:val=\"restart\"/>", &p("", Some((1, 0)), "Kabel")), c("", &(t("dva") + &t("řádky"))), c("", &right("120"))),
        format!("<w:tr>{}{}</w:tr>", c("<w:vMerge/>", "<w:p/>"), c("<w:gridSpan w:val=\"2\"/>", &right("celkem"))),
        format!("<w:tr><w:trPr><w:gridBefore w:val=\"1\"/></w:trPr><w:sdt><w:sdtPr><w:alias/></w:sdtPr><w:sdtContent>{}</w:sdtContent></w:sdt></w:tr>", c("", &(table(&[1, 1], &format!("<w:tr>{}{}</w:tr>", c("", &t("vnitřní")), c("", &t("tabulka")))) + "<w:p/>"))),
    ];
    let frame = |inner: &str| format!("<w:p><w:r><w:t>U rámečku</w:t></w:r><w:r><mc:AlternateContent><mc:Choice Requires=\"wps\"><w:drawing><wp:anchor><wp:positionH><wp:posOffset>12345</wp:posOffset></wp:positionH><wp:docPr id=\"1\" name=\"Textové pole 1\"/><a:graphic><wps:wsp><wps:txbx><w:txbxContent>{inner}</w:txbxContent></wps:txbx></wps:wsp></a:graphic></wp:anchor></w:drawing></mc:Choice><mc:Fallback><w:pict><v:textbox><w:txbxContent>{inner}</w:txbxContent></v:textbox></w:pict></mc:Fallback></mc:AlternateContent></w:r></w:p>");
    let picture = "<w:p><w:r><w:t>Logo </w:t><w:drawing><wp:inline><wp:docPr id=\"2\" name=\"Obrázek 1\" descr=\"popis\"/><a:graphic><a:graphicData><pic:pic><pic:nvPicPr><pic:cNvPr id=\"0\" name=\"\"/></pic:nvPicPr><pic:blipFill><a:blip r:link=\"rId9\"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>";
    let body = table(&[3000, 6000, 1000], &rows.concat()) + &t("Pod tabulkou.") + &frame(&t("V rámečku.")) + picture + &table(&[9000], &format!("<w:tr>{}</w:tr>", c("", &(p("Osnova", None, "Orámovaný nadpis") + &table(&[1, 1], &format!("<w:tr>{}{}</w:tr>", c("", &t("a")), c("", &t("b"))))))));
    let d = open(docx(&body)).unwrap();
    let want = ["H1|Položka|Popis|Cena", "1|1. Kabel|dva⏎řádky|120»", "1||celkem»+1|", "1||vnitřní→tabulka|", "Pod tabulkou.", "U rámečku", "V rámečku.", "Logo [obrázek]", "### Orámovaný nadpis", "2|a|b"];
    assert_eq!(lines(&d), want);
    assert_eq!((&d.tables[1].widths[..], d.tables[1].fit), (&[3000.0, 6000.0, 1000.0][..], true));
}

#[test]
fn a_long_word_document_ends_at_its_limits() {
    let end = |v: &[String]| (v.len(), v.last().unwrap().clone());
    let note = format!("! {MORE}");
    // By pieces, by letters, and one endless paragraph.
    assert_eq!(end(&read_lines(docx(&p("", None, "a").repeat(5000)))), (PIECES + 1, note.clone()));
    let v = read_lines(docx(&p("", None, &"slovo ".repeat(300)).repeat(1000)));
    assert!((280..330).contains(&v.len()) && v.last() == Some(&note), "{}", v.len());
    let one = format!("<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>{}</w:t></w:r></w:p>", "slovo ".repeat(2000).trim_end());
    let d = open(docx(&one)).unwrap();
    let all: Vec<&Para> = d.pieces.iter().map(|p| if let Piece::Text(p) = p { p } else { panic!() }).collect();
    assert!(all.len() == 4 && all.iter().all(|p| p.text.len() <= 4000 && p.spans == [(0..p.text.trim_end().len().max(p.text.len()), Style::Bold)]), "{all:?}");
    assert_eq!(all.iter().map(|p| p.text.trim()).collect::<Vec<_>>().join(" "), "slovo ".repeat(2000).trim_end());
    // Tables in tables without an end: deeper ones are left out, nothing overflows.
    let deep = "<w:tbl><w:tr><w:tc>".repeat(20_000) + &p("", None, "dno");
    assert!(matches!(open(docx(&(p("", None, "nahoře") + &deep))), Ok(d) if d.pieces.len() == 1));
    let deep = "<w:p><w:r><w:txbxContent>".repeat(20_000);
    assert!(matches!(open(docx(&(p("", None, "nahoře") + &deep))), Ok(d) if d.pieces.len() == 1));
    // Spans and depths from another world.
    let odd = r#"<w:tbl><w:tr><w:trPr><w:gridBefore w:val="4000000000"/></w:trPr><w:tc><w:tcPr><w:gridSpan w:val="4000000000"/></w:tcPr><w:p><w:pPr><w:numPr><w:ilvl w:val="900"/><w:numId w:val="1"/></w:numPr><w:outlineLvl w:val="200"/></w:pPr><w:r><w:t>x</w:t></w:r></w:p></w:tc><w:tc/></w:tr></w:tbl>"#;
    let _ = open(docx(&(odd.to_string() + &p("", None, "a"))));
}

// ---- Excel ---------------------------------------------------------------------------------------

/// A book as Excel writes it: sheets by name, state and content after `<worksheet>`.
fn xlsx(before: &str, sheets: &[(&str, &str, String)], strings: &str) -> Vec<u8> {
    let list: String = sheets.iter().enumerate().map(|(i, s)| format!(r#"<sheet name="{}" sheetId="{}"{} r:id="rId{}"/>"#, s.0, i + 5, s.1, i + 1)).collect();
    let book = format!(r#"{HEAD}<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="{RELS}"><fileVersion appName="xl"/>{before}<bookViews><workbookView/></bookViews><sheets>{list}</sheets><definedNames><definedName name="x">List1!$A$1</definedName></definedNames></workbook>"#);
    // Files of the sheets in another order than the sheets.
    let file = |i: usize| format!("worksheets/sheet{}.xml", sheets.len() - i);
    let names: Vec<(String, String)> = (0..sheets.len()).map(|i| (format!("rId{}", i + 1), file(i))).collect();
    let mut links: Vec<(&str, &str, &str)> = names.iter().map(|n| (n.0.as_str(), "worksheet", n.1.as_str())).collect();
    links.extend([("rId90", "styles", "styles.xml"), ("rId91", "sharedStrings", "sharedStrings.xml")]);
    let styles = r##"<styleSheet xmlns="x"><numFmts count="2"><numFmt numFmtId="164" formatCode="#,##0.00\ &quot;Kč&quot;"/><numFmt numFmtId="165" formatCode="[$-405]d\.\ mmmm\ yyyy;@"/></numFmts><fonts/><cellStyleXfs count="1"><xf numFmtId="9"/></cellStyleXfs><cellXfs count="6"><xf numFmtId="0"/><xf numFmtId="14" applyNumberFormat="1"/><xf numFmtId="164"/><xf numFmtId="165"/><xf numFmtId="10"/><xf numFmtId="20"/></cellXfs></styleSheet>"##;
    let content: Vec<(String, String)> = sheets.iter().enumerate().map(|(i, s)| (format!("xl/{}", file(i)), format!(r#"{HEAD}<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="{RELS}">{}</worksheet>"#, s.2))).collect();
    let (main, own) = (rels(&[("rId1", "officeDocument", "/xl/workbook.xml")]), rels(&links));
    let mut m: Vec<(&str, &str)> = vec![("[Content_Types].xml", "<Types/>"), ("_rels/.rels", &main), ("xl/workbook.xml", &book), ("xl/_rels/workbook.xml.rels", &own), ("xl/styles.xml", styles), ("xl/sharedStrings.xml", strings)];
    m.extend(content.iter().map(|c| (c.0.as_str(), c.1.as_str())));
    package(&m)
}

const STRINGS: &str = r#"<sst count="5" uniqueCount="5"><si><t>Datum</t></si><si><r><rPr><b/></rPr><t xml:space="preserve">Část</t></r><r><t>ka &amp; daň</t></r><rPh sb="0" eb="1"><t>カ</t></rPh></si><si><t/></si><si><t xml:space="preserve">dva_x000D_
řádky </t></si><si><t>nikde</t></si></sst>"#;

#[test]
fn excel_cells_stand_where_they_are() {
    let first = r#"<dimension ref="A1:H9"/><sheetFormatPr defaultRowHeight="15"/><cols><col min="2" max="2" width="20.7109375" customWidth="1"/><col min="3" max="3" width="9" hidden="1"/></cols><sheetData>
<row r="1" spans="1:4"><c r="A1" t="s"><v>0</v></c><c r="B1" s="2" t="s"><v>1</v></c><c r="C1" t="s"><v>4</v></c><c r="D1" t="s"><v>2</v></c></row>
<row r="2"><c r="A2" s="1"><v>46023</v></c><c r="B2" s="2"><v>1234.5</v></c><c r="C2"><v>9</v></c><c r="D2" s="4"><v>0.21</v></c></row>
<row r="4" hidden="1"><c r="A4"><v>7</v></c></row>
<row r="5"><c r="A5" s="3"><v>46380.75</v></c><c r="B5"><f>A1*2</f><v>0.30000000000000004</v></c><c r="D5" t="str"><f>"a"</f><v>výsledek</v></c><c r="E5" t="b"><v>1</v></c><c r="F5" t="e"><v>#N/A</v></c><c r="H5" t="inlineStr"><is><t>přímo</t></is></c></row>
<row r="6"><c r="A6" s="1"/><c r="B6" s="2"/></row>
<row><c t="s"><v>3</v></c><c s="5"><v>0.5</v></c></row>
<row r="4000"><c r="D4000"><f>SUM(D1:D9)</f><v></v></c></row>
</sheetData><mergeCells count="1"><mergeCell ref="B1:D1"/></mergeCells>"#;
    let b = xlsx("<workbookPr/>", &[("Přehled &amp; ceny", "", first.into()), ("Skrytý", r#" state="hidden""#, first.into()), ("Velmi", r#" state="veryHidden""#, first.into()), ("Prázdný", "", "<sheetData/>".into())], STRINGS);
    let d = open(b).unwrap();
    let want = [
        "## Přehled & ceny",
        "H0||A|B|D|E|F|G|H",
        "0|1»|Datum|Částka & daň+1|||||",
        "0|2»|1.1.2026»|1\u{a0}234,50 Kč»|21,00%»||||",
        "0|3»|||||||",
        "0|5»|24. prosinec 2026»|0,3»|výsledek|PRAVDA|#N/A||přímo",
        "0|6»|||||||",
        "0|7»|dva řádky|12:00»|||||",
        "0|4000»|||=SUM(D1:D9)+1||||",
        "## Prázdný",
        "! List je prázdný.",
    ];
    assert_eq!(lines(&d), want);
    let w = &d.tables[0];
    assert!(!w.fit && w.widths.len() == 8 && w.widths[2] > 140.0 && w.widths[1] > 100.0 && (60.0..70.0).contains(&w.widths[6]), "{:?}", w.widths);
    // The other system of dates.
    let one = r#"<sheetData><row r="1"><c r="A1" s="1"><v>44561</v></c></row></sheetData>"#;
    assert_eq!(read_lines(xlsx(r#"<workbookPr date1904="1"/>"#, &[("a", "", one.into())], ""))[2], "0|1»|1.1.2026»");
}

#[test]
fn excel_numbers_look_as_their_format_says() {
    let n = |v: f64, code: &str| sheet::shown(v, code, false).replace('\u{a0}', " ");
    let table: &[(f64, &str, &str)] = &[
        (0.1 + 0.2, "General", "0,3"),
        (-1234567.0, "General", "-1234567"),
        (420777123456.0, "", "420777123456"),
        (1e300, "", "1E+300"),
        (1.5e-12, "", "1,5E-12"),
        (-0.0, "", "0"),
        (2.5, "0", "3"),
        (1.005, "0.00", "1,01"),
        (0.5, "#,##0.00", "0,50"),
        (0.0, "#", "0"),
        (1234567.891, "#,##0.0", "1 234 567,9"),
        (1234567.891, "#,##0,", "1 235"),
        (-1234.5, "#,##0.00\\ \"Kč\"", "-1 234,50 Kč"),
        (-1234.5, "#,##0\\ \"Kč\";[Red]\\-#,##0\\ \"Kč\"", "-1 235 Kč"),
        (-7.0, "0;(0)", "(7)"),
        (-0.001, "0.00", "0,00"),
        (12.5, "_-* #,##0.00\\ [$€-407]_-;\\-* #,##0.00\\ [$€-407]_-", "12,50 €"),
        (0.1234, "0.0%", "12,3%"),
        (1.5, "0.0##", "1,5"),
        (12345.678, "0.00E+00", "1,23E+04"),
        (777123456.0, "000\\ 000\\ 000", "777 123 456"),
        (11000.0, "000\\ 00", "110 00"),
        (7.0, "0000", "0007"),
        (3.25, "# ?/?", "3,25"),
        (3.0, "General\" ks\"", "3 ks"),
        (5.0, ";;;", ""),
        (0.0, "0;-0;;@", ""),
        (1.0, "d.m.yyyy", "1.1.1900"),
        (59.0, "d.m.yyyy", "28.2.1900"),
        (60.0, "d.m.yyyy", "29.2.1900"),
        (61.0, "d.m.yyyy", "1.3.1900"),
        (46380.0, "yyyy\\-mm\\-dd", "2026-12-24"),
        (46380.604166667, "yyyy-mm-dd h:mm:ss", "2026-12-24 14:30:00"),
        (46380.0, "[$-F800]dddd\\,\\ d\\.\\ mmmm\\ yyyy", "čtvrtek, 24. prosinec 2026"),
        (46023.0, "ddd mmm/yy", "čt led/26"),
        (0.75, "h:mm AM/PM", "6:00 PM"),
        (0.0, "hh:mm", "00:00"),
        (1.5, "[h]:mm:ss", "36:00:00"),
        (0.0007, "mm:ss.0", "01:00,5"),
        (-5.0, "d.m.yyyy", "-5"),
        (1e9, "d.m.yyyy", "1000000000"),
    ];
    for (v, code, want) in table {
        assert_eq!(n(*v, code), *want, "{v} as {code}");
    }
    // Any code gives something, or at least ends.
    for code in ["\"", "\\", "[", "[$", "_", "*", "0.0.0", ",", ".", "%", "E+", "0E+", "@", "/", "AM/PM", "mmmmmm", "[mmm]", "\"a\"0\"b\"0.0\"c\"", "#,#", "0,0,0,,", "ž0ž", "?"] {
        for v in [0.0, -1.5, 1e15, 46380.5, f64::MAX, f64::MIN_POSITIVE] {
            n(v, code);
        }
    }
    assert_eq!([0, 25, 26, 701, 702, 16383].map(sheet::letters), ["A", "Z", "AA", "ZZ", "AAA", "XFD"]);
}

#[test]
fn a_large_book_ends_at_its_limits() {
    let sheet = |rows: usize, cols: usize| format!("<sheetData>{}</sheetData>", (1..=rows).map(|r| format!("<row r=\"{r}\">{}</row>", (1..=cols).map(|c| format!("<c><v>{}</v></c>", r * c)).collect::<String>())).collect::<String>());
    let last = |rows, cols| {
        let v = read_lines(xlsx("", &[("a", "", sheet(rows, cols))], ""));
        (v.len(), v.last().unwrap().clone())
    };
    assert_eq!(last(200, 30), (202, format!("0|200»|{}", (1..=30).map(|c| format!("{}»", c * 200)).collect::<Vec<_>>().join("|"))));
    assert_eq!(last(201, 3), (203, "! List pokračuje, zobrazeno je prvních 200 řádků.".into()));
    assert_eq!(last(5, 31), (8, "! List pokračuje, zobrazeno je prvních 30 sloupců.".into()));
    assert_eq!(last(500, 40).1, "! List pokračuje, zobrazeno je prvních 200 řádků a 30 sloupců.");
    let many: Vec<_> = (0..12).map(|_| ("list", "", sheet(1, 1))).collect();
    let v = read_lines(xlsx("", &many, ""));
    assert_eq!((v.iter().filter(|l| *l == "## list").count(), v.last().unwrap().as_str()), (10, format!("! {MORE}").as_str()));
    // A long text goes over empty cells and stays one line; a long number gets its room.
    let long = format!("<sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>{}</t></is></c><c r=\"F1\"><v>123456789012345</v></c></row></sheetData>", "slovo ".repeat(100));
    let d = open(xlsx("", &[("a", "", long)], "")).unwrap();
    let Piece::Row(r) = &d.pieces[2] else { panic!() };
    assert!(r.cells[1].over == 4 && r.cells[1].text.len() < 310 && d.tables[0].widths[6] > 110.0);
}

#[test]
fn damaged_books_do_no_harm() {
    let s = r#"<cols><col min="1" max="99999999999"/><col min="0" max="0" width="-5"/></cols><sheetData><row r="1"><c r="A1" t="s"><v>1</v></c><c r="ZZZZZZZZZ1"><v>1</v></c><c r="1"><v>x</v></c></row></sheetData><mergeCells><mergeCell ref="A1:XFD1048576"/><mergeCell ref="B2:A1"/></mergeCells>"#;
    let b = xlsx("", &[("a", "", s.into())], STRINGS);
    let _ = open(b.clone()).unwrap();
    survives(&b);
}

// ---- all kinds -----------------------------------------------------------------------------------

#[test]
fn a_package_that_cannot_be_read_says_why() {
    let why = |b: Vec<u8>| {
        let f = std::env::temp_dir().join(format!("fm-doc-{}-{}.docx", std::process::id(), b.len()));
        std::fs::write(&f, &b).unwrap();
        let mut p = crate::preview::Preview::new(Default::default(), false, 2560);
        p.show(&f, &crate::fsys::Entry { size: b.len() as u64, ..crate::app::tests::test_entry("a.docx") });
        std::fs::remove_file(&f).unwrap();
        (p.state().to_string(), p.status())
    };
    let good = docx(&p("", None, "text"));
    // The handler has nothing to say here: there is no window.
    assert_eq!(why(good.clone()), ("text".into(), SIMPLE.into()));
    assert_eq!(why([&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1][..], &[0; 600]].concat()).0, LOCKED);
    assert_eq!(why(good[..good.len() / 2].to_vec()).0, DAMAGED);
    assert_eq!(why(b"neco uplne jineho".to_vec()).0, DAMAGED);
    assert_eq!(why(package(&[("a.txt", "a")])).0, DAMAGED);
    assert_eq!(why(docx("")).0, NO_TEXT);
    // Nobody waits, or the time was up before there was anything.
    let slow = docx(&("<w:p/>".repeat(100) + &p("", None, "text")));
    assert!(matches!(document(Cursor::new(slow.clone()), &Stop::new(&|| false, LONG)), Err(Fail::Late)));
    assert!(matches!(document(Cursor::new(slow), &Stop::new(&|| true, Duration::ZERO)), Err(Fail::Late)));
}

/// Cut anywhere or with a byte changed anywhere, inside the packed parts and outside: an answer.
fn survives(b: &[u8]) {
    let step = (b.len() / 150).max(1);
    for i in (0..b.len()).step_by(step) {
        let _ = open(b[..i].to_vec());
        for v in [0, 0xff, b[i] ^ 0x20] {
            let mut b = b.to_vec();
            b[i] = v;
            let _ = open(b);
        }
    }
}

#[test]
fn damaged_word_documents_do_no_harm() {
    let body = [p("Nadpis1", None, "Nadpis"), p("", Some((1, 1)), "bod"), "<w:tbl><w:tblGrid><w:gridCol w:w=\"5\"/></w:tblGrid><w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p></w:tc><w:tc/></w:tr></w:tbl>".into()].concat();
    survives(&docx(&body));
    // The text itself cut off anywhere.
    for i in (0..body.len()).filter(|&i| body.is_char_boundary(i)) {
        let _ = open(docx(&body[..i]));
    }
}
