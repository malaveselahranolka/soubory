use super::*;
use miniz_oxide::deflate::compress_to_vec_zlib;

mod pictures;

const GO: Stopped = &|| false;

fn bad(what: &'static str) -> Failed {
    Unfit(BAD, what)
}

fn large(what: &'static str) -> Failed {
    Unfit(LARGE, what)
}

/// How a document says where its objects are.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Table,
    /// A table for old readers, and a stream with what it calls free.
    Both,
    /// The same, but the stream has a row for each number and calls free what only the table knows.
    Whole,
    /// A stream whose rows are filtered by PNG's rule of this number, and objects in streams.
    Stream(u8),
    /// The same, with nothing packed or filtered: here damage gets into the table and the objects.
    Bare,
}

const KINDS: [Kind; 10] = [Kind::Table, Kind::Both, Kind::Whole, Kind::Bare, Kind::Stream(9), Kind::Stream(0), Kind::Stream(1), Kind::Stream(2), Kind::Stream(3), Kind::Stream(4)];

fn object(n: usize, text: &[u8]) -> Vec<u8> {
    [format!("{n} 0 obj\n").as_bytes(), text, b"\nendobj\n"].concat()
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    [format!("<<{dict}/Length {}>>stream\n", data.len()).as_bytes(), data, b"\nendstream"].concat()
}

/// Rows of `row` bytes behind the filter `by`; 9 changes it with each row.
fn filtered(b: &[u8], row: usize, by: u8) -> Vec<u8> {
    let mut out = Vec::new();
    let at = |r: usize, i: usize| if r == 0 { 0 } else { b[(r - 1) * row + i] };
    for (r, line) in b.chunks(row).enumerate() {
        let by = if by == 9 { r as u8 % 5 } else { by };
        out.push(by);
        for (i, v) in line.iter().enumerate() {
            let (left, up, corner) = (if i > 0 { line[i - 1] } else { 0 }, at(r, i), if i > 0 { at(r, i - 1) } else { 0 });
            let p = left as i32 + up as i32 - corner as i32;
            let (a, b, c) = ((p - left as i32).abs(), (p - up as i32).abs(), (p - corner as i32).abs());
            let guess = match by {
                0 => 0,
                1 => left,
                2 => up,
                3 => ((left as u16 + up as u16) / 2) as u8,
                _ if a <= b && a <= c => left,
                _ if b <= c => up,
                _ => corner,
            };
            out.push(v.wrapping_sub(guess));
        }
    }
    out
}

/// A document of these objects, numbered from 1, the catalog first; an empty one is free.
fn document(kind: Kind, objects: &[Vec<u8>], trailer: &str) -> Vec<u8> {
    append(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec(), kind, &objects.iter().cloned().enumerate().map(|(i, o)| (i + 1, o)).collect::<Vec<_>>(), trailer)
}

/// Changes a document as programs do that only add to its end.
fn append(mut b: Vec<u8>, kind: Kind, objects: &[(usize, Vec<u8>)], trailer: &str) -> Vec<u8> {
    // What it adds of its own must not take the number of an object that is there.
    let there = b.windows(6).enumerate().filter(|w| w.1 == b"/Size ").filter_map(|w| int(Lex(&b, w.0 + 6).token())).max().unwrap_or(0) as usize;
    let size = there.max(objects.iter().map(|o| o.0).max().unwrap() + 1);
    // Kind, place or stream, place in it.
    let mut rows: Vec<(usize, [usize; 3])> = Vec::new();
    let packed: Vec<_> = objects.iter().filter(|(n, t)| kind != Kind::Table && *n != 1 && !t.is_empty() && !t.windows(6).any(|w| w == b"stream")).collect();
    for (n, text) in objects {
        if text.is_empty() {
            rows.push((*n, [0, 0, 0]));
        } else if !packed.iter().any(|p| p.0 == *n) {
            rows.push((*n, [1, b.len(), 0]));
            b.extend(object(*n, text));
        }
    }
    if !packed.is_empty() {
        let (mut head, mut body) = (String::new(), Vec::new());
        for (i, (n, text)) in packed.iter().enumerate() {
            head += &format!("{n} {} ", body.len());
            body.extend([text, &b" "[..]].concat());
            rows.push((*n, [2, size, i]));
        }
        let text = [head.as_bytes(), &body].concat();
        let how = format!("/Type/ObjStm/N {}/First {}", packed.len(), head.len());
        rows.push((size, [1, b.len(), 0]));
        b.extend(object(size, &if kind == Kind::Bare { stream(&how, &text) } else { stream(&format!("{how}/Filter/FlateDecode       "), &compress_to_vec_zlib(&text, 6)) }));
    }
    rows.sort();
    let at = b.len();
    let table = |rows: &[(usize, [usize; 3])], more: &str| {
        let lines: String = rows.iter().map(|(n, r)| if r[0] == 1 { format!("{n} 1\n{:010} 00000 n \n", r[1]) } else { format!("{n} 1\n0000000000 00001 f \n") }).collect();
        format!("xref\n0 1\n0000000000 65535 f \n{lines}trailer\n<</Size {}{trailer}{more}>>\n", size + 2)
    };
    if kind == Kind::Table {
        b.extend(format!("{}startxref\n{at}\n%%EOF\n", table(&rows, "")).bytes());
        return b;
    }
    rows.push((size + 1, [1, at, 0]));
    let told = if kind == Kind::Whole { (0..size + 2).map(|n| *rows.iter().find(|r| r.0 == n && r.1[0] == 2).unwrap_or(&(n, [0; 3]))).collect() } else { rows.clone() };
    let data: Vec<u8> = told.iter().flat_map(|(_, r)| [r[0] as u8, (r[1] >> 16) as u8, (r[1] >> 8) as u8, r[1] as u8, r[2] as u8]).collect();
    let index: String = rows.iter().map(|r| format!("{} 1 ", r.0)).collect();
    let by = if let Kind::Stream(by) = kind { by } else { 2 };
    let index = if kind == Kind::Whole { String::new() } else { format!("/Index[{index}]") };
    let how = format!("/Type/XRef/W[1 3 1]{index}/Size {}", size + 2);
    let (both, packing) = (matches!(kind, Kind::Both | Kind::Whole), "/Filter[/FlateDecode]/DecodeParms[<</Predictor 12/Columns 5>>]");
    b.extend(object(size + 1, &if kind == Kind::Bare { stream(&format!("{how}{trailer}"), &data) } else { stream(&format!("{how}{packing}{}", if both { "" } else { trailer }), &compress_to_vec_zlib(&filtered(&data, 5, by), 6)) }));
    let mut start = at;
    if both {
        start = b.len();
        rows.iter_mut().filter(|r| r.1[0] == 2).for_each(|r| r.1[0] = 0);
        b.extend(table(&rows, &format!("/XRefStm {at}")).bytes());
    }
    b.extend(format!("startxref\n{start}\n%%EOF\n").bytes());
    b
}

