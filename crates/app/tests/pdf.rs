//! `fm --read-pdf` (src/pdf/engine.rs) with documents these tests write themselves.
#![cfg(all(windows, debug_assertions))]
#[path = "../src/helper.rs"]
mod helper;

use helper::{Child, Frame, Lent};
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Security::*;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::FSCTL_SET_SPARSE;
use windows::Win32::System::Threading::*;

/// For what must come: this machine may be busy with other work for minutes.
const LONG: Duration = Duration::from_secs(300);
const OK: u8 = 0;
const PASSWORD: u8 = 1;
const DAMAGED: u8 = 2;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("fm-pdf-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    fn file(&self, name: &str, b: &[u8]) -> PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, b).unwrap();
        p
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Pages of a width, a height (points) and what is drawn on them; `more` goes to the trailer.
fn pdf(pages: &[(u32, u32, &str)], more: &str) -> Vec<u8> {
    let kids: Vec<_> = (0..pages.len()).map(|i| format!("{} 0 R", 3 + 2 * i)).collect();
    let mut objects = vec!["<</Type/Catalog/Pages 2 0 R>>".into(), format!("<</Type/Pages/Count {}/Kids[{}]>>", pages.len(), kids.join(" "))];
    for (i, (w, h, draw)) in pages.iter().enumerate() {
        objects.push(format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 {w} {h}]/Contents {} 0 R/Resources<<>>>>", 4 + 2 * i));
        objects.push(format!("<</Length {}>>stream\n{draw}\nendstream", draw.len()));
    }
    let (mut b, mut at) = (b"%PDF-1.7\n".to_vec(), Vec::new());
    for (i, o) in objects.iter().enumerate() {
        at.push(b.len());
        b.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).bytes());
    }
    let xref = b.len();
    b.extend(format!("xref\n0 {}\n0000000000 65535 f \n", at.len() + 1).bytes());
    b.extend(at.iter().flat_map(|a| format!("{a:010} 00000 n \n").into_bytes()));
    b.extend(format!("trailer\n<</Size {}/Root 1 0 R{more}>>\nstartxref\n{xref}\n%%EOF\n", at.len() + 1).bytes());
    b
}

/// A black square in the lower left quarter.
const QUARTER: &str = "0 0 100 100 re f";

/// So many curves that drawing them takes seconds.
fn slow() -> String {
    let mut x = 1u32;
    let mut n = || {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        20 + (x >> 16) % 560
    };
    (0..400_000).map(|_| format!("{} {} m {} {} {} {} {} {} c S\n", n(), n(), n(), n(), n(), n(), n(), n())).collect()
}

fn child() -> Child {
    let mut c = Child::start("--read-pdf", Some(2 << 30)).unwrap();
    assert_eq!(c.ask("ready", LONG, || true), Ok((OK, Vec::new())));
    c
}

fn lend(c: &Child, p: &Path) -> Lent {
    let m = std::fs::metadata(p).unwrap();
    c.lend(p, m.file_size(), m.last_write_time()).unwrap()
}

fn open(c: &mut Child, p: &Path) -> Frame {
    let l = lend(c, p);
    c.ask(&format!("open {}", l.handle()), LONG, || true).unwrap()
}

/// Width and height of each page.
fn sizes(c: &mut Child, p: &Path) -> Vec<(f32, f32)> {
    let (status, b) = open(c, p);
    assert_eq!(status, OK, "{p:?}");
    let one = |b: &[u8]| f32::from_le_bytes(b.try_into().unwrap());
    b.chunks_exact(8).map(|b| (one(&b[..4]), one(&b[4..]))).collect()
}

fn page(c: &mut Child, p: &Path, n: u32, size: [u32; 2], part: [u32; 4]) -> Frame {
    let file = lend(c, p);
    let ([w, h], [l, t, r, b]) = (size, part);
    c.ask(&format!("page {} {n} {w} {h} {l} {t} {r} {b}", file.handle()), LONG, || true).unwrap()
}

