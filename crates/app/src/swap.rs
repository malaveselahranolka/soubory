//! New contents for a file that is there. Whatever fails and whenever fm ends, the file is whole and
//! under its name: with the old contents or with the new ones.
//!
//! Not by `ReplaceFileW`, which moves the old file out of the way first: for a moment there is none
//! of that name. The new file is made whole beside the old one and takes its name in one step.
use crate::fsys::wide_path;
use crate::shell::{aside, ops};
use std::fs::{File, FileTimes, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::windows::{fs::FileTimesExt, fs::MetadataExt, fs::OpenOptionsExt, io::AsRawHandle};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{HANDLE, WIN32_ERROR};
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;
use windows::core::PCWSTR;

/// A file that nobody else can write to, rename or delete while this lives.
pub struct Old {
    /// Where it really is, when a link led there.
    path: PathBuf,
    file: File,
}

const CAN_BE_SET: u32 = FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0 | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED.0 | FILE_ATTRIBUTE_PINNED.0 | FILE_ATTRIBUTE_UNPINNED.0;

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

impl Old {
    /// For looking, and for `replace`. `write`: for `write_byte`, which others who read it may prevent.
    pub fn open(path: &Path, write: bool) -> io::Result<Old> {
        let path = real(path)?;
        let file = OpenOptions::new().read(true).write(write).share_mode(FILE_SHARE_READ.0).open(&path)?;
        Ok(Old { path, file })
    }

    pub fn read_only(&self) -> io::Result<bool> {
        Ok(self.file.metadata()?.file_attributes() & FILE_ATTRIBUTE_READONLY.0 != 0)
    }

    /// How many names the file has (hard links). The others would keep the old contents.
    pub fn names(&self) -> io::Result<u32> {
        let mut i = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(handle(&self.file), &mut i) }.map_err(told)?;
        Ok(i.nNumberOfLinks)
    }

    /// The first `max` bytes, or all there are.
    pub fn read(&mut self, max: u64) -> io::Result<Vec<u8>> {
        let mut b = Vec::new();
        b.try_reserve_exact(self.file.metadata()?.len().min(max) as usize + 1)?;
        self.file.rewind()?;
        (&self.file).take(max).read_to_end(&mut b)?;
        Ok(b)
    }

    /// Changes one byte, which the disk writes whole or not at all.
    pub fn write_byte(&mut self, at: u64, v: u8) -> io::Result<()> {
        self.file.seek(io::SeekFrom::Start(at))?;
        self.file.write_all(&[v])?;
        self.file.sync_all()
    }

    /// Puts `new` in the place of the contents. The file keeps its attributes, rights, named streams
    /// and the time it was made. On an error it is as it was, and nothing is left beside it.
    pub fn replace(self, new: &[u8]) -> io::Result<()> {
        self.replace_by(new, true)
    }

    /// Not `at_once`: as on volumes that do not know that step.
    fn replace_by(self, new: &[u8], at_once: bool) -> io::Result<()> {
        if self.read_only()? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let new_file = self.beside()?;
        let done = self.fill(&new_file, new).and_then(|_| self.put(&new_file, at_once));
        if done.is_err() {
            let _ = std::fs::remove_file(&new_file);
        }
        done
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

    fn fill(&self, new_file: &Path, new: &[u8]) -> io::Result<()> {
        step("copied")?;
        // Not emptied on opening, which would take the streams away.
        let mut f = OpenOptions::new().write(true).open(new_file)?;
        let (one, two) = new.split_at(new.len() / 2);
        f.write_all(one)?;
        step("half")?;
        f.write_all(two)?;
        f.set_len(new.len() as u64)?;
        f.set_times(FileTimes::new().set_created(self.file.metadata()?.created()?))?;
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
        f.sync_all()
    }

    /// The new file takes the name: in one step of the file system, also while others read the old one.
    /// Where that is not known (FAT, some servers) Windows removes the old one first.
    fn put(self, new_file: &Path, at_once: bool) -> io::Result<()> {
        step("now")?;
        if at_once {
            // The old file may be taken away from here on, but still not written to.
            let _still = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0).open(&self.path)?;
            drop(self.file);
            match again(|| take_name(new_file, &self.path)) {
                // The file system (or the server) does not know this step.
                Err(e) if matches!(e.raw_os_error(), Some(1 | 50 | 87 | 120)) => {}
                r => return r,
            }
        } else {
            drop(self.file);
        }
        let (a, b) = (wide_path(new_file), wide_path(&self.path));
        again(|| unsafe { MoveFileExW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr()), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) }.map_err(told))
    }
}

/// A virus scanner or an indexer may have just opened either file: a few more tries.
fn again(f: impl Fn() -> io::Result<()>) -> io::Result<()> {
    for _ in 0..20 {
        match f() {
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) => std::thread::sleep(std::time::Duration::from_millis(20)),
            r => return r,
        }
    }
    f()
}

/// Gives the file `from` the name `to`, which another file has: that one is gone in the same moment.
fn take_name(from: &Path, to: &Path) -> io::Result<()> {
    /// FILE_RENAME_FLAG_…
    const REPLACE_IF_EXISTS: u32 = 1;
    const POSIX_SEMANTICS: u32 = 2;
    const HEAD: usize = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    step("at once")?;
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
fn step(_: &str) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
fn step(at: &str) -> io::Result<()> {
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

    fn replace(p: &Path, new: &[u8], at_once: bool) -> io::Result<()> {
        Old::open(p, false)?.replace_by(new, at_once)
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
            let (log, at) = (seen.clone(), p.clone());
            AT.set(Some(Box::new(move |s| {
                log.borrow_mut().insert(s.to_string(), std::fs::read(&at).unwrap());
                Ok(())
            })));
            replace(&p, b"new", way).unwrap();
            let steps: Vec<String> = seen.borrow().keys().cloned().collect();
            assert_eq!(steps, if way { &["at once", "copied", "half", "now", "written"][..] } else { &["copied", "half", "now", "written"] });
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
        for code in [1, 50, 87, 120] {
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

    /// Others look at the file all the time: it is there, and it is one of the two.
    #[test]
    fn nobody_ever_misses_the_file() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        let d = Dir::new("watched");
        let p = d.file("foto.png", &[0; 5000]);
        let (stop, looks) = (AtomicBool::new(false), AtomicUsize::new(0));
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    while !stop.load(SeqCst) {
                        let b = std::fs::read(&p).unwrap_or_else(|e| {
                            stop.store(true, SeqCst);
                            panic!("{e}")
                        });
                        assert!(b.len() == 5000 && b.iter().all(|v| *v == b[0]));
                        looks.fetch_add(1, SeqCst);
                    }
                });
            }
            for i in 0u32.. {
                if stop.load(SeqCst) || i >= 200 && looks.load(SeqCst) > 200 {
                    break;
                }
                replace(&p, &[i as u8; 5000], true).unwrap();
            }
            stop.store(true, SeqCst);
        });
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
