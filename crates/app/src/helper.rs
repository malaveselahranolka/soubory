//! A second fm process for work on other people's files that may crash, hang or eat the memory:
//! it costs that process, not the windows. A child is started with one switch (`main`), reads one
//! line per request and answers in frames: `u32 length of the payload, u8 kind, payload`.
//!
//! New helpers never open a path. fm opens the file and lends the child its handle ([`Child::lend`]),
//! so fm can take the file back at any moment, for a rename or a deletion, without waiting for the
//! child. Two rules make that safe: only fm closes a lent handle, and a child that may still use one
//! that was closed is ended, never asked again. Its value could already name another file.
//!
//! Everything here is for worker threads. This file uses nothing of fm: tests/helper.rs includes it.
#![allow(dead_code)] // The tests that include this file each use only a part of it.
use std::fs::File;
use std::io::{self, BufRead, Read, Write};
use std::mem::ManuallyDrop;
use std::os::windows::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;
use windows::Win32::System::Com::*;
use windows::Win32::System::Console::*;
use windows::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode};
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, GetCurrentProcess, GetExitCodeProcess, GetProcessId, TerminateProcess, WaitForSingleObject};
use windows::core::{HRESULT, PCWSTR, Ref, implement};

/// Kind and payload.
pub type Frame = (u8, Vec<u8>);

// ---- fm's side ------------------------------------------------------------------------------------

pub struct Child {
    proc: Arc<Proc>,
    input: ChildStdin,
    frames: mpsc::Receiver<Frame>,
}

struct Proc {
    process: OwnedHandle,
    /// Closing it ends the child. Nobody else has a handle, so Windows closes it with fm, however
    /// fm ends: a child that hangs does not notice the end of its input.
    _job: Option<OwnedHandle>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    ended: bool,
    /// Something was said and not answered yet: the child may be reading what it was lent.
    busy: bool,
    /// Handles in the child that fm has to close.
    lent: Vec<usize>,
}

/// A console program for a test. The tests are no console program themselves: without this Windows
/// opens a terminal window on the user's screen for each one, and it stays there.
#[cfg(test)]
pub fn quiet(exe: &str) -> Command {
    let mut c = Command::new(exe);
    c.creation_flags(CREATE_NO_WINDOW.0);
    c
}

impl Child {
    /// `memory`: bytes the child may use. `longest`: bytes of its longest answer. A longer one is none:
    /// the child is broken or somebody else speaks through it, and what it says is kept in fm.
    pub fn start(switch: &str, memory: Option<usize>, longest: u32) -> io::Result<Child> {
        // Cargo sets it for tests/helper.rs, whose own program is no fm.
        Child::start_exe(&option_env!("CARGO_BIN_EXE_fm").map_or_else(std::env::current_exe, |p| Ok(p.into()))?, switch, memory, longest)
    }