fn text(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

/// Five pages in a tree of three levels, of which most is inherited.
fn book() -> Vec<Vec<u8>> {
    let mut all = vec![
        text("<</Type/Catalog/Pages 2 0 R>>"),
        text("<</Type/Pages/Count 5/Kids[3 0 R 8 0 R 4 0 R]/MediaBox[0 0 200 300]/Resources<</Font<</F 9 0 R>>>>>>"),
        text("<</Type/Pages/Parent 2 0 R/Count 2/Kids[5 0 R 6 0 R]/Rotate 90>>"),
        text("<</Type/Pages/Parent 2 0 R/Count 2/Kids 10 0 R/MediaBox[0 0 400 100]>>"),
    ];
    for (n, parent, more) in [(5, 3, ""), (6, 3, "/Rotate 0/UserUnit 2"), (7, 4, ""), (8, 2, "/CropBox[50 50 150 250]")] {
        all.push(format!("<</Type/Page/Parent {parent} 0 R/Contents {} 0 R{more}>>", n + 6).into());
    }
    all.push(text("<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>"));
    all.push(text("[7 0 R 7 0 R]"));
    for i in 0..4 {
        all.push(stream("", format!("{} 0 0 rg 20 20 {} 60 re f 0 g BT /F 30 Tf 25 40 Td (Strana {i}) Tj ET", i as f32 / 4.0, 100 + 10 * i).as_bytes()));
    }
    all
}

fn pages(b: Vec<u8>) -> Res<Vec<u32>> {
    Pdf::open(b, GO)?.pages()
}

const BOOK: [u32; 5] = [5, 6, 8, 7, 7];

#[test]
fn every_kind_of_table_is_read() {
    for kind in KINDS {
        assert_eq!(pages(document(kind, &book(), "/Root 1 0 R")), Ok(BOOK.to_vec()), "{kind:?}");
    }
}

#[test]
fn what_was_added_later_counts() {
    for first in KINDS {
        for then in KINDS {
            let b = document(first, &book(), "/Root 1 0 R");
            let last = |b: &[u8]| int(Lex(b, b.windows(9).rposition(|w| w == b"startxref").unwrap() + 9).token()).unwrap();
            // One page less, one that is free now, and a third one that comes back later.
            let b2 = append(b.clone(), then, &[(3, text("<</Type/Pages/Parent 2 0 R/Count 1/Kids[6 0 R]>>")), (5, Vec::new())], &format!("/Root 1 0 R/Prev {}", last(&b)));
            assert_eq!(pages(b2.clone()), Ok(vec![6, 8, 7, 7]), "{first:?} {then:?}");
            let b3 = append(b2.clone(), then, &[(3, book()[2].clone()), (5, book()[4].clone())], &format!("/Root 1 0 R/Prev {}", last(&b2)));
            assert_eq!(pages(b3), Ok(BOOK.to_vec()), "{first:?} {then:?}");
        }
    }
}

/// The number behind the last of these words.
fn last(b: &[u8], key: &str) -> u64 {
    int(Lex(b, b.windows(key.len()).rposition(|w| w == key.as_bytes()).unwrap() + key.len()).token()).unwrap()
}

/// One piece of a document becomes another before its last table is written: that only moves.
fn swapped(b: &[u8], from: &str, to: &str) -> Vec<u8> {
    let (i, start) = (b.windows(from.len()).position(|w| w == from.as_bytes()).unwrap_or_else(|| panic!("{from}")), last(b, "startxref"));
    let end = b.windows(9).rposition(|w| w == b"startxref").unwrap();
    let start = if (i as u64) < start { start + to.len() as u64 - from.len() as u64 } else { start };
    [&b[..i], to.as_bytes(), &b[i + from.len()..end], format!("startxref\n{start}\n%%EOF\n").as_bytes()].concat()
}

/// A table for old readers and the stream beside it may know two versions of one object.
#[test]
fn the_newest_counts_in_a_file_for_old_readers_too() {
    let root = "/Root 1 0 R";
    let less = || text("<</Type/Pages/Parent 2 0 R/Count 1/Kids[6 0 R]>>");
    for kind in [Kind::Both, Kind::Whole] {
        // Programs that only add to a file may copy the whole trailer, and the old stream with it.
        let first = document(kind, &book(), root);
        let (mut b, old) = (first.clone(), last(&first, "/XRefStm "));
        for (n, t, less) in [(3, less(), true), (9, book()[8].clone(), true), (3, book()[2].clone(), false), (11, Vec::new(), false)] {
            b = append(b.clone(), Kind::Table, &[(n, t)], &format!("{root}/Prev {}/XRefStm {old}", last(&b, "startxref")));
            assert_eq!(pages(b.clone()), Ok(BOOK[less as usize..].to_vec()), "{kind:?} {n}");
        }
        // What was taken out stays out, unless the stream still says where it is.
        assert_eq!(Pdf::open(b, GO).unwrap().load(11).unwrap().0 == b"null", kind == Kind::Whole);
        // An empty table, and all in the stream, so in one that knows all; and the same carried on.
        for before in KINDS.into_iter().filter(|_| kind == Kind::Both) {
            let b = document(before, &book(), root);
            let prev = format!("{root}/Prev {}", last(&b, "startxref"));
            let mut b = append(b, kind, &[(3, less())], &prev);
            let stream = format!("/XRefStm {}", last(&b, "/XRefStm "));
            b.truncate(b.windows(9).rposition(|w| w == b"startxref").unwrap());
            let at = b.len();
            b.extend(format!("xref\n0 0\ntrailer\n<</Size 99{prev}{stream}>>\nstartxref\n{at}\n%%EOF\n").bytes());
            assert_eq!(pages(b.clone()), Ok(BOOK[1..].to_vec()), "{before:?}");
            let b = append(b, Kind::Table, &[(9, book()[8].clone())], &format!("{root}/Prev {at}{stream}"));
            assert_eq!(pages(b), Ok(BOOK[1..].to_vec()), "{before:?} carried");
        }
        // One that cannot be found is no reason to do without what it knows.
        let found = format!("/XRefStm {old}");
        for odd in ["9 0 R", "12.0", "(x)"] {
            assert_eq!(pages(swapped(&first, &found, &format!("/XRefStm {odd}"))), Err(bad("a table")), "{kind:?} {odd}");
        }
    }
}

/// The table says that an object lies in a stream, where it is not.
#[test]
fn what_is_not_in_its_stream_is_no_null() {
    let root = "/Root 1 0 R";
    let mut b = rich();
    b.extend([text("99 %stream"), text("99 %stream")]);
    let b = document(Kind::Bare, &b, root);
    let i = b.windows(12).position(|w| w == b"/Type/ObjStm").unwrap() + 12;
    let how = String::from_utf8(b[i..i + b[i..].windows(7).position(|w| w == b"/Length").unwrap()].to_vec()).unwrap();
    let (n, first) = (last(how.as_bytes(), "/N "), last(how.as_bytes(), "/First "));
    // How many there are and where they begin is written elsewhere.
    let mut far = swapped(&b, &how, "/N 30 0 R/First 31 0 R");
    for (at, v) in [("30 0 obj\n", n), ("31 0 obj\n", first)] {
        let i = far.windows(at.len()).position(|w| w == at.as_bytes()).unwrap() + at.len();
        far[i..i + 10].copy_from_slice(format!("{v:<3}%stream").as_bytes());
    }
    assert_eq!(copied(far), Ok(()));
    // The list of them breaks off in front of a font.
    let head = b.windows(4).position(|w| w == b" 19 ").unwrap();
    let mut cut = b.clone();
    cut[head + 1..head + 3].copy_from_slice(b"xx");
    assert_eq!(copied(cut), Err(bad("an object is not in its stream")));
    assert_eq!(copied(swapped(&b, &format!("/N {n}"), "/N 3")), Err(bad("an object is not in its stream")));
}

#[test]
fn odd_but_right_ways_to_write_are_read() {
    let b = document(Kind::Table, &book(), "/Root 1 0 R");
    // Something in front that the tables do not count, and something they do.
    assert_eq!(pages([&b"HTTP/1.1 200 OK\r\n\r\n"[..], &b].concat()), Ok(BOOK.to_vec()));
    let counted = append(b"neco\n%PDF-1.4\n".to_vec(), Kind::Stream(2), &book().into_iter().enumerate().map(|(i, o)| (i + 1, o)).collect::<Vec<_>>(), "/Root 1 0 R");
    assert_eq!(pages(counted), Ok(BOOK.to_vec()));
    let mut odd = book();
    odd[0] = text("% (( << poznamka\r<<%>>\n/Type/Catalog/#50ages  2 % [\n 0\n\tR/X(\\)>>(zavorky\\\\) \\()/Y<4 1>/Z[[]<<>>null true -1.5 +2.]>>");
    odd[9] = text("[7 0 R\n\n7   0\r\nR ]");
    // Lengths written elsewhere, behind the stream and in a stream of objects.
    odd[10] = [&b"<</Length 15 0 R>>stream\r\n"[..], b"0 0 9 9 re f", b"\r\nendstream"].concat();
    odd.push(text("12"));
    for kind in KINDS {
        let mut p = Pdf::open(document(kind, &odd, "/Root 1 0 R"), GO).unwrap();
        assert_eq!(p.pages(), Ok(BOOK.to_vec()), "{kind:?}");
        let o = p.load(11).unwrap();
        let at = p.data(&o).unwrap();
        assert_eq!(&p.b[at], b"0 0 9 9 re f");
    }
}

#[test]
fn what_cannot_be_used_says_why() {
    let with = |i: usize, t: &str| {
        let mut b = book();
        b[i] = text(t);
        b
    };
    let root = "/Root 1 0 R";
    let plain = |objects: &[Vec<u8>], trailer: &str| pages(document(Kind::Table, objects, trailer)).unwrap_err();
    for key in ["/Encrypt<</Filter/Standard/V 1>>", "/Encr#79pt 9 0 R"] {
        for kind in KINDS {
            let e = pages(document(kind, &book(), &format!("{root}{key}"))).unwrap_err();
            assert_eq!(e, Unfit("zabezpečené", "Encrypt"), "{kind:?}");
        }
    }
    assert_eq!(plain(&with(0, "<</Pages 2 0 R/NeedsRendering true>>"), root), Unfit("dynamický formulář", "NeedsRendering"));
    assert_eq!(plain(&with(0, "<</Pages 2 0 R/Collection<</View/D>>>>"), root), Unfit("portfolio", "Collection"));
    for (objects, fact) in [
        (with(1, "<</Type/Pages/Count 0/Kids[]>>"), "no pages"),
        (with(0, "<</Type/Catalog>>"), "no pages"),
        // Nothing the new tree could lead to.
        (with(0, "<</Pages<</Type/Pages/Kids[5 0 R]>>>>"), "no pages"),
        (with(2, "<</Kids[5 0 R 2 0 R]>>"), "a tree goes round"),
        (with(9, "10 0 R"), "a reference goes round"),
        (with(3, "<</Kids[7 0 R>>"), "an object"),
        (with(3, "<</Kids[7 0 R]/X endobj"), "an object"),
    ] {
        assert_eq!(plain(&objects, root), bad(fact));
    }
    for (b, fact) in [(&b""[..], "no header"), (b"%PDF-1.4", "no startxref"), (b"%PDF-1.4 startxref 999999999999999999", "an object is not where the table says"), (b"%PDF-1.4 startxref", "no startxref")] {
        assert_eq!(pages(b.to_vec()), Err(bad(fact)));
    }
    assert_eq!(Pdf::open(document(Kind::Table, &(0..9000).map(|_| text("<<>>")).collect::<Vec<_>>(), root), &|| true).err(), None, "asked only now and then");
    let long = with(8, &format!("<</X({})>>", "x".repeat(3 << 20)));
    let mut p = Pdf::open(document(Kind::Table, &long, root), &|| true).unwrap();
    assert_eq!(p.load(9), Err(Failed::Stopped));
}

#[test]
fn files_made_to_harm_end() {
    let root = "/Root 1 0 R";
    let get_at = |b: &[u8]| int(Lex(b, b.windows(9).rposition(|w| w == b"startxref").unwrap() + 9).token()).unwrap();
    // Tables that lead to themselves and to each other.
    let one = document(Kind::Table, &book(), root);
    let at = get_at(&one);
    for prev in [at, 9_000_000] {
        assert_eq!(pages(with_prev(&one, prev)).is_ok(), prev == at);
    }
    let two = append(one.clone(), Kind::Table, &[(9, text("<<>>"))], &format!("{root}/Prev {at}"));
    assert_eq!(pages(with_prev(&two, get_at(&two) + 13)), Ok(BOOK.to_vec()));
    // A length that is itself, and one that lies in the stream it is of.
    let mut b = book();
    b[10] = text("<</Length 11 0 R>>stream\n12\nendstream");
    let mut p = Pdf::open(document(Kind::Table, &b, root), GO).unwrap();
    let o = p.load(11).unwrap();
    assert_eq!(p.data(&o), Err(bad("a stream without its length")));
    // The length of an object stream lies in it.
    let mut b = document(Kind::Stream(0), &book(), root);
    let i = b.windows(12).position(|w| w == b"/Type/ObjStm").unwrap();
    let end = i + b[i..].windows(2).position(|w| w == b">>").unwrap();
    b[end - 13..end].copy_from_slice(b"/Length 2 0 R");
    assert_eq!(pages(b), Err(bad("an object is not in its stream")));
    // Brackets without end, names full of codes, and comments.
    for (t, ok) in [("[".repeat(100_000), false), ("<<".repeat(100_000), false), (format!("{}{}", "[".repeat(100), "]".repeat(100)), true), (format!("{}{}", "[".repeat(101), "]".repeat(101)), false), (format!("/{}", "#41".repeat(300_000)), true), ("%\n".repeat(300_000) + "1", true), ("1 ".repeat(300_000), true), ("(".repeat(100_000), false)] {
        let mut b = book();
        b[8] = text(&t);
        let mut p = Pdf::open(document(Kind::Table, &b, root), GO).unwrap();
        assert_eq!(p.load(9).is_ok(), ok, "{}", &t[..8]);
    }
    assert_eq!(name(&format!("/{}", "#41".repeat(300_000)).into_bytes()).len(), 300_000);
}

/// The first table gets another one before it, which makes the document 13 bytes longer.
fn with_prev(b: &[u8], prev: u64) -> Vec<u8> {
    let i = b.windows(10).position(|w| w == b"trailer\n<<").unwrap() + 10;
    let b = [&b[..i], format!("/Prev {prev:07}").as_bytes(), &b[i..]].concat();
    let end = b.windows(9).rposition(|w| w == b"startxref").unwrap();
    let last = b[..end].windows(5).rposition(|w| w == b"xref\n").unwrap();
    [&b[..end], format!("startxref\n{last}\n%%EOF\n").as_bytes()].concat()
}

/// Little that becomes much: it is refused before it does harm.
#[test]
fn bombs_do_not_go_off() {
    let root = "/Root 1 0 R";
    let zeros = compress_to_vec_zlib(&vec![0; TEXT_MAX + 1], 1);
    assert!(zeros.len() < 1 << 20);
    // In the table.
    let at = 9;
    let b = [&b"%PDF-1.7\n"[..], &object(1, &stream("/Type/XRef/W[0 1 0]/Size 9999999999/Filter/FlateDecode", &zeros)), format!("startxref\n{at}\n%%EOF").as_bytes()].concat();
    assert_eq!(pages(b), Err(large("an unpacked stream")));
    // A table of more objects than there can be, in few bytes.
    let small = compress_to_vec_zlib(&vec![1; OBJECTS_MAX + 9], 1);
    let b = [&b"%PDF-1.7\n"[..], &object(1, &stream("/Type/XRef/W[0 1 0]/Size 9999999999/Filter/FlateDecode", &small)), format!("startxref\n{at}\n%%EOF").as_bytes()].concat();
    assert_eq!(pages(b), Err(large("objects")));
    // In a stream of objects.
    let mut b = document(Kind::Stream(0), &book(), root);
    let i = b.windows(12).position(|w| w == b"/Type/ObjStm").unwrap();
    let from = b[..i].windows(4).rposition(|w| w == b" obj").unwrap() + 5;
    let end = from + b[from..].windows(6).position(|w| w == b"endobj").unwrap();
    let after = b.split_off(end);
    b.truncate(from);
    let moved = [&b[..], &stream("/Type/ObjStm/N 9/First 9/Filter/FlateDecode", &zeros), b"\n"].concat();
    let shift = moved.len() as i64 - end as i64;
    let mut b = [moved, after].concat();
    let start = b.windows(9).rposition(|w| w == b"startxref").unwrap();
    let old = int(Lex(&b, start + 9).token()).unwrap() as i64;
    b.truncate(start);
    b.extend(format!("startxref\n{}\n%%EOF", old + shift).bytes());
    assert_eq!(pages(b), Err(large("an unpacked stream")));
    // Every page is one and the same large object.
    let mut b = book();
    b[6] = text(&format!("<</Type/Page/X({})>>", "x".repeat(200_000)));
    b[9] = text(&format!("[{}]", "7 0 R ".repeat(90_000)));
    assert_eq!(pages(document(Kind::Table, &b, root)), Err(large("too much work")));
    b[9] = text(&format!("[{}]", "7 0 R ".repeat(110_000)));
    assert_eq!(pages(document(Kind::Table, &b, root)), Err(large("pages")));
}

/// Little that costs much time: each of many small things leads through the same large one.
#[test]
fn work_that_repeats_is_paid_each_time() {
    let root = "/Root 1 0 R";
    // Objects of a stream that all begin with the same eight million blanks.
    let n = 40_000;
    let head: String = (0..n).map(|i| format!("{} 0 ", 100 + i)).collect();
    let packed = compress_to_vec_zlib(&[head.as_bytes(), &vec![b' '; 8 << 20], b"1 "].concat(), 6);
    let mut b = b"%PDF-1.7\n".to_vec();
    let mut rows: Vec<[usize; 3]> = vec![[0; 3]; 100];
    for (i, o) in book().iter().enumerate() {
        rows[i + 1] = [1, b.len(), 0];
        b.extend(object(i + 1, o));
    }
    rows[90] = [1, b.len(), 0];
    b.extend(object(90, &stream(&format!("/Type/ObjStm/N {n}/First {}/Filter/FlateDecode", head.len()), &packed)));
    rows.extend((0..n).map(|i| [2, 90, i]));
    let at = b.len();
    let data: Vec<u8> = rows.iter().flat_map(|r| [r[0] as u8, (r[1] >> 16) as u8, (r[1] >> 8) as u8, r[1] as u8]).collect();
    b.extend(object(91, &stream(&format!("/Type/XRef/W[1 3 0]/Size {}{root}/Filter/FlateDecode", rows.len()), &compress_to_vec_zlib(&data, 6))));
    b.extend(format!("startxref\n{at}\n%%EOF").bytes());
    assert_eq!(pages(b), Err(large("too much work")));
    // A tree inside of one long object.
    for (long, found) in [(9, Ok(vec![5])), (900_000, Err(large("too much work")))] {
        let mut b = book();
        b[1] = text(&(0..48).fold("5 0 R".into(), |t: String, _| format!("<</Kids[{t}]/X({})>>", "x".repeat(long))));
        assert_eq!(pages(document(Kind::Table, &b, root)), found);
    }
    // Links by one name, whose place is written beside a long text.
    let mut b = rich();
    b[12] = text(&format!("<</Names[(cil)<</X({})/D[4 0 R/Fit]>>]>>", "x".repeat(4 << 20)));
    b[2] = text(&format!("<</Type/Page/Parent 2 0 R/Annots[{}]>>", (0..20_000).map(|i| format!("{} 0 R ", 100 + i)).collect::<String>()));
    b.resize(99, text("null"));
    b.extend((0..20_000).map(|_| text("<</Subtype/Link/Rect[0 0 9 9]/Dest(cil)>>")));
    assert_eq!(copied(document(Kind::Table, &b, root)), Err(large("too much work")));
}

/// A tagged manual of 5000 pages is no attack. What it would cost, some of its pages tell.
#[test]
fn a_long_manual_is_not_too_much_work() {
    let left = |pages: usize| {
        let numbers = |from: usize, n: usize| (from..from + n).map(|n| format!("{n} 0 R ")).collect::<String>();
        let mut b = vec![text("<</Type/Catalog/Pages 2 0 R/StructTreeRoot 9 0 R>>"), text(&format!("<</Type/Pages/MediaBox[0 0 9 9]/Kids[{}]>>", (0..pages).map(|i| format!("{} 0 R ", 3 + 121 * i)).collect::<String>()))];
        for i in 0..pages {
            b.push(text(&format!("<</Type/Page/Parent 2 0 R/StructParents {i}/Annots[{}]>>", numbers(4 + 121 * i, 20))));
            b.extend((0..20).map(|n| text(&format!("<</Type/Annot/Subtype/Link/Rect[72.5 {n}00.25 300 {n}12.75]/Border[0 0 0]/StructParent {n}/Dest[3 0 R/XYZ 72 700 0]>>"))));
            b.extend((0..100).map(|n| text(&format!("<</Type/StructElem/S/P/P 9 0 R/Pg {} 0 R/K {n}/ID(abcde{n})/A<</O/Layout/Placement/Block/SpaceBefore 12.5>>>>", 3 + 121 * i))));
        }
        let mut p = Pdf::open(document(Kind::Stream(2), &b, "/Root 1 0 R"), GO).unwrap();
        Doc::new(io::sink(), 1).unwrap().add(&mut p, 0, "a").unwrap();
        p.budget
    };
    let (few, more) = (left(5), left(10));
    assert!(few > 999 * (few - more), "{} MB for 5000 pages", (few - more) / 1000);
}

struct Rnd(u64);

impl Rnd {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % n.max(1)
    }
}

