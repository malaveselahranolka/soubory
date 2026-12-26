//! New contents for a file that is there. Whatever fails and whenever fm ends, the file is whole and
//! under its name: with the old contents or with the new ones. (On a volume that cannot do it in one
//! step a crash can leave it under a „~fm-…“ name beside.)
//!
//! Not by `ReplaceFileW`, which moves the old file out of the way first: for a moment there is none
//! of that name. The new file is made whole beside the old one and takes its name in one step.
use crate::fsys::wide_path;
use crate::shell::{aside, ops};
use std::fs::{File, FileTimes, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::windows::{fs::FileTimesExt, fs::MetadataExt, fs::OpenOptionsExt, io::AsRawHandle};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{ERROR_SHARING_VIOLATION, HANDLE, WIN32_ERROR};
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::SystemServices::{FILE_PERSISTENT_ACLS, FILE_SUPPORTS_POSIX_UNLINK_RENAME};
use windows::core::PCWSTR;

/// A file that nobody else can write to, rename or delete while this lives.
pub struct Old {
    /// Where it really is, when a link led there.
    path: PathBuf,
    file: File,
}

const CAN_BE_SET: u32 = FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0 | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED.0 | FILE_ATTRIBUTE_PINNED.0 | FILE_ATTRIBUTE_UNPINNED.0;

/// The size of a file and when it was written.
pub type Stamp = (u64, SystemTime);

/// The time for a file that fm has changed: later than the one it had, and an even second, which every
/// file system keeps as it is. (FAT counts in two seconds and rounds up, so there too the time is
/// another one when somebody else writes to the file right after.) Where the old time is not past yet,
/// it is so much later that a comparison of folders, which allows for FAT, sees a newer file too.
pub fn time_after(was: SystemTime) -> SystemTime {
    let even = |t: SystemTime| t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() / 2 * 2);
    UNIX_EPOCH + Duration::from_secs(even(SystemTime::now()).max(even(was) + 6))
}

/// Where a link leads; any other path stays as it is.
fn real(path: &Path) -> io::Result<PathBuf> {
    if std::fs::symlink_metadata(path)?.file_type().is_symlink() { std::fs::canonicalize(path) } else { Ok(path.to_path_buf()) }
}

/// With Windows' own number of the error, which is what everybody here asks for.
fn told(e: windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error(WIN32_ERROR::from_error(&e).map_or(e.code().0, |w| w.0 as i32))
}

fn handle(f: &File) -> HANDLE {
    HANDLE(f.as_raw_handle())
}

fn info(f: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(handle(f), &mut i) }.map_err(told)?;
    Ok(i)
}

/// By what the disk knows the file under every name.
fn id(f: &File) -> io::Result<(u32, u32, u32)> {
    info(f).map(|i| (i.dwVolumeSerialNumber, i.nFileIndexHigh, i.nFileIndexLow))
}

/// The file at `path` for a question about it: nothing of it is read, so nothing is downloaded.
fn look(path: &Path) -> io::Result<File> {
    OpenOptions::new().access_mode(0).open(path)
}

/// The same for every name of a file and for the links that lead to it.
pub fn key(path: &Path) -> String {
    let find = || {
        let f = look(path)?;
        // (Not every disk has numbers that can be trusted; one that knows more names of a file does.)
        if info(&f)?.nNumberOfLinks > 1 { id(&f).map(|i| format!("{i:?}")) } else { std::fs::canonicalize(path).map(|p| ops::key(&p)) }
    };
    find().unwrap_or_else(|_| ops::key(path))
}

impl Old {
    /// For looking, and for `replace`. `write`: for `write_byte`, which others who read it may prevent.
    pub fn open(path: &Path, write: bool) -> io::Result<Old> {
        let path = real(path)?;
        // Windows itself lets nobody write while it reads a picture for its small image, which took it
        // up to 2.3 s for 60 megapixels on a busy computer.
        let file = again(if write { 150 } else { 20 }, &[32, 33], || step("open").and_then(|_| OpenOptions::new().read(true).write(write).share_mode(FILE_SHARE_READ.0).open(&path)))?;
        Ok(Old { path, file })
    }

    pub fn stamp(&self) -> io::Result<Stamp> {
        let m = self.file.metadata()?;
        Ok((m.len(), m.modified()?))
    }

    pub fn read_only(&self) -> io::Result<bool> {
        Ok(self.file.metadata()?.file_attributes() & FILE_ATTRIBUTE_READONLY.0 != 0)
    }

    /// How many names the file has (hard links). The others would keep the old contents.
    pub fn names(&self) -> io::Result<u32> {
        info(&self.file).map(|i| i.nNumberOfLinks)
    }

    /// The first `max` bytes, or all there are.
    pub fn read(&mut self, max: u64) -> io::Result<Vec<u8>> {
        let mut b = Vec::new();
        b.try_reserve_exact(self.file.metadata()?.len().min(max) as usize + 1)?;
        self.file.rewind()?;
        (&self.file).take(max).read_to_end(&mut b)?;
        Ok(b)
    }

