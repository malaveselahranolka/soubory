//! fm's helper processes (src/helper.rs) with real children: `fm --dev-helper`, which does wrong
//! what a child can do wrong, and the reader of documents.
#![cfg(all(windows, debug_assertions))]
#[path = "../src/helper.rs"]
mod helper;

use helper::{Borrowed, Child, Refused};
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Pipes::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::PCWSTR;

/// For what must come: this machine may be busy with other work for minutes.
const LONG: Duration = Duration::from_secs(300);

fn child() -> Child {
    Child::start("--dev-helper", None).unwrap()
}

fn ask(c: &mut Child, line: &str) -> Result<String, ()> {
    c.ask(line, LONG, || true).map(|(_, b)| String::from_utf8(b).unwrap())
}

struct Process(OwnedHandle);

impl Process {
    fn of(id: &str) -> Process {
        unsafe { Process(OwnedHandle::from_raw_handle(OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, id.parse().unwrap()).unwrap().0)) }
    }
    fn ends(&self) -> bool {
        unsafe { WaitForSingleObject(HANDLE(self.0.as_raw_handle()), LONG.as_millis() as u32) == WAIT_OBJECT_0 }
    }
}

/// None is left behind by a test that failed.
impl Drop for Process {
    fn drop(&mut self) {
        unsafe {
            let _ = TerminateProcess(HANDLE(self.0.as_raw_handle()), 1);
        }
    }
}

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("fm-helper-{name}-{}", std::process::id()));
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

fn known(p: &Path) -> (u64, u64) {
    let m = std::fs::metadata(p).unwrap();
    (m.file_size(), m.last_write_time())
}