/// The pixels of a part, as BGRA.
fn pixels(c: &mut Child, p: &Path, n: u32, size: [u32; 2], part: [u32; 4]) -> Vec<[u8; 4]> {
    let (status, b) = page(c, p, n, size, part);
    let (w, h) = (part[2] - part[0], part[3] - part[1]);
    assert_eq!((status, &b[..4], &b[4..8]), (OK, &w.to_le_bytes()[..], &h.to_le_bytes()[..]));
    assert_eq!(b.len(), 8 + (w * h * 4) as usize);
    b[8..].chunks_exact(4).map(|p| p.try_into().unwrap()).collect()
}

const WHITE: [u8; 4] = [255; 4];
const BLACK: [u8; 4] = [0, 0, 0, 255];

#[test]
fn pages_have_their_sizes_and_their_pictures() {
    let d = Dir::new("pages");
    let p = d.file("a.pdf", &pdf(&[(200, 200, QUARTER), (300, 150, ""), (200, 200, "1 0 0 rg 0 0 200 200 re f")], ""));
    let mut c = child();
    let s = sizes(&mut c, &p);
    // Points to DIPs.
    for (got, want) in s.iter().zip([(200.0, 200.0), (300.0, 150.0), (200.0, 200.0)]) {
        assert!((got.0 - want.0 * 96.0 / 72.0).abs() < 0.5 && (got.1 - want.1 * 96.0 / 72.0).abs() < 0.5, "{got:?}");
    }
    assert_eq!(s.len(), 3);
    let px = pixels(&mut c, &p, 0, [100, 100], [0, 0, 100, 100]);
    assert_eq!((px[10 * 100 + 10], px[90 * 100 + 10], px[90 * 100 + 90]), (WHITE, BLACK, WHITE));
    assert!(pixels(&mut c, &p, 1, [60, 30], [0, 0, 60, 30]).iter().all(|p| *p == WHITE));
    assert!(pixels(&mut c, &p, 2, [50, 50], [0, 0, 50, 50]).iter().all(|p| *p == [0, 0, 255, 255]));
    // There is none, and the others go on.
    assert_eq!(page(&mut c, &p, 3, [50, 50], [0, 0, 50, 50]).0, DAMAGED);
    assert_eq!(page(&mut c, &p, 0, [0, 0], [0, 0, 0, 0]).0, DAMAGED);
    assert_eq!(pixels(&mut c, &p, 0, [10, 10], [0, 0, 10, 10]).len(), 100);
}

/// Zoomed in only a part is drawn; it must lie exactly over the same part of the whole.
#[test]
fn a_cut_out_is_that_part_of_the_page() {
    let d = Dir::new("part");
    let draw = "0 0 100 100 re f 3 w 10 190 m 190 10 l S 0.5 w 20 20 160 160 re S 0 0.4 0.8 rg 120 120 m 180 120 l 150 180 l f";
    let p = d.file("a.pdf", &pdf(&[(200, 200, draw)], ""));
    let mut c = child();
    sizes(&mut c, &p);
    let (n, [l, t, r, b]) = (800, [130, 210, 610, 700]);
    let whole = pixels(&mut c, &p, 0, [n, n], [0, 0, n, n]);
    let part = pixels(&mut c, &p, 0, [n, n], [l, t, r, b]);
    let far = (t..b).flat_map(|y| (l..r).map(move |x| (x, y))).zip(&part).filter(|((x, y), px)| whole[(y * n + x) as usize].iter().zip(*px).any(|(a, b)| a.abs_diff(*b) > 24)).count();
    assert!(far * 1000 < part.len(), "{far} of {} pixels differ", part.len());
    assert!(part.iter().any(|p| *p == BLACK) && part.iter().any(|p| *p == WHITE));
}