    /// `start` with the program named: unit tests are no fm either and take the one built for the
    /// tests in tests/ ([`fm_beside_tests`]).
    pub fn start_exe(exe: &Path, switch: &str, memory: Option<usize>, longest: u32) -> io::Result<Child> {
        let mut c = Command::new(exe);
        c.arg(switch).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW.0);
        // Not in the folder fm was started in: while a process runs in one, it cannot be renamed and
        // its drive cannot be removed.
        if let Some(sys) = std::env::var_os("SystemRoot") {
            c.current_dir(Path::new(&sys).join("System32"));
        }
        let mut child = c.spawn()?;
        let (input, mut out) = (child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?, child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?);
        let process = OwnedHandle::from(child);
        let proc = Arc::new(Proc { _job: job(&process, memory), process, state: Default::default() });
        // One frame waits at most: a child gone mad must not fill fm's memory.
        let (tx, frames) = mpsc::sync_channel(1);
        std::thread::spawn({
            let proc = proc.clone();
            move || {
                while let Ok(f) = read_frame(&mut out, longest) {
                    if tx.send(f).is_err() {
                        break;
                    }
                }
                proc.end();
            }
        });
        Ok(Child { proc, input, frames })
    }

    /// One line, not waiting for an answer.
    pub fn say(&mut self, line: &str) -> io::Result<()> {
        let mut s = self.proc.state();
        // Two lines would be two requests, and the second answer would belong to the next one.
        if s.ended || line.contains('\n') {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        s.busy = true;
        drop(s);
        self.input.write_all(format!("{line}\n").as_bytes())
    }

    /// One line and its answer. Err: crashed, silent for longer than `limit`, no longer `wanted`
    /// or its file was taken back. The child is ended then, the next request needs a new one.
    pub fn ask(&mut self, line: &str, limit: Duration, wanted: impl Fn() -> bool) -> Result<Frame, ()> {
        let r = self.answer(line, limit, wanted);
        if r.is_none() {
            self.end();
        }
        r.ok_or(())
    }

    fn answer(&mut self, line: &str, limit: Duration, wanted: impl Fn() -> bool) -> Option<Frame> {
        self.say(line).ok()?;
        let mut start = Instant::now();
        // `wanted` may wait inside while the user has the work paused: that is not the child's time.
        let mut go_on = || {
            let (asked, go) = (Instant::now(), wanted());
            start += asked.elapsed();
            go && start.elapsed() < limit
        };
        let frame = loop {
            match self.frames.recv_timeout(Duration::from_millis(50)) {
                Ok(f) => break f,
                Err(mpsc::RecvTimeoutError::Timeout) if go_on() => {}
                Err(_) => return None,
            }
        };
        let mut s = self.proc.state();
        s.busy = false;
        // Its file was closed under its hands: who knows what it read.
        (!s.ended).then_some(frame)
    }

    /// The frames of a child that speaks unasked, for the thread that reads them. They end with the
    /// child. Not together with `ask`.
    pub fn frames(&mut self) -> mpsc::Receiver<Frame> {
        std::mem::replace(&mut self.frames, mpsc::channel().1)
    }

    /// Takes back what it was lent and terminates it. Does not wait until it is gone, which took up
    /// to 15 s on a busy machine; the thread that reads its frames ends with it.
    pub fn end(&self) {
        self.proc.end();
    }

    /// Known without asking it: its output ends with it.
    pub fn ended(&self) -> bool {
        self.proc.state().ended
    }

    pub fn id(&self) -> u32 {
        unsafe { GetProcessId(self.proc.handle()) }
    }

    /// How it ended: 1 when fm did it, otherwise the code of its crash. For the log, so not waited
    /// for longer than a moment.
    pub fn exit_code(&self) -> Option<u32> {
        let mut code = 0;
        unsafe {
            if WaitForSingleObject(self.proc.handle(), 1000) != WAIT_OBJECT_0 {
                return None;
            }
            GetExitCodeProcess(self.proc.handle(), &mut code).ok()?;
        }
        Some(code)
    }

    /// fm's own copy of a handle the child has made and told the value of: a surface it draws on.
    pub fn copy(&self, handle: usize) -> Option<OwnedHandle> {
        let mut h = HANDLE::default();
        unsafe {
            DuplicateHandle(self.proc.handle(), HANDLE(handle as *mut _), GetCurrentProcess(), &mut h, 0, false, DUPLICATE_SAME_ACCESS).ok()?;
            Some(OwnedHandle::from_raw_handle(h.0))
        }
    }

    /// Lends the file for reading if it still has the size and date fm knows.
    pub fn lend(&self, path: &Path, size: u64, modified: u64) -> Result<Lent, Refused> {
        self.lend_open(open(path, Some((size, modified)))?).ok_or(Refused::Ended)
    }

    /// Lends an open file; fm's own handle is closed. None: the child has ended.
    pub fn lend_open(&self, f: File) -> Option<Lent> {
        let mut s = self.proc.state();
        if s.ended {
            return None;
        }
        let mut h = HANDLE::default();
        unsafe { DuplicateHandle(GetCurrentProcess(), HANDLE(f.as_raw_handle()), self.proc.handle(), &mut h, 0, false, DUPLICATE_SAME_ACCESS).ok()? };
        s.lent.push(h.0 as usize);
        Some(Lent { proc: self.proc.clone(), handle: h.0 as usize })
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.end();
    }
}