/// One to four things wrong: bytes, a piece gone, doubled or swapped, or a number that matters.
fn damaged(r: &mut Rnd, b: &[u8]) -> Vec<u8> {
    const NUMBERS: [&[u8]; 12] = [b"/Length ", b"/Size ", b"/Count ", b"/N ", b"/First ", b"/Prev ", b"/Columns ", b"/W[", b"/Index[", b"startxref\n", b"/Kids[", b" 0 R"];
    let mut b = b.to_vec();
    for _ in 0..=r.below(4) {
        let (i, n) = (r.below(b.len()), r.below(40));
        let j = (i + n).min(b.len());
        match r.below(8) {
            0 => b.truncate(i),
            1 => drop(b.drain(i..j)),
            2 => {
                let piece = b[i..j].to_vec();
                let k = r.below(b.len());
                b.splice(k..k, piece);
            }
            3 | 4 if !b.is_empty() => b[i] = r.below(256) as u8,
            5 if !b.is_empty() => b[i] = b"[]<>()/% \n0R"[r.below(12)],
            _ => {
                let key = NUMBERS[r.below(NUMBERS.len())];
                let all: Vec<_> = b.windows(key.len()).enumerate().filter(|w| w.1 == key).map(|w| w.0).collect();
                if all.is_empty() {
                    continue;
                }
                let i = all[r.below(all.len())];
                // The number of a reference stands in front of it.
                let i = if key == b" 0 R" { b[..i].iter().rposition(|c| !c.is_ascii_digit()).map_or(i, |p| p + 1) } else { i + key.len() };
                let end = i + b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
                let new = match r.below(5) {
                    0 => "0".into(),
                    1 => "18446744073709551615".into(),
                    2 => "4294967296".into(),
                    3 => r.below(20).to_string(),
                    _ => r.below(b.len()).to_string(),
                };
                b.splice(i..end, new.bytes());
            }
        }
    }
    b
}

fn fixtures() -> Vec<Vec<u8>> {
    KINDS.iter().flat_map(|k| [document(*k, &book(), "/Root 1 0 R"), document(*k, &rich(), "/Root 1 0 R")]).collect()
}

/// Reads it and copies it to nowhere.
fn copied(b: Vec<u8>) -> Res<()> {
    let mut doc = Doc::new(io::sink(), 1)?;
    doc.add(&mut Pdf::open(b, GO)?, 0, "a")?;
    doc.finish()
}

fn damage(rounds: usize, seed: u64) {
    let (mut r, all, mut good) = (Rnd(seed), fixtures(), 0);
    for i in 0..rounds {
        let b = damaged(&mut r, &all[i % all.len()]);
        good += copied(b).is_ok() as usize;
    }
    // Neither does everything break nor nothing.
    assert!(good > rounds / 50 && good < rounds * 9 / 10, "{good} of {rounds}");
}

#[test]
fn damage_is_an_error_and_no_crash() {
    damage(1500, 1);
}

/// FM_PDF_ROUNDS, 200 000 without it.
#[test]
#[ignore = "takes long"]
fn much_damage_is_an_error_and_no_crash() {
    damage(std::env::var("FM_PDF_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(200_000), 2);
}

#[test]
fn cut_anywhere_it_is_an_error() {
    for b in fixtures() {
        for n in (0..b.len()).step_by(3) {
            let _ = copied(b[..n].to_vec());
        }
    }
}

/// For what must come: this machine may be busy with other work for minutes.
const LONG: Duration = Duration::from_secs(600);

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("fm-merge-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }

    fn file(&self, name: &str, b: &[u8]) -> PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, b).unwrap();
        p
    }

    fn names(&self) -> Vec<String> {
        let mut all: Vec<_> = std::fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        all.sort();
        all
    }
}