#[test]
fn documents_that_cannot_be_opened_say_why() {
    let d = Dir::new("why");
    let good = pdf(&[(200, 200, QUARTER)], "");
    let id = "0123456789abcdef0123456789abcdef";
    let key = |n: usize| "5a".repeat(n);
    let old = format!("/ID[<{id}><{id}>]/Encrypt<</Filter/Standard/V 1/R 2/O<{}>/U<{}>/P -4>>", key(32), key(32));
    let new = format!(
        "/ID[<{id}><{id}>]/Encrypt<</Filter/Standard/V 5/R 6/Length 256/O<{}>/U<{}>/OE<{}>/UE<{}>/Perms<{}>/P -4/CF<</StdCF<</CFM/AESV3/AuthEvent/DocOpen/Length 32>>>>/StmF/StdCF/StrF/StdCF>>",
        key(48), key(48), key(32), key(32), key(16)
    );
    let mut c = child();
    for (name, bytes, status) in [
        ("heslo.pdf", pdf(&[(200, 200, QUARTER)], &old), PASSWORD),
        ("nové heslo.pdf", pdf(&[(200, 200, QUARTER)], &new), PASSWORD),
        ("useknutý.pdf", good[..good.len() / 2].to_vec(), DAMAGED),
        ("prázdný.pdf", Vec::new(), DAMAGED),
        ("text.pdf", b"Tohle neni PDF. ".repeat(100), DAMAGED),
        ("nuly.pdf", vec![0; 100_000], DAMAGED),
    ] {
        let p = d.file(name, &bytes);
        assert_eq!(open(&mut c, &p).0, status, "{name}");
        // What was open before is gone too.
        assert_eq!(page(&mut c, &p, 0, [10, 10], [0, 0, 10, 10]).0, DAMAGED, "{name}");
    }
    let p = d.file("dobrý.pdf", &good);
    assert_eq!(sizes(&mut c, &p).len(), 1);
}

/// What fm does to the file afterwards: each needs that nobody has it open.
fn all_goes(d: &Dir, p: &Path) {
    drop(File::options().read(true).write(true).share_mode(0).open(p).unwrap());
    let (dir, moved) = (p.parent().unwrap(), d.0.join("přejmenovaná"));
    std::fs::rename(dir, &moved).unwrap();
    let p = moved.join(p.file_name().unwrap());
    let q = p.with_extension("jiná");
    std::fs::rename(&p, &q).unwrap();
    std::fs::remove_file(&q).unwrap();
    std::fs::remove_dir(&moved).unwrap();
}

fn in_folder(d: &Dir, b: &[u8]) -> PathBuf {
    std::fs::create_dir(d.0.join("složka")).unwrap();
    d.file(r"složka\soubor.pdf", b)
}

/// The document stays open in the engine, the file does not.
#[test]
fn between_requests_the_file_is_free() {
    let d = Dir::new("between");
    let pages: Vec<_> = (0..300).map(|_| (200, 200, QUARTER)).collect();
    let bytes = pdf(&pages, "");
    let p = in_folder(&d, &bytes);
    let mut c = child();
    assert_eq!(sizes(&mut c, &p).len(), 300);
    let first = pixels(&mut c, &p, 0, [100, 100], [0, 0, 100, 100]);
    all_goes(&d, &p);
    // Back again, lent again: a page that was never read comes from the document opened before.
    let p = in_folder(&d, &bytes);
    assert!(pixels(&mut c, &p, 299, [100, 100], [0, 0, 100, 100]) == first);
    all_goes(&d, &p);
}

#[test]
fn during_a_request_the_file_is_taken() {
    let d = Dir::new("during");
    let p = in_folder(&d, &pdf(&[(600, 600, &slow())], ""));
    let mut c = child();
    sizes(&mut c, &p);
    let frames = c.frames();
    let l = lend(&c, &p);
    c.say(&format!("page {} 0 2400 2400 0 0 2400 2400", l.handle())).unwrap();
    assert!(frames.recv_timeout(Duration::from_millis(200)).is_err(), "too fast to prove anything");
    assert!(std::fs::rename(p.parent().unwrap(), d.0.join("ne")).is_err());
    std::thread::scope(|s| s.spawn(|| l.take_back()).join().unwrap());
    all_goes(&d, &p);
    assert_eq!(frames.recv_timeout(LONG), Err(std::sync::mpsc::RecvTimeoutError::Disconnected));
}

fn process(c: &Child) -> OwnedHandle {
    unsafe { OwnedHandle::from_raw_handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, c.id()).unwrap().0) }
}

