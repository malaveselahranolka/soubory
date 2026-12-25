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
    let d = document(Cursor::new(b), &Stop::new(&|| true, LONG));
    // Whatever is made of it gets to the window as it is.
    if let Ok(d) = &d {
        assert!(wire::decode(&wire::encode(d)).as_ref() == Some(d));
    }
    d
}

/// A document in a form that is easy to compare: a line for each piece.
pub fn lines(d: &Doc) -> Vec<String> {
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

/// All letters a preview would hold, and the longest paragraph of a table.
fn letters(d: &Doc) -> (usize, usize) {
    let all = |p: &Piece| match p {
        Piece::Text(p) => vec![p.text.len() + p.mark.len()],
        Piece::Row(r) => r.cells.iter().map(|c| c.text.len()).collect(),
        _ => Vec::new(),
    };
    let long = |p: &Piece| if let Piece::Row(_) = p { all(p).into_iter().max().unwrap_or(0) } else { 0 };
    (d.pieces.iter().flat_map(all).sum(), d.pieces.iter().map(long).max().unwrap_or(0))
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
fn what_a_recorded_change_took_away_is_not_there() {
    let gone = |mark: &str, l: u8, text: &str| format!(r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="{l}"/><w:numId w:val="1"/></w:numPr><w:rPr>{mark}</w:rPr></w:pPr><w:del w:id="2"><w:r><w:delText>{text}</w:delText></w:r></w:del></w:p>"#);
    let i = |t: &str| p("", Some((1, 0)), t);
    let body = [i("a"), gone(r#"<w:del w:id="1" w:author="x"/>"#, 0, "b"), i("c"), gone(r#"<w:rPr/><w:moveFrom w:id="1"/>"#, 0, "d"), i("e"), gone("<w:b/>", 0, "jen text")];
    assert_eq!(read_lines(docx(&body.concat())), [">1. a", ">2. c", ">3. e", ">4. "]);
    let tr = |props: &str, cells: &[&str]| format!("<w:tr><w:trPr>{props}</w:trPr>{}</w:tr>", cells.iter().map(|c| format!("<w:tc><w:tcPr/>{}</w:tc>", if c.is_empty() { "<w:p/>".into() } else { i(c) })).collect::<String>());
    let rows = [tr("", &["a", "b"]), tr(r#"<w:del w:id="5" w:author="x"/>"#, &["pryč", "taky"]), tr(r#"<w:ins w:id="6"/>"#, &["c", "d"])];
    assert_eq!(read_lines(docx(&format!("<w:tbl>{}</w:tbl>", rows.concat()))), ["0|1. a|2. b", "0|3. c|4. d"]);
    let cells = |gone: &str| format!("<w:tr><w:tc><w:tcPr/>{}</w:tc><w:tc><w:tcPr>{gone}</w:tcPr>{}</w:tc><w:tc><w:tcPr/>{}</w:tc></w:tr>", p("", None, "x"), p("", None, "y"), p("", None, "z"));
    assert_eq!(read_lines(docx(&format!("<w:tbl>{}{}</w:tbl>", cells(""), cells(r#"<w:cellDel w:id="7"/>"#)))), ["0|x|y|z", "0|x|z|"]);
}

#[test]
fn hidden_by_a_style_is_hidden_too() {
    let r = |props: &str, text: &str| format!(r#"<w:r><w:rPr>{props}</w:rPr><w:t xml:space="preserve">{text}</w:t></w:r>"#);
    let body = [
        format!("<w:p>{}{}{}{}</w:p>", r("", "vidět "), r(r#"<w:rStyle w:val="Skryt"/>"#, "TAJNÉ"), r(r#"<w:rStyle w:val="Skryt2"/>"#, "TAKY"), r(r#"<w:rStyle w:val="Skryt"/><w:vanish w:val="0"/>"#, "přece")),
        p("SkrytOdst", Some((1, 0)), "skrytý odstavec"),
        p("", Some((1, 0)), "první"),
        format!(r#"<w:p><w:pPr><w:pStyle w:val="SkrytOdst"/></w:pPr>{}</w:p>"#, r(r#"<w:vanish w:val="false"/>"#, "odkrytý")),
    ];
    let own = r#"<w:style w:type="character" w:styleId="Skryt"><w:name w:val="Skryté"/><w:rPr><w:vanish/></w:rPr></w:style><w:style w:type="character" w:styleId="Skryt2"><w:basedOn w:val="Skryt"/></w:style><w:style w:type="paragraph" w:styleId="SkrytOdst"><w:rPr><w:vanish/></w:rPr></w:style></w:styles>"#;
    let text = format!("{HEAD}<w:document><w:body>{}</w:body></w:document>", body.concat());
    let styles = STYLES.replace("</w:styles>", own);
    let b = package(&[("_rels/.rels", &rels(&[("rId1", "officeDocument", "word/document.xml")])), ("word/document.xml", &text), ("word/_rels/document.xml.rels", &rels(&[("rId1", "styles", "styles.xml"), ("rId2", "numbering", "numbering.xml")])), ("word/styles.xml", &styles), ("word/numbering.xml", &lists())]);
    assert_eq!(read_lines(b), ["vidět přece", ">1. první", "odkrytý"]);
    let auto = r#"<style:style style:name="PH" style:family="paragraph"><style:text-properties text:display="none"/></style:style><text:list-style style:name="L"><text:list-level-style-number text:level="1" style:num-suffix="." style:num-format="1"/></text:list-style>"#;
    let items = r#"<text:list-item><text:p>a</text:p></text:list-item><text:list-item><text:p text:style-name="PH">skrytý</text:p></text:list-item><text:list-item><text:p>b</text:p></text:list-item>"#;
    assert_eq!(read_lines(odf(auto, &format!(r#"<office:text><text:list text:style-name="L">{items}</text:list></office:text>"#))), [">1. a", ">2. b"]);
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
    // Tables in tables without an end: nothing overflows, and no text is lost.
    let deep = "<w:tbl><w:tr><w:tc>".repeat(20_000) + &p("", None, "dno");
    assert!(matches!(open(docx(&(p("", None, "nahoře") + &deep))), Ok(d) if lines(&d) == ["nahoře", "dno"]));
    let deep = "<w:p><w:r><w:txbxContent>".repeat(20_000) + "<w:p><w:r><w:t>dno</w:t></w:r></w:p>";
    assert!(matches!(open(docx(&(p("", None, "nahoře") + &deep))), Ok(d) if lines(&d) == ["nahoře", "dno"]));
    let deep = "<mc:Fallback>".repeat(500_000);
    assert!(matches!(open(docx(&(p("", None, "nahoře") + &deep))), Ok(d) if lines(&d) == ["nahoře"]));
    // Spans and depths from another world.
    let odd = r#"<w:tbl><w:tr><w:trPr><w:gridBefore w:val="4000000000"/></w:trPr><w:tc><w:tcPr><w:gridSpan w:val="4000000000"/></w:tcPr><w:p><w:pPr><w:numPr><w:ilvl w:val="900"/><w:numId w:val="1"/></w:numPr><w:outlineLvl w:val="200"/></w:pPr><w:r><w:t>x</w:t></w:r></w:p></w:tc><w:tc/></w:tr></w:tbl>"#;
    let _ = open(docx(&(odd.to_string() + &p("", None, "a"))));
}

/// A cell is laid out whole, so a long one goes on in further rows of its table.
#[test]
fn a_long_cell_loses_nothing() {
    let paragraph = |k: usize| format!("{k:03} {}", "slovo ".repeat(160).trim_end());
    let all: Vec<String> = (0..100).map(paragraph).collect();
    let cell = |inner: &str| format!("<w:tc><w:tcPr/>{inner}</w:tc>");
    let long: String = all.iter().map(|t| p("", None, t)).collect();
    let one = "souvislý".repeat(3000);
    let body = format!(r#"<w:tbl><w:tr>{}{}{}</w:tr><w:tr>{}{}{}</w:tr></w:tbl>"#, cell(&long), cell(&p("", None, "vedle")), cell(&p("", None, &one)), cell(&p("", None, "a")), cell(&p("", None, "b")), cell(&p("", None, "c")));
    let d = open(docx(&body)).unwrap();
    assert!(letters(&d).1 <= 4000, "{:?}", letters(&d));
    let rows: Vec<&Row> = d.pieces.iter().map(|p| if let Piece::Row(r) = p { r } else { panic!("{p:?}") }).collect();
    let column = |k: usize| rows[..rows.len() - 1].iter().map(|r| r.cells[k].text.as_str()).collect::<Vec<_>>();
    assert_eq!(column(0).join(" ").split_whitespace().collect::<Vec<_>>(), all.join(" ").split_whitespace().collect::<Vec<_>>());
    assert_eq!((column(1).concat(), column(2).concat()), ("vedle".to_string(), one));
    assert_eq!(rows.last().unwrap().cells.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
    assert!(rows.iter().all(|r| r.table == 0 && r.cells.len() == 3));
    // One stretch of letters larger than all that is shown.
    let d = open(docx(&p("", None, &"a".repeat(3 * TEXT)))).unwrap();
    assert!((TEXT..TEXT + 100).contains(&letters(&d).0) && lines(&d).last().unwrap() == &format!("! {MORE}"));
    // The name of a sheet comes from the file too.
    let d = open(odf("", &format!("<office:spreadsheet><table:table table:name=\"{}\"/></office:spreadsheet>", "dlouhý název\n".repeat(50_000)))).unwrap();
    assert!(letters(&d).0 < 1000 && lines(&d)[0].starts_with("## dlouhý název dlouhý") && lines(&d)[0].ends_with('…'), "{:?}", letters(&d));
}

// ---- Excel ---------------------------------------------------------------------------------------

/// A book as Excel writes it: sheets by name, state and content after `<worksheet>`. The formats of
/// its tables and conditions (`<dxfs>`) have numbers of their own, which are not those of the cells.
fn xlsx(before: &str, sheets: &[(&str, &str, String)], strings: &str) -> Vec<u8> {
    let list: String = sheets.iter().enumerate().map(|(i, s)| format!(r#"<sheet name="{}" sheetId="{}"{} r:id="rId{}"/>"#, s.0, i + 5, s.1, i + 1)).collect();
    let book = format!(r#"{HEAD}<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="{RELS}"><fileVersion appName="xl"/>{before}<bookViews><workbookView/></bookViews><sheets>{list}</sheets><definedNames><definedName name="x">List1!$A$1</definedName></definedNames></workbook>"#);
    // Files of the sheets in another order than the sheets.
    let file = |i: usize| format!("worksheets/sheet{}.xml", sheets.len() - i);
    let names: Vec<(String, String)> = (0..sheets.len()).map(|i| (format!("rId{}", i + 1), file(i))).collect();
    let mut links: Vec<(&str, &str, &str)> = names.iter().map(|n| (n.0.as_str(), "worksheet", n.1.as_str())).collect();
    links.extend([("rId90", "styles", "styles.xml"), ("rId91", "sharedStrings", "sharedStrings.xml")]);
    let styles = r##"<styleSheet xmlns="x"><numFmts count="2"><numFmt numFmtId="164" formatCode="#,##0.00\ &quot;Kč&quot;"/><numFmt numFmtId="165" formatCode="[$-405]d\.\ mmmm\ yyyy;@"/></numFmts><fonts/><cellStyleXfs count="1"><xf numFmtId="9"/></cellStyleXfs><cellXfs count="6"><xf numFmtId="0"/><xf numFmtId="14" applyNumberFormat="1"/><xf numFmtId="164"/><xf numFmtId="165"/><xf numFmtId="10"/><xf numFmtId="20"/></cellXfs><dxfs count="2"><dxf><numFmt numFmtId="14" formatCode="0.00%"/></dxf><dxf><numFmt numFmtId="20" formatCode="d.m.yyyy"/></dxf></dxfs></styleSheet>"##;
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
fn a_formula_whose_result_is_empty_shows_nothing() {
    let s = r#"<sheetData><row r="1"><c r="A1" t="str"><f>IF(B1=0,"",B1)</f><v></v></c><c r="B1"><f>SUM(C1)</f><v></v></c><c r="C1" t="str"><f>""</f></c><c r="D1"><v>1</v></c></row></sheetData>"#;
    assert_eq!(read_lines(xlsx("", &[("a", "", s.into())], "")), ["## a", "H0||A|B|C|D", "0|1»||=SUM(C1)+1||1»"]);
}

#[test]
fn a_sheet_without_a_table_says_why() {
    let why = |s: &str| read_lines(xlsx("", &[("a", "", s.into())], STRINGS))[1..].to_vec();
    assert_eq!(why("<sheetData/>"), ["! List je prázdný."]);
    assert_eq!(why("<sheetData/><drawing r:id=\"rId1\"/>"), ["! V listu je jen graf nebo obrázek."]);
    assert_eq!(why(r#"<sheetData><row r="1"><c r="AF1"><v>1</v></c></row></sheetData>"#), ["! V prvních 30 sloupcích není nic vidět, list pokračuje."]);
    assert_eq!(why(r#"<sheetData><row r="1" hidden="1"><c r="A1"><v>1</v></c></row></sheetData>"#), ["! Obsah listu je skrytý."]);
    assert_eq!(why(r#"<sheetData><row r="1" hidden="1"/></sheetData>"#), ["! List je prázdný."]);
    assert_eq!(why(r#"<cols><col min="1" max="2" hidden="1"/></cols><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData>"#), ["! Obsah listu je skrytý."]);
    let why = |s: &str| read_lines(odf("", &format!("<office:spreadsheet><table:table table:name=\"a\">{s}</table:table></office:spreadsheet>")))[1..].to_vec();
    let cell = "<table:table-cell><text:p>x</text:p></table:table-cell>";
    assert_eq!(why("<table:table-row/>"), ["! List je prázdný."]);
    assert_eq!(why("<table:shapes><draw:frame/></table:shapes><table:table-row/>"), ["! V listu je jen graf nebo obrázek."]);
    assert_eq!(why(&format!("<table:table-row table:visibility=\"collapse\">{cell}</table:table-row>")), ["! Obsah listu je skrytý."]);
    assert_eq!(why(&format!("<table:table-column table:visibility=\"collapse\"/><table:table-row>{cell}</table:table-row>")), ["! Obsah listu je skrytý."]);
    assert_eq!(why(&format!("<table:table-row><table:table-cell table:number-columns-repeated=\"40\"/>{cell}</table:table-row>")), ["! V prvních 30 sloupcích není nic vidět, list pokračuje."]);
}

/// A text that could not be found shows that there is one.
#[test]
fn strings_that_are_out_of_reach_leave_a_sign() {
    let s = r#"<sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c><c r="C1"><v>7</v></c><c r="D1" t="s"><v>2</v></c></row></sheetData>"#;
    // The part ends within the second string.
    let long = format!("<sst><si><t>první</t></si><si><t>{}</t></si><si><t>třetí</t></si></sst>", "a ".repeat(sheet::STRINGS / 2));
    let v = read_lines(xlsx("", &[("a", "", s.into())], &long));
    assert!(v[2].starts_with("0|1»|první|a a ") && v[2].ends_with("|7»|…"), "{}", v[2]);
    assert_eq!(v[3], format!("! {MORE}"));
    // Not there at all, or damaged.
    let b = xlsx("", &[("a", "", s.into())], STRINGS);
    let mut gone = b.clone();
    for at in b.windows(20).enumerate().filter(|w| w.1 == b"xl/sharedStrings.xml").map(|w| w.0).collect::<Vec<_>>() {
        gone[at] = b'y';
    }
    assert_eq!(read_lines(gone)[2], "0|1»|…|…|7»|…");
    let at = b.windows(20).position(|w| w == b"xl/sharedStrings.xml").unwrap();
    let mut bad = b;
    bad[at + 20..at + 40].fill(0xFF);
    assert_eq!(read_lines(bad)[2], "0|1»|…|…|7»|…");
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
        // Bookkeeping: zero is a dash.
        (0.0, "_-* #,##0.00\\ \"Kč\"_-;\\-* #,##0.00\\ \"Kč\"_-;_-* \"-\"??\\ \"Kč\"_-;_-@_-", "- Kč"),
        (0.0, "_-* #,##0.00_-;\\-* #,##0.00_-;_-* \"-\"??_-;_-@_-", "-"),
        (0.0, "0;-0;\"nic\"#", "nic"),
        (0.0, "?", "0"),
        // Fifteen digits of a number are known, the rest is noise.
        (1234567.8, "#,##0.##########", "1 234 567,8"),
        (5.0, "0.000000000000000000", "5,000000000000000000"),
        (0.1 + 0.2, "0.####################", "0,3"),
        (-9.5, "0.00000000000000", "-9,50000000000000"),
        (2f64.powi(60), "0.0", "1152921504606846976,0"),
        (1.005, "0.00", "1,01"),
        // Sections with conditions of their own.
        (500.0, "[>=1000000]0.0,,\"M\";[>=1000]0.0,\"k\";0", "500"),
        (5000.0, "[>=1000000]0.0,,\"M\";[>=1000]0.0,\"k\";0", "5,0k"),
        (5e6, "[>=1000000]0.0,,\"M\";[>=1000]0.0,\"k\";0", "5,0M"),
        (-5.0, "[>=1000000]0.0,,\"M\";[>=1000]0.0,\"k\";0", "-5"),
        (1.0, "[=1]0\" den\";[<5]0\" dny\";0\" dnů\"", "1 den"),
        (3.0, "[=1]0\" den\";[<5]0\" dny\";0\" dnů\"", "3 dny"),
        (7.0, "[=1]0\" den\";[<5]0\" dny\";0\" dnů\"", "7 dnů"),
        (0.25, "[<1]0.00;0", "0,25"),
        (12.0, "[<1]0.00;0", "12"),
        (-3.0, "[Red][<0]0\" dluh\";[Blue]0", "3 dluh"),
        (50.0, "[>100]\"velké\";[<=10]\"malé\"", "50"),
        (420777123456.0, "[<=9999999]###\\ ##\\ ##;##\\ ##\\ ##\\ ##", "420777 12 34 56"),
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
    for code in ["\"", "\\", "[", "[$", "_", "*", "0.0.0", ",", ".", "%", "E+", "0E+", "@", "/", "AM/PM", "mmmmmm", "[mmm]", "\"a\"0\"b\"0.0\"c\"", "[>", "[>=]0", "[<>x]0;0", "[=0]", "#,#", "0,0,0,,", "ž0ž", "?"] {
        for v in [0.0, -1.5, 1e15, 46380.5, f64::MAX, f64::MIN_POSITIVE] {
            n(v, code);
        }
    }
    // More places than a number can have.
    for code in [format!("0.{}E+0", "0".repeat(70_000)), format!("0.{}", "0".repeat(70_000)), "0".repeat(70_000)] {
        assert!(n(1.0, &code).len() < 100_000, "{}", &code[..9]);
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

/// What is written once and named by thousands is there once, and no longer than Office has it.
#[test]
fn long_formats_and_marks_are_not_copied() {
    let long = "x".repeat(1 << 20);
    let styles = format!(r#"<styleSheet><numFmts><numFmt numFmtId="164" formatCode="0\{long}"/></numFmts><cellXfs>{}</cellXfs></styleSheet>"#, r#"<xf numFmtId="164"/>"#.repeat(1000));
    let f = sheet::formats(&styles, &Stop::new(&|| true, LONG));
    assert_eq!((f.styles.len(), f.code(999).len()), (1000, 255));
    // In a list of Word each item has the mark, in the numbering each list its levels.
    let level = format!(r#"<w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="{long}%1"/></w:lvl>"#);
    let nums: String = (1..=5000).map(|n| format!(r#"<w:num w:numId="{n}"><w:abstractNumId w:val="0"/><w:lvlOverride w:ilvl="0"><w:startOverride w:val="{n}"/></w:lvlOverride></w:num>"#)).collect();
    let numbering = format!("<w:numbering><w:abstractNum w:abstractNumId=\"0\">{level}</w:abstractNum>{nums}</w:numbering>");
    let text = format!("<w:document><w:body>{}</w:body></w:document>", (1..=1000).map(|n| format!(r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="{n}"/></w:numPr></w:pPr><w:r><w:t>a</w:t></w:r></w:p>"#)).collect::<String>());
    let b = package(&[("_rels/.rels", &rels(&[("rId1", "officeDocument", "word/document.xml")])), ("word/document.xml", &text), ("word/_rels/document.xml.rels", &rels(&[("rId2", "numbering", "numbering.xml")])), ("word/numbering.xml", &numbering)]);
    let d = open(b).unwrap();
    assert!(d.pieces.len() >= 1000 && letters(&d).0 < TEXT, "{:?}", letters(&d));
    // The same in the forms of OpenDocument and PowerPoint.
    let auto = format!(r#"<text:list-style style:name="L"><text:list-level-style-number text:level="1" style:num-prefix="{long}" style:num-suffix="." style:num-format="1"/></text:list-style><text:list-style style:name="B"><text:list-level-style-bullet text:level="1" text:bullet-char="{long}"/></text:list-style>"#);
    let list = |style: &str| format!(r#"<text:list text:style-name="{style}">{}</text:list>"#, "<text:list-item><text:p>a</text:p></text:list-item>".repeat(500));
    let d = open(odf(&auto, &format!("<office:text>{}{}</office:text>", list("L"), list("B")))).unwrap();
    assert!(d.pieces.len() >= 1000 && letters(&d).0 < TEXT, "{:?}", letters(&d));
    let d = open(pptx(&[("", shape("", &format!(r#"<a:p><a:pPr><a:buChar char="{long}"/></a:pPr><a:r><a:t>a</a:t></a:r></a:p>"#)))])).unwrap();
    assert!(letters(&d).0 < 2000);
}

#[test]
fn damaged_books_do_no_harm() {
    let s = r#"<cols><col min="1" max="99999999999"/><col min="0" max="0" width="-5"/></cols><sheetData><row r="1"><c r="A1" t="s"><v>1</v></c><c r="ZZZZZZZZZ1"><v>1</v></c><c r="1"><v>x</v></c></row></sheetData><mergeCells><mergeCell ref="A1:XFD1048576"/><mergeCell ref="B2:A1"/></mergeCells>"#;
    let b = xlsx("", &[("a", "", s.into())], STRINGS);
    let _ = open(b.clone()).unwrap();
    survives(&b);
}

// ---- PowerPoint ----------------------------------------------------------------------------------

/// A presentation whose slides lie in files numbered from the last one.
fn pptx(slides: &[(&str, String)]) -> Vec<u8> {
    let n = slides.len();
    let list: String = (0..n).map(|i| format!(r#"<p:sldId id="{}" r:id="rId{}"/>"#, 256 + i, i + 2)).collect();
    let main = format!(r#"{HEAD}<p:presentation xmlns:a="a" xmlns:r="{RELS}" xmlns:p="p" saveSubsetFonts="1"><p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId1"/></p:sldMasterIdLst><p:sldIdLst>{list}</p:sldIdLst><p:sldSz cx="12192000" cy="6858000"/></p:presentation>"#);
    let names: Vec<(String, String)> = (0..n).map(|i| (format!("rId{}", i + 2), format!("slides/slide{}.xml", n - i))).collect();
    let mut links = vec![("rId1", "slideMaster", "slideMasters/slideMaster1.xml")];
    links.extend(names.iter().map(|n| (n.0.as_str(), "slide", n.1.as_str())));
    let content: Vec<(String, String)> = slides
        .iter()
        .zip(&names)
        .map(|((attrs, shapes), name)| (format!("ppt/{}", name.1), format!(r#"{HEAD}<p:sld xmlns:a="a" xmlns:r="{RELS}" xmlns:p="p"{attrs}><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>{shapes}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#)))
        .collect();
    let (top, own) = (rels(&[("rId1", "officeDocument", "ppt/presentation.xml")]), rels(&links));
    let mut m: Vec<(&str, &str)> = vec![("[Content_Types].xml", "<Types/>"), ("_rels/.rels", &top), ("ppt/presentation.xml", &main), ("ppt/_rels/presentation.xml.rels", &own)];
    m.extend(content.iter().map(|c| (c.0.as_str(), c.1.as_str())));
    package(&m)
}

fn shape(ph: &str, paragraphs: &str) -> String {
    format!(r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="Nadpis 1"/><p:cNvSpPr><a:spLocks noGrp="1"/></p:cNvSpPr><p:nvPr>{ph}</p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr><a:normAutofit/></a:bodyPr><a:lstStyle><a:lvl1pPr><a:buNone/></a:lvl1pPr></a:lstStyle>{paragraphs}</p:txBody></p:sp>"#)
}

#[test]
fn slides_in_the_order_of_the_presentation() {
    let a = |props: &str, text: &str| format!(r#"<a:p>{props}<a:r><a:rPr lang="cs-CZ" dirty="0"/><a:t>{text}</a:t></a:r><a:endParaRPr lang="cs-CZ"/></a:p>"#);
    let lvl = |n: u8| format!(r#"<a:pPr lvl="{n}"/>"#);
    let auto = |kind: &str, more: &str| format!(r#"<a:pPr marL="342900"{more}><a:buFont typeface="+mj-lt"/><a:buAutoNum type="{kind}"/></a:pPr>"#);
    let title = r#"<p:ph type="title"/>"#;
    let first = shape(r#"<p:ph type="subTitle" idx="1"/>"#, &a("", "Podtitul")) + &shape(r#"<p:ph type="ctrTitle"/>"#, &format!("{}{}", a("", "Výroční"), a("", "zpráva")));
    let points = shape(title, "<a:p><a:r><a:rPr b=\"1\"/><a:t>Plán</a:t></a:r></a:p>")
        + &shape(r#"<p:ph idx="1"/>"#, &[a("", "první"), a(&lvl(1), "pod ním"), a(&lvl(2), "hlouběji"), "<a:p><a:endParaRPr/></a:p>".into(), a("<a:pPr marL=\"0\" indent=\"0\"><a:buNone/></a:pPr>", "bez odrážky"), a("<a:pPr><a:buFont typeface=\"Wingdings\"/><a:buChar char=\"\u{fc}\"/></a:pPr>", "hotovo")].concat())
        + &shape(r#"<p:ph type="sldNum" sz="quarter" idx="12"/>"#, r#"<a:p><a:fld id="{1}" type="slidenum"><a:t>2</a:t></a:fld></a:p>"#)
        + &shape(r#"<p:ph type="ftr" idx="11"/>"#, &a("", "zápatí"));
    let numbers = shape("", &[a(&auto("arabicPeriod", ""), "jedna"), a(&auto("arabicPeriod", ""), "dvě"), a(&auto("alphaLcParenR", " lvl=\"1\""), "písmeno"), a(&auto("arabicPeriod", ""), "tři"), a("", "mezi"), a(&auto("romanLcParenBoth", ""), "znovu")].concat())
        + "<p:grpSp><p:nvGrpSpPr/><p:sp><p:nvSpPr><p:nvPr/></p:nvSpPr><p:txBody><a:p><a:r><a:rPr b=\"1\"/><a:t>ve </a:t></a:r><a:r><a:rPr i=\"1\" b=\"0\"><a:solidFill/></a:rPr><a:t>skupině</a:t></a:r><a:br/><a:r><a:t>pod</a:t></a:r></a:p></p:txBody></p:sp></p:grpSp>";
    let cell = |attrs: &str, text: &str| format!("<a:tc{attrs}><a:txBody><a:bodyPr/><a:lstStyle/>{}</a:txBody><a:tcPr/></a:tc>", if text.is_empty() { "<a:p><a:endParaRPr/></a:p>".into() } else { a("", text) });
    let table = format!(
        r#"<p:graphicFrame><p:nvGraphicFramePr><p:nvPr><p:ph idx="1"/></p:nvPr></p:nvGraphicFramePr><a:graphic><a:graphicData uri="table"><a:tbl><a:tblPr firstRow="1" bandRow="1"><a:tableStyleId>{{5C22544A}}</a:tableStyleId></a:tblPr><a:tblGrid><a:gridCol w="4064000"/><a:gridCol w="4064000"/></a:tblGrid><a:tr h="370840">{}{}</a:tr><a:tr h="370840">{}{}</a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame><p:pic><p:nvPicPr/></p:pic>"#,
        cell("", "Rok"), cell("", "Zisk"), cell(" gridSpan=\"2\"", "2026"), cell(" hMerge=\"1\"", "")
    );
    let b = pptx(&[("", first), ("", points), (r#" show="0""#, numbers), ("", table), ("", "<p:pic><p:nvPicPr><p:nvPr><p:ph type=\"pic\"/></p:nvPr></p:nvPicPr></p:pic>".into())]);
    let want = [
        "! Snímek 1", "## Výroční zpráva", "Podtitul",
        "---", "! Snímek 2", "## Plán", ">• první", ">>• pod ním", ">>>• hlouběji", "bez odrážky", ">✓ hotovo",
        "---", "! Snímek 3 (skrytý)", ">1. jedna", ">2. dvě", ">>a) písmeno", ">3. tři", "mezi", ">>(i) znovu", "*ve */skupině/⏎pod",
        "---", "! Snímek 4", "H0|Rok|Zisk", "0|2026+1|",
        "---", "! Snímek 5", "! Snímek bez textu",
    ];
    assert_eq!(read_lines(b.clone()), want);
    survives(&b);
    // A slide that is not there takes no other with it.
    let gone = pptx(&[("", shape(title, &a("", "jeden"))), ("", shape(title, &a("", "dva")))]);
    let at = gone.windows(21).position(|w| w == b"ppt/slides/slide2.xml").unwrap();
    let mut gone = gone;
    let list = gone.windows(21).rposition(|w| w == b"ppt/slides/slide2.xml").unwrap();
    (gone[at], gone[list]) = (b'x', b'x');
    assert_eq!(read_lines(gone), ["! Snímek 1", "! Snímek nelze přečíst.", "---", "! Snímek 2", "## dva"]);
}

// ---- OpenDocument --------------------------------------------------------------------------------

const SPACES: &str = r#"xmlns:office="o" xmlns:style="s" xmlns:text="t" xmlns:table="ta" xmlns:draw="d" xmlns:fo="f" xmlns:svg="svg" xmlns:presentation="p" office:version="1.3""#;

/// As LibreOffice writes it: `auto` are the styles of the text itself, `body` its content.
fn odf(auto: &str, body: &str) -> Vec<u8> {
    let content = format!(r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content {SPACES}><office:scripts/><office:font-face-decls><style:font-face style:name="Arial"/></office:font-face-decls><office:automatic-styles>{auto}</office:automatic-styles><office:body>{body}</office:body></office:document-content>"#);
    let level = |n: u8, format: &str, more: &str| format!(r#"<text:outline-level-style text:level="{n}" style:num-format="{format}"{more}><style:list-level-properties/></text:outline-level-style>"#);
    let styles = format!(r#"<office:document-styles {SPACES}><office:styles><style:default-style style:family="paragraph"/><style:style style:name="Standard" style:family="paragraph" style:class="text"/><style:style style:name="Heading_20_1" style:display-name="Heading 1" style:family="paragraph" style:parent-style-name="Standard" style:default-outline-level="1"><style:text-properties fo:font-weight="bold"/></style:style><style:style style:name="Title" style:family="paragraph" style:parent-style-name="Standard"/><style:style style:name="Silné" style:family="text"><style:text-properties fo:font-weight="bold" style:font-weight-asian="bold"/></style:style><text:outline-style style:name="Outline">{}{}{}</text:outline-style></office:styles><office:automatic-styles><style:style style:name="P1" style:family="paragraph"><style:text-properties fo:font-weight="bold"/></style:style></office:automatic-styles><office:master-styles><style:master-page><style:header><text:p>záhlaví</text:p></style:header></style:master-page></office:master-styles></office:document-styles>"#,
        level(1, "1", r#" style:num-suffix=".""#), level(2, "1", r#" text:display-levels="2""#), level(3, "", ""));
    package(&[("mimetype", "application/vnd.oasis.opendocument.text"), ("content.xml", &content), ("styles.xml", &styles), ("META-INF/manifest.xml", "<manifest:manifest><manifest:file-entry manifest:full-path=\"/\"/></manifest:manifest>")])
}

#[test]
fn an_open_text_is_read_like_a_word_one() {
    let auto = r#"<style:style style:name="P1" style:family="paragraph" style:parent-style-name="Title"/><style:style style:name="P2" style:family="paragraph" style:parent-style-name="Standard" style:list-style-name="L1"><style:paragraph-properties fo:text-align="end"/></style:style><style:style style:name="T1" style:family="text"><style:text-properties fo:font-style="italic"/></style:style><style:style style:name="T2" style:family="text"><style:text-properties fo:font-weight="normal"/></style:style><style:style style:name="T3" style:family="text"><style:text-properties text:display="none"/></style:style>
<style:style style:name="A.A" style:family="table-column"><style:table-column-properties style:column-width="4.0cm" style:rel-column-width="16383*"/></style:style><style:style style:name="A.B" style:family="table-column"><style:table-column-properties style:column-width="8cm"/></style:style>
<text:list-style style:name="L1"><text:list-level-style-number text:level="1" text:style-name="Numbering" style:num-suffix="." style:num-format="1"/><text:list-level-style-number text:level="2" style:num-suffix=")" style:num-format="a"/></text:list-style><text:list-style style:name="L2"><text:list-level-style-bullet text:level="1" text:bullet-char="•"/><text:list-level-style-bullet text:level="2" text:bullet-char="◦"/></text:list-style>"#;
    let li = |inner: &str| format!("<text:list-item>{inner}</text:list-item>");
    let tp = |text: &str| format!("<text:p text:style-name=\"P2\">{text}</text:p>");
    let body = [
        r#"<office:text><office:forms form:automatic-focus="false"/><text:tracked-changes><text:changed-region><text:deletion><text:p>smazané</text:p></text:deletion></text:changed-region></text:tracked-changes><text:sequence-decls><text:sequence-decl text:name="Table"/></text:sequence-decls>"#.to_string(),
        r#"<text:p text:style-name="P1">Zpráva</text:p>"#.into(),
        r#"<text:h text:style-name="Heading_20_1" text:outline-level="1">Úvod</text:h><text:h text:style-name="Heading_20_2" text:outline-level="2">Cíl</text:h><text:h text:style-name="Heading_20_2" text:outline-level="2">Postup</text:h><text:h text:outline-level="3">Bez čísla</text:h><text:h text:outline-level="1" text:is-list-header="true">Příloha</text:h>"#.into(),
        "<text:p text:style-name=\"Standard\">Dvě<text:s text:c=\"2\"/>mezery,\n   zalomený <text:span text:style-name=\"Silné\">tučný <text:span text:style-name=\"T1\">oboje</text:span><text:span text:style-name=\"T2\"> ne</text:span></text:span> text<text:note text:note-class=\"footnote\"><text:note-citation>1</text:note-citation><text:note-body><text:p>pod čarou</text:p></text:note-body></text:note><office:annotation><dc:creator>Já</dc:creator><text:p>poznámka</text:p></office:annotation><text:span text:style-name=\"T3\">skrytý</text:span>.<text:line-break/><text:a xlink:href=\"https://example.test\">odkaz</text:a><text:tab/>konec</text:p>".into(),
        format!(r#"<text:list xml:id="list1" text:style-name="L1">{}{}</text:list>"#, li(&(tp("první") + &tp("druhý odstavec"))), li(&(tp("druhý") + &format!("<text:list>{}{}</text:list>", li(&tp("pod ním")), li(&tp("a dál")))))),
        "<text:p>Mezi.</text:p>".into(),
        format!(r#"<text:list text:continue-numbering="true" text:style-name="L1">{}</text:list>"#, li(&tp("třetí"))),
        format!(r#"<text:list text:style-name="L1">{}<text:list-item text:start-value="9">{}</text:list-item></text:list>"#, li(&tp("znovu")), tp("devět")),
        format!(r#"<text:list text:style-name="L2">{}</text:list>"#, li(&format!("<text:list>{}</text:list>", li(&tp("bod"))))),
        r#"<text:p>Obr. <draw:frame draw:name="Obrázek1" text:anchor-type="as-char"><draw:image xlink:href="Pictures/1.svg"/><draw:image xlink:href="Pictures/1.png"/><svg:title>Logo</svg:title><svg:desc>popis</svg:desc></draw:frame><draw:frame><draw:text-box><text:p>v rámci</text:p></draw:text-box></draw:frame></text:p>"#.into(),
        r#"<table:table table:name="Tabulka1"><table:table-column table:style-name="A.A"/><table:table-column table:style-name="A.B" table:number-columns-repeated="2"/><table:table-header-rows><table:table-row><table:table-cell office:value-type="string"><text:p>Rok</text:p></table:table-cell><table:table-cell table:number-columns-spanned="2"><text:p>Zisk</text:p></table:table-cell><table:covered-table-cell/></table:table-row></table:table-header-rows><table:table-row><table:table-cell><text:p>2026</text:p></table:table-cell><table:table-cell><text:p text:style-name="P2">5</text:p></table:table-cell><table:table-cell><text:p/></table:table-cell></table:table-row></table:table>"#.into(),
        r#"<text:table-of-content><text:table-of-content-source><text:index-title-template>vzor</text:index-title-template></text:table-of-content-source><text:index-body><text:index-title><text:p>Obsah</text:p></text:index-title></text:index-body></text:table-of-content></office:text>"#.into(),
    ];
    let want = [
        "# Zpráva", "# 1. Úvod", "## 1.1 Cíl", "## 1.2 Postup", "### Bez čísla", "# Příloha", "Dvě  mezery, zalomený *tučný /oboje*/ ne text.⏎odkaz→konec", ">1. první", ">druhý odstavec", ">2. druhý", ">>a) pod ním", ">>b) a dál", "Mezi.", ">3. třetí", ">1. znovu", ">9. devět", ">>◦ bod",
        "Obr. [obrázek]", "v rámci", "H0|Rok|Zisk+1|", "0|2026|5»|", "Obsah",
    ];
    let b = odf(auto, &body.concat());
    let d = open(b.clone()).unwrap();
    assert_eq!(lines(&d), want);
    let w = &d.tables[0].widths;
    assert!((w[1] / w[0] - 2.0).abs() < 0.01 && w[1] == w[2], "{w:?}");
    survives(&b);
    let deep = "<text:list><text:list-item>".repeat(20_000) + "<text:p>dno</text:p>";
    assert_eq!(read_lines(odf(auto, &format!("<office:text>{deep}"))).len(), 1);
    let deep = "<table:table><table:table-row><table:table-cell><text:p><draw:frame><draw:text-box>".repeat(20_000) + "<text:p>dno</text:p>";
    let _ = open(odf(auto, &format!("<office:text>{deep}")));
}

#[test]
fn open_sheets_count_what_is_repeated() {
    let auto = r#"<style:style style:name="co1" style:family="table-column"><style:table-column-properties style:column-width="5cm"/></style:style><style:style style:name="ta1" style:family="table"><style:table-properties table:display="true"/></style:style><style:style style:name="ta2" style:family="table"><style:table-properties table:display="false"/></style:style>"#;
    let c = |kind: &str, more: &str, text: &str| format!(r#"<table:table-cell office:value-type="{kind}"{more}><text:p>{text}</text:p></table:table-cell>"#);
    let empty = |n: u32| format!(r#"<table:table-cell table:number-columns-repeated="{n}"/>"#);
    let row = |more: &str, cells: String| format!("<table:table-row{more}>{cells}</table:table-row>");
    let first = [
        row("", c("string", r#" table:number-columns-spanned="3""#, "Rozpočet") + r#"<table:covered-table-cell table:number-columns-repeated="2"/>"# + &empty(16381)),
        row("", c("date", r#" office:date-value="2026-12-24""#, "24. 12. 26") + &c("float", r#" office:value="1234.5" table:number-columns-repeated="2""#, "1 234,50") + "<table:table-cell office:value-type=\"string\"><office:annotation><text:p>pozn.</text:p></office:annotation><text:p>dva</text:p><text:p>řádky</text:p></table:table-cell>"),
        row(r#" table:visibility="filter""#, c("string", "", "odfiltrovaný")),
        row(r#" table:number-rows-repeated="2""#, c("string", "", "dvakrát")),
        row(r#" table:number-rows-repeated="30""#, empty(16384)),
        row("", c("string", "", "dole")),
        row(r#" table:number-rows-repeated="1048540""#, empty(16384)),
    ];
    let table = |name: &str, style: &str, rows: &str| format!(r#"<table:table table:name="{name}" table:style-name="{style}"><office:forms/><table:table-column table:style-name="co1"/><table:table-column table:number-columns-repeated="16383"/>{rows}</table:table>"#);
    let body = format!("<office:spreadsheet><table:calculation-settings/>{}{}{}{}<table:named-expressions/></office:spreadsheet>", table("List1", "ta1", &first.concat()), table("Skrytý", "ta2", &first.concat()), table("Prázdný", "ta1", &row(r#" table:number-rows-repeated="1048576""#, empty(16384))), table("Dlouhý", "ta1", &row(r#" table:number-rows-repeated="1048576""#, c("float", r#" table:number-columns-repeated="16384""#, "1"))));
    let b = odf(auto, &body);
    let d = open(b.clone()).unwrap();
    let v = lines(&d);
    let want = ["## List1", "H0||A|B|C|D", "0|1»|Rozpočet+2|||", "0|2»|24. 12. 26»|1 234,50»|1 234,50»|dva řádky", "0|4»|dvakrát|||", "0|5»|dvakrát|||", "0|36»|dole|||", "## Prázdný", "! List je prázdný.", "## Dlouhý"];
    assert_eq!(&v[..10], want);
    assert_eq!((v.len(), v.last().unwrap().as_str()), (212, "! List pokračuje, zobrazeno je prvních 200 řádků a 30 sloupců."));
    assert!((d.tables[0].widths[1] - 189.0).abs() < 1.0);
    survives(&b);
}

/// The limits count what is shown, not the cells read for it.
#[test]
fn full_sheets_are_shown_as_far_as_said() {
    let row = |r: usize| format!("<table:table-row>{}</table:table-row>", (0..35).map(|c| format!(r#"<table:table-cell office:value-type="string"><text:p>{r}.{c}</text:p></table:table-cell>"#)).collect::<String>());
    let rows: String = (0..210).map(row).collect();
    let body: String = (1..4).map(|n| format!(r#"<table:table table:name="L{n}">{rows}</table:table>"#)).collect();
    let v = read_lines(odf("", &format!("<office:spreadsheet>{body}</office:spreadsheet>")));
    let said = "! List pokračuje, zobrazeno je prvních 200 řádků a 30 sloupců.";
    assert_eq!((v.len(), v.iter().filter(|l| *l == said).count(), v.last().unwrap().as_str()), (3 * 203, 3, said));
}

#[test]
fn repeated_cells_end_at_the_limits() {
    let row = |more: &str, inner: &str| format!(r#"<table:table><table:table-row><table:table-cell{more}>{inner}</table:table-cell></table:table-row></table:table>"#);
    for deep in [2, 7] {
        let text = "a".repeat(1000);
        let inner = (0..deep).fold(format!("<text:p>{text}</text:p>"), |inner, _| row(r#" table:number-columns-repeated="63""#, &inner));
        let d = open(odf("", &format!("<office:text>{inner}</office:text>"))).unwrap();
        assert!(letters(&d).0 < 2 * TEXT, "{deep}: {:?}", letters(&d));
        assert_eq!(lines(&d).last().unwrap(), &format!("! {MORE}"));
    }
    let few = open(odf("", &format!("<office:text>{}</office:text>", row(r#" table:number-columns-repeated="3""#, "<text:p>a</text:p>")))).unwrap();
    assert_eq!(lines(&few), ["0|a|a|a"]);
}

/// Rows that are repeated millions of times and never seen: that it ends is what is tested.
#[test]
fn repeated_rows_that_are_hidden_take_no_time() {
    let row = r#"<table:table-row table:number-rows-repeated="16777216"><table:table-cell><text:p>x</text:p></table:table-cell></table:table-row>"#;
    let one = |columns: &str| format!(r#"<office:spreadsheet><table:table table:name="a">{columns}{}</table:table></office:spreadsheet>"#, row.repeat(2000));
    assert_eq!(read_lines(odf("", &one(r#"<table:table-column table:visibility="collapse"/>"#))).len(), 2);
    // Hidden columns told one by one, more than a sheet has.
    assert_eq!(read_lines(odf("", &one(&r#"<table:table-column table:visibility="collapse"/><table:table-column/>"#.repeat(50_000)))).len(), 2);
}

#[test]
fn open_slides_and_what_is_locked() {
    let auto = r#"<style:style style:name="dp1" style:family="drawing-page"><style:drawing-page-properties presentation:display-footer="true"/></style:style><style:style style:name="dp2" style:family="drawing-page"><style:drawing-page-properties presentation:visibility="hidden"/></style:style><text:list-style style:name="L2"><text:list-level-style-bullet text:level="1" text:bullet-char="●"/></text:list-style>"#;
    let page = |style: &str, inner: &str| format!(r#"<draw:page draw:name="page1" draw:style-name="{style}" draw:master-page-name="Default"><office:forms/>{inner}<presentation:notes><draw:frame presentation:class="notes"><draw:text-box><text:p>poznámky</text:p></draw:text-box></draw:frame></presentation:notes></draw:page>"#);
    let frame = |class: &str, inner: &str| format!(r#"<draw:frame presentation:style-name="pr1" presentation:class="{class}"><draw:text-box>{inner}</draw:text-box></draw:frame>"#);
    let body = [
        page("dp1", &(frame("outline", r#"<text:list text:style-name="L2"><text:list-item><text:p>bod</text:p></text:list-item></text:list>"#) + &frame("title", "<text:p><text:span>Nadpis</text:span></text:p>") + &frame("page-number", "<text:p>1</text:p>"))),
        page("dp2", r#"<draw:custom-shape><text:p>ve tvaru</text:p><draw:enhanced-geometry/></draw:custom-shape><draw:frame><table:table><table:table-column/><table:table-row><table:table-cell><text:p>a</text:p></table:table-cell><table:table-cell><text:p>b</text:p></table:table-cell></table:table-row></table:table><draw:image xlink:href="Pictures/TablePreview1.svm"/></draw:frame>"#),
        page("dp1", ""),
    ];
    let b = odf(auto, &format!("<office:presentation>{}<presentation:settings/></office:presentation>", body.concat()));
    assert_eq!(read_lines(b.clone()), ["! Snímek 1", "## Nadpis", ">● bod", "---", "! Snímek 2 (skrytý)", "ve tvaru", "0|a|b", "---", "! Snímek 3", "! Snímek bez textu"]);
    survives(&b);
    // With a password: the parts are noise, and the manifest says why.
    let manifest = r#"<manifest:manifest><manifest:file-entry manifest:full-path="content.xml" manifest:size="1"><manifest:encryption-data manifest:checksum="x"/></manifest:file-entry></manifest:manifest>"#;
    let locked = package(&[("mimetype", "x"), ("content.xml", "\u{1}\u{2}"), ("META-INF/manifest.xml", manifest)]);
    assert!(matches!(open(locked), Err(Fail::Zip(Bad::Locked))));
    let whole = package(&[("mimetype", "x"), ("encrypted-package", "\u{1}"), ("META-INF/manifest.xml", manifest)]);
    assert!(matches!(open(whole), Err(Fail::Zip(Bad::Locked))));
}

// ---- all kinds -----------------------------------------------------------------------------------

/// Hebrew and Arabic documents say which way they are read. A table or a sheet has its first column
/// at the right then.
#[test]
fn documents_that_are_read_from_the_right() {
    let rtl = |d: &Doc| d.pieces.iter().map(|p| if let Piece::Text(p) = p { p.rtl } else { None }).collect::<Vec<_>>();
    let para = |props: &str| format!("<w:p><w:pPr>{props}</w:pPr><w:r><w:t>שלום</w:t></w:r></w:p>");
    let cell = |more: &str, t: &str| format!("<w:tc><w:tcPr>{more}</w:tcPr>{}</w:tc>", p("", None, t));
    let table = |props: &str| format!(r#"<w:tbl><w:tblPr>{props}</w:tblPr><w:tblGrid><w:gridCol w:w="100"/><w:gridCol w:w="200"/><w:gridCol w:w="300"/></w:tblGrid><w:tr>{}{}</w:tr><w:tr>{}{}{}</w:tr></w:tbl>"#, cell("", "a"), cell(r#"<w:gridSpan w:val="2"/>"#, "b"), cell("", "x"), cell("", "y"), cell("", "z"));
    let body = [para("<w:bidi/>"), para(""), para(r#"<w:bidi w:val="0"/>"#), para(r#"<w:pStyle w:val="Ivrit"/>"#), para(r#"<w:pStyle w:val="Ivrit"/><w:bidi w:val="0"/>"#), table("<w:bidiVisual/>"), table("")];
    let text = format!("<w:document><w:body>{}</w:body></w:document>", body.concat());
    let styles = r#"<w:styles><w:style w:type="paragraph" w:styleId="Z"><w:pPr><w:bidi/></w:pPr></w:style><w:style w:type="paragraph" w:styleId="Ivrit"><w:basedOn w:val="Z"/></w:style></w:styles>"#;
    let d = open(package(&[("_rels/.rels", &rels(&[("rId1", "officeDocument", "word/document.xml")])), ("word/document.xml", &text), ("word/_rels/document.xml.rels", &rels(&[("rId1", "styles", "styles.xml")])), ("word/styles.xml", styles)])).unwrap();
    assert_eq!(rtl(&d)[..5], [Some(true), None, Some(false), Some(true), Some(false)]);
    assert_eq!(lines(&d)[5..], ["0|b+1||a", "0|z|y|x", "1|a|b+1|", "1|x|y|z"]);
    assert_eq!((&d.tables[0].widths[..], &d.tables[1].widths[..]), (&[300.0, 200.0, 100.0][..], &[100.0, 200.0, 300.0][..]));
    // PowerPoint says the side of the page, the others the end of a line.
    let a = |props: &str| format!("<a:p><a:pPr {props}/><a:r><a:t>שלום</a:t></a:r></a:p>");
    let tc = |props: &str| format!("<a:tc><a:txBody>{}</a:txBody></a:tc>", a(props));
    let slide = shape("", &(a(r#"algn="r" rtl="1""#) + &a(r#"rtl="0""#) + &a(""))) + &format!(r#"<a:tbl><a:tblPr rtl="1"/><a:tr>{}{}{}</a:tr></a:tbl>"#, tc(r#"algn="r" rtl="1""#), tc(r#"algn="l" rtl="1""#), tc(r#"algn="r""#));
    let d = open(pptx(&[("", slide)])).unwrap();
    assert_eq!(rtl(&d)[1..4], [Some(true), Some(false), None]);
    assert!(matches!(d.pieces.last(), Some(Piece::Row(r)) if r.right == 0b011), "{:?}", d.pieces.last());
    let auto = r#"<style:style style:name="P9" style:family="paragraph"><style:paragraph-properties fo:text-align="end" style:writing-mode="rl-tb"/></style:style><style:style style:name="P8" style:family="paragraph"><style:paragraph-properties style:writing-mode="page"/></style:style><style:style style:name="T1" style:family="table"><style:table-properties table:display="true" style:writing-mode="rl-tb"/></style:style>"#;
    let row = "<table:table-row><table:table-cell><text:p>a</text:p></table:table-cell><table:table-cell office:value-type=\"float\"><text:p>5</text:p></table:table-cell></table:table-row>";
    let d = open(odf(auto, &format!(r#"<office:text><text:p text:style-name="P9">שלום</text:p><text:p text:style-name="P8">שלום</text:p><table:table table:style-name="T1">{row}</table:table></office:text>"#))).unwrap();
    assert_eq!((&rtl(&d)[..2], &lines(&d)[2]), (&[Some(true), None][..], &"0|5|a".to_string()));
    // Sheets with their numbers; the text goes on over what is empty beside it.
    let want = ["H0|B|A|", "0|5»|a»|1»"];
    let d = open(odf(auto, &format!(r#"<office:spreadsheet><table:table table:name="a" table:style-name="T1">{row}</table:table></office:spreadsheet>"#))).unwrap();
    assert_eq!((&lines(&d)[1..], d.from_right), (&want.map(String::from)[..], true));
    let sheet = |view: &str| format!(r#"<sheetViews><sheetView{view} workbookViewId="0"/></sheetViews><sheetData><row r="1"><c r="A1" t="str"><v>a</v></c><c r="B1"><v>5</v></c></row></sheetData>"#);
    let d = open(xlsx("", &[("a", "", sheet(r#" rightToLeft="1""#)), ("b", "", sheet(""))], "")).unwrap();
    assert_eq!((&lines(&d)[1..3], &lines(&d)[4..], d.from_right), (&want.map(String::from)[..], &["H1||A|B", "1|1»|a|5»"].map(String::from)[..], true));
    assert_eq!(d.tables[0].widths.iter().rev().collect::<Vec<_>>(), d.tables[1].widths.iter().collect::<Vec<_>>());
}

/// What is too long for one layout goes on from the side it began at.
#[test]
fn long_texts_go_on_from_the_same_side() {
    let (hebrew, czech) = ("שלום ".to_string() + &"Praha 12. ".repeat(1500), "Slovo ".to_string() + &"שלום ".repeat(2000));
    // The way every piece is read, and for a cell whether it stands at the right end.
    let sides = |d: &Doc| {
        let all: Vec<(bool, bool)> = d.pieces.iter().filter_map(|p| match p {
            Piece::Text(p) => Some((p.from_right(), p.from_right())),
            // As flow.rs puts it.
            Piece::Row(r) => Some((r.cells[0].from_right(), if r.right & 1 == 1 { !r.cells[0].from_right() || r.cells[0].rtl.is_none() } else { r.cells[0].from_right() })),
            _ => None,
        }).collect();
        assert!(all.len() > 2 && all.iter().all(|s| *s == all[0]), "{all:?}");
        all[0]
    };
    let word = |props: &str, t: &str| format!("<w:p><w:pPr>{props}</w:pPr><w:r><w:t>{t}</w:t></w:r></w:p>");
    let read = |body: &str| sides(&open(docx(body)).unwrap());
    let head = r#"<w:outlineLvl w:val="0"/>"#;
    for (props, t, right) in [("", &hebrew, true), (head, &hebrew, true), ("<w:bidi/>", &czech, true), ("", &czech, false), (r#"<w:bidi w:val="0"/>"#, &hebrew, false)] {
        assert_eq!(read(&word(props, t)), (right, right), "{props} {}", &t[..10]);
    }
    let table = |props: &str, t: &str| format!("<w:tbl><w:tr><w:tc><w:tcPr/>{}</w:tc><w:tc><w:tcPr/>{}</w:tc></w:tr></w:tbl>", word(props, t), word("", "b"));
    let end = r#"<w:jc w:val="right"/>"#;
    for (props, t, side) in [("", &hebrew, (true, true)), (end, &hebrew, (true, true)), (end, &czech, (false, true)), ("", &czech, (false, false))] {
        assert_eq!(read(&table(props, t)), side, "{props} {}", &t[..10]);
    }
    // The old formats tell nothing.
    assert_eq!(sides(&Doc { pieces: host::paragraphs(&hebrew), ..Default::default() }), (true, true));
}

/// A file of the old format with these names in its directory, four to a sector: the head, the table
/// of sectors, then the directory with something else between its parts.
pub fn old_file(names: &[&str]) -> Vec<u8> {
    let parts: Vec<&[&str]> = names.chunks(4).collect();
    let mut b = vec![0u8; 512 * (2 + 2 * parts.len())];
    b[..4].copy_from_slice(OLD);
    b[0x1E] = 9;
    b[0x30..0x34].copy_from_slice(&1u32.to_le_bytes());
    // (Sector 0, right after the head, is the table.)
    for (k, part) in parts.iter().enumerate() {
        let sector = 1 + 2 * k;
        let next = if k + 1 < parts.len() { sector as u32 + 2 } else { 0xFFFF_FFFE };
        b[512 + 4 * sector..][..4].copy_from_slice(&next.to_le_bytes());
        for (i, name) in part.iter().enumerate() {
            let at = 512 * (sector + 1) + 128 * i;
            name.encode_utf16().enumerate().for_each(|(j, c)| b[at + 2 * j..][..2].copy_from_slice(&c.to_le_bytes()));
        }
    }
    b
}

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
    // The old format holds a package with a password, or an old document under a new name.
    assert_eq!(why(old_file(&["EncryptionInfo", "EncryptedPackage"])).0, LOCKED);
    assert_eq!(why(old_file(&["EncryptedPackage"])[..700].to_vec()).0, DAMAGED);
    for (names, kind) in [(&["Root Entry", "Data", "1Table", "WordDocument"][..], Some("doc")), (&["Workbook"], Some("xls")), (&["a", "b", "c", "d", "PowerPoint Document"], Some("ppt")), (&["__properties"], None)] {
        assert_eq!(old_kind(Cursor::new(old_file(names))), kind, "{names:?}");
    }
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
