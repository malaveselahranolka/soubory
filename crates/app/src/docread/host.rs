//! Documents are read in a second fm process (`fm --read-text`, helper.rs): the readers here are
//! safe Rust, but a file made for it can still take all the memory or the stack, and the old formats
//! need Windows' own filters. Each preview has a [`Desk`] with at most one such process, for one file
//! after the other. The search in contents has one of its own (contents.rs).
use super::*;
use crate::contents;
use crate::helper::{self, Borrowed, Child, Frame, Refused};
use crate::preview::{Content, FAILED, Job, Made, Picture, Way, away, cannot, unread};
use std::io::SeekFrom;
use std::sync::{Mutex, MutexGuard, TryLockError};

/// What the process answers: the text or the document, or why there is none.
pub const READ: u8 = 1;
/// Nothing here knows the type.
pub const NONE: u8 = 0;
pub const PASSWORD: u8 = 2;
pub const BROKEN: u8 = 3;
const EMPTY: u8 = 4;
const LATE: u8 = 5;
/// The file could not be read; with Windows' number of the error.
const UNREAD: u8 = 6;

/// More than any document needs.
const MEMORY: usize = 1 << 30;
/// How long all of it may take. The pool gives a reader up after 10 s, with a thread that could
/// still answer. (The machine that runs the tests may be busy for minutes.)
const WAIT: Duration = Duration::from_secs(if cfg!(test) { 300 } else { 8 });
/// So long a process may take to start. On a machine that is busy it can be more than one file waits,
/// and then it is there for the next.
const START: Duration = Duration::from_secs(if cfg!(test) { 300 } else { 60 });
/// So much longer a file may take that nobody waits for any more, or as long as the process took to
/// start: a new one would cost the next file the same.
const GRACE: Duration = Duration::from_millis(250);
/// The process ends when it had no work for so long, and when the preview shows something else for so
/// long, as the one that reads PDF does.
const IDLE: Duration = Duration::from_secs(60);
const REST: Duration = Duration::from_secs(5);

// ---- fm's side --------------------------------------------------------------------------------------

pub fn read(j: &Job) -> Made {
    let (status, b) = match j.docs.ask(j, Instant::now() + WAIT) {
        Ok(f) => f,
        Err(why) => return why,
    };
    match status {
        READ => match wire::decode(&b) {
            Some(doc) => Made { content: Content::Flow(doc), note: SIMPLE.into() },
            None => {
                log("answered what cannot be");
                j.docs.end();
                cannot(DAMAGED)
            }
        },
        PASSWORD => cannot(LOCKED),
        EMPTY => cannot(NO_TEXT),
        LATE => Content::Stuck.into(),
        UNREAD => unread(&std::io::Error::from_raw_os_error(b.try_into().map_or(0, i32::from_le_bytes))),
        // Windows has no filter for the type, or it is a web page that an export called a sheet.
        NONE => Content::Icon.into(),
        _ => cannot(DAMAGED),
    }
}