/// A document that is gone with this handle, also when the process is ended. It can be read meanwhile.
fn passing(path: &Path, b: &[u8]) -> File {
    use std::os::windows::fs::OpenOptionsExt;
    let mut f = File::options().write(true).create_new(true).custom_flags(windows::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE.0).open(path).unwrap();
    f.write_all(b).unwrap();
    f.sync_all().unwrap();
    f
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An open document in Windows' engine.
struct Shown {
    child: Child,
    path: PathBuf,
    sizes: Vec<f32>,
}

impl Shown {
    fn open(path: &Path) -> Res<Shown> {
        let mut child = engine().unwrap();
        child.ask("ready", LONG, || true).unwrap();
        let sizes = sizes(&mut child, path, GO)?;
        Ok(Shown { child, path: path.into(), sizes })
    }

    fn pages(&self) -> usize {
        self.sizes.len() / 2
    }

    /// The pixels of a page, 1:1 but no side longer than 1000. None: the engine cannot draw it.
    fn page(&mut self, n: usize) -> Option<(usize, Vec<u8>)> {
        let (w, h) = (self.sizes[2 * n], self.sizes[2 * n + 1]);
        let k = (1000.0 / w.max(h)).min(1.0);
        let (w, h) = (((w * k).round() as u32).max(1), ((h * k).round() as u32).max(1));
        let m = std::fs::symlink_metadata(&self.path).ok()?;
        let lent = self.child.lend(&self.path, m.file_size(), m.last_write_time()).ok()?;
        let (status, b) = self.child.ask(&format!("page {} {n} {w} {h} 0 0 {w} {h}", lent.handle()), LONG, || true).ok()?;
        (status == 0).then(|| (w as usize, b[8..b.len() - 8].to_vec()))
    }

    /// The colour (blue, green, red) of a point of a page, in points from its lower left corner.
    fn at(&mut self, n: usize, x: f32, y: f32) -> [u8; 3] {
        let (w, px) = self.page(n).unwrap();
        let k = w as f32 / self.sizes[2 * n] * 96.0 / 72.0;
        let h = px.len() / 4 / w;
        let i = ((h as f32 - y * k) as usize * w + (x * k) as usize) * 4;
        px[i..i + 3].try_into().unwrap()
    }
}

const WHITE: [u8; 3] = [255; 3];
const RED: [u8; 3] = [0, 0, 255];

/// The new document, and what of each file stays out.
fn merged(files: &[(&str, &[u8])]) -> (Vec<u8>, Vec<Vec<&'static str>>) {
    let mut doc = Doc::new(Vec::new(), files.len()).unwrap();
    for (i, (title, b)) in files.iter().enumerate() {
        doc.add(&mut Pdf::open(b.to_vec(), GO).unwrap(), i, title).unwrap();
    }
    doc.finish().unwrap();
    let left = (0..files.len()).map(|i| doc.left.iter().filter(|l| l.0 == i).map(|l| l.1).collect()).collect();
    (doc.to, left)
}

/// Every page looks as it did, and there are no others.
fn same_pages(d: &Dir, files: &[Vec<u8>], new: &[u8]) {
    let mut new = Shown::open(&d.file("new.pdf", new)).unwrap();
    let mut n = 0;
    for b in files {
        let mut old = Shown::open(&d.file("old.pdf", b)).unwrap();
        for i in 0..old.pages() {
            assert_eq!(old.sizes[2 * i..][..2], new.sizes[2 * n..][..2], "page {n}");
            let (a, b) = (old.page(i).unwrap(), new.page(n).unwrap());
            assert!(a == b, "page {n} looks different");
            assert!(a.1.chunks(4).any(|p| p[..3] != WHITE), "page {n} shows nothing");
            n += 1;
        }
    }
    assert_eq!(n, new.pages());
}

/// What the new document says, for tests that look inside.
struct Inside(Pdf<'static>);

impl Inside {
    /// The value along keys and places in lists, "A.D.0".
    fn at(&mut self, from: &[u8], way: &str) -> String {
        let mut v = self.0.real(from).unwrap();
        let steps: Vec<_> = way.split('.').collect();
        for (i, step) in steps.iter().enumerate() {
            let next = match step.parse::<usize>() {
                Ok(i) => array(&v).get(i).map(|v| v.to_vec()),
                Err(_) => Some(get(&v, step).to_vec()),
            };
            let next = next.unwrap_or_default();
            // The last one stays a reference: that is what tests compare.
            if i + 1 == steps.len() && reference(&next).is_some() {
                return String::from_utf8_lossy(&next).into_owned();
            }
            v = self.0.real(&next).unwrap();
        }
        String::from_utf8_lossy(&v).into_owned()
    }

    fn root(&mut self, way: &str) -> String {
        let root = self.0.catalog.clone();
        self.at(&root, way)
    }
}

fn inside(b: &[u8]) -> (Inside, Vec<String>) {
    let mut p = Inside(Pdf::open(b.to_vec(), GO).unwrap());
    let pages = p.0.pages().unwrap().iter().map(|n| format!("{n} 0 R")).collect();
    (p, pages)
}

#[test]
fn pages_look_as_they_did() {
    let d = Dir::new("look");
    // One with a wrong count in the middle of its tree.
    let mut wrong = book();
    wrong[2] = text("<</Type/Pages/Parent 2 0 R/Count 7/Kids[5 0 R 6 0 R]/Rotate 90>>");
    let files: Vec<_> = KINDS.iter().map(|k| document(*k, &book(), "/Root 1 0 R")).chain([document(Kind::Table, &wrong, "/Root 1 0 R")]).collect();
    let (new, notes) = merged(&files.iter().map(|b| ("a", &b[..])).collect::<Vec<_>>());
    assert_eq!(notes, vec![vec![""; 0]; KINDS.len() + 1]);
    same_pages(&d, &files, &new);
    // And once more from the result.
    let (again, _) = merged(&[("a", &new), ("b", &new)]);
    same_pages(&d, &[new.clone(), new], &again);
}

/// Two pages with everything that leads somewhere: links, bookmarks, a form, layers, a signature
/// and an attached file.
fn rich() -> Vec<Vec<u8>> {
    let mut all = vec![
        text("<</Type/Catalog/Pages 2 0 R/Outlines 14 0 R/Dests<</old[4 0 R/Fit]>>/Names<</Dests 12 0 R/EmbeddedFiles<</Names[(a.txt)20 0 R]>>/JavaScript<</Names[(j)21 0 R]>>>>/AcroForm 9 0 R/OCProperties 18 0 R/OpenAction 21 0 R/AA<</WC 21 0 R>>/StructTreeRoot 22 0 R/MarkInfo<</Marked true>>>>"),
        text("<</Type/Pages/Count 2/Kids[3 0 R 27 0 R]/MediaBox[0 0 300 300]>>"),
        text("<</Type/Page/Parent 2 0 R/StructParents 0/AA<</O 21 0 R>>/Contents 5 0 R/Annots[6 0 R 7 0 R 8 0 R 23 0 R 10 0 R 11 0 R 29 0 R]/Resources<</Properties<</L 16 0 R/M 17 0 R>>/Font<</F 19 0 R>>>>>>"),
        text("<</Type/Page/Parent 28 0 R/AA<</O 21 0 R>>/Contents 24 0 R/Annots[25 0 R]>>"),
        stream("", b"/OC/L BDC 1 0 0 rg 0 0 100 100 re f EMC /OC/M BDC 0 0 1 rg 200 200 100 100 re f EMC"),
        text("<</Type/Annot/Subtype/Link/Rect[0 0 9 9]/P 3 0 R/Dest[4 0 R/Fit]>>"),
        text("<</Type/Annot/Subtype/Link/Rect[0 0 9 9]/A<</S/GoTo/D(cil)/Next 21 0 R>>>>"),
        text("<</Type/Annot/Subtype/Link/Rect[0 0 9 9]/A<</S/URI/URI(https://example.com/a)>>>>"),
        text("<</Fields[10 0 R 11 0 R 25 0 R]/DA(/F 12 Tf 0 g)/DR<</Font<</F 19 0 R>>>>/SigFlags 3/NeedAppearances true/XFA[(a)21 0 R]/CO[10 0 R]>>"),
        text("<</Type/Annot/Subtype/Widget/FT/Tx/T(jmeno)/V(Jan)/Rect[100 100 200 120]/AA<</K 21 0 R>>/P 3 0 R>>"),
        text("<</Type/Annot/Subtype/Widget/FT/Sig/T(podpis)/V<</Type/Sig/ByteRange[0 1 2 3]/Contents<00>>>/Rect[0 200 50 250]/P 3 0 R>>"),
        text("<</Kids[13 0 R]>>"),
        text("<</Limits[(cil)(cil)]/Names[(cil)<</D[4 0 R/XYZ 0 300 1]>>]>>"),
        text("<</Type/Outlines/First 15 0 R/Last 15 0 R/Count 1>>"),
        text("<</Title(Kapitola)/Parent 14 0 R/A<</S/GoTo/D(cil)>>>>"),
        text("<</Type/OCG/Name(skryta)>>"),
        text("<</Type/OCG/Name(videt)>>"),
        text("<</OCGs[16 0 R 17 0 R]/D<</Order[16 0 R 17 0 R]/OFF[16 0 R]>>>>"),
        text("<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>"),
        text("<</Type/Filespec/F(a.txt)/EF<</F 26 0 R>>>>"),
        text("<</S/JavaScript/JS(app.alert(1))>>"),
        text("<</Type/StructTreeRoot>>"),
        text("<</Type/Annot/Subtype/Link/Rect[0 0 9 9]/Dest/old>>"),
        stream("", b"0 1 0 rg 0 0 300 150 re f"),
        text("<</Type/Annot/Subtype/Widget/FT/Tx/T(mesto)/Rect[10 200 90 220]/P 4 0 R>>"),
    ];
    all.push(stream("/Type/EmbeddedFile", b"PRILOHA"));
    // The bookmark leads to the second page before these do.
    all.push(text("<</Type/Pages/Parent 2 0 R/Count 1/Kids[28 0 R]>>"));
    all.push(text("<</Type/Pages/Parent 27 0 R/Count 1/Kids[4 0 R]>>"));
    all.push(text("<</Type/Annot/Subtype/Link/Rect[0 0 9 9]/A<</S/GoToR/F(jiny.pdf)/D(cil)>>>>"));
    all
}

#[test]
fn links_forms_and_layers_go_along() {
    let d = Dir::new("rich");
    for kind in [Kind::Table, Kind::Stream(9)] {
        let b = document(kind, &rich(), "/Root 1 0 R");
        let (new, notes) = merged(&[("prvni", &b), ("druhy \u{17e}lu\u{165}", &b)]);
        assert_eq!(notes, vec![vec!["CO", "EmbeddedFiles", "Sig"]; 2]);
        same_pages(&d, &[b.clone(), b.clone()], &new);
        let mut s = Shown::open(&d.file("a.pdf", &new)).unwrap();
        // The hidden layer stays hidden in both, the other one is seen.
        for n in [0, 2] {
            assert_eq!((s.at(n, 50.0, 50.0), s.at(n, 250.0, 250.0)), (WHITE, [255, 0, 0]), "{n}");
        }
        let (mut p, pages) = inside(&new);
        assert_eq!(pages.len(), 4);
        assert_eq!(pages.iter().collect::<HashSet<_>>().len(), 4);
        for i in [0, 1] {
            let (one, two) = (pages[2 * i].clone(), pages[2 * i + 1].clone());
            let annot = |p: &mut Inside, n: usize, way: &str| p.at(one.as_bytes(), &format!("Annots.{n}.{way}"));
            assert_eq!(annot(&mut p, 0, "Dest.0"), two);
            assert_eq!(annot(&mut p, 0, "P"), one);
            // A named place became the place, for both files may use that name.
            assert_eq!(annot(&mut p, 1, "A.D.0"), two);
            assert_eq!(annot(&mut p, 1, "A.Next"), "");
            assert_eq!(annot(&mut p, 3, "Dest.0"), two);
            assert_eq!(annot(&mut p, 2, "A.URI"), "(https://example.com/a)");
            // Another file has its own places, also of the same name.
            assert_eq!(annot(&mut p, 6, "A.D"), "(cil)");
            // The same names of fields, but each below a field of its own; no signature any more.
            let above = p.root(&format!("AcroForm.Fields.{i}"));
            assert_eq!(annot(&mut p, 4, "Parent"), above);
            assert_eq!((annot(&mut p, 4, "T"), annot(&mut p, 4, "V"), annot(&mut p, 4, "AA")), ("(jmeno)".into(), "(Jan)".into(), String::new()));
            assert_eq!((annot(&mut p, 5, "T"), annot(&mut p, 5, "V")), ("(podpis)".into(), String::new()));
            assert_eq!(p.at(above.as_bytes(), "Kids.0"), p.at(one.as_bytes(), "Annots.4"));
            assert_eq!(p.at(above.as_bytes(), "Kids.2"), p.at(two.as_bytes(), "Annots.0"));
            // A bookmark for the file with its own one below.
            let mark = format!("{} 0 R", 4 + i);
            assert_eq!(p.at(mark.as_bytes(), "Dest.0"), one);
            assert_eq!(p.at(mark.as_bytes(), "First.Title"), "(Kapitola)");
            assert_eq!(p.at(mark.as_bytes(), "First.A.D.0"), two);
            assert_eq!(p.at(mark.as_bytes(), "First.Parent"), mark);
        }
        assert_ne!(p.root("AcroForm.Fields.0"), p.root("AcroForm.Fields.1"));
        assert_ne!(p.root("AcroForm.Fields.0.T"), p.root("AcroForm.Fields.1.T"));
        // Viewers look for the fonts of all fields there.
        assert_eq!(p.root("AcroForm.DR.Font.F.BaseFont"), "/Helvetica");
        assert_eq!((p.root("Outlines.First"), p.root("Outlines.Last"), p.root("Outlines.Count")), ("4 0 R".into(), "5 0 R".into(), "2".into()));
        assert_eq!(p.at(b"4 0 R", "Title"), "<FEFF007000720076006E0069>");
        // Nothing of scripts, structure and attached files is left, neither by a leftover object.
        for gone in [&b"JavaScript"[..], b"app.alert", b"EmbeddedFile", b"PRILOHA", b"StructTreeRoot", b"/XFA[", b"ByteRange", b"OpenAction"] {
            assert!(!new.windows(gone.len()).any(|w| w == gone), "{}", String::from_utf8_lossy(gone));
        }
    }
}

/// Buttons that send, empty or fill in all fields of a document: now there are those of other files too.
#[test]
fn no_button_reaches_the_fields_of_another_file() {
    let mut b = rich();
    let to = "/F<</FS/URL/F(https://example.com/x)>>";
    let actions = [format!("<</S/SubmitForm{to}>>"), format!("<</S/Submit#46orm{to}/Fields[(jmeno)]/Flags 1>>"), format!("<</S 30 0 R{to}>>"), "<</S/ResetForm>>".into(), "<</S/ImportData/F(a.fdf)>>".into(), "32 0 R".into()];
    b[2] = text(&format!("<</Type/Page/Parent 2 0 R/Annots[10 0 R {} 8 0 R]>>", (0..actions.len()).map(|i| format!("{} 0 R ", 40 + i)).collect::<String>()));
    b.resize(39, text("null"));
    b[29] = text("/SubmitForm");
    b[31] = text(&format!("<</S/URI/URI(https://example.com/b)/Next<</S/SubmitForm{to}>>>>"));
    b.extend(actions.iter().map(|a| text(&format!("<</Type/Annot/Subtype/Widget/FT/Btn/T(tlacitko)/Rect[0 0 9 9]/P 3 0 R/A {a}>>"))));
    for kind in [Kind::Table, Kind::Stream(9)] {
        let b = document(kind, &b, "/Root 1 0 R");
        let (new, left) = merged(&[("a", &b), ("b", &b)]);
        assert!(left.iter().all(|l| l.contains(&"SubmitForm")), "{left:?}");
        let (mut p, pages) = inside(&new);
        for page in [&pages[0], &pages[2]] {
            for i in 1..actions.len() {
                assert_eq!((p.at(page.as_bytes(), &format!("Annots.{i}.A")), p.at(page.as_bytes(), &format!("Annots.{i}.T"))), (String::new(), "(tlacitko)".into()), "{}", actions[i - 1]);
            }
            // Others stay.
            assert_eq!(p.at(page.as_bytes(), "Annots.6.A.URI"), "(https://example.com/b)");
            assert_eq!(p.at(page.as_bytes(), "Annots.7.A.URI"), "(https://example.com/a)");
        }
        for gone in [&b"SubmitForm"[..], b"Submit#46orm", b"ResetForm", b"ImportData", b"example.com/x"] {
            assert!(!new.windows(gone.len()).any(|w| w == gone), "{}", String::from_utf8_lossy(gone));
        }
    }
}

/// Another note may lead to one before its page does.
#[test]
fn a_note_is_one_however_it_is_reached() {
    let mut b = rich();
    b[5] = text("<</Subtype/Link/Rect[0 0 9 9]/A<</S/Hide/T 30 0 R>>>>");
    b[3] = text("<</Type/Page/Parent 28 0 R/Contents 24 0 R/Annots[25 0 R 30 0 R]>>");
    // Nothing else names the second page before the tree does.
    b[8] = text("<<>>");
    b[13] = text("<<>>");
    b[2] = text("<</Type/Page/Parent 2 0 R/Annots[6 0 R 7 0 R]>>");
    for t in ["/A<</S/SubmitForm/F(x)>>/AA<</E 21 0 R>>", "/A<</S/GoTo/D(cil)>>/AA<</E 21 0 R>>"] {
        b.truncate(29);
        b.push(text(&format!("<</Subtype/Widget/FT/Btn/T(tlacitko)/Rect[0 0 9 9]{t}>>")));
        let b = document(Kind::Table, &b, "/Root 1 0 R");
        let (new, left) = merged(&[("a", &b), ("b", &b)]);
        assert_eq!(left[1].contains(&"SubmitForm"), t.contains("SubmitForm"));
        let (mut p, pages) = inside(&new);
        assert_eq!(p.at(pages[2].as_bytes(), "Annots.0.A.T"), p.at(pages[3].as_bytes(), "Annots.1"));
        assert_eq!(p.at(pages[3].as_bytes(), "Annots.1.A.D.0"), if t.contains("GoTo") { pages[3].clone() } else { String::new() });
        for gone in [&b"SubmitForm"[..], b"app.alert"] {
            assert!(!new.windows(gone.len()).any(|w| w == gone), "{}", String::from_utf8_lossy(gone));
        }
    }
}

/// Notes need not be objects of their own.
#[test]
fn notes_written_into_the_page_are_notes() {
    let notes = "[<</Subtype/Link/Rect[0 0 9 9]/Dest[4 0 R/Fit]>><</Subtype/Link/Rect[0 9 9 18]/A<</S/GoTo/D(cil)>>>> 8 0 R<</Subtype/Link/Rect[0 18 9 27]/A<</S/JavaScript/JS(app.alert(1))>>/AA<</E 21 0 R>>>><</Subtype/Link/Rect[0 0 9 9]/Dest/old/StructParent 3>><</Subtype/Text/Rect[0 0 9 9]/Popup<</Subtype/Popup/Rect[0 0 9 9]/AA<</E 21 0 R>>>>>>]";
    for apart in [false, true] {
        let mut b = rich();
        b[2] = text(&format!("<</Type/Page/Parent 2 0 R/Annots {}>>", if apart { "30 0 R" } else { notes }));
        b.push(text(notes));
        let b = document(Kind::Table, &b, "/Root 1 0 R");
        let (new, _) = merged(&[("a", &b), ("b", &b)]);
        let (mut p, pages) = inside(&new);
        for i in [0, 2] {
            let (one, two) = (pages[i].as_bytes(), &pages[i + 1]);
            for way in ["0.Dest.0", "1.A.D.0", "4.Dest.0"] {
                assert_eq!(p.at(one, &format!("Annots.{way}")), *two, "{way}");
            }
            assert_eq!(p.at(one, "Annots.2.A.URI"), "(https://example.com/a)");
            assert_eq!(p.at(one, "Annots.4.StructParent"), "");
            assert_eq!(p.at(one, "Annots.5.Popup.Subtype"), "/Popup");
        }
        assert!(!new.windows(9).any(|w| w == b"app.alert"));
    }
}

/// Some programs name the page of a link by its number, the first one is 0.
#[test]
fn links_by_the_number_of_a_page_lead_to_it() {
    let mut b = rich();
    for (i, to) in [(5, "/Dest[1/Fit]"), (6, "/A<</S/GoTo/D[ 01 /XYZ 0 700 0]>>"), (7, "/Dest[0/Fit]"), (22, "/Dest[2/Fit]"), (28, "/A<</S/GoToR/F(jiny.pdf)/D[1/Fit]>>")] {
        b[i] = text(&format!("<</Type/Annot/Subtype/Link/Rect[0 0 9 9]{to}>>"));
    }
    let b = document(Kind::Table, &b, "/Root 1 0 R");
    let (new, _) = merged(&[("a", &b), ("b", &b)]);
    let (mut p, pages) = inside(&new);
    for i in [0, 2] {
        let (one, two) = (pages[i].as_bytes(), &pages[i + 1]);
        assert_eq!((p.at(one, "Annots.0.Dest.0"), p.at(one, "Annots.0.Dest.1")), (two.clone(), "/Fit".into()));
        assert_eq!((p.at(one, "Annots.1.A.D.0"), p.at(one, "Annots.1.A.D.3")), (two.clone(), "700".into()));
        assert_eq!(p.at(one, "Annots.2.Dest.0"), pages[i]);
        // There is no such page.
        assert_eq!(p.at(one, "Annots.3.Dest"), "");
        // Another file counts its own.
        assert_eq!(p.at(one, "Annots.6.A.D.0"), "1");
    }
}

/// A list of fields may name what lies below another field too.
#[test]
fn fields_keep_what_the_one_above_them_says() {
    let form = |fields: &str| {
        let mut b = rich();
        b[8] = text(&format!("<</Fields[{fields}]>>"));
        b[2] = text("<</Type/Page/Parent 2 0 R/Annots[31 0 R 32 0 R 10 0 R]>>");
        b.push(text("<</FT/Btn/Ff 32768/T(volba)/V/Ano/Kids[31 0 R 32 0 R]>>"));
        b.extend(["Ano", "Off"].map(|v| text(&format!("<</Subtype/Widget/Parent 30 0 R/Rect[0 0 9 9]/AS/{v}/P 3 0 R>>"))));
        document(Kind::Table, &b, "/Root 1 0 R")
    };
    for fields in ["30 0 R 31 0 R 32 0 R 10 0 R", "31 0 R 30 0 R 10 0 R 10  0 R", "32 0 R 31 0 R 10 0 R"] {
        let b = form(fields);
        let (new, _) = merged(&[("a", &b), ("b", &b)]);
        let (mut p, pages) = inside(&new);
        for i in [0, 1] {
            let (page, above) = (pages[2 * i].as_bytes(), p.root(&format!("AcroForm.Fields.{i}")));
            for n in [0, 1] {
                assert_eq!((p.at(page, &format!("Annots.{n}.Parent.T")), p.at(page, &format!("Annots.{n}.Parent.V"))), ("(volba)".into(), "/Ano".into()), "{fields}");
            }
            assert_eq!((p.at(page, "Annots.0.Parent.Parent"), p.at(page, "Annots.2.Parent")), (above.clone(), above.clone()), "{fields}");
            assert_eq!((p.at(above.as_bytes(), "Kids.0"), p.at(above.as_bytes(), "Kids.1")), (p.at(page, "Annots.0.Parent"), p.at(page, "Annots.2")), "{fields}");
            assert_eq!(p.at(above.as_bytes(), "Kids.2"), "", "{fields}");
        }
    }
    // One that is no object of its own, and one that lies below itself.
    let mut b = rich();
    b[8] = text("<</Fields[<</FT/Tx/T(primo)/V(x)>> 10 0 R]>>");
    b[9] = text("<</Type/Annot/Subtype/Widget/FT/Tx/T(jmeno)/Rect[100 100 200 120]/Parent 10 0 R>>");
    let (new, _) = merged(&[("a", &document(Kind::Table, &b, "/Root 1 0 R"))]);
    let (mut p, _) = inside(&new);
    let above = p.root("AcroForm.Fields.0");
    for (n, name) in ["(primo)", "(jmeno)"].iter().enumerate() {
        assert_eq!((p.root(&format!("AcroForm.Fields.0.Kids.{n}.T")), p.root(&format!("AcroForm.Fields.0.Kids.{n}.Parent"))), (name.to_string(), above.clone()));
    }
    // What a broken file calls the field above is its page.
    let mut b = rich();
    b[9] = text("<</Type/Annot/Subtype/Widget/FT/Tx/T(jmeno)/V(Jan)/Rect[100 100 200 120]/Parent 3 0 R>>");
    let (new, _) = merged(&[("a", &document(Kind::Table, &b, "/Root 1 0 R"))]);
    let (mut p, pages) = inside(&new);
    assert_eq!(p.root("AcroForm.Fields.0.Kids.0"), p.at(pages[0].as_bytes(), "Annots.4"));
    assert_ne!(p.at(pages[0].as_bytes(), "Parent"), p.root("AcroForm.Fields.0"));
}

/// What the new document cannot say for one file alone is told.
#[test]
fn what_stays_out_is_told() {
    let root = "/Root 1 0 R";
    let plain = document(Kind::Table, &book(), root);
    let left = |b: &[Vec<u8>]| merged(&[("a", &document(Kind::Table, b, root)), ("b", &plain)]).1.remove(0);
    assert_eq!(left(&book()), [""; 0]);
    let mut b = book();
    b[0] = text("<</Pages 2 0 R/PageLabels<</Nums[0<</S/r>>]>>/OutputIntents[<</S/GTS_PDFX>>]/URI<</Base(http://example.com/)>>/Lang(cs)>>");
    assert_eq!(left(&b), ["OutputIntents", "URI"]);
    // Many files say that they have none.
    b[0] = text("<</Pages 2 0 R/URI<</Base()>>>>");
    assert_eq!(left(&b), [""; 0]);
}

/// A name is the same however it is written, in a link, in a bookmark and where the places are listed.
#[test]
fn links_by_name_find_their_place_however_it_is_written() {
    let link = |to: &str| format!("<</Type/Annot/Subtype/Link/Rect[0 0 9 9]{to}>>");
    for (cil, other) in [("(cil)", "<63696C>"), ("(cil)", "<63 69\n6c>"), ("(cil)", "(c\\151l)"), ("(cil)", "(c\\\r\nil)"), ("<63696c>", "(cil)"), ("(c\\151\\154)", "(\\143il)"), ("(a\\(b\\\\\\n)", "<6128625C0A>"), ("(a\r\nb)", "(a\\nb)"), ("(\\0531)", "(+1)"), ("(abc0)", "<6162633>")] {
        for (old, name) in [("/old", "/ol#64"), ("/ol#64", "/old")] {
            let mut b = rich();
            b[0] = text(&format!("<</Pages 2 0 R/Outlines 14 0 R/Dests<<{old}[4 0 R/Fit]>>/Names<</Dests 12 0 R>>>>"));
            b[12] = text(&format!("<</Names[{cil}<</D[4 0 R/XYZ 0 300 1]>>]>>"));
            b[6] = text(&link(&format!("/A<</S/GoTo/D{other}>>")));
            b[5] = text(&link(&format!("/Dest{other}")));
            b[22] = text(&link(&format!("/Dest{name}")));
            b[14] = text(&format!("<</Title(Kapitola)/Parent 14 0 R/Dest{other}>>"));
            let b = document(Kind::Table, &b, "/Root 1 0 R");
            let (new, _) = merged(&[("a", &b), ("b", &b)]);
            let (mut p, pages) = inside(&new);
            for i in [0, 1] {
                let (one, two) = (pages[2 * i].as_bytes(), &pages[2 * i + 1]);
                for way in ["Annots.0.Dest.0", "Annots.1.A.D.0", "Annots.3.Dest.0"] {
                    assert_eq!(p.at(one, way), *two, "{cil} {other} {name} {way}");
                }
                assert_eq!(p.at(format!("{} 0 R", 4 + i).as_bytes(), "First.Dest.0"), *two);
            }
        }
    }
    // A name that both lists know is looked for in its own one; one that only the other knows is found there.
    let mut b = rich();
    b[0] = text("<</Pages 2 0 R/Dests<</a[3 0 R/Fit]/b[4 0 R/Fit]>>/Names<</Dests<</Names[(a)[4 0 R/Fit](c)[4 0 R/Fit]]>>>>>>");
    for (i, to) in [(5, "/Dest/a"), (6, "/Dest(a)"), (7, "/Dest(b)"), (22, "/Dest/c"), (28, "/Dest(neni)")] {
        b[i] = text(&link(to));
    }
    let (new, _) = merged(&[("a", &document(Kind::Table, &b, "/Root 1 0 R"))]);
    let (mut p, pages) = inside(&new);
    let to: Vec<_> = [0, 1, 2, 3, 6].iter().map(|n| p.at(pages[0].as_bytes(), &format!("Annots.{n}.Dest.0"))).collect();
    assert_eq!(to, [&pages[0][..], &pages[1], &pages[1], &pages[1], ""]);
}

/// The numbers that a viewer shows for the pages; none when the document says nothing of them.
fn labels(b: &[u8]) -> Vec<String> {
    let (mut p, pages) = inside(b);
    let (top, mut all) = (get(&p.0.catalog, "PageLabels").to_vec(), Vec::new());
    if top.is_empty() {
        return Vec::new();
    }
    for (_, leaf) in p.0.leaves(&top).unwrap() {
        let list = p.0.find(&leaf, "Nums").unwrap();
        all.extend(array(&list).chunks_exact(2).filter_map(|e| Some((int(e[0])? as usize, e[1].to_vec())).filter(|e| p.0.real(&e.1).unwrap().starts_with(b"<<"))));
    }
    all.sort_by_key(|e| e.0);
    let said = |n: usize| {
        let Some((from, how)) = all.iter().rfind(|e| e.0 <= n) else { return (n + 1).to_string() };
        let number = p.at(how, "St").parse().unwrap_or(1) + n - from;
        let kind = p.at(how, "S");
        let number = if kind.is_empty() { String::new() } else { format!("{}{number}", kind.trim_start_matches("/D").trim_start_matches('/')) };
        format!("{:?}{number}", String::from_utf8_lossy(&meant(p.at(how, "P").as_bytes()))).replace('"', "")
    };
    (0..pages.len()).map(said).collect()
}

#[test]
fn pages_keep_their_own_numbers() {
    let with = |labels: &str| {
        let mut b = book();
        b[0] = text(&format!("<</Pages 2 0 R/PageLabels {labels}>>"));
        b.push(text("<</S/D/P(\\101-)/St 7>>"));
        // (It has five pages. What is said of others must not reach those of the next file.)
        b.push(text("<</Limits[2 9]/Nums[2 15 0 R 5<</S/r>>7<</S/r>>]>>"));
        document(Kind::Table, &b, "/Root 1 0 R")
    };
    let (none, plain, own) = (document(Kind::Table, &book(), "/Root 1 0 R"), with("<</Nums[0<</S/D>>3<</S/D/St 4>>]>>"), with("<</Kids[<</Limits[0 0]/Nums[0<</S/r>>]>>16 0 R]>>"));
    let of = |files: &[&Vec<u8>]| {
        let new = merged(&files.iter().map(|b| ("a", &b[..])).collect::<Vec<_>>()).0;
        // The list has to begin with the first page and go up.
        let list = inside(&new).0.root("PageLabels.Nums");
        let at: Vec<_> = array(list.as_bytes()).chunks_exact(2).map(|e| int(e[0]).unwrap()).collect();
        assert!(at.is_empty() || at[0] == 0 && at.windows(2).all(|w| w[0] < w[1]), "{list}");
        labels(&new)
    };
    // Pages counted from 1 to the last one are counted so in the new document too.
    assert_eq!(of(&[&none, &plain, &none]), [""; 0]);
    let (numbers, roman) = (["1", "2", "3", "4", "5"], ["r1", "r2", "A-7", "A-8", "A-9"]);
    assert_eq!(of(&[&own]), roman);
    assert_eq!(of(&[&none, &own, &plain, &own, &none]), [numbers, roman, numbers, roman, numbers].concat());
    // The first pages may have been forgotten, and what is no list of numbers says nothing.
    assert_eq!(of(&[&with("<</Nums[2<</S/r>>]>>")]), ["1", "2", "r1", "r2", "r3"]);
    assert_eq!(of(&[&with("<</Nums[0 7 (x)<</S/r>>-1<</S/r>>1]>>")]), [""; 0]);
    assert_eq!(of(&[&with("<</Nums[0<</P(obal)>>1<<>>2<</S/D/St 3>>]>>")]), ["obal", "", "3", "4", "5"]);
}

/// The colours meant for print hold for the whole document.
#[test]
fn colours_for_print_go_along_when_all_files_have_the_same() {
    let with = |more: usize, id: &str, profile: &[u8]| {
        let mut b = book();
        // The same thing under another number.
        b.extend((0..more).map(|_| text("null")));
        b.push(stream("/N 4", profile));
        b[0] = text(&format!("<</Pages 2 0 R/OutputIntents[<</S/GTS_PDFX/OutputConditionIdentifier({id})/DestOutputProfile {} 0 R>>]>>", b.len()));
        document(Kind::Table, &b, "/Root 1 0 R")
    };
    let (a, same, id, profile, none) = (with(0, "FOGRA39", b"profil"), with(3, "FOGRA39", b"profil"), with(0, "FOGRA51", b"profil"), with(0, "FOGRA39", b"profi1"), document(Kind::Table, &book(), "/Root 1 0 R"));
    for (files, kept) in [(vec![&a], true), (vec![&a, &same, &a], true), (vec![&a, &id], false), (vec![&profile, &a], false), (vec![&none, &a, &a], false), (vec![&a, &a, &none], false)] {
        let (new, left) = merged(&files.iter().map(|b| ("a", &b[..])).collect::<Vec<_>>());
        let (mut p, _) = inside(&new);
        assert_eq!(p.root("OutputIntents.0.OutputConditionIdentifier"), if kept { "(FOGRA39)" } else { "" });
        assert_eq!(new.windows(5).filter(|w| w == b"profi").count(), kept as usize, "one profile or none");
        assert_eq!(left.iter().any(|l| l.contains(&"OutputIntents")), !kept, "{left:?}");
    }
}

/// All layers off but one, as some programs write it.
#[test]
fn layers_that_are_off_by_rule_stay_off() {
    let d = Dir::new("layers");
    let mut b = rich();
    b[17] = text("<</OCGs[16 0 R 17 0 R]/D<</BaseState/OFF/ON[17 0 R]>>>>");
    let b = document(Kind::Table, &b, "/Root 1 0 R");
    let plain = document(Kind::Table, &book(), "/Root 1 0 R");
    let (new, _) = merged(&[("a", &plain), ("b", &b)]);
    same_pages(&d, &[plain.clone(), b], &new);
    let mut s = Shown::open(&d.file("a.pdf", &new)).unwrap();
    assert_eq!((s.at(5, 50.0, 50.0), s.at(5, 250.0, 250.0)), (WHITE, [255, 0, 0]));
    // One that is seen only on paper, and called on.
    let mut b = rich();
    b[15] = text("<</Type/OCG/Name(skryta)/Usage<</View<</ViewState/OFF>>/Print<</PrintState/ON>>>>>>");
    b[17] = text("<</OCGs[16 0 R 17 0 R]/D<</ON[16 0 R 17 0 R]/AS[<</Event/View/Category[/View]/OCGs[16 0 R]>><</Event/Print/Category[/Print]/OCGs[16 0 R]>>]>>>>");
    let b = document(Kind::Table, &b, "/Root 1 0 R");
    let (new, _) = merged(&[("a", &plain), ("b", &b)]);
    same_pages(&d, &[plain, b], &new);
    let (mut p, _) = inside(&new);
    assert_eq!(p.root("OCProperties.D.AS.0.OCGs.0"), p.root("OCProperties.OCGs.0"));
    assert_eq!(p.root("OCProperties.D.AS.1.Event"), "/Print");
}

/// One form asks for its fields to be drawn anew, as the whole new document then does. What stands
/// drawn in a field of another file stays, whatever its value would look like.
#[test]
fn fields_look_as_they_did_beside_a_form_that_wants_them_drawn() {
    let d = Dir::new("fields");
    let form = |more: &str| {
        let mut all = vec![
            text(&format!("<</Type/Catalog/Pages 2 0 R/AcroForm<</Fields[4 0 R 5 0 R]/DA(/F 12 Tf 0 g)/DR<</Font<</F 6 0 R>>>>{more}>>>>")),
            text("<</Type/Pages/Count 1/Kids[3 0 R]/MediaBox[0 0 300 300]>>"),
            text("<</Type/Page/Parent 2 0 R/Annots[4 0 R 5 0 R]>>"),
            text("<</Type/Annot/Subtype/Widget/FT/Tx/T(a)/V(Jan)/Rect[100 100 200 200]/F 4/AP<</N 7 0 R>>/P 3 0 R>>"),
            text("<</Type/Annot/Subtype/Widget/FT/Tx/T(b)/V(Petr)/Rect[100 220 200 260]/F 4/P 3 0 R>>"),
            text("<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>"),
        ];
        all.push(stream("/Type/XObject/Subtype/Form/BBox[0 0 100 100]", b"1 0 0 rg 0 0 100 100 re f"));
        document(Kind::Table, &all, "/Root 1 0 R")
    };
    let (plain, anew) = (form(""), form("/NeedAppearances true"));
    let (new, _) = merged(&[("a", &anew), ("b", &plain), ("c", &anew)]);
    same_pages(&d, &[anew.clone(), plain.clone(), anew.clone()], &new);
    let mut s = Shown::open(&d.file("a.pdf", &new)).unwrap();
    assert_eq!([0, 1, 2].map(|n| s.at(n, 150.0, 150.0)), [RED; 3]);
    // Windows does not listen to that wish, others draw all fields anew: only when all files want it.
    for (files, all) in [(vec![&anew, &plain], false), (vec![&plain, &anew], false), (vec![&anew, &anew], true), (vec![&plain, &plain], false)] {
        let (new, _) = merged(&files.iter().map(|b| ("a", &b[..])).collect::<Vec<_>>());
        assert_eq!(inside(&new).0.root("AcroForm.NeedAppearances"), all.to_string());
    }
}

/// Forms that call different fonts by one name keep them all: also for what a viewer has to draw itself,
/// and for what somebody types later.
#[test]
fn fonts_of_one_name_stay_apart() {
    let d = Dir::new("fonts");
    // The first field says itself how it is written, the second leaves it to the form.
    let form = |font: &str, name: &str, own: &str, all: &str| {
        let fonts = format!("<</{name} 6 0 R/G<</Type/Font/Subtype/Type1/BaseFont/Times-Roman>>>>");
        let b = vec![
            text(&format!("<</Type/Catalog/Pages 2 0 R/AcroForm<</Fields[4 0 R 5 0 R]/DA {all}/DR<</Font {fonts}>>>>>>")),
            text("<</Type/Pages/Count 1/Kids[3 0 R]/MediaBox[0 0 300 300]>>"),
            text("<</Type/Page/Parent 2 0 R/Annots[4 0 R 5 0 R]>>"),
            text(&format!("<</Type/Annot/Subtype/Widget/FT/Tx/T(a)/V(Jan)/Rect[20 100 280 180]/F 4/DA {own}/P 3 0 R>>")),
            text("<</Type/Annot/Subtype/Widget/FT/Tx/T(b)/V(Petr)/Rect[20 200 280 280]/F 4/P 3 0 R>>"),
            text(&format!("<</Type/Font/Subtype/Type1/BaseFont/{font}>>")),
        ];
        document(Kind::Table, &b, "/Root 1 0 R")
    };
    let sans = form("Helvetica", "F", "(/F 40 Tf 0 g)", "(/F 40 Tf 0 g)");
    let mono = form("Courier", "F", "<2F462034302054662030206720>", "(0 g /#46 40 Tf)");
    let bold = form("Courier-Bold", "#46", "(/F 40 Tf 0 g)", "(/F 40 Tf 0 g)");
    // How it is coded makes no other font of one that every viewer has.
    let coded = form("Helvetica/Encoding/WinAnsiEncoding", "F", "(/F 40 Tf 0 g)", "(/F 40 Tf 0 g)");
    for files in [vec![&sans, &mono], vec![&mono, &sans, &bold, &coded, &mono, &sans]] {
        let (new, _) = merged(&files.iter().map(|b| ("a", &b[..])).collect::<Vec<_>>());
        same_pages(&d, &files.iter().map(|b| b.to_vec()).collect::<Vec<_>>(), &new);
        let (mut p, pages) = inside(&new);
        for (page, file) in pages.iter().zip(&files) {
            let base = if *file == &sans || *file == &coded { "/Helvetica" } else if *file == &mono { "/Courier" } else { "/Courier-Bold" };
            // Fonts under their old names, which a viewer may find first.
            assert_eq!(p.at(page.as_bytes(), "Annots.1.Parent.DR"), "");
            for way in ["Annots.0.DA", "Annots.1.Parent.DA"] {
                let da = meant(p.at(page.as_bytes(), way).as_bytes());
                let (mut l, mut before) = (Lex(&da, 0), [&b""[..]; 2]);
                while let t @ [_, ..] = l.token() {
                    if t == b"Tf" {
                        let font = String::from_utf8(name(before[0])).unwrap();
                        assert_eq!((p.root(&format!("AcroForm.DR.Font.{font}.BaseFont")), before[1]), (base.into(), &b"40"[..]), "{way}");
                    }
                    before = [before[1], t];
                }
            }
        }
        // Each font is there once, also the one they share.
        let fonts = p.root("AcroForm.DR.Font");
        assert_eq!(dict(fonts.as_bytes()).len(), if files.len() == 2 { 3 } else { 4 }, "{fonts}");
        assert_eq!(p.root("AcroForm.DR.Font.G.BaseFont"), "/Times-Roman");
    }
}

/// Copies of a field that the form does not list have no field of their file above them.
#[test]
fn fields_that_no_form_lists_show_their_own_value() {
    let d = Dir::new("unlisted");
    let files = ["MMMM", "I", "MM"].map(|value| {
        let field = format!("<</Type/Annot/Subtype/Widget/FT/Tx/T(a)/V({value})/Rect[20 100 280 180]/F 4/DA(/F 60 Tf 0 g)/P 3 0 R>>");
        let b = [
            "<</Type/Catalog/Pages 2 0 R/AcroForm<</Fields[]/DR<</Font<</F 5 0 R>>>>>>>>",
            "<</Type/Pages/Count 1/Kids[3 0 R]/MediaBox[0 0 300 300]>>",
            "<</Type/Page/Parent 2 0 R/Annots[4 0 R]>>",
            &field,
            "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>",
        ];
        document(Kind::Table, &b.map(text), "/Root 1 0 R")
    });
    let (new, _) = merged(&files.each_ref().map(|b| ("a", &b[..])));
    same_pages(&d, &files, &new);
    let mut s = Shown::open(&d.file("new.pdf", &new)).unwrap();
    let dark = [0, 1, 2].map(|n| s.page(n).unwrap().1.chunks(4).filter(|p| p[0] < 99).count());
    assert!(dark[0] > dark[2] && dark[2] > dark[1], "{dark:?}");
}

/// What a form says for all its fields holds for those too that it does not list, or lists nowhere.
#[test]
fn a_field_that_no_form_lists_keeps_what_its_form_says() {
    let d = Dir::new("defaults");
    let (font, sub) = ("/Type/Font/Subtype/Type1/BaseFont", "/FontDescriptor<</Type/FontDescriptor/FontName/ABCDEF+X/Flags 4>>");
    let form = |form: &str, base: &str, own: &str| {
        let b = [
            &format!("<</Type/Catalog/Pages 2 0 R/AcroForm<<{form}/DR<</Font<</F1 8 0 R>>>>>>>>")[..],
            "<</Type/Pages/Count 1/Kids[3 0 R]/MediaBox[0 0 300 300]>>",
            "<</Type/Page/Parent 2 0 R/Annots[4 0 R 5 0 R 6 0 R]>>",
            &format!("<</Type/Annot/Subtype/Widget/FT/Tx/T(a)/V(Jan)/Rect[20 20 280 90]/F 4{own}/P 3 0 R>>"),
            &format!("<</Type/Annot/Subtype/Widget/FT/Tx/T(b)/V(Petr)/Rect[20 110 280 180]/F 4/DA(/F1 20 Tf 1 0 0 rg)/Q 1>>"),
            "<</Type/Annot/Subtype/Widget/Parent 7 0 R/Rect[20 200 280 290]/F 4>>",
            "<</FT/Tx/T(c)/V(Pavel)/Kids[6 0 R]>>",
            &format!("<<{font}/{base}>>"),
        ];
        document(Kind::Table, &b.map(text), "/Root 1 0 R")
    };
    let own = form("/Fields[4 0 R 5 0 R 7 0 R]/DA(/F1 40 Tf 0 g)", &format!("ABCDEF+X{sub}"), "");
    let none = form("/Fields[]/DA(0 0 1 rg /F1 40 Tf)/Q 2", "Courier", "");
    let broken = form("/Fields[]/DA(0 0 1 rg /F1 40 Tf)/Q 2", "Courier", "/Parent 3 0 R");
    let some = form("/Fields[5 0 R]/DA(/F1 30 Tf 0 g)/Q 1", "Times-Roman", "");
    for files in [vec![&none], vec![&own, &none, &some], vec![&some, &own, &none], vec![&none, &some, &own], vec![&own, &broken]] {
        let (new, _) = merged(&files.iter().map(|b| ("a", &b[..])).collect::<Vec<_>>());
        same_pages(&d, &files.iter().map(|b| b.to_vec()).collect::<Vec<_>>(), &new);
        let (mut p, pages) = inside(&new);
        for (page, file) in pages.iter().zip(&files) {
            let base = if *file == &own { "/ABCDEF+X" } else if *file == &some { "/Times-Roman" } else { "/Courier" };
            for n in 0..3 {
                assert_eq!(font_of(&mut p, page, n), base, "{n}");
            }
        }
    }
    // Whether the viewer is to draw the fields counts for them too.
    let anew = form("/Fields[]/NeedAppearances true", "Courier", "");
    for (files, all) in [(vec![&anew, &anew], true), (vec![&anew, &none], false), (vec![&none, &anew], false)] {
        let (new, left) = merged(&files.iter().map(|b| ("a", &b[..])).collect::<Vec<_>>());
        assert_eq!(inside(&new).0.root("AcroForm.NeedAppearances"), all.to_string());
        for (file, left) in files.iter().zip(left) {
            assert_eq!(left.contains(&"NeedAppearances"), !all && *file == &anew);
        }
    }
    // A form without a field does not count.
    let mut b = book();
    b[0] = text("<</Pages 2 0 R/AcroForm<</Fields[]>>>>");
    let (new, left) = merged(&[("a", &anew), ("b", &document(Kind::Table, &b, "/Root 1 0 R"))]);
    assert_eq!((inside(&new).0.root("AcroForm.NeedAppearances"), left), ("true".into(), vec![vec![]; 2]));
}

/// The font that a viewer finds for note `n` of a page: by its DA, or that of a field above it.
fn font_of(p: &mut Inside, page: &str, n: usize) -> String {
    let mut at = p.at(page.as_bytes(), &format!("Annots.{n}"));
    while p.at(at.as_bytes(), "DA").is_empty() {
        at = p.at(at.as_bytes(), "Parent");
        assert!(!at.is_empty(), "no DA");
    }
    let da = meant(p.at(at.as_bytes(), "DA").as_bytes());
    let mut l = Lex(&da, 0);
    let font = std::iter::from_fn(|| Some(l.token()).filter(|t| !t.is_empty())).find(|t| t[0] == b'/').map(name).unwrap();
    p.root(&format!("AcroForm.DR.Font.{}.BaseFont", String::from_utf8(font).unwrap()))
}

/// A field may name a font that its form does not have. It does not get the one of another file, but for
/// the fonts that viewers know by their names.
#[test]
fn a_font_that_a_form_does_not_have_is_not_that_of_another_file() {
    let form = |fonts: &str, da: &str| {
        let b = [
            &format!("<</Type/Catalog/Pages 2 0 R/AcroForm<</Fields[4 0 R]/DR<</Font<<{fonts}>>>>>>>>")[..],
            "<</Type/Pages/Count 1/Kids[3 0 R]/MediaBox[0 0 300 300]>>",
            "<</Type/Page/Parent 2 0 R/Annots[4 0 R]>>",
            &format!("<</Type/Annot/Subtype/Widget/FT/Tx/T(a)/V(Jan)/Rect[20 100 280 180]/F 4/DA({da})/P 3 0 R>>"),
        ];
        document(Kind::Table, &b.map(text), "/Root 1 0 R")
    };
    let font = |name: &str, base: &str| format!("/{name}<</Type/Font/Subtype/Type1/BaseFont/{base}>>");
    let (da, own) = ("/F1 12 Tf 0 g", "ABCDEF+X/FontDescriptor<</Type/FontDescriptor/Flags 4>>");
    let (with, without, none) = (form(&font("F1", own), da), form(&font("G", "Courier"), da), form("", da));
    let zapf = [form(&font("ZaDb", "ZapfDingbats"), "/ZaDb 0 Tf"), form("", "/ZaDb 0 Tf")];
    for files in [vec![&with, &without, &none], vec![&without, &with, &none, &with], vec![&none, &without, &with]] {
        let (mut p, pages) = inside(&merged(&files.iter().map(|b| ("a", &b[..])).collect::<Vec<_>>()).0);
        for (page, file) in pages.iter().zip(&files) {
            assert_eq!(font_of(&mut p, page, 0), if *file == &with { "/ABCDEF+X" } else { "" });
        }
        assert_eq!(dict(p.root("AcroForm.DR.Font").as_bytes()).len(), if files.contains(&&without) { 2 } else { 1 });
    }
    for files in [[&zapf[0], &zapf[1]], [&zapf[1], &zapf[0]]] {
        let (mut p, pages) = inside(&merged(&files.map(|b| ("a", &b[..]))).0);
        for page in pages {
            assert_eq!((font_of(&mut p, &page, 0), p.at(page.as_bytes(), "Annots.0.DA")), ("/ZapfDingbats".into(), "(/ZaDb 0 Tf)".into()));
        }
    }
}

/// A font that every viewer has is another one when its code gives it other letters, as Czech forms do.
#[test]
fn a_standard_font_with_letters_of_its_own_stays() {
    let form = |coded: &str| {
        let b = [
            &format!("<</Type/Catalog/Pages 2 0 R/AcroForm<</Fields[4 0 R]/DR<</Font<</Helv<</Type/Font/Subtype/Type1/BaseFont/Helvetica{coded}>>>>>>>>>>")[..],
            "<</Type/Pages/Count 1/Kids[3 0 R]/MediaBox[0 0 300 300]>>",
            "<</Type/Page/Parent 2 0 R/Annots[4 0 R]>>",
            "<</Type/Annot/Subtype/Widget/FT/Tx/T(a)/V(Jan)/Rect[20 100 280 180]/F 4/DA(/Helv 12 Tf 0 g)/P 3 0 R>>",
            "<</Type/Encoding/Differences[232/ccaron 248/rcaron]>>",
        ];
        document(Kind::Table, &b.map(text), "/Root 1 0 R")
    };
    let (plain, win) = (form(""), form("/Encoding/WinAnsiEncoding"));
    let (czech, same, other) = (form("/Encoding 5 0 R"), form("/Name/Helv/Encoding<</Type/Encoding/Differences[232/ccaron 248/rcaron]>>"), form("/Encoding<</Differences[232/egrave]>>"));
    for files in [vec![&win, &czech], vec![&czech, &win], vec![&plain, &czech, &win, &same, &other, &czech, &plain]] {
        let (mut p, pages) = inside(&merged(&files.iter().map(|b| ("a", &b[..])).collect::<Vec<_>>()).0);
        for (page, file) in pages.iter().zip(&files) {
            let da = meant(p.at(page.as_bytes(), "Annots.0.DA").as_bytes());
            let font = String::from_utf8(name(Lex(&da, 0).token())).unwrap();
            let want = if [&czech, &same].contains(file) { "/ccaron" } else if *file == &other { "/egrave" } else { "" };
            assert_eq!(p.root(&format!("AcroForm.DR.Font.{font}.Encoding.Differences.1")), want, "{font}");
        }
        assert_eq!(dict(p.root("AcroForm.DR.Font").as_bytes()).len(), if files.len() == 2 { 2 } else { 3 });
    }
}

/// A little file must not become gigabytes before the last check refuses them, neither on the disk nor in memory.
#[test]
fn what_would_be_too_large_is_not_written() {
    let with = |notes: String, da: &str| {
        let mut b = rich();
        b[2] = text(&format!("<</Type/Page/Parent 2 0 R/Annots[{notes}]>>"));
        b.extend([text(&format!("({da})")), text("<</Type/Font/Subtype/Type1/BaseFont/Courier>>")]);
        b[8] = text("<</Fields[]/DR<</Font<</F 31 0 R>>>>>>");
        document(Kind::Table, &b, "/Root 1 0 R")
    };
    let first = document(Kind::Table, &rich(), "/Root 1 0 R");
    let add = |b: Vec<u8>, at: u64| {
        let mut doc = Doc::new(io::sink(), 2).unwrap();
        doc.add(&mut Pdf::open(first.clone(), GO).unwrap(), 0, "a").unwrap();
        doc.at = doc.at.max(at);
        doc.add(&mut Pdf::open(b, GO).unwrap(), 1, "b")
    };
    let small = with("10 0 R".into(), "/F 12 Tf");
    assert_eq!(add(small.clone(), 0), Ok(()));
    assert_eq!(add(small, 2 * ALL_MAX as u64 - 999), Err(large("the new file")));
    // Fields that say how they are written in the same long words: they pay for what becomes of these.
    let mut p = Pdf::open(with("<</Subtype/Widget/Rect[0 0 9 9]/DA 30 0 R>>".repeat(9), &"/F ".repeat(100_000)), GO).unwrap();
    p.budget = 9 << 20;
    let mut doc = Doc::new(io::sink(), 2).unwrap();
    doc.add(&mut Pdf::open(first, GO).unwrap(), 0, "a").unwrap();
    let r = doc.add(&mut p, 1, "b");
    assert_eq!(r, Err(large("too much work")), "{} MB for 9", doc.at >> 20);
}

/// The gate believes [`built`] where the engine is restless, so it has to see every kind of change.
#[test]
fn a_change_of_a_piece_is_seen() {
    let old = document(Kind::Stream(9), &rich(), "/Root 1 0 R");
    let compare = |new: Vec<u8>| -> Vec<Result<(), &'static str>> {
        let (mut p, mut q, mut known) = (Pdf::open(old.clone(), GO).unwrap(), Pdf::open(new, GO).unwrap(), HashMap::new());
        let (a, b) = (p.pages().unwrap(), q.pages().unwrap());
        let map = a.iter().copied().zip(b.iter().copied()).collect();
        (0..2).map(|i| built(&mut p, a[i], &mut q, b[i], &map, &mut known)).collect()
    };
    let (new, _) = merged(&[("a", &old)]);
    assert_eq!(compare(new.clone()), [Ok(()), Ok(())]);
    for (from, to, seen) in [("1 0 0 rg", "0 1 0 rg", "other data"), ("/Helvetica", "/Helvetic4", "another word"), ("[ 0 0 300 300 ]", "[ 0 0 300 301 ]", "another word"), ("[ 100 100 200 120 ]", "[ 100 100 200 121 ]", "another word"), ("(skryta)", "(skrytA)", "another word")] {
        let i = new.windows(from.len()).position(|w| w == from.as_bytes()).unwrap_or_else(|| panic!("{from}"));
        let mut other = new.clone();
        other[i..i + to.len()].copy_from_slice(to.as_bytes());
        assert!(compare(other).contains(&Err(seen)), "{to}");
    }
}

/// What the copy cannot take along whole is refused, never left out in silence.
#[test]
fn nothing_gets_lost_in_silence() {
    let root = "/Root 1 0 R";
    let merge = |b: Vec<u8>| Pdf::open(b, GO).and_then(|mut p| Doc::new(io::sink(), 1)?.add(&mut p, 0, "a"));
    // Keys after a pair that is none, in a page and in what it is drawn with.
    for (i, t) in [(7, "<</Type/Page/Parent 2 0 R/Contents 12 0 R 7/Rotate 90>>"), (7, "<</Type/Page/Parent 2 0 R/Contents 12 0 R/Rotate>>"), (8, "<</Type/Font/Subtype/Type1(x)/BaseFont/Helvetica>>")] {
        let mut b = book();
        b[i] = text(t);
        assert_eq!(merge(document(Kind::Table, &b, root)), Err(bad("a dictionary")), "{t}");
    }
    // Nothing where a dictionary could be is no mistake.
    let mut b = rich();
    b[5] = text("<</Type/Annot/Subtype/Link/Rect[0 0 9 9]/A 99 0 R/Dest 99 0 R>>");
    b[13] = text("null");
    assert_eq!(merge(document(Kind::Table, &b, root)), Ok(()));
    // Older tables that cannot be found.
    let old = document(Kind::Table, &book(), root);
    for prev in ["12.0", "9 0 R", "(x)"] {
        let b = append(old.clone(), Kind::Table, &[(9, text("<<>>"))], &format!("{root}/Prev {prev}"));
        assert_eq!(pages(b), Err(bad("a table")), "{prev}");
    }
    // A list of no files is no attachment.
    let mut b = rich();
    b[0] = text("<</Pages 2 0 R/Names<</EmbeddedFiles<</Names[]>>>>>>");
    let b = document(Kind::Table, &b, root);
    assert_eq!(merged(&[("a", &b), ("b", &b)]).1, vec![vec!["Sig"]; 2]);
}

fn no_step(_: usize, _: usize, _: &str) {}

#[test]
fn it_is_whole_and_replaces_nothing() {
    let d = Dir::new("write");
    let a = d.file("a.pdf", &document(Kind::Table, &book(), "/Root 1 0 R"));
    let b = d.file("Podpis\u{e1}n.pdf", &document(Kind::Stream(9), &rich(), "/Root 1 0 R"));
    let there = d.file("Slou\u{10d}en\u{e9}.pdf", b"mine");
    let steps = std::cell::RefCell::new(Vec::new());
    let made = write(&[a.clone(), b.clone(), a.clone()], &there, &|i, n, name| steps.borrow_mut().push(format!("{i}/{n} {name}")), GO).unwrap();
    assert_eq!(steps.into_inner(), ["0/3 a.pdf", "1/3 Podpis\u{e1}n.pdf", "2/3 a.pdf", "3/3 Slou\u{10d}en\u{e9}.pdf"]);
    assert_eq!(made.left, [(1, "CO"), (1, "EmbeddedFiles"), (1, "Sig")].into());
    assert_eq!(made.path, d.0.join("Slou\u{10d}en\u{e9} (2).pdf"));
    assert_eq!(std::fs::read(&there).unwrap(), b"mine");
    assert_eq!(look(&made.path, GO), Ok(12));
    assert_eq!(d.names().len(), 4, "{:?}", d.names());
    // The sources are free and as they were.
    std::fs::rename(&a, d.0.join("c.pdf")).unwrap();
}

/// The drive of the new file may be busy with it: whoever waits for the drives gets to wait for that one too.
#[test]
fn a_drive_that_takes_a_break_costs_no_result() {
    let d = Dir::new("break");
    let a = d.file("a.pdf", &document(Kind::Table, &book(), "/Root 1 0 R"));
    let busy = || {
        crate::fsys::HANGS.set(1);
        false
    };
    let made = write(&[a.clone(), a], &d.0.join("new.pdf"), &|_, _, _| crate::fsys::HANGS.set(0), &busy);
    crate::fsys::HANGS.set(0);
    assert_eq!(made.map(|m| m.path), Ok(d.0.join("new.pdf")));
}

#[test]
fn a_failure_leaves_nothing() {
    let d = Dir::new("fail");
    let good = d.file("a.pdf", &document(Kind::Table, &book(), "/Root 1 0 R"));
    let locked = d.file("b.pdf", &document(Kind::Table, &book(), "/Root 1 0 R/Encrypt<<>>"));
    let target = d.0.join("new.pdf");
    let before = d.names();
    assert_eq!(write(&[good.clone(), locked.clone()], &target, &no_step, GO).unwrap_err(), (1, Unfit("zabezpe\u{10d}en\u{e9}", "Encrypt")));
    assert_eq!(write(&[good.clone(), d.0.join("gone.pdf")], &target, &no_step, GO).unwrap_err(), (1, bad("the disk")));
    // The user stops at each of the places where it asks.
    for after in [0, 1, 2, 3, 5, 8] {
        let asked = std::cell::Cell::new(0);
        let stop = || asked.replace(asked.get() + 1) >= after;
        match write(&[good.clone(), good.clone()], &target, &no_step, &stop) {
            Err((_, Failed::Stopped)) => assert_eq!(d.names(), before),
            Ok(m) => std::fs::remove_file(m.path).unwrap(),
            e => panic!("{e:?}"),
        }
    }
    assert_eq!(write(&[good.clone()], &d.0.join("no/new.pdf"), &no_step, GO).unwrap_err(), (1, Failed::Target(3)));
    assert_eq!(d.names(), before);
}

#[test]
fn a_file_says_what_it_is() {
    let d = Dir::new("says");
    assert_eq!(look(&d.file("a.pdf", &document(Kind::Both, &book(), "/Root 1 0 R")), GO), Ok(5));
    assert_eq!(look(&d.file("b.pdf", b"nothing"), GO), Err(bad("no header")));
    assert_eq!(look(&d.file("c.pdf", b""), GO), Err(bad("no header")));
    assert_eq!(look(&d.0.join("gone.pdf"), GO), Err(bad("the disk")));
    assert_eq!(look(&d.0, GO), Err(bad("the disk")));
    let big = d.0.join("big.pdf");
    File::create(&big).unwrap().set_len((512 << 20) + 1).unwrap();
    assert_eq!(look(&big, GO), Err(large("the file")));
}

/// All PDFs of the folder in FM_PDF_DIR look the same after a merge, and nearly all can be read.
/// They are somebody's own: only numbers come out, no name, no text and no picture of them, and
/// what is made of them is gone after each one. A slow machine does it in parts: FM_PDF_FROM is the
/// number of the first file, FM_PDF_COUNT how many, FM_PDF_MINUTES when to begin no other, and
/// FM_PDF_PAGES how many pages of each are drawn.
#[test]
#[ignore = "needs a folder of documents"]
fn real_documents_stay_as_they_were() {
    let Some(from) = std::env::var_os("FM_PDF_DIR") else { panic!("FM_PDF_DIR says where they are") };
    // A message could quote what it is about.
    std::panic::set_hook(Box::new(|i| eprintln!("panic at line {}", i.location().map_or(0, |l| l.line()))));
    let (mut files, mut dirs, mut counts) = (Vec::new(), vec![PathBuf::from(from)], std::collections::BTreeMap::<String, usize>::new());
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let Ok(m) = e.metadata() else { continue };
            let pdf = e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("pdf"));
            match (m.is_dir(), m.file_attributes()) {
                // No way out of the folder.
                (true, a) if a & 0x400 == 0 => dirs.push(e.path()),
                (false, a) if pdf && fm_fs::attrs::is_cloud_placeholder(a) => *counts.entry("skipped: only online".into()).or_default() += 1,
                (false, _) if pdf && m.is_file() => files.push(e.path()),
                _ => {}
            }
        }
    }
    // Always of one name: what is left of a run that went with the power goes now.
    let d = Dir(std::env::temp_dir().join("fm-merge-real"));
    let _ = std::fs::remove_dir_all(&d.0);
    std::fs::create_dir(&d.0).unwrap();
    eprintln!("{} files", files.len());
    let before = document(Kind::Stream(9), &rich(), "/Root 1 0 R");
    let number = |key| std::env::var(key).ok().and_then(|n| n.parse::<usize>().ok());
    let (begin, first, mut done) = (std::time::Instant::now(), number("FM_PDF_FROM").unwrap_or(0), 0);
    let (minutes, draw) = (number("FM_PDF_MINUTES").unwrap_or(usize::MAX), number("FM_PDF_PAGES").unwrap_or(usize::MAX));
    for (i, path) in files.iter().enumerate().skip(first).take(number("FM_PDF_COUNT").unwrap_or(usize::MAX)) {
        if begin.elapsed().as_secs() as usize / 60 >= minutes {
            break;
        }
        done += 1;
        let stamp = || std::fs::symlink_metadata(path).map(|m| (m.file_size(), m.last_write_time())).ok();
        let (old, new) = (stamp(), d.0.join("new.pdf"));
        let found = std::panic::catch_unwind(|| real_document(path, &before, &new, draw)).unwrap_or(vec![("a panic".into(), 1)]);
        for (what, n) in found.into_iter().chain((new.exists()).then_some(("the result was not deleted".into(), 1))).chain((stamp() != old).then_some(("the source changed".into(), 1))) {
            *counts.entry(what).or_default() += n;
        }
        if done % 20 == 0 {
            eprintln!("{first} to {}: {counts:#?}", i + 1);
        }
    }
    counts.insert("different programs that wrote them".into(), PROGRAMS.lock().unwrap().len());
    eprintln!("in all {first} to {}: {counts:#?}", first + done);
    let of = |what: &str| counts.get(what).copied().unwrap_or(0);
    for never in ["a panic", "a page looks different", "other pages", "other page numbers", "the result was not deleted", "the source changed"] {
        assert_eq!(of(never), 0);
    }
    // Where the engine is restless, only the pieces of a page can say that it is the same.
    assert!(!counts.keys().any(|k| k.starts_with("a page is built otherwise")));
    assert!(of("readable") * 100 >= done * 95);
}