/// `FM_FAKE_HANG_READ=<part of a path>`: the drive of such files lists its folders, but opens none of
/// them for 20 s. With `FM_FAKE_STUCK` it stopped only when the process already read one.
#[cfg(debug_assertions)]
pub fn maybe_fake_hang(p: &Path) {
    if std::env::var("FM_FAKE_HANG_READ").is_ok_and(|v| !v.is_empty() && p.to_string_lossy().contains(&v)) {
        std::thread::sleep(Duration::from_secs(20));
    }
}

/// Opens a file to lend it ([`Child::lend_open`]), if it still has the size and date that fm knows,
/// if it knows any. Never fetches one that is only online. The caller has asked `fsys::hung`.
pub fn open(path: &Path, known: Option<(u64, u64)>) -> Result<File, Refused> {
    #[cfg(debug_assertions)]
    if std::env::var_os("FM_FAKE_STUCK").is_none() {
        maybe_fake_hang(path);
    }
    let online = |attrs| fm_fs::attrs::is_cloud_placeholder(attrs);
    let now = std::fs::symlink_metadata(path)?;
    if online(now.file_attributes()) {
        return Err(Refused::Online);
    }
    // Overlapped: closing any other handle waits for the read under way, on a drive that does
    // not answer for ever.
    let f = File::options().read(true).custom_flags(FILE_FLAG_OVERLAPPED.0).open(path)?;
    let open = f.metadata()?;
    if online(open.file_attributes()) {
        return Err(Refused::Online);
    }
    // Lists show the size and date of a link itself.
    let is = if now.file_type().is_symlink() { &now } else { &open };
    if known.is_some_and(|k| k != (is.file_size(), is.last_write_time())) {
        return Err(Refused::Changed);
    }
    Ok(f)
}

/// The fm.exe that Cargo builds before it runs all the tests, above the folder of a unit test's program.
#[cfg(test)]
pub fn fm_beside_tests() -> std::path::PathBuf {
    std::env::current_exe().unwrap().ancestors().map(|d| d.join("fm.exe")).find(|p| p.is_file()).expect("fm.exe is built before the tests that need it")
}

/// Why a file was not lent.
#[derive(Debug)]
pub enum Refused {
    /// Only in the cloud: reading it would download it.
    Online,
    /// Not the file fm knows any more.
    Changed,
    Unread(io::Error),
    /// The child is of no more use.
    Ended,
}

impl From<io::Error> for Refused {
    fn from(e: io::Error) -> Refused {
        Refused::Unread(e)
    }
}

/// A file the child reads. Dropped after the answer it is closed there and the child goes on;
/// dropped earlier, it ends the child.
pub struct Lent {
    proc: Arc<Proc>,
    handle: usize,
}

impl Lent {
    /// Its value in the child, for the request.
    pub fn handle(&self) -> usize {
        self.handle
    }

    /// The file is wanted elsewhere: closed at once, from any thread. Ends the child also between
    /// two requests, because whoever holds this may be about to ask with the closed handle.
    pub fn take_back(&self) {
        self.proc.end();
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        let mut s = self.proc.state();
        if s.busy {
            drop(s);
            self.proc.end();
        } else if let Some(i) = s.lent.iter().position(|h| *h == self.handle) {
            self.proc.close(s.lent.swap_remove(i));
        }
    }
}

impl Proc {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn handle(&self) -> HANDLE {
        HANDLE(self.process.as_raw_handle())
    }

    fn end(&self) {
        let mut s = self.state();
        if std::mem::replace(&mut s.ended, true) {
            return;
        }
        // First: a process that ends keeps its files open until its last thread is gone.
        for h in s.lent.drain(..) {
            self.close(h);
        }
        unsafe {
            let _ = TerminateProcess(self.handle(), 1);
        }
    }

    fn close(&self, h: usize) {
        unsafe {
            let _ = DuplicateHandle(self.handle(), HANDLE(h as *mut _), HANDLE::default(), std::ptr::null_mut(), 0, false, DUPLICATE_CLOSE_SOURCE);
        }
    }
}