/// The picture of an SVG file, or that there is none.
pub fn drawing(j: &Job) -> Made {
    let (status, mut b) = match j.docs.ask(j, Instant::now() + WAIT) {
        Ok(f) => f,
        Err(why) => return why,
    };
    let side = |b: &[u8], i: usize| b.get(i..i + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (w, h) = (side(&b, 0), side(&b, 4));
    if status != READ || b.len() as u64 != 8 + w as u64 * h as u64 * 4 {
        return Content::Icon.into();
    }
    b.drain(..8);
    Content::Image(Picture { w, h, data: b, full: (w, h), ..Default::default() }).into()
}

/// A process that reads documents: `ready` tells that it can, `doc <lent handle> <ms> <extension>`
/// asks for a document to be shown, `draw <lent handle> <longest side> svg` for a drawing, `text <lent handle> <most characters> <extension>` for its words.
pub fn child() -> std::io::Result<Child> {
    #[cfg(not(test))]
    return Child::start("--read-text", Some(MEMORY), wire::MOST as u32);
    #[cfg(test)]
    Child::start_exe(&helper::fm_beside_tests(), "--read-text", Some(MEMORY), wire::MOST as u32)
}

fn log(what: &str) {
    crate::prefs::log(&format!("the reader of documents {what}"));
}

/// The process of one preview, kept for its next file.
#[derive(Default)]
pub struct Desk(Mutex<Kept>);

#[derive(Default)]
struct Kept {
    child: Option<Child>,
    /// Since when it has had no work.
    since: Option<Instant>,
    /// How long it took to start.
    start: Duration,
}

impl Desk {
    /// The answer about one file, or what the preview says instead.
    fn ask(&self, j: &Job, until: Instant) -> Result<Frame, Made> {
        // First the process and then the file: nobody has it open while a process starts, and no
        // other file waits for a drive that does not answer.
        drop(self.ready(j, until)?);
        let file = helper::open(&j.path, None).map_err(|e| match e {
            Refused::Unread(e) => unread(&e),
            _ => Content::Cloud.into(),
        })?;
        let mut k = self.ready(j, until)?;
        let grace = k.start.max(GRACE);
        let child = k.child.as_mut().ok_or(Content::Stuck)?;
        let lent = child.lend_open(file).ok_or(Content::Stuck)?;
        let ext = j.path.extension().unwrap_or_default().to_string_lossy();
        let line = match j.way {
            Way::Drawing => format!("draw {} {} {ext}", lent.handle(), if j.in_pane() { 1024 } else { j.max_px }),
            _ => format!("doc {} {} {ext}", lent.handle(), TIME.as_millis()),
        };
        // Stopped at once when the preview is gone, or an operation needs the file: that ends the job
        // only as long as the preview has not gone on to another one.
        let left = Cell::new(None);
        let waits = || {
            j.wanted() || !j.over() && !away(&j.path) && {
                left.set(left.get().or_else(|| Some(Instant::now())));
                left.get().is_some_and(|t| t.elapsed() < grace)
            }
        };
        let r = child.ask(&line, until.saturating_duration_since(Instant::now()), waits);
        // Closes the file. After an answer the process goes on.
        drop(lent);
        r.map_err(|()| {
            let child = k.child.take();
            if !j.wanted() || Instant::now() >= until {
                return Content::Stuck.into();
            }
            // It crashed, or wanted more memory than any document needs.
            log(&format!("ended while it read a document (exit code {:#x})", child.and_then(|c| c.exit_code()).unwrap_or(0)));
            cannot(DAMAGED)
        })
    }

    /// The process, able to work, as soon as the file before is done.
    fn ready(&self, j: &Job, until: Instant) -> Result<MutexGuard<'_, Kept>, Made> {
        let mut k = loop {
            match self.0.try_lock() {
                Ok(k) => break k,
                Err(TryLockError::Poisoned(e)) => break e.into_inner(),
                Err(TryLockError::WouldBlock) => {}
            }
            if !j.wanted() || Instant::now() >= until {
                return Err(Content::Stuck.into());
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        if k.child.as_ref().is_none_or(Child::ended) {
            // Before the new one: never two at a time.
            k.child = None;
            let start = Instant::now();
            let mut child = child().map_err(|e| {
                log(&format!("does not start: {e}"));
                cannot(FAILED)
            })?;
            // Not cut short for a file nobody waits for any more: with an arrow key held down there
            // would never be a process.
            if child.ask("ready", START, || !j.over()).is_err() {
                if j.over() {
                    return Err(Content::Stuck.into());
                }
                log(&format!("cannot work (exit code {:#x})", child.exit_code().unwrap_or(0)));
                return Err(cannot(FAILED));
            }
            (k.child, k.start) = (Some(child), start.elapsed());
        }
        k.since = Some(Instant::now());
        if j.wanted() && Instant::now() < until { Ok(k) } else { Err(Content::Stuck.into()) }
    }

    /// Once a second: ends a process without work. `shown`: the preview has a document of its own. True
    /// while there is a process.
    pub fn rest(&self, shown: bool) -> bool {
        let Ok(mut k) = self.0.try_lock() else { return true };
        if k.since.is_some_and(|t| t.elapsed() >= if shown { IDLE } else { REST }) {
            k.child = None;
        }
        k.child.is_some()
    }

    fn end(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).child = None;
    }
}

// ---- in the process ---------------------------------------------------------------------------------

/// What the preview shows of the lent file, within `ms`.
pub fn answer(file: &Borrowed, ms: u64, ext: &str) -> Frame {
    match shown(file, ext, &Stop::new(&|| true, Duration::from_millis(ms))) {
        Ok(doc) => (READ, wire::encode(&doc)),
        // Whatever the reader makes of it: the disk did not give the file.
        Err(_) if file.failed().is_some() => (UNREAD, file.failed().unwrap_or(0).to_le_bytes().to_vec()),
        Err(Fail::Zip(Bad::Unread(e))) => (UNREAD, e.raw_os_error().unwrap_or(0).to_le_bytes().to_vec()),
        Err(Fail::Zip(Bad::Damaged)) => (BROKEN, Vec::new()),
        Err(Fail::Zip(Bad::Locked)) => (PASSWORD, Vec::new()),
        Err(Fail::Unknown) => (NONE, Vec::new()),
        Err(Fail::Empty) => (EMPTY, Vec::new()),
        Err(Fail::Late) => (LATE, Vec::new()),
    }
}

fn shown(file: &Borrowed, ext: &str, stop: &Stop) -> Result<Doc, Fail> {
    let Some(kind) = old_type(file, ext)? else { return document(Place::new(file), stop) };
    let text = contents::filter_text(&file.stream(), kind, TEXT, &|| stop.go());
    let text = text.map_err(|why| match why {
        PASSWORD => Bad::Locked.into(),
        // By its name alone it is a document.
        BROKEN if start(file).is_ok_and(|s| s.starts_with(OLD) || s.starts_with(RTF)) => Fail::from(Bad::Damaged),
        _ => Fail::Unknown,
    })?;
    stop.more.set(text.len() >= TEXT);
    ended(Doc { pieces: paragraphs(&text), ..Default::default() }, stop)
}

/// Words and paragraphs are all that a filter knows, not how they look.
pub fn paragraphs(text: &str) -> Vec<Piece> {
    let mut pieces = Vec::new();
    for line in text.split(['\n', '\r', '\u{b}', '\u{c}']) {
        // Signs of the old formats: the end of a cell, a field, a picture.
        let line: String = line.chars().map(|c| if c == '\u{7}' { '\t' } else { c }).filter(|&c| c == '\t' || !c.is_control()).collect();
        put(&mut pieces, Para::new(Look::Body, line.trim()));
    }
    pieces
}

const RTF: &[u8] = b"{\\rtf";

fn start(file: &Borrowed) -> std::io::Result<Vec<u8>> {
    let mut b = vec![0; 8];
    let n = file.read_at(0, &mut b)?;
    b.truncate(n);
    Ok(b)
}

/// The type Windows has a filter for, by what is in the file and only then by its name: an old
/// document may have a new name and the other way round. None: a new one, or nothing known.
pub fn old_type<'a>(file: &Borrowed, ext: &'a str) -> Result<Option<&'a str>, Bad> {
    let (start, named) = (start(file)?, Some(ext).filter(|e| contents::FILTERED.contains(&e.to_ascii_lowercase().as_str())));
    Ok(match () {
        _ if start.starts_with(OLD) => match old_kind(Place::new(file)) {
            Some("") => return Err(Bad::Locked),
            k => k.or(named),
        },
        _ if start.starts_with(b"PK") => None,
        // Many a program writes RTF and calls it .doc.
        _ if start.starts_with(RTF) => Some("rtf"),
        _ => named,
    })
}