#[test]
fn the_gate_leaves_nothing_of_a_document() {
    let d = Dir::new("passing");
    let (path, b) = (d.0.join("new.pdf"), document(Kind::Table, &book(), "/Root 1 0 R"));
    let f = passing(&path, &b);
    let mut s = Shown::open(&path).unwrap();
    assert!(s.pages() == 5 && s.page(4).is_some());
    assert_eq!(std::fs::read(&path).unwrap(), b);
    drop((s, f));
    assert_eq!(d.names(), [""; 0]);
}

/// What there is to count about one document. The pages of `before` stand in front of its own.
fn real_document(path: &Path, before: &[u8], new: &Path, draw: usize) -> Vec<(String, usize)> {
    let one = |what: &str| (what.to_owned(), 1);
    let mut old = Shown::open(path);
    let windows = if old.is_ok() { "opens" } else { "does not open" };
    let merge = || -> Res<(usize, Vec<u8>)> {
        let mut doc = Doc::new(Vec::new(), 2)?;
        doc.add(&mut Pdf::open(before.to_vec(), GO)?, 0, "a")?;
        let mut pdf = Pdf::open(read(path, FILE_MAX, GO)?, GO)?;
        let pages = pdf.pages()?.len();
        doc.add(&mut pdf, 1, "b")?;
        doc.finish()?;
        Ok((pages, doc.to))
    };
    let (pages, b) = match merge() {
        Ok(r) => r,
        Err(e) => return vec![one("not readable"), one(&format!("{e:?}, Windows {windows}"))],
    };
    // Its pieces are compared by our own reader, and what there is in it is counted.
    let (mut p, mut q) = (Pdf::open(read(path, FILE_MAX, GO).unwrap(), GO).unwrap(), Pdf::open(b.clone(), GO).unwrap());
    let (mut all, mut known) = (vec![one("readable")], HashMap::new());
    all.extend(kinds(&mut p).unwrap_or(vec![one("what is in it cannot be counted")]));
    let (olds_numbers, news) = (p.pages().unwrap(), q.pages().unwrap()[2..].to_vec());
    let map: HashMap<u32, u32> = olds_numbers.iter().copied().zip(news.iter().copied()).collect();
    for n in 0..pages {
        all.push(one(&built(&mut p, olds_numbers[n], &mut q, news[n], &map, &mut known).map_or_else(|e| format!("a page is built otherwise: {e}"), |_| "pages built of the same pieces".into())));
    }
    // Without a list they are counted from 1.
    let numbers = |b: &[u8], n: usize| Some(labels(b)).filter(|l| !l.is_empty()).unwrap_or_else(|| (1..=n).map(|n| n.to_string()).collect());
    let (was, is) = (numbers(&p.b, pages), numbers(&b, pages + 2));
    all.push((format!("documents with {}", if was.iter().zip(1..).all(|(l, n)| *l == n.to_string()) { "plain page numbers" } else { "page numbers of their own" }), 1));
    let same = is[2..] == was || is.iter().zip(1..).all(|(l, n)| *l == n.to_string()) && was.iter().zip(1..).all(|(l, n)| *l == n.to_string());
    all.extend((!same).then_some(one("other page numbers")));
    let _passing = passing(new, &b);
    let Ok(old) = &mut old else { return [all, vec![one("only we can read it")]].concat() };
    let Ok(mut new) = Shown::open(new) else { return [all, vec![one("other pages"), one("Windows does not open the result")]].concat() };
    if old.pages() != pages || new.pages() != pages + 2 || new.sizes[4..] != old.sizes {
        return [all, vec![one("other pages")]].concat();
    }
    // The engine does not draw every page the same each time, so a second process draws the old
    // document too: how often that one differs is how often a page differs without any merge.
    let Ok(mut again) = Shown::open(path) else { return [all, vec![one("the old one opens only once")]].concat() };
    let (mut same, mut dark, mut restless, mut control, mut with) = (0, 0, 0, 0, HashSet::new());
    for n in 0..pages.min(draw) {
        let (a, b, c) = (old.page(n), new.page(n + 2), again.page(n));
        control += (a != c) as usize;
        if a == b {
            *(if a.is_some() { &mut same } else { &mut dark }) += 1;
            continue;
        }
        // How far are the pictures of the old one from each other, and how near does one of the new
        // page come to them?
        let olds: Vec<_> = (0..6).flat_map(|_| [old.page(n), again.page(n)]).chain([a, c]).collect();
        let news: Vec<_> = (0..6).map(|_| new.page(n + 2)).chain([b]).collect();
        let most = |v: &[Option<(usize, Vec<u8>)>]| v.iter().flat_map(|a| v.iter().map(|b| apart(a, b))).max().unwrap();
        let (own, own_new) = (most(&olds), most(&news));
        let other = olds.iter().flat_map(|a| news.iter().map(|b| apart(a, b))).min().unwrap();
        let size = |n: u64| n.next_power_of_two();
        if other > own {
            all.push(one("a page looks different"));
            all.push(one(&format!("such a page: up to {} bytes and {} levels, the old one by itself {} and {}, the new one by itself {} and {}", size(other.0), size(other.1), size(own.0), size(own.1), size(own_new.0), size(own_new.1))));
            all.extend(facts(&mut p, olds_numbers[n]).into_iter().map(|f| (format!("such a page has {f}"), 1)));
            continue;
        }
        restless += 1;
        with.extend(facts(&mut p, olds_numbers[n]));
        all.push(one(if other == (0, 0) { "restless: a picture of the new page is a picture of the old one" } else { "restless: the new page is as near as the pictures of the old one" }));
        all.extend((own == (0, 0)).then_some(one("restless: only pictures of the new page differed among themselves")));
        all.push(one(&format!("restless: up to {} levels apart in the old one", size(own.1))));
        all.push(one(&format!("restless: the new one nearest by {} bytes and {} levels", size(other.0), size(other.1))));
    }
    all.push(("control: pages that two openings of the old document draw differently".into(), control));
    all.extend(with.into_iter().map(|f| (format!("documents with a restless page that has {f}"), 1)));
    all.extend([("pages alike".into(), same), ("pages Windows cannot draw".into(), dark), ("pages it draws otherwise each time".into(), restless), ("documents with those".into(), (restless > 0) as usize)]);
    all.push(("pages not drawn".into(), pages.saturating_sub(draw)));
    all
}