    /// Changes one byte, which the disk writes whole or not at all, and gives the file this time. How
    /// that left the file.
    pub fn write_byte(&mut self, at: u64, v: u8, time: SystemTime) -> io::Result<Stamp> {
        self.file.seek(io::SeekFrom::Start(at))?;
        self.file.write_all(&[v])?;
        // Set through this handle, so that Windows sets no other one when it is closed.
        let _ = self.file.set_modified(time);
        if let Err(e) = step("flush").and_then(|_| self.file.sync_all()) {
            // Some drives do not know how to. What the file says now is what counts.
            let mut now = [!v];
            let _ = self.file.seek(io::SeekFrom::Start(at)).and_then(|_| self.file.read_exact(&mut now));
            if now != [v] {
                return Err(e);
            }
        }
        // (Of a file that has gone in this moment nothing will be taken back.)
        Ok(self.stamp().unwrap_or((0, UNIX_EPOCH)))
    }

    /// Puts `new` in the place of the contents, with this time. The file keeps its attributes, rights,
    /// named streams and the time it was made. How that left the file; on an error it is as it was, and
    /// nothing is left beside it. An error with a text in it is the one exception: the file is whole,
    /// but it has this name now.
    pub fn replace(self, new: &[u8], time: SystemTime) -> io::Result<Stamp> {
        self.replace_by(new, time, true)
    }

    /// Not `at_once`: as on volumes that do not know that step.
    fn replace_by(self, new: &[u8], time: SystemTime, at_once: bool) -> io::Result<Stamp> {
        if self.read_only()? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let (path, new_file) = (self.path.clone(), self.beside()?);
        let (stamp, can) = self.fill(&new_file, new, time).inspect_err(|_| remove(&new_file))?;
        let Err(e) = self.put(&new_file, at_once && can) else { return Ok(stamp) };
        if ops::there(&path) || e.get_ref().is_some() {
            remove(&new_file);
            return Err(e);
        }
        // The disk has lost the old one: this is all that is left of the picture.
        match renamed("last", &new_file, &path) {
            Ok(()) => Ok(stamp),
            Err(_) if ops::there(&new_file) => Err(io::Error::other(ops::name(&new_file))),
            Err(_) => Err(e),
        }
    }

    /// A copy of the file under a name of its own: Windows takes along the streams and attributes.
    fn beside(&self) -> io::Result<PathBuf> {
        let dir = self.path.parent().ok_or(io::ErrorKind::NotFound)?;
        let mut tries = 0;
        loop {
            let to = aside(dir, &ops::name(&self.path));
            let (a, b) = (wide_path(&self.path), wide_path(&to));
            match unsafe { CopyFileExW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr()), None, None, None, COPY_FILE_FAIL_IF_EXISTS) } {
                Ok(()) => return Ok(to),
                Err(e) => match told(e) {
                    e if e.kind() == io::ErrorKind::AlreadyExists && tries < 100 => tries += 1,
                    e => return Err(e),
                },
            }
        }
    }

    /// How the new file is then, and whether the volume says that it can replace a file in one step.
    fn fill(&self, new_file: &Path, new: &[u8], time: SystemTime) -> io::Result<(Stamp, bool)> {
        step("copied")?;
        // Not emptied on opening, which would take the streams away.
        let mut f = OpenOptions::new().write(true).open(new_file)?;
        let (one, two) = new.split_at(new.len() / 2);
        f.write_all(one)?;
        step("half")?;
        f.write_all(two)?;
        f.set_len(new.len() as u64)?;
        f.set_times(FileTimes::new().set_created(self.file.metadata()?.created()?).set_modified(time))?;
        let mut can = 0;
        unsafe {
            // Not all of them were copied.
            let w = wide_path(new_file);
            SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(self.file.metadata()?.file_attributes() & CAN_BE_SET | FILE_ATTRIBUTE_ARCHIVE.0)).map_err(told)?;
            GetVolumeInformationByHandleW(handle(&f), None, None, None, Some(&mut can), None).map_err(told)?;
        }
        if can & FILE_PERSISTENT_ACLS != 0 {
            rights(&self.path, new_file)?;
        }
        step("written")?;
        f.sync_all()?;
        let m = f.metadata()?;
        Ok(((m.len(), m.modified()?), can & FILE_SUPPORTS_POSIX_UNLINK_RENAME != 0))
    }

    /// The new file takes the name: in one step of the file system, also while others read the old one.
    /// Where that is not known (FAT, some servers) the old one steps aside, and goes once the new one
    /// has the name. Not by Windows' own replacing: FAT takes the entries of both files away before it
    /// writes the new one, and a disk that fails in between has lost them both.
    fn put(self, new_file: &Path, at_once: bool) -> io::Result<()> {
        step("now")?;
        let was = self.stamp()?;
        let Old { path, file } = self;
        // Somebody else has saved the file meanwhile: theirs stays.
        let theirs = || Err(io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION.0 as i32));
        if at_once {
            // The old file may be taken away from here on, but still not written to.
            let still = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0).open(&path)?;
            drop(file);
            let r = again(20, &BUSY, || {
                step("at once")?;
                if id(&look(&path)?)? == id(&still)? { take_name(new_file, &path) } else { theirs() }
            });
            match r {
                // The file system (or the server) does not know this step after all.
                Err(e) if matches!(e.raw_os_error(), Some(1 | 50 | 87 | 120 | 124)) => {}
                // (Unless only the answer was lost.)
                Err(e) if ops::there(new_file) || !ops::there(&path) => return Err(e),
                _ => return Ok(()),
            }
        } else {
            drop(file);
        }
        let away = aside(path.parent().ok_or(io::ErrorKind::NotFound)?, &ops::name(&path));
        renamed("aside", &path, &away)?;
        // Here nobody else looks for it: now it shows whether it is the one that was read.
        let same = std::fs::metadata(&away).and_then(|m| Ok((m.len(), m.modified()?) == was));
        let Err(e) = same.and_then(|same| if same { renamed("named", new_file, &path) } else { theirs() }) else {
            remove(&away);
            return Ok(());
        };
        let back = renamed("back", &away, &path);
        Err(if back.is_err() && ops::there(&away) { io::Error::other(ops::name(&away)) } else { e })
    }
}