/// The lent file for whoever wants a place in it.
struct Place<'a> {
    file: &'a Borrowed,
    at: u64,
}

impl Place<'_> {
    fn new(file: &Borrowed) -> Place<'_> {
        Place { file, at: 0 }
    }
}

impl Read for Place<'_> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        let n = self.file.read_at(self.at, b)?;
        self.at += n as u64;
        Ok(n)
    }
}

impl Seek for Place<'_> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let at = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => self.file.size().checked_add_signed(n),
            SeekFrom::Current(n) => self.at.checked_add_signed(n),
        };
        self.at = at.ok_or(std::io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::tests::{job, next_job};
    use crate::zip::pack;
    use std::path::PathBuf;

    /// For what must come: this machine may be busy with other work for minutes.
    const LONG: Duration = Duration::from_secs(300);

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("fm-docs-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }

        fn docx(&self, name: &str, text: &str) -> PathBuf {
            let rels = r#"<Relationships><Relationship Id="rId1" Type="http://x/officeDocument" Target="word/document.xml"/></Relationships>"#;
            let body = format!("<w:document><w:body><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:body></w:document>");
            let f = self.0.join(name);
            std::fs::write(&f, pack(&[("_rels/.rels", rels.as_bytes()), ("word/document.xml", body.as_bytes())])).unwrap();
            f
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn text(m: Made) -> String {
        match m.content {
            Content::Flow(d) => crate::docread::tests::lines(&d).join("|"),
            Content::Cannot(why) => why,
            Content::Stuck => "stuck".into(),
            _ => "nothing".into(),
        }
    }

    fn process(j: &Job) -> Option<u32> {
        j.docs.0.lock().unwrap().child.as_ref().map(Child::id)
    }

    #[test]
    fn one_process_reads_one_file_after_the_other() {
        let d = Dir::new("one");
        let (a, b) = (d.docx("a.docx", "první"), d.docx("b.docx", "druhý"));
        let j = job(a.clone());
        assert_eq!((text(read(&j)), process(&j).is_some()), ("první".into(), true));
        let first = process(&j);
        // Neither what cannot be read nor what is not there costs it.
        std::fs::write(d.0.join("c.docx"), "nic").unwrap();
        for (f, says) in [(b.clone(), "druhý"), (d.0.join("c.docx"), DAMAGED), (d.0.join("není.docx"), "Soubor nelze přečíst:"), (a.clone(), "první")] {
            assert!(text(read(&next_job(&j, Some(f.clone())))).starts_with(says), "{f:?}");
            assert_eq!(process(&j), first, "{f:?}");
        }
        // Nobody has the file any more.
        std::fs::rename(&a, d.0.join("a2.docx")).unwrap();
        std::fs::rename(d.0.join("a2.docx"), &a).unwrap();
        // One that ended while nobody asked it, and one that crashes: the next file has a new one.
        j.docs.0.lock().unwrap().child.as_ref().unwrap().end();
        assert_eq!(text(read(&next_job(&j, Some(b.clone())))), "druhý");
        assert_ne!(process(&j), first);
        assert_eq!(text(read(&next_job(&j, Some(d.docx("a.fm-crash", ""))))), DAMAGED);
        assert_eq!(process(&j), None);
        assert_eq!(text(read(&next_job(&j, Some(b)))), "druhý");
        // It is kept for a while, and then there is nothing to watch.
        let since = |t| j.docs.0.lock().unwrap().since = Instant::now().checked_sub(t);
        since(REST);
        assert!(j.docs.rest(true) && process(&j).is_some());
        // Something else is shown: for the next document soon after it, and no longer.
        since(REST / 2);
        assert!(j.docs.rest(false) && process(&j).is_some());
        since(REST);
        assert!(!j.docs.rest(false) && process(&j).is_none());
        assert_eq!(text(read(&next_job(&j, Some(a)))), "první");
        since(IDLE);
        assert!(!j.docs.rest(true) && process(&j).is_none());
    }

    #[test]
    fn a_reader_that_hangs_is_given_up_and_gives_the_file_back() {
        let d = Dir::new("hang");
        let (hangs, good) = (d.docx("a.fm-hang", ""), d.docx("b.docx", "text"));
        // The time was up when the process had started: it is there for the next file.
        let j = job(hangs.clone());
        assert!(j.docs.ask(&j, Instant::now()).is_err_and(|m| text(m) == "stuck"));
        assert!(process(&j).is_some());
        // Now it runs out while the file is read.
        let since = Instant::now();
        while process(&j).is_some() && since.elapsed() < LONG {
            assert!(j.docs.ask(&j, Instant::now() + Duration::from_millis(300)).is_err_and(|m| text(m) == "stuck"));
        }
        assert_eq!(process(&j), None);
        // An operation needs the file, the preview is closed, or another file is shown.
        for next in [None, Some(good.clone())] {
            let j = job(hangs.clone());
            std::thread::scope(|s| {
                let at_work = s.spawn(|| text(read(&j)));
                let waits = Instant::now();
                // Held by the reader until it has an answer.
                while j.docs.0.try_lock().is_ok_and(|k| k.child.is_none()) && waits.elapsed() < LONG {
                    std::thread::sleep(Duration::from_millis(1));
                }
                let n = next_job(&j, next.clone());
                if next.is_some() {
                    assert_eq!(text(read(&n)), "text");
                }
                assert_eq!(at_work.join().unwrap(), "stuck");
            });
            std::fs::rename(&hangs, d.0.join("jinak")).unwrap();
            std::fs::rename(d.0.join("jinak"), &hangs).unwrap();
        }
    }

    /// The preview has gone on to another file, and the one before may still take as long as a new
    /// process would: not when an operation needs it.
    #[test]
    fn an_operation_takes_a_file_that_was_passed_over() {
        let d = Dir::new("passed");
        let (hangs, good) = (d.docx("a.fm-hang", ""), d.docx("b.docx", "text"));
        let j = job(good.clone());
        assert_eq!(text(read(&j)), "text");
        j.docs.0.lock().unwrap().start = LONG;
        let j = next_job(&j, Some(hangs.clone()));
        std::thread::scope(|s| {
            let at_work = s.spawn(|| {
                let _held = crate::preview::hold(&hangs, None).unwrap();
                text(read(&j))
            });
            // Until the process has the file: the desk is taken for longer than it is to look.
            let (mut taken, since) = (0, Instant::now());
            while taken < 100 && since.elapsed() < LONG {
                taken = if j.docs.0.try_lock().is_err() { taken + 1 } else { 0 };
                std::thread::sleep(Duration::from_millis(1));
            }
            let _next = next_job(&j, Some(good));
            let (since, moved) = (Instant::now(), d.0.with_extension("jinam"));
            let _away = crate::preview::let_go([d.0.as_path()]);
            // Its folder, too. (Two seconds are enough, but not for a machine that is busy.)
            while std::fs::rename(&d.0, &moved).is_err() {
                assert!(since.elapsed() < LONG / 5, "still open");
                std::thread::sleep(Duration::from_millis(5));
            }
            std::fs::rename(&moved, &d.0).unwrap();
            assert_eq!(at_work.join().unwrap(), "stuck");
        });
    }

    /// In the process, with the rights and the limits of the others there.
    #[test]
    fn an_svg_is_drawn_or_its_source_is_shown() {
        let d = Dir::new("svg");
        crate::preview::tests::svg_thumbnails(false);
        let svg = |name: &str, inner: &str| {
            let f = d.0.join(name);
            std::fs::write(&f, format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10">{inner}</svg>"#)).unwrap();
            f
        };
        let red = svg("a.svg", r##"<rect width="10" height="10" fill="#f00"/>"##);
        let mut j = job(red.clone());
        j.way = Way::Drawing;
        let Content::Image(p) = drawing(&j).content else { panic!("not drawn") };
        assert_eq!((p.w, p.h), (2560, 1280));
        let at = |x: u32| p.data[((640 * p.w + x) * 4) as usize..][..4].to_vec();
        assert_eq!((at(100), at(2000)), (vec![0, 0, 255, 255], vec![255; 4]));
        // One that has what Direct2D leaves out, or nothing to be seen; and what is no drawing at all.
        let first = process(&j);
        let shown = |f: &PathBuf| {
            let mut p = crate::preview::Preview::new(Default::default(), false, 2560);
            p.show(f, &crate::fsys::Entry { size: 9, ..crate::app::tests::test_entry(&f.file_name().unwrap().to_string_lossy()) });
            p.state().to_string()
        };
        assert_eq!([shown(&red), shown(&svg("b.svg", "<text>a</text>")), shown(&svg("c.svg", "<defs/>")), shown(&svg("d.svg", "<g"))], ["image", "text", "text", "text"]);
        // A name of its own for a colour, from a file beside it: it is not read.
        std::fs::write(d.0.join("a.dtd"), "<!ENTITY c 'blue'>").unwrap();
        let f = d.0.join("e.svg");
        let dtd = d.0.join("a.dtd").to_string_lossy().replace('\\', "/");
        std::fs::write(&f, format!(r#"<!DOCTYPE svg SYSTEM "file:///{dtd}"><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 9 9"><rect width="9" height="9" fill="&c;"/></svg>"#)).unwrap();
        match drawing(&next_job(&j, Some(f))).content {
            Content::Image(p) => assert_ne!(p.data[..4], [255, 0, 0, 255], "read"),
            c => assert!(matches!(c, Content::Icon)),
        }
        assert_eq!(process(&j), first);
    }

    /// By what is in the file, whatever it is called.
    #[test]
    fn a_name_does_not_say_what_a_document_is() {
        let d = Dir::new("names");
        let rtf: &[u8] = br"{\rtf1\ansi\ansicpg1250 V\'e1\'9een\'e1\par}";
        let locked = crate::docread::tests::old_file(&["EncryptionInfo", "EncryptedPackage"]);
        let j = job(d.docx("a.docx", "text"));
        for ext in ["doc", "docx", "xls", "odt", "rtf", "ppt"] {
            let named = |b: &[u8]| {
                let f = d.0.join(format!("b.{ext}"));
                std::fs::write(&f, b).unwrap();
                text(read(&next_job(&j, Some(f))))
            };
            assert_eq!(named(&std::fs::read(d.0.join("a.docx")).unwrap()), "text", "{ext}");
            assert_eq!(named(rtf), "Vážená", "{ext}");
            assert_eq!(named(&locked), LOCKED, "{ext}");
        }
        // A web page that an export called a sheet is no damaged one.
        let page = |name: &str| {
            std::fs::write(d.0.join(name), "<html><table><tr><td>1</td></tr></table></html>").unwrap();
            text(read(&next_job(&j, Some(d.0.join(name)))))
        };
        assert_eq!((page("c.xls"), page("c.xlsx")), ("nothing".into(), DAMAGED.into()));
    }
}