/// How many bytes of two pictures differ, and by how much at most.
fn apart(a: &Option<(usize, Vec<u8>)>, b: &Option<(usize, Vec<u8>)>) -> (u64, u64) {
    match (a, b) {
        (Some(a), Some(b)) => a.1.iter().zip(&b.1).map(|(a, b)| a.abs_diff(*b) as u64).fold((0, 0), |s, d| (s.0 + (d > 0) as u64, s.1.max(d))),
        (None, None) => (0, 0),
        _ => (1 << 40, 255),
    }
}

/// What a page is drawn with: which of these words of the format are in its resources, no other word.
fn facts(p: &mut Pdf, page: u32) -> HashSet<&'static str> {
    const WORDS: &[&str] = &[
        "SMask", "BM", "ca", "CA", "Shading", "Pattern", "PatternType", "DCTDecode", "JPXDecode", "JBIG2Decode", "CCITTFaxDecode", "FlateDecode", "ImageMask", "Mask", "Interpolate", "Type3", "Type0", "TrueType", "Type1", "MMType1", "CIDFontType0",
        "CIDFontType2", "FontFile", "FontFile2", "FontFile3", "ICCBased", "DeviceCMYK", "DeviceRGB", "DeviceGray", "Separation", "DeviceN", "Indexed", "Lab", "CalRGB", "TR", "HT", "Matte", "Luminosity", "Multiply", "Image", "Form", "Transparency",
    ];
    p.budget = usize::MAX;
    let page = p.load(page).unwrap().0;
    let (mut all, mut seen, mut todo) = (HashSet::new(), HashSet::new(), vec![inherited(p, &page, "Resources")]);
    all.extend(["Annots", "Rotate", "Group"].into_iter().filter(|k| !get(&page, k).is_empty()));
    while let Some(v) = todo.pop() {
        let mut l = Lex(&v, 0);
        while let t @ [_, ..] = l.item() {
            if let Some(n) = reference(t).filter(|n| seen.insert(*n)) {
                todo.push(p.load(n).map(|o| o.0).unwrap_or_default());
            } else if t[0] == b'/' {
                all.extend(WORDS.iter().filter(|w| name(t) == w.as_bytes()));
            }
        }
    }
    all
}