/// A document of 200 MB, most of it a picture that no page shows.
#[test]
fn a_large_file_is_not_read_whole() {
    let d = Dir::new("large");
    let size = 200u64 << 20;
    let p = d.0.join("a.pdf");
    let small = String::from_utf8(pdf(&[(200, 200, QUARTER)], "")).unwrap();
    // Its middle is zeros that take no room on the disk. Not its ends: the engine skips zeros
    // there as spaces, however many.
    let (objects, table) = small.split_at(small.find("xref\n").unwrap());
    let some = "obraz\n".repeat(20_000);
    let end = format!("{some}endstream\nendobj\n");
    let table = table.replace(&format!("startxref\n{}\n", objects.len()), &format!("startxref\n{}\n", size + end.len() as u64));
    let mut f = File::create(&p).unwrap();
    unsafe { DeviceIoControl(HANDLE(f.as_raw_handle()), FSCTL_SET_SPARSE, None, 0, None, 0, None, None).unwrap() };
    write!(f, "{objects}9 0 obj\n<</Length {size}>>stream\n{some}").unwrap();
    f.seek(SeekFrom::Start(size)).unwrap();
    write!(f, "{end}{table}").unwrap();
    drop(f);
    let mut c = child();
    let process = process(&c);
    let read = || unsafe {
        let mut n = IO_COUNTERS::default();
        GetProcessIoCounters(HANDLE(process.as_raw_handle()), &mut n).unwrap();
        n.ReadTransferCount
    };
    let before = read();
    assert_eq!(sizes(&mut c, &p).len(), 1);
    assert_eq!(pixels(&mut c, &p, 0, [100, 100], [0, 0, 100, 100])[90 * 100 + 10], BLACK);
    let n = read() - before;
    assert!(n > 0 && n < 4 << 20, "{n} bytes read");
}

#[test]
fn its_rights_are_low() {
    let c = child();
    let mut token = HANDLE::default();
    let label = unsafe {
        OpenProcessToken(HANDLE(process(&c).as_raw_handle()), TOKEN_QUERY, &mut token).unwrap();
        let token = OwnedHandle::from_raw_handle(token.0);
        let (mut b, mut n) = ([0u64; 16], 0);
        GetTokenInformation(HANDLE(token.as_raw_handle()), TokenIntegrityLevel, Some(b.as_mut_ptr().cast()), size_of_val(&b) as u32, &mut n).unwrap();
        *GetSidSubAuthority((*b.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid, 0)
    };
    assert_eq!(label, 0x1000);
}

/// The engine, and what plays media and opens archives, is loaded where it is used: in fm's import
/// table it would come with every start of every window.
#[test]
fn fm_starts_without_the_engines() {
    let b = std::fs::read(env!("CARGO_BIN_EXE_fm")).unwrap();
    let u16_at = |i: usize| u16::from_le_bytes(b[i..i + 2].try_into().unwrap()) as usize;
    let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize;
    let pe = u32_at(0x3C);
    let sections = pe + 24 + u16_at(pe + 20);
    let place = |rva: usize| {
        let s = (0..u16_at(pe + 6)).map(|i| sections + 40 * i).find(|s| (u32_at(s + 12)..u32_at(s + 12) + u32_at(s + 8)).contains(&rva)).unwrap();
        rva - u32_at(s + 12) + u32_at(s + 20)
    };
    // The second data directory of a PE32+ header; 20 bytes for each library.
    let table = place(u32_at(pe + 24 + 112 + 8));
    let names: Vec<_> = (0..).map(|i| u32_at(table + 20 * i + 12)).take_while(|n| *n != 0).map(|n| b[place(n)..].split(|b| *b == 0).next().unwrap().to_ascii_lowercase()).map(|n| String::from_utf8(n).unwrap()).collect();
    assert!(names.iter().any(|n| n == "kernel32.dll"), "{names:?}");
    for n in ["windows.data.pdf", "mfplat", "mfreadwrite", "archiveint"] {
        assert!(!names.iter().any(|m| m.starts_with(n)), "{n} in {names:?}");
    }
}