/// Without it the child works too, only less guarded.
fn job(process: &OwnedHandle, memory: Option<usize>) -> Option<OwnedHandle> {
    unsafe {
        let h = CreateJobObjectW(None, PCWSTR::null()).ok()?;
        let job = OwnedHandle::from_raw_handle(h.0);
        let mut l = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        l.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        l.BasicLimitInformation.ActiveProcessLimit = 1;
        if let Some(m) = memory {
            l.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            l.ProcessMemoryLimit = m;
        }
        SetInformationJobObject(h, JobObjectExtendedLimitInformation, (&raw const l).cast(), size_of_val(&l) as u32).ok()?;
        AssignProcessToJobObject(h, HANDLE(process.as_raw_handle())).ok()?;
        Some(job)
    }
}

fn read_frame(from: &mut impl Read, longest: u32) -> io::Result<Frame> {
    let mut head = [0; 5];
    from.read_exact(&mut head)?;
    let n = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    if n > longest {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // Memory for what really comes, not for what was promised.
    let mut b = Vec::new();
    if from.take(n as u64).read_to_end(&mut b)? < n as usize {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok((head[4], b))
}

// ---- the child's side -----------------------------------------------------------------------------

static OUT: OnceLock<Mutex<File>> = OnceLock::new();

/// The child's life: `answer` gets each line, None leaves it without an answer. Ends with the
/// input, so also when fm is gone.
pub fn serve(mut answer: impl FnMut(&str) -> Option<Frame>) -> i32 {
    let input = unsafe {
        // A crash is expected of damaged files: no error window.
        SetErrorMode(SEM_NOGPFAULTERRORBOX | SEM_FAILCRITICALERRORS);
        // The pipes are fm's alone. A library that prints would break the frames, and one that asks
        // for the type of its input while another thread waits for a line would wait with it.
        let own = |n| {
            let h = GetStdHandle(n).ok().filter(|h| !h.is_invalid())?;
            SetStdHandle(n, HANDLE::default()).ok()?;
            Some(File::from_raw_handle(h.0))
        };
        let (Some(input), Some(out)) = (own(STD_INPUT_HANDLE), own(STD_OUTPUT_HANDLE)) else { return 1 };
        let _ = OUT.set(Mutex::new(out));
        input
    };
    for line in io::BufReader::new(input).lines() {
        let Ok(line) = line else { break };
        if let Some((kind, payload)) = answer(&line)
            && send(kind, &payload).is_err()
        {
            break;
        }
    }
    0
}

/// A frame to fm, also unasked and from any thread of the child.
pub fn send(kind: u8, payload: &[u8]) -> io::Result<()> {
    let mut out = OUT.get().ok_or(io::ErrorKind::NotConnected)?.lock().unwrap();
    let n = (payload.len() as u32).to_le_bytes();
    out.write_all(&[n[0], n[1], n[2], n[3], kind])?;
    out.write_all(payload)
}

const BLOCK: usize = 16 << 10;
const BLOCKS: usize = 256;

/// The child's view of the file it is lent. Remembers what it read last, only until the file is
/// given back: the next one may be another of the same size and date. A read fails when nothing
/// is lent.
#[derive(Clone, Default)]
pub struct Borrowed(Arc<Mutex<Cache>>);

#[derive(Default)]
struct Cache {
    /// Never closed here: only fm closes it.
    file: Option<ManuallyDrop<File>>,
    /// Of the file lent last: a stream may be asked for it between requests.
    size: u64,
    /// Why a read of it failed, if one did.
    failed: Option<i32>,
    /// Number and content, the last used one last. Shorter than BLOCK only at the end of the file.
    blocks: Vec<(u64, Vec<u8>)>,
}

/// The file may be read until this is dropped: before the answer, since fm closes the handle then.
pub struct InUse(Borrowed);

impl Drop for InUse {
    fn drop(&mut self) {
        // Waits for a read under way on another thread.
        let mut c = self.0.0.lock().unwrap();
        c.file = None;
        c.blocks.clear();
    }
}

impl Borrowed {
    /// `handle` from the request ([`Lent::handle`]).
    pub fn lend(&self, handle: usize) -> io::Result<InUse> {
        let f = ManuallyDrop::new(unsafe { File::from_raw_handle(handle as *mut _) });
        let size = f.metadata().inspect_err(|e| self.0.lock().unwrap().failed = e.raw_os_error())?.file_size();
        *self.0.lock().unwrap() = Cache { file: Some(f), size, ..Default::default() };
        Ok(InUse(self.clone()))
    }

    pub fn size(&self) -> u64 {
        self.0.lock().unwrap().size
    }

    /// Windows' number of the error that a read of the file lent last ended with. A component
    /// that got the error says something of its own about the file.
    pub fn failed(&self) -> Option<i32> {
        self.0.lock().unwrap().failed
    }

    /// Less than asked for only at the end.
    pub fn read_at(&self, mut at: u64, buf: &mut [u8]) -> io::Result<usize> {
        let mut c = self.0.lock().unwrap();
        let mut n = 0;
        while n < buf.len() {
            let part = c.block(at / BLOCK as u64)?.get((at % BLOCK as u64) as usize..).unwrap_or_default();
            let k = part.len().min(buf.len() - n);
            if k == 0 {
                break;
            }
            buf[n..n + k].copy_from_slice(&part[..k]);
            n += k;
            at += k as u64;
        }
        Ok(n)
    }

    /// For Windows' components. Each stream has a position of its own.
    pub fn stream(&self) -> IStream {
        Stream { file: self.clone(), at: Mutex::new(0) }.into()
    }
}

impl Cache {
    fn block(&mut self, i: u64) -> io::Result<&[u8]> {
        let f = self.file.as_ref().ok_or(io::Error::from_raw_os_error(ERROR_INVALID_HANDLE.0 as i32))?;
        if let Some(p) = self.blocks.iter().rposition(|b| b.0 == i) {
            let b = self.blocks.remove(p);
            self.blocks.push(b);
        } else {
            let (mut b, mut n) = (vec![0; BLOCK], 0);
            while n < BLOCK {
                match f.seek_read(&mut b[n..], i * BLOCK as u64 + n as u64) {
                    Ok(0) => break,
                    Ok(k) => n += k,
                    Err(e) => {
                        self.failed = e.raw_os_error();
                        return Err(e);
                    }
                }
            }
            b.truncate(n);
            if self.blocks.len() == BLOCKS {
                self.blocks.remove(0);
            }
            self.blocks.push((i, b));
        }
        Ok(&self.blocks.last().unwrap().1)
    }
}

#[implement(IStream)]
struct Stream {
    file: Borrowed,
    at: Mutex<u64>,
}

impl ISequentialStream_Impl for Stream_Impl {
    fn Read(&self, pv: *mut core::ffi::c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
        if pv.is_null() {
            return STG_E_INVALIDPOINTER;
        }
        let mut at = self.at.lock().unwrap();
        let r = self.file.read_at(*at, unsafe { std::slice::from_raw_parts_mut(pv.cast(), cb as usize) });
        let n = *r.as_ref().unwrap_or(&0);
        *at += n as u64;
        if !pcbread.is_null() {
            unsafe { *pcbread = n as u32 };
        }
        match r {
            Err(e) => windows::core::Error::from(e).code(),
            Ok(_) if n < cb as usize => S_FALSE,
            Ok(_) => S_OK,
        }
    }

    fn Write(&self, _: *const core::ffi::c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for Stream_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, new: *mut u64) -> windows::core::Result<()> {
        let mut at = self.at.lock().unwrap();
        let base = match from {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => *at,
            STREAM_SEEK_END => self.file.size(),
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        *at = base.checked_add_signed(by).ok_or(STG_E_INVALIDFUNCTION)?;
        if !new.is_null() {
            unsafe { *new = *at };
        }
        Ok(())
    }

    fn SetSize(&self, _: u64) -> windows::core::Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(&self, to: Ref<IStream>, cb: u64, read: *mut u64, written: *mut u64) -> windows::core::Result<()> {
        let to = to.ok()?;
        let mut at = self.at.lock().unwrap();
        let (mut buf, mut n) = (vec![0; BLOCK], 0);
        while n < cb {
            let want = (cb - n).min(BLOCK as u64) as usize;
            let k = self.file.read_at(*at, &mut buf[..want])?;
            if k == 0 {
                break;
            }
            unsafe { to.Write(buf.as_ptr().cast(), k as u32, None).ok()? };
            *at += k as u64;
            n += k as u64;
        }
        for p in [read, written] {
            if !p.is_null() {
                unsafe { *p = n };
            }
        }
        Ok(())
    }

    fn Commit(&self, _: &STGC) -> windows::core::Result<()> {
        Ok(())
    }

    fn Revert(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, stat: *mut STATSTG, _: &STATFLAG) -> windows::core::Result<()> {
        if stat.is_null() {
            return Err(STG_E_INVALIDPOINTER.into());
        }
        unsafe { stat.write(STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: self.file.size(), grfMode: STGM_READ, ..Default::default() }) };
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IStream> {
        let at = *self.at.lock().unwrap();
        Ok(Stream { file: self.file.clone(), at: Mutex::new(at) }.into())
    }
}

/// `fm --dev-helper`, debug builds: a child that does wrong what a child can do wrong
/// (tests/helper.rs).
#[cfg(debug_assertions)]
pub fn dev_child() -> i32 {
    let (file, mut kept) = (Borrowed::default(), None);
    serve(move |line| {
        let mut words = line.split(' ');
        let what = words.next().unwrap_or_default();
        let mut n = words.map(|w| w.parse::<usize>().unwrap_or(0));
        let mut n = || n.next().unwrap_or(0);
        let text = match what {
            "crash" => unsafe {
                (8 as *mut u64).write_volatile(0);
                String::new()
            },
            "hang" => loop {
                std::thread::park();
            },
            "id" => format!("{}", std::process::id()),
            // A handle of its own, which stays open.
            "handle" => {
                let f = ManuallyDrop::new(File::open(std::env::current_exe().unwrap()).unwrap());
                format!("{}", f.as_raw_handle() as usize)
            }
            "silent" => return None,
            "twice" => {
                let _ = send(1, b"first");
                "second".into()
            }
            "frame" => "a".repeat(n()),
            "long" => {
                let _ = OUT.get().unwrap().lock().unwrap().write_all(&[0xFF; 5]);
                return None;
            }
            // Cut off in the middle.
            "short" => {
                let _ = OUT.get().unwrap().lock().unwrap().write_all(&[9, 0, 0, 0, 1, 7]);
                std::process::exit(0);
            }
            "folder" => format!("{}", std::env::current_dir().unwrap().display()),
            "print" => {
                println!("a library that prints");
                "printed".into()
            }
            "memory" => {
                let mut b = Vec::<u8>::new();
                format!("{}", b.try_reserve_exact(n() << 20).is_ok())
            }
            "process" => format!("{}", Command::new(std::env::current_exe().unwrap()).arg("--dev-helper").stdin(Stdio::null()).spawn().is_ok()),
            // A child of its own, which hangs. Answers with its process id.
            "child" => {
                let mut c = Child::start("--dev-helper", None, 0).unwrap();
                c.say("hang").unwrap();
                let id = c.id();
                kept = Some(c);
                format!("{id}")
            }
            // handle, position, length
            "read" => {
                let r = file.lend(n()).and_then(|_in_use| {
                    let (at, mut b) = (n() as u64, vec![0; n()]);
                    let k = file.read_at(at, &mut b)?;
                    b.truncate(k);
                    Ok(b)
                });
                return Some(r.map_or_else(|e| (0, e.to_string().into_bytes()), |b| (1, b)));
            }
            "late" => file.read_at(n() as u64, &mut [0; 4]).map_or_else(|e| format!("{:?}", e.raw_os_error()), |k| format!("read {k}")),
            // Reads for ever; says so once.
            "chew" => {
                let _in_use = file.lend(n());
                let _ = send(2, b"");
                loop {
                    file.0.lock().unwrap().blocks.clear();
                    let _ = file.read_at(0, &mut [0; 64]);
                }
            }
            _ => format!("{line} {}", kept.is_some()),
        };
        Some((1, text.into_bytes()))
    })
}