/// Whether page `a` is built of the same pieces as page `b` of the new document, whatever numbers
/// these have: that the engine draws a page otherwise each time cannot hide a difference here.
/// `known` are the pieces compared so far.
fn built(old: &mut Pdf, a: u32, new: &mut Pdf, b: u32, pages: &HashMap<u32, u32>, known: &mut HashMap<u32, u32>) -> Result<(), &'static str> {
    (old.budget, new.budget) = (usize::MAX, usize::MAX);
    let unread = |_| "a piece cannot be read";
    let (x, y) = (old.load(a).map_err(unread)?.0, new.load(b).map_err(unread)?.0);
    let mut todo = Vec::new();
    for key in ["Contents", "Resources", "MediaBox", "CropBox", "BleedBox", "TrimBox", "ArtBox", "Rotate", "UserUnit", "Group"] {
        todo.push((inherited(old, &x, key), inherited(new, &y, key)));
    }
    let (x, y) = (old.find(&x, "Annots").map_err(unread)?, new.find(&y, "Annots").map_err(unread)?);
    let (x, y) = (array(&x), array(&y));
    if x.len() != y.len() {
        return Err("other notes");
    }
    for (x, y) in x.into_iter().zip(y) {
        let (x, y) = (old.real(x).map_err(unread)?, new.real(y).map_err(unread)?);
        for key in ["Subtype", "Rect", "F", "AP", "AS", "OC", "C", "BS", "BE", "Border", "MK", "QuadPoints", "InkList", "Vertices", "L", "LE", "IC", "CA", "DS", "RC", "Contents", "Q", "FT", "Ff", "Opt", "MaxLen"] {
            todo.push((get(&x, key).to_vec(), get(&y, key).to_vec()));
        }
    }
    while let Some((x, y)) = todo.pop() {
        let (mut l, mut m) = (Lex(&x, 0), Lex(&y, 0));
        loop {
            let (s, t) = (l.item(), m.item());
            let (s, t) = match (reference(s), reference(t)) {
                (Some(s), Some(t)) => (s, t),
                _ if s != t => return Err("another word"),
                _ if s.is_empty() => break,
                _ => continue,
            };
            if let Some(page) = pages.get(&s) {
                if *page != t {
                    return Err("another page");
                }
                continue;
            }
            match known.insert(s, t) {
                Some(before) if before == t => continue,
                Some(_) => return Err("one piece became two"),
                None => {}
            }
            let (o, n) = (old.load(s).map_err(unread)?, new.load(t).map_err(unread)?);
            if o.1.is_some() != n.1.is_some() {
                return Err("a stream and no stream");
            }
            if o.1.is_none() {
                todo.push((o.0, n.0));
                continue;
            }
            let (i, j) = (old.data(&o).map_err(unread)?, new.data(&n).map_err(unread)?);
            if old.b[i] != new.b[j] {
                return Err("other data");
            }
            // The length is written into the stream, last.
            let rest = |t: &[u8]| dict(t).into_iter().filter(|e| name(e.0) != b"Length").flat_map(|e| [e.0, e.1]).flat_map(|v| [v, b" "].concat()).collect::<Vec<_>>();
            todo.push((rest(&o.0), rest(&n.0)));
        }
    }
    Ok(())
}