fn lend(c: &Child, p: &Path) -> helper::Lent {
    let (size, modified) = known(p);
    c.lend(p, size, modified).unwrap()
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

// ---- the process ----------------------------------------------------------------------------------

#[test]
fn one_child_answers_request_after_request() {
    let mut c = child();
    let id = ask(&mut c, "id").unwrap();
    // What a library prints does not get between the frames.
    assert_eq!(ask(&mut c, "print").unwrap(), "printed");
    assert_eq!(ask(&mut c, "Příliš žluťoučký 😀").unwrap(), "Příliš žluťoučký 😀 false");
    assert_eq!(ask(&mut c, "id").unwrap(), id);
    // A name with a line end would be two requests.
    assert!(ask(&mut c, "a\nid").is_err());
}

#[test]
fn a_crash_costs_only_the_child() {
    let mut c = child();
    let p = Process::of(&ask(&mut c, "id").unwrap());
    assert!(ask(&mut c, "crash").is_err());
    assert!(p.ends());
    // Never asked again, also when it is tried.
    assert!(ask(&mut c, "id").is_err());
    assert!(ask(&mut child(), "id").is_ok());
}

#[test]
fn a_handle_of_the_child_is_copied_into_fm() {
    let mut c = child();
    let h = ask(&mut c, "handle").unwrap().parse().unwrap();
    let exe = std::fs::metadata(env!("CARGO_BIN_EXE_fm")).unwrap().file_size();
    // It outlives the child, and one that ended gives none.
    let f = File::from(c.copy(h).unwrap());
    let p = Process::of(&ask(&mut c, "id").unwrap());
    assert!(c.copy(usize::MAX - 7).is_none());
    c.end();
    assert!(p.ends() && c.copy(h).is_none());
    assert_eq!(f.metadata().unwrap().file_size(), exe);
}

#[test]
fn a_child_that_hangs_is_ended() {
    let mut c = child();
    let p = Process::of(&ask(&mut c, "id").unwrap());
    assert!(c.ask("hang", Duration::from_millis(300), || true).is_err());
    assert!(p.ends());
    // Nobody wants the answer any more.
    let mut c = child();
    let p = Process::of(&ask(&mut c, "id").unwrap());
    assert!(c.ask("hang", LONG, || false).is_err());
    assert!(p.ends());
    // Dropped while it hangs.
    let mut c = child();
    let p = Process::of(&ask(&mut c, "id").unwrap());
    c.say("hang").unwrap();
    drop(c);
    assert!(p.ends());
}

/// `wanted` may wait inside, while the user has the work paused: that is not the child's time.
#[test]
fn a_pause_is_not_waited_for_the_child() {
    let (limit, asked) = (Duration::from_secs(10), std::cell::Cell::new(0));
    let paused = || {
        asked.set(asked.get() + 1);
        if asked.get() == 1 {
            std::thread::sleep(limit + Duration::from_secs(1));
        }
        asked.get() < 3
    };
    assert!(child().ask("hang", limit, paused).is_err());
    assert_eq!(asked.get(), 3, "it was given up although it had its time still before it");
}

#[test]
fn broken_frames_end_the_child() {
    // Longer than any frame may be, and cut off.
    for line in ["long", "short"] {
        let mut c = child();
        let p = Process::of(&ask(&mut c, "id").unwrap());
        assert!(ask(&mut c, line).is_err(), "{line}");
        assert!(p.ends());
    }
}

#[test]
fn frames_come_unasked_until_the_end() {
    let mut c = child();
    let frames = c.frames();
    c.say("twice").unwrap();
    assert_eq!(frames.recv_timeout(LONG).unwrap(), (1, b"first".to_vec()));
    assert_eq!(frames.recv_timeout(LONG).unwrap(), (1, b"second".to_vec()));
    // `say` after the end is refused, and the reader of the frames is told.
    c.end();
    assert!(c.say("id").is_err());
    assert_eq!(frames.recv_timeout(LONG), Err(std::sync::mpsc::RecvTimeoutError::Disconnected));
}

#[test]
fn the_job_allows_one_process_and_so_much_memory() {
    let mut c = Child::start("--dev-helper", Some(256 << 20)).unwrap();
    assert_eq!(ask(&mut c, "process").unwrap(), "false");
    assert_eq!(ask(&mut c, "memory 64").unwrap(), "true");
    assert_eq!(ask(&mut c, "memory 512").unwrap(), "false");
    assert_eq!(ask(&mut child(), "memory 512").unwrap(), "true");
}

/// fm ends by TerminateProcess, and a child that hangs does not read the end of its input.
#[test]
fn a_child_that_hangs_ends_with_fm() {
    let mut fm = Command::new(env!("CARGO_BIN_EXE_fm")).arg("--dev-helper").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    fm.stdin.as_mut().unwrap().write_all(b"child\n").unwrap();
    let mut head = [0; 5];
    fm.stdout.as_mut().unwrap().read_exact(&mut head).unwrap();
    let mut id = vec![0; head[0] as usize];
    fm.stdout.as_mut().unwrap().read_exact(&mut id).unwrap();
    let p = Process::of(std::str::from_utf8(&id).unwrap());
    fm.kill().unwrap();
    fm.wait().unwrap();
    assert!(p.ends());
}

#[test]
fn documents_are_read_and_one_that_hangs_is_given_up() {
    let d = Dir::new("text");
    let rtf = d.file("smlouva.rtf", br"{\rtf1\ansi\ansicpg1250\deff0{\fonttbl{\f0\fnil Arial;}}\pard\f0 V\'e1\'9een\'e1 smlouva\par}");
    let stuck = d.file("fm-helper-uvizne.rtf", &std::fs::read(&rtf).unwrap());
    // Only this file's name has it, so the other tests do not mind.
    unsafe { std::env::set_var("FM_FAKE_STUCK", "fm-helper-uvizne") };
    let mut c = Child::start("--read-text", None).unwrap();
    let line = |p: &Path| format!("1000\t{}", p.display());
    let (kind, text) = c.ask(&line(&rtf), LONG, || true).unwrap();
    assert_eq!((kind, String::from_utf8(text).unwrap().trim()), (1, "Vážená smlouva"));
    assert_eq!(c.ask(&line(&d.0.join("není.rtf")), LONG, || true).unwrap(), (3, Vec::new()));
    assert!(c.ask(&line(&stuck), Duration::from_millis(300), || true).is_err());
}

// ---- lending --------------------------------------------------------------------------------------

#[test]
fn a_lent_file_is_read_and_only_while_it_is_lent() {
    let d = Dir::new("read");
    let bytes: Vec<u8> = (0..100_000u32).flat_map(u32::to_le_bytes).collect();
    let p = d.file("a.bin", &bytes);
    let mut c = child();
    let id = ask(&mut c, "id").unwrap();
    for (at, n) in [(0, 10), (16_380, 9), (399_990, 100), (400_000, 5), (1 << 40, 5)] {
        let l = lend(&c, &p);
        let got = c.ask(&format!("read {} {at} {n}", l.handle()), LONG, || true).unwrap();
        assert_eq!(got, (1, bytes[at.min(bytes.len())..(at + n).min(bytes.len())].to_vec()), "{at} {n}");
        drop(l);
        // Also what it remembers is not read any more.
        assert_eq!(ask(&mut c, "late 0").unwrap(), "Some(6)");
    }
    // Given back after the answer it goes on working.
    assert_eq!(ask(&mut c, "id").unwrap(), id);
    // Changed in place and lent again: nothing old is shown.
    std::fs::write(&p, b"new").unwrap();
    let l = lend(&c, &p);
    assert_eq!(ask(&mut c, &format!("read {} 0 10", l.handle())).unwrap(), "new");
}

#[test]
fn only_the_file_fm_knows_is_lent() {
    let d = Dir::new("known");
    let p = d.file("a.txt", b"one");
    let (size, modified) = known(&p);
    let c = child();
    assert!(c.lend(&p, size, modified).is_ok());
    // Another file of the same size in its place.
    std::fs::rename(&p, d.0.join("b.txt")).unwrap();
    std::fs::write(&p, b"two").unwrap();
    File::options().write(true).open(&p).unwrap().set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
    assert!(matches!(c.lend(&p, size, modified), Err(Refused::Changed)));
    assert!(matches!(c.lend(&p, size + 1, known(&p).1), Err(Refused::Changed)));
    // Only online (the mark older sync clients set; nothing else can be set by hand).
    let w = wide(&p.to_string_lossy());
    let (size, modified) = known(&p);
    unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_ATTRIBUTE_OFFLINE).unwrap() };
    assert!(matches!(c.lend(&p, size, modified), Err(Refused::Online)));
    std::fs::remove_file(&p).unwrap();
    assert!(matches!(c.lend(&p, size, modified), Err(Refused::Unread(e)) if e.kind() == std::io::ErrorKind::NotFound));
    let b = d.0.join("b.txt");
    let held = File::options().read(true).share_mode(0).open(&b).unwrap();
    let (size, modified) = (held.metadata().unwrap().file_size(), held.metadata().unwrap().last_write_time());
    assert!(matches!(c.lend(&b, size, modified), Err(Refused::Unread(_))));
    drop(held);
    c.end();
    assert!(matches!(c.lend(&b, size, modified), Err(Refused::Ended)));
}