/// Who holds a file for a moment: a virus scanner, an indexer.
const BUSY: [i32; 3] = [5, 32, 33];

/// So many more tries, 20 ms apart, while it fails with one of these.
fn again<T>(tries: u32, busy: &[i32], f: impl Fn() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..tries {
        match f() {
            Err(e) if e.raw_os_error().is_some_and(|c| busy.contains(&c)) => std::thread::sleep(Duration::from_millis(20)),
            r => return r,
        }
    }
    f()
}

fn remove(p: &Path) {
    let _ = again(20, &BUSY, || std::fs::remove_file(p));
}

/// Another name for a file, never that of one that is there. What is on the disk then counts, not the
/// answer: that may be lost on the way.
fn renamed(at: &str, from: &Path, to: &Path) -> io::Result<()> {
    let (a, b) = (wide_path(from), wide_path(to));
    let r = again(20, &BUSY, || step(at).and_then(|_| unsafe { MoveFileExW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr()), MOVEFILE_WRITE_THROUGH) }.map_err(told)));
    if r.is_err() && !ops::there(from) && ops::there(to) { Ok(()) } else { r }
}

/// Gives the file `from` the name `to`, which another file has: that one is gone in the same moment.
fn take_name(from: &Path, to: &Path) -> io::Result<()> {
    /// FILE_RENAME_FLAG_…
    const REPLACE_IF_EXISTS: u32 = 1;
    const POSIX_SEMANTICS: u32 = 2;
    const HEAD: usize = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let f = OpenOptions::new().access_mode(DELETE.0 | SYNCHRONIZE.0).open(from)?;
    let mut name = wide_path(to);
    name.pop();
    // In whole u64s, for the alignment of the handle in it.
    let mut b = vec![0u64; (HEAD + 2 * name.len() + 2).div_ceil(8)];
    unsafe {
        let i = b.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        (*i).Anonymous.Flags = REPLACE_IF_EXISTS | POSIX_SEMANTICS;
        (*i).FileNameLength = 2 * name.len() as u32;
        std::ptr::copy_nonoverlapping(name.as_ptr(), b.as_mut_ptr().byte_add(HEAD).cast(), name.len());
        SetFileInformationByHandle(handle(&f), FileRenameInfoEx, b.as_ptr().cast(), 8 * b.len() as u32).map_err(told)
    }
}

/// Who may do what with `from` holds for `to` too, whether the file has it from the folder or not.
fn rights(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (wide_path(from), wide_path(to));
    let what = DACL_SECURITY_INFORMATION;
    unsafe {
        let mut n = 0;
        let _ = GetFileSecurityW(PCWSTR(from.as_ptr()), what.0, None, 0, &mut n);
        let mut b = vec![0u64; (n as usize).div_ceil(8).max(1)];
        let sd = PSECURITY_DESCRIPTOR(b.as_mut_ptr().cast());
        GetFileSecurityW(PCWSTR(from.as_ptr()), what.0, Some(sd), 8 * b.len() as u32, &mut n).ok().map_err(told)?;
        // Without it Windows forgets that the rights come from the folder.
        let (mut has, mut revision) = (0, 0);
        GetSecurityDescriptorControl(sd, &mut has, &mut revision).map_err(told)?;
        if has & SE_DACL_AUTO_INHERITED.0 != 0 {
            SetSecurityDescriptorControl(sd, SE_DACL_AUTO_INHERIT_REQ, SE_DACL_AUTO_INHERIT_REQ).map_err(told)?;
        }
        SetFileSecurityW(PCWSTR(to.as_ptr()), what, sd).ok().map_err(told)
    }
}