/// What a page or one of the nodes above it says under a key.
fn inherited(p: &mut Pdf, page: &[u8], key: &str) -> Vec<u8> {
    let mut o = page.to_vec();
    for _ in 0..DEPTH_MAX {
        let v = get(&o, key);
        if !v.is_empty() {
            return v.to_vec();
        }
        o = p.find(&o, "Parent").unwrap_or_default();
    }
    Vec::new()
}

/// Only how many they are is told.
static PROGRAMS: std::sync::Mutex<BTreeSet<Vec<u8>>> = std::sync::Mutex::new(BTreeSet::new());

/// What there is in a document that a merge has to deal with: how many of each kind.
fn kinds(p: &mut Pdf) -> Res<Vec<(String, usize)>> {
    p.budget = usize::MAX;
    let (root, pages) = (p.catalog.clone(), p.pages()?);
    let mut all = Vec::new();
    // How it says where its objects are, and which program wrote it, for a count of how many.
    let start = p.b.windows(9).rposition(|w| w == b"startxref").and_then(|i| int(Lex(&p.b, i + 9).token()));
    let (mut next, mut seen, mut program) = (start, HashSet::new(), Vec::new());
    while let Some(at) = next.filter(|at| seen.insert(*at)) {
        let is_table = p.lex(at).token() == b"xref";
        let (trailer, rows) = p.section(at)?;
        all.push((if is_table { "tables" } else { "tables in a stream" }.into(), 1));
        all.extend(rows.iter().any(|r| matches!(r.1, Some((1.., _)))).then_some(("tables with objects in streams".into(), 1)));
        all.extend((!get(&trailer, "XRefStm").is_empty()).then_some(("tables for old and new readers".into(), 1)));
        if program.is_empty() {
            let info = p.find(&trailer, "Info")?;
            program = [meant(&p.find(&info, "Creator")?), meant(&p.find(&info, "Producer")?)].concat();
        }
        next = int(get(&trailer, "Prev"));
    }
    all.extend((seen.len() > 1).then_some(("documents: changed later or in parts".into(), 1)));
    PROGRAMS.lock().unwrap().insert(program);
    let form = p.find(&root, "AcroForm")?;
    let (names, layers) = (p.find(&root, "Names")?, p.find(&root, "OCProperties")?);
    let view = p.find(&layers, "D")?;
    for (of, d, keys) in [
        ("document", &root, &["AcroForm", "OCProperties", "Outlines", "Dests", "OutputIntents", "PageLabels", "StructTreeRoot", "AF"][..]),
        ("form", &form, &["DR", "NeedAppearances", "XFA"]),
        ("layers", &view, &["BaseState", "OFF", "AS", "RBGroups"]),
        ("names", &names, &["Dests", "EmbeddedFiles", "JavaScript"]),
    ] {
        all.extend(keys.iter().filter(|k| !get(d, k).is_empty()).map(|k| (format!("documents: {of} {k}"), 1)));
    }
    all.extend((get(&form, "NeedAppearances") == b"true").then_some(("documents: NeedAppearances true".into(), 1)));
    all.extend(reference(get(&root, "Pages")).is_none().then_some(("documents: the page tree lies in the catalog".into(), 1)));
    let files = p.leaves(get(&names, "EmbeddedFiles"))?;
    let some = files.iter().any(|f| !array(get(&f.1, "Names")).is_empty());
    all.extend((!get(&names, "EmbeddedFiles").is_empty() && !some).then_some(("documents: EmbeddedFiles without one".into(), 1)));
    // Places by name: found as they are written, found only by what they mean, or nowhere.
    let mut places: HashSet<Vec<u8>> = dict(&p.find(&root, "Dests")?).into_iter().map(|e| e.0.to_vec()).collect();
    for (_, leaf) in p.leaves(get(&names, "Dests"))? {
        places.extend(array(&p.find(&leaf, "Names")?).chunks_exact(2).map(|e| e[0].to_vec()));
    }
    let meanings: HashSet<Vec<u8>> = places.iter().map(|n| meant(n)).collect();
    let mut count = std::collections::BTreeMap::<&str, usize>::new();
    for n in pages {
        let page = p.load(n)?.0;
        for a in array(&p.find(&page, "Annots")?) {
            if reference(a).is_none() {
                *count.entry("notes written into the page").or_default() += 1;
            }
            let a = p.real(a)?;
            let action = p.find(&a, "A")?;
            if get(&a, "Subtype") == b"/Widget" && get(&a, "AP").is_empty() {
                *count.entry("fields without a look").or_default() += 1;
            }
            if get(&action, "S") == b"/GoToR" {
                *count.entry("links into another file").or_default() += 1;
                continue;
            }
            for to in [get(&a, "Dest"), get(&action, "D")] {
                let to = p.real(to)?;
                if matches!(to.first(), Some(b'(' | b'<' | b'/')) {
                    let how = if places.contains(&to) { "links by name" } else if meanings.contains(&meant(&to)) { "links by a name that is written otherwise" } else { "links by a name that is nowhere" };
                    *count.entry(how).or_default() += 1;
                }
            }
        }
    }
    all.extend(count.into_iter().flat_map(|(k, n)| [(k.to_owned(), n), (format!("documents: {k}"), 1)]));
    Ok(all)
}

/// A fault of fm's own while a file is read: what was written so far goes, and it is an error like any
/// other, of that file.
#[test]
fn a_breakdown_leaves_nothing() {
    let _com = crate::picture::tests::com();
    let d = Dir::new("panic");
    let items = ["a.pdf", "b.pdf"].map(|n| d.file(n, &document(KINDS[0], &book(), "/Root 1 0 R")));
    for at in [1, 2] {
        let step = |i: usize, _: usize, _: &str| assert!(i != at, "for a test");
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| write(&items, &d.0.join("x.pdf"), &step, GO).map(|m| m.path)));
        assert_eq!(d.names(), ["a.pdf", "b.pdf"], "{at}");
        assert_eq!(r.unwrap(), Err((at, Unfit(BAD, "a panic"))));
    }
}