/// Copies and unpacked files share size and date: one child must not mix them up.
#[test]
fn a_file_of_the_same_size_and_date_is_another_file() {
    let d = Dir::new("same");
    let mut c = child();
    for text in ["first", "other"] {
        let p = d.file(text, text.as_bytes());
        File::options().write(true).open(&p).unwrap().set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
        let l = lend(&c, &p);
        assert_eq!(ask(&mut c, &format!("read {} 0 10", l.handle())).unwrap(), text);
    }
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

fn in_folder(d: &Dir) -> PathBuf {
    std::fs::create_dir(d.0.join("složka")).unwrap();
    d.file(r"složka\soubor.pdf", &[7; 1 << 20])
}

#[test]
fn between_requests_the_file_is_free() {
    let d = Dir::new("between");
    let p = in_folder(&d);
    let mut c = child();
    let l = lend(&c, &p);
    ask(&mut c, &format!("read {} 0 100", l.handle())).unwrap();
    // The child has it open: fm's own handle is gone, and the folder cannot be renamed.
    assert!(std::fs::rename(p.parent().unwrap(), d.0.join("ne")).is_err());
    drop(l);
    all_goes(&d, &p);
    assert!(ask(&mut c, "id").is_ok());
    // Taken by somebody else while its holder is about to ask: the closed handle is not used.
    let p = in_folder(&d);
    let l = lend(&c, &p);
    l.take_back();
    all_goes(&d, &p);
    assert!(ask(&mut c, &format!("read {} 0 100", l.handle())).is_err());
}

#[test]
fn during_a_request_the_file_is_taken_and_the_child_ended() {
    let d = Dir::new("during");
    for way in ["take back", "drop", "end"] {
        let p = in_folder(&d);
        let mut c = child();
        let process = Process::of(&ask(&mut c, "id").unwrap());
        let frames = c.frames();
        let l = lend(&c, &p);
        c.say(&format!("chew {}", l.handle())).unwrap();
        assert_eq!(frames.recv_timeout(LONG).unwrap().0, 2);
        match way {
            // By another thread, as an operation of fm does it.
            "take back" => std::thread::scope(|s| s.spawn(|| l.take_back()).join().unwrap()),
            "drop" => drop(l),
            _ => c.end(),
        }
        all_goes(&d, &p);
        assert!(c.say("id").is_err(), "{way}");
        assert!(process.ends(), "{way}");
    }
}

/// `ask` waits on one thread, the file is taken back on another.
#[test]
fn a_request_ends_when_its_file_is_taken() {
    let d = Dir::new("asked");
    let p = d.file("a", &[1; 1000]);
    let mut c = child();
    let l = lend(&c, &p);
    let line = format!("hang {}", l.handle());
    let r = std::thread::scope(|s| {
        let t = s.spawn(|| c.ask(&line, LONG, || true));
        std::thread::sleep(Duration::from_millis(300));
        l.take_back();
        t.join().unwrap()
    });
    assert!(r.is_err());
}

/// A pipe nobody writes into stands for a drive that does not answer: taking the file back must not
/// wait for the read.
#[test]
fn a_read_that_hangs_does_not_hold_fm() {
    let name = format!(r"\\.\pipe\fm-helper-{}", std::process::id());
    let w = wide(&name);
    let _server = unsafe {
        let h = CreateNamedPipeW(PCWSTR(w.as_ptr()), PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE, 1, 0, 0, 0, None);
        assert!(!h.is_invalid());
        OwnedHandle::from_raw_handle(h.0)
    };
    let f = File::options().read(true).custom_flags(FILE_FLAG_OVERLAPPED.0).open(&name).unwrap();
    let mut c = child();
    let l = c.lend_open(f).unwrap();
    let line = format!("read {} 0 10", l.handle());
    std::thread::scope(|s| {
        let t = s.spawn(|| c.ask(&line, LONG, || true));
        std::thread::sleep(Duration::from_millis(1000));
        assert!(!t.is_finished());
        let (tx, rx) = std::sync::mpsc::channel();
        let l = &l;
        s.spawn(move || {
            l.take_back();
            tx.send(()).unwrap();
        });
        rx.recv_timeout(LONG).unwrap();
        assert!(t.join().unwrap().is_err());
    });
}

// ---- the stream -----------------------------------------------------------------------------------

fn borrowed(p: &Path) -> (Borrowed, File, helper::InUse) {
    let f = File::options().read(true).custom_flags(FILE_FLAG_OVERLAPPED.0).open(p).unwrap();
    let b = Borrowed::default();
    let u = b.lend(f.as_raw_handle() as usize).unwrap();
    (b, f, u)
}

#[test]
fn the_stream_reads_like_the_file() {
    let d = Dir::new("stream");
    // More blocks than it remembers.
    let bytes: Vec<u8> = (0..1_500_000u32).flat_map(|n| n.wrapping_mul(2_654_435_761).to_le_bytes()).collect();
    let p = d.file("a.bin", &bytes);
    let (b, f, in_use) = borrowed(&p);
    let (s, len) = (b.stream(), bytes.len());
    let read = |s: &IStream, n: usize| {
        let (mut b, mut got) = (vec![0u8; n], 0);
        let r = unsafe { s.Read(b.as_mut_ptr().cast(), n as u32, Some(&mut got)) };
        b.truncate(got as usize);
        (r, b)
    };
    unsafe {
        let mut stat = STATSTG::default();
        s.Stat(&mut stat, STATFLAG_NONAME).unwrap();
        assert_eq!((stat.cbSize, stat.r#type), (len as u64, STGTY_STREAM.0 as u32));
        // Here and there, twice: the second time partly from memory.
        for i in (0..400usize).chain(0..400) {
            let (at, n) = (i * 7_919_993 % len, i * 131 % 40_000);
            s.Seek(at as i64, STREAM_SEEK_SET, None).unwrap();
            let (r, got) = read(&s, n);
            assert!(got == bytes[at..(at + n).min(len)], "{at} {n}");
            assert_eq!(r, if at + n > len { S_FALSE } else { S_OK });
        }
        let mut at = 0;
        s.Seek(-4, STREAM_SEEK_END, Some(&mut at)).unwrap();
        assert_eq!(at, len as u64 - 4);
        assert!(s.Seek(-5_999_997, STREAM_SEEK_CUR, None).is_err());
        // A copy starts where this one is and goes its own way.
        let t = s.Clone().unwrap();
        assert_eq!(read(&s, 10), (S_FALSE, bytes[len - 4..].to_vec()));
        assert_eq!(read(&s, 10), (S_FALSE, Vec::new()));
        assert_eq!(read(&t, 2), (S_OK, bytes[len - 4..len - 2].to_vec()));
        s.Seek(100, STREAM_SEEK_SET, None).unwrap();
        let (to, mut n) = (SHCreateMemStream(None).unwrap(), 0);
        s.CopyTo(&to, 50_000, None, Some(&mut n)).unwrap();
        to.Seek(0, STREAM_SEEK_SET, None).unwrap();
        assert_eq!((n, read(&to, 50_000).1), (50_000, bytes[100..50_100].to_vec()));
        assert!(s.Write(b"x".as_ptr().cast(), 1, None).is_err());
        // Returned: an error, not the end of the file.
        drop(in_use);
        assert!(read(&s, 1).0.is_err());
    }
    drop(f);
}

/// A component of Windows on another thread, as they will use it.
#[test]
fn windows_reads_a_picture_from_the_stream() {
    let d = Dir::new("wic");
    let mut bmp = Vec::from(*b"BM");
    for n in [54 + 16, 0, 54, 40, 2, 2, 1 | 24 << 16, 0, 16, 0, 0, 0, 0u32] {
        bmp.extend(n.to_le_bytes());
    }
    bmp.extend([1, 2, 3, 4, 5, 6, 0, 0, 7, 8, 9, 10, 11, 12, 0, 0]);
    let p = d.file("a.bmp", &bmp);
    std::thread::spawn(move || unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).unwrap();
        let (b, _f, _in_use) = borrowed(&p);
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
        let frame = wic.CreateDecoderFromStream(&b.stream(), std::ptr::null(), WICDecodeMetadataCacheOnDemand).unwrap().GetFrame(0).unwrap();
        let mut px = [0; 16];
        frame.CopyPixels(std::ptr::null(), 8, &mut px).unwrap();
        // Rows from the bottom up in the file.
        assert_eq!((px[..6].to_vec(), px[8..14].to_vec()), (vec![7, 8, 9, 10, 11, 12], vec![1, 2, 3, 4, 5, 6]));
    })
    .join()
    .unwrap();
}