/// Where a test looks at the files or lets something fail.
#[cfg(not(test))]
pub fn step(_: &str) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
pub fn step(at: &str) -> io::Result<()> {
    tests::AT.with_borrow_mut(|f| f.as_mut().map_or(Ok(()), |f| f(at)))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::os::windows::fs::symlink_file;

    type At = Box<dyn FnMut(&str) -> io::Result<()>>;
    thread_local!(pub static AT: std::cell::RefCell<Option<At>> = const { std::cell::RefCell::new(None) });

    /// A folder of the test's own, gone when it ends.
    pub struct Dir(pub PathBuf);

    impl Dir {
        pub fn new(tag: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("fm-swap-{tag}-{}", std::process::id()));
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
        pub fn file(&self, name: &str, b: &[u8]) -> PathBuf {
            let p = self.0.join(name);
            std::fs::write(&p, b).unwrap();
            p
        }
        pub fn names(&self) -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into()).collect();
            v.sort();
            v
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// (What it says of the file it leaves is what the next one finds.)
    fn replace(p: &Path, new: &[u8], at_once: bool) -> io::Result<()> {
        let old = Old::open(p, false)?;
        let time = time_after(old.stamp()?.1);
        let now = old.replace_by(new, time, at_once)?;
        assert_eq!(now, (new.len() as u64, time));
        assert!(!at_once || AT.with_borrow(|a| a.is_some()) || Old::open(p, false)?.stamp()? == now);
        Ok(())
    }

    /// At once, and as on a volume that cannot.
    const WAYS: [bool; 2] = [true, false];

    #[test]
    fn the_file_is_whole_at_every_step_and_after_every_failure() {
        let d = Dir::new("steps");
        let p = d.file("foto.png", b"the old picture");
        for way in WAYS {
            // What is under the name at each step, when all goes well.
            let seen = std::rc::Rc::new(std::cell::RefCell::new(BTreeMap::new()));
            let (log, at) = (seen.clone(), [p.clone(), d.0.join("~fm-foto (2).png")]);
            AT.set(Some(Box::new(move |s| {
                // (Without the one step it lies aside for a moment.)
                log.borrow_mut().insert(s.to_string(), std::fs::read(&at[(s == "named") as usize]).unwrap());
                Ok(())
            })));
            replace(&p, b"new", way).unwrap();
            let steps: Vec<String> = seen.borrow().keys().cloned().collect();
            assert_eq!(steps, if way { &["at once", "copied", "half", "now", "open", "written"][..] } else { &["aside", "copied", "half", "named", "now", "open", "written"] });
            assert!(seen.borrow().values().all(|b| b == b"the old picture"));
            assert_eq!((std::fs::read(&p).unwrap(), d.names()), (b"new".to_vec(), vec!["foto.png".to_string()]));
            // Each step fails once: with a full disk, a disk that is gone, a refusal.
            for s in &steps {
                for code in [112, 21, 5] {
                    std::fs::write(&p, b"the old picture").unwrap();
                    let s = s.clone();
                    AT.set(Some(Box::new(move |at| if at == s { Err(io::Error::from_raw_os_error(code)) } else { Ok(()) })));
                    assert_eq!(replace(&p, b"new", way).unwrap_err().raw_os_error(), Some(code));
                    assert_eq!((std::fs::read(&p).unwrap(), d.names()), (b"the old picture".to_vec(), vec!["foto.png".to_string()]));
                }
            }
            AT.set(None);
            std::fs::write(&p, b"the old picture").unwrap();
        }
    }

    /// A file system or a server that does not know the one step: the other way does it.
    #[test]
    fn a_volume_that_cannot_do_it_at_once_gets_the_other_way() {
        let d = Dir::new("other-way");
        let p = d.file("foto.png", b"old");
        for code in [1, 50, 87, 120, 124] {
            std::fs::write(&p, b"old").unwrap();
            AT.set(Some(Box::new(move |at| if at == "at once" { Err(io::Error::from_raw_os_error(code)) } else { Ok(()) })));
            replace(&p, b"new", true).unwrap();
            assert_eq!((std::fs::read(&p).unwrap(), d.names()), (b"new".to_vec(), vec!["foto.png".to_string()]));
        }
        // Held for a moment by a scanner: tried again.
        let tries = std::rc::Rc::new(std::cell::Cell::new(0));
        let n = tries.clone();
        std::fs::write(&p, b"old").unwrap();
        AT.set(Some(Box::new(move |at| {
            n.set(n.get() + (at == "at once") as i32);
            if at == "at once" && n.get() < 4 { Err(io::Error::from_raw_os_error(32)) } else { Ok(()) }
        })));
        replace(&p, b"new", true).unwrap();
        AT.set(None);
        assert_eq!((std::fs::read(&p).unwrap(), tries.get()), (b"new".to_vec(), 4));
    }

    /// FAT takes the entries of both names away before it writes the new one, and says itself that an
    /// error in between cannot be undone. Whatever one step loses, one whole picture is left.
    #[test]
    fn a_disk_that_fails_in_the_middle_never_takes_both() {
        for bad in ["aside", "named", "back"] {
            let d = Dir::new("lost");
            let p = d.file("foto.png", b"old");
            let dir = d.0.clone();
            AT.set(Some(Box::new(move |s| {
                let gone: &[&str] = match s {
                    "aside" => &["foto.png"],
                    "named" => &["~fm-foto.png"],
                    "back" => &["~fm-foto (2).png"],
                    _ => return Ok(()),
                };
                // (On the way back only once there is one.)
                if s != bad {
                    return if bad == "back" && s == "named" { Err(io::Error::from_raw_os_error(1117)) } else { Ok(()) };
                }
                gone.iter().for_each(|n| std::fs::remove_file(dir.join(n)).unwrap());
                Err(io::Error::from_raw_os_error(1117))
            })));
            let r = replace(&p, b"new", false);
            AT.set(None);
            let left = d.names();
            assert!(!left.is_empty(), "{bad}: both are gone, and it says {r:?}");
            assert!(left.iter().all(|n| matches!(&*std::fs::read(d.0.join(n)).unwrap(), b"old" | b"new")));
            assert_eq!(left, ["foto.png"], "{bad}: {r:?}");
        }
        // Nothing goes back to its name, for a disk that fails or because somebody has taken it: it is
        // said where the picture is.
        for taken in [false, true] {
            let d = Dir::new("told");
            let p = d.file("foto.png", b"old");
            let at = p.clone();
            AT.set(Some(Box::new(move |s| match s {
                "named" | "back" if !taken => Err(io::Error::from_raw_os_error(1117)),
                "named" => std::fs::write(&at, b"theirs"),
                _ => Ok(()),
            })));
            let e = replace(&p, b"new", false).unwrap_err();
            AT.set(None);
            assert_eq!((e.get_ref().is_some(), e.to_string()), (true, "~fm-foto (2).png".into()));
            assert_eq!(std::fs::read(d.0.join("~fm-foto (2).png")).unwrap(), b"old");
            assert_eq!((std::fs::read(&p).ok(), d.names().len()), if taken { (Some(b"theirs".to_vec()), 2) } else { (None, 1) });
        }
        // The answer is lost, not the work.
        for lost in ["aside", "named"] {
            let d = Dir::new("answer");
            let p = d.file("foto.png", b"old");
            let dir = d.0.clone();
            AT.set(Some(Box::new(move |s| {
                if s != lost {
                    return Ok(());
                }
                let (from, to) = if s == "aside" { ("foto.png", "~fm-foto (2).png") } else { ("~fm-foto.png", "foto.png") };
                std::fs::rename(dir.join(from), dir.join(to)).unwrap();
                Err(io::Error::from_raw_os_error(64))
            })));
            replace(&p, b"new", false).unwrap();
            AT.set(None);
            assert_eq!((std::fs::read(&p).unwrap(), d.names()), (b"new".to_vec(), vec!["foto.png".to_string()]));
        }
    }

    /// Another program saves the file while fm waits for its turn: that is the one that stays.
    #[test]
    fn what_others_save_meanwhile_is_not_replaced() {
        for way in WAYS {
            // Written into the file, or put in its place, as many programs do.
            for over in [false, true] {
                if way && !over {
                    // Nobody writes to it: it is held until the end.
                    continue;
                }
                let d = Dir::new("saved");
                let p = d.file("foto.png", b"old");
                let (dir, mut first) = (d.0.clone(), true);
                AT.set(Some(Box::new(move |s| {
                    if !matches!(s, "at once" | "aside") || !std::mem::take(&mut first) {
                        return Ok(());
                    }
                    let to = if over { "theirs" } else { "foto.png" };
                    std::fs::write(dir.join(to), b"saved by another program").unwrap();
                    if over {
                        std::fs::rename(dir.join(to), dir.join("foto.png")).unwrap();
                    }
                    Err(io::Error::from_raw_os_error(32))
                })));
                let r = replace(&p, b"new", way);
                AT.set(None);
                assert_eq!((String::from_utf8(std::fs::read(&p).unwrap()).unwrap(), r.is_err(), d.names()), ("saved by another program".into(), true, vec!["foto.png".to_string()]), "at once: {way}, over: {over}");
            }
        }
    }

    /// Windows reads a picture for its small image and lets nobody write meanwhile.
    #[test]
    fn a_file_that_is_held_for_a_moment_is_opened_after_it() {
        let d = Dir::new("moment");
        let p = d.file("foto.jpg", b"old");
        for (code, times) in [(33, 3), (32, 100)] {
            let mut left = times;
            AT.set(Some(Box::new(move |s| {
                left -= (s == "open") as i32;
                if s == "open" && left >= 0 { Err(io::Error::from_raw_os_error(code)) } else { Ok(()) }
            })));
            let r = Old::open(&p, true).map(drop);
            AT.set(None);
            assert!(r.is_ok(), "{r:?}");
        }
    }

    /// Some drives do not know how to flush; the byte is written all the same.
    #[test]
    fn a_byte_that_is_written_is_no_failure() {
        let d = Dir::new("flush");
        let p = d.file("foto.jpg", b"old");
        for (code, v) in [(1, b'1'), (50, b'2'), (87, b'3')] {
            AT.set(Some(Box::new(move |s| if s == "flush" { Err(io::Error::from_raw_os_error(code)) } else { Ok(()) })));
            let mut f = Old::open(&p, true).unwrap();
            let r = f.write_byte(1, v, time_after(f.stamp().unwrap().1));
            drop(f);
            AT.set(None);
            assert_eq!((r.ok(), std::fs::read(&p).unwrap()[1]), (Old::open(&p, false).unwrap().stamp().ok(), v), "{code}");
        }
    }

    #[test]
    fn what_belongs_to_the_file_stays_with_it() {
        let d = Dir::new("keeps");
        for way in WAYS {
            let p = d.file("foto.png", b"old and rather long contents");
            let stream = |s: &str| PathBuf::from(format!("{}:{s}", p.display()));
            std::fs::write(stream("Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3").unwrap();
            std::fs::write(stream("poznámka"), vec![7; 100_000]).unwrap();
            let made = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
            OpenOptions::new().write(true).open(&p).unwrap().set_times(FileTimes::new().set_created(made).set_modified(made)).unwrap();
            // A right of its own beside those from the folder.
            assert!(crate::helper::quiet("icacls").arg(&p).args(["/grant", "*S-1-1-0:(R)"]).output().unwrap().status.success());
            assert!(crate::helper::quiet("attrib").args(["+h", "+i"]).arg(&p).status().unwrap().success());
            let says = |p: &Path| String::from_utf8_lossy(&crate::helper::quiet("icacls").arg(p).output().unwrap().stdout).into_owned();
            let rights = says(&p);
            assert!(rights.matches(":(").count() > 2 && rights.contains("(I)"), "{rights}");
            let control = |p: &Path| dacl_control(p);
            let was = control(&p);
            replace(&p, b"new", way).unwrap();
            assert_eq!(std::fs::read(&p).unwrap(), b"new");
            assert_eq!(std::fs::read(stream("Zone.Identifier")).unwrap(), b"[ZoneTransfer]\r\nZoneId=3");
            assert_eq!(std::fs::read(stream("poznámka")).unwrap(), vec![7; 100_000]);
            let m = std::fs::metadata(&p).unwrap();
            assert_eq!(m.created().unwrap(), made);
            assert!(m.modified().unwrap() > made);
            assert_eq!(m.file_attributes() & 0x2002, 0x2002, "hidden and not indexed");
            assert_eq!((says(&p), control(&p)), (rights, was));
            assert_eq!(d.names(), ["foto.png"]);
            std::fs::remove_file(&p).unwrap();
        }
    }

    fn dacl_control(p: &Path) -> u16 {
        let w = wide_path(p);
        let mut b = [0u64; 512];
        let sd = PSECURITY_DESCRIPTOR(b.as_mut_ptr().cast());
        let (mut n, mut has, mut revision) = (0, 0, 0);
        unsafe {
            GetFileSecurityW(PCWSTR(w.as_ptr()), DACL_SECURITY_INFORMATION.0, Some(sd), 4096, &mut n).unwrap();
            GetSecurityDescriptorControl(sd, &mut has, &mut revision).unwrap();
        }
        has
    }

    #[test]
    fn a_file_in_use_is_left_as_it_is() {
        let d = Dir::new("held");
        for way in WAYS {
            let p = d.file("foto.png", b"old");
            let held = |share: FILE_SHARE_MODE| OpenOptions::new().read(true).share_mode(share.0).open(&p).unwrap();
            // Somebody reads it and does not want it taken away.
            let other = held(FILE_SHARE_READ);
            assert!(matches!(replace(&p, b"new", way).unwrap_err().raw_os_error(), Some(5 | 32)));
            drop(other);
            assert_eq!((std::fs::read(&p).unwrap(), d.names()), (b"old".to_vec(), vec!["foto.png".to_string()]));
            // Somebody writes to it: it is not even read.
            let other = OpenOptions::new().write(true).open(&p).unwrap();
            assert_eq!(Old::open(&p, false).err().unwrap().raw_os_error(), Some(32));
            drop(other);
        }
        // Somebody reads it who does not mind: they go on with the old contents.
        let p = d.file("foto.png", b"old");
        let mut other = OpenOptions::new().read(true).open(&p).unwrap();
        replace(&p, b"new", true).unwrap();
        let mut b = Vec::new();
        other.read_to_end(&mut b).unwrap();
        assert_eq!((b, std::fs::read(&p).unwrap()), (b"old".to_vec(), b"new".to_vec()));
        // While it is held here, nobody else writes to it, renames it or deletes it.
        let old = Old::open(&p, false).unwrap();
        assert!(OpenOptions::new().write(true).open(&p).is_err() && std::fs::remove_file(&p).is_err() && std::fs::rename(&p, d.0.join("b")).is_err());
        drop(old);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_read_only_file_is_not_replaced() {
        let d = Dir::new("readonly");
        for way in WAYS {
            let p = d.file("foto.png", b"old");
            let set = |on: bool| {
                let mut m = std::fs::metadata(&p).unwrap().permissions();
                m.set_readonly(on);
                std::fs::set_permissions(&p, m).unwrap();
            };
            set(true);
            assert!(Old::open(&p, false).unwrap().read_only().unwrap());
            assert!(replace(&p, b"new", way).is_err());
            assert_eq!(std::fs::read(&p).unwrap(), b"old");
            set(false);
            // The copy beside it was read-only as well.
            for n in d.names().iter().filter(|n| *n != "foto.png") {
                panic!("{n} was left behind");
            }
        }
    }

    #[test]
    fn a_link_stays_a_link() {
        // Windows' own link is always there, and only looked at.
        let users = PathBuf::from(std::env::var_os("SystemDrive").unwrap()).join(r"\Users\All Users");
        assert_eq!(real(&users).unwrap(), std::fs::canonicalize(std::env::var_os("ProgramData").unwrap()).unwrap());
        let d = Dir::new("link");
        // The form in which such a path comes back.
        let p = std::fs::canonicalize(d.file("foto.png", b"old")).unwrap();
        assert!(p.to_string_lossy().starts_with(r"\\?\"));
        for (way, new) in WAYS.into_iter().zip([b"one", b"two"]) {
            replace(&p, new, way).unwrap();
            assert_eq!((std::fs::read(d.0.join("foto.png")).unwrap(), d.names()), (new.to_vec(), vec!["foto.png".to_string()]));
        }
        std::fs::remove_file(&p).unwrap();
        std::fs::create_dir(d.0.join("jinde")).unwrap();
        let p = d.file(r"jinde\foto.png", b"old");
        // Through a linked folder, which anybody may make.
        assert!(crate::helper::quiet("cmd").args(["/c", "mklink", "/J"]).arg(d.0.join("cesta")).arg(d.0.join("jinde")).output().unwrap().status.success());
        for (way, new) in WAYS.into_iter().zip([b"one", b"two"]) {
            replace(&d.0.join(r"cesta\foto.png"), new, way).unwrap();
            assert_eq!(std::fs::read(&p).unwrap(), new);
        }
        assert_eq!(std::fs::read_dir(d.0.join("jinde")).unwrap().count(), 1);
        std::fs::remove_dir(d.0.join("cesta")).unwrap();
        let link = d.0.join("odkaz.png");
        if let Err(e) = symlink_file(&p, &link) {
            // Without the developer mode only an administrator makes one.
            assert_eq!(e.raw_os_error(), Some(1314));
            return eprintln!("no right to make a link: not tested");
        }
        for (way, new) in WAYS.into_iter().zip([b"one", b"two"]) {
            replace(&link, new, way).unwrap();
            assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
            assert_eq!((std::fs::read(&link).unwrap(), std::fs::read(&p).unwrap()), (new.to_vec(), new.to_vec()));
        }
        assert_eq!(d.names(), ["jinde", "odkaz.png"]);
    }

    #[test]
    fn a_changed_file_has_a_time_that_every_disk_keeps() {
        let of = |s: f64| UNIX_EPOCH + Duration::from_secs_f64(s);
        let even = |t: SystemTime| t.duration_since(UNIX_EPOCH).unwrap().as_nanos() % 2_000_000_000 == 0;
        let now = SystemTime::now();
        let t = time_after(of(1e9));
        assert!(even(t) && t <= SystemTime::now() && t + Duration::from_secs(2) > now);
        // Turned twice within a moment, and one whose clock was wrong.
        let later = time_after(t);
        assert!(even(later) && later > t);
        assert_eq!([time_after(of(9e9)), time_after(of(9e9 + 1.5))], [of(9e9 + 6.0); 2]);
    }

    #[test]
    fn every_name_of_a_file_is_the_same_file() {
        let d = Dir::new("key");
        let (a, b) = (d.file("a.png", b"old"), d.file("b.png", b"old"));
        assert!(key(&a) != key(&b) && key(&a) == key(&d.0.join("A.PNG")));
        std::fs::create_dir(d.0.join("jinde")).unwrap();
        let c = d.file(r"jinde\c.png", b"old");
        assert!(crate::helper::quiet("cmd").args(["/c", "mklink", "/J"]).arg(d.0.join("cesta")).arg(d.0.join("jinde")).output().unwrap().status.success());
        assert_eq!(key(&c), key(&d.0.join(r"cesta\c.png")));
        std::fs::remove_dir(d.0.join("cesta")).unwrap();
        std::fs::hard_link(&a, d.0.join(r"jinde\d.png")).unwrap();
        assert_eq!(key(&a), key(&d.0.join(r"jinde\d.png")));
        // One that is not there is what it is called.
        assert_eq!(key(Path::new(r"C:\Nikde\X.png")), r"c:\nikde\x.png");
    }

    #[test]
    fn every_name_of_a_file_is_counted() {
        let d = Dir::new("names");
        let p = d.file("a.png", b"old");
        assert_eq!(Old::open(&p, false).unwrap().names().unwrap(), 1);
        std::fs::hard_link(&p, d.0.join("b.png")).unwrap();
        assert_eq!(Old::open(&p, false).unwrap().names().unwrap(), 2);
    }

    #[test]
    fn a_long_path_is_no_obstacle() {
        let d = Dir::new("long");
        let deep = (0..6).fold(d.0.clone(), |p, i| p.join(format!("{i} {}", "složka ".repeat(8).trim())));
        std::fs::create_dir_all(&deep).unwrap();
        let p = deep.join("foto.png");
        assert!(p.as_os_str().len() > 300);
        for (way, new) in WAYS.into_iter().zip([b"one", b"two"]) {
            std::fs::write(&p, b"old").unwrap();
            replace(&p, new, way).unwrap();
            assert_eq!(std::fs::read(&p).unwrap(), new);
            assert_eq!(std::fs::read_dir(&deep).unwrap().count(), 1);
        }
    }

    /// Others look at the file all the time: it is there, and it is one of the two. (On a busy computer
    /// Windows itself says once in thousands of times that there is none, for up to a tenth of a second.)
    #[test]
    fn nobody_ever_misses_the_file() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        let d = Dir::new("watched");
        let p = d.file("foto.png", &[0; 5000]);
        let (stop, looks, missed) = (AtomicBool::new(false), AtomicUsize::new(0), AtomicUsize::new(0));
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    while !stop.load(SeqCst) {
                        let Ok(b) = std::fs::read(&p) else {
                            missed.fetch_add(1, SeqCst);
                            while !p.exists() && !stop.load(SeqCst) {}
                            continue;
                        };
                        assert!(b.len() == 5000 && b.iter().all(|v| *v == b[0]));
                        looks.fetch_add(1, SeqCst);
                    }
                });
            }
            let all = (0u32..).take_while(|i| *i < 200 || looks.load(SeqCst) <= 200).try_for_each(|i| replace(&p, &[i as u8; 5000], true));
            stop.store(true, SeqCst);
            all.unwrap();
        });
        assert!(p.exists() && missed.load(SeqCst) <= 4, "missed {missed:?} times");
    }

    /// Runs only as the process that the next test ends: replaces the file until then.
    #[test]
    fn replacing_until_the_end() {
        let Some(p) = std::env::var_os("FM_TEST_REPLACE").map(PathBuf::from) else { return };
        for i in 0u32.. {
            replace(&p, &vec![i as u8; 300_000], true).unwrap();
        }
    }

    #[test]
    fn a_process_that_ends_in_the_middle_leaves_a_whole_file() {
        let d = Dir::new("ended");
        let p = d.file("foto.png", &vec![0; 300_000]);
        for i in 0..12 {
            let mut c = crate::helper::quiet(std::env::current_exe().unwrap().to_str().unwrap());
            c.args(["--exact", "swap::tests::replacing_until_the_end"]).env("FM_TEST_REPLACE", &p).stdout(std::process::Stdio::null());
            let was = std::fs::metadata(&p).unwrap().last_write_time();
            let mut c = c.spawn().unwrap();
            // Once it is at work; then at another moment each time.
            while std::fs::metadata(&p).unwrap().last_write_time() == was {
                assert!(c.try_wait().unwrap().is_none(), "it ended by itself");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            std::thread::sleep(std::time::Duration::from_micros(700 * i));
            c.kill().unwrap();
            c.wait().unwrap();
            let b = std::fs::read(&p).unwrap();
            assert!(b.len() == 300_000 && b.iter().all(|v| *v == b[0]), "round {i}");
        }
        // What it had under way lies beside, under a name that says whose it is.
        assert!(d.names().iter().all(|n| n == "foto.png" || n.starts_with("~fm-foto")), "{:?}", d.names());
    }
}
