//! Whether files have the same content, for the search for duplicates and for comparing two folders.
//! Everything goes through open files, never through a path that may mean another file a moment
//! later. No window and no message: it runs on workers.
use crate::{fsys, overlay};
use fm_fs::attrs::is_cloud_placeholder;
use fm_index::CancelToken;
use std::{
    fs::File,
    hash::{DefaultHasher, Hash, Hasher},
    io::{Error, Result},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{FileExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    time::Duration,
};
use windows::Win32::{
    Foundation::HANDLE,
    Storage::FileSystem::*,
    System::{SystemInformation::GetSystemTimeAsFileTime, SystemServices::FILE_SUPPORTS_OPEN_BY_FILE_ID},
};
use windows::core::PCWSTR;

/// What an open file is known by. Two readings that are equal, `id` and `changed` included: nobody
/// wrote to it in between. (The times of a write are certain only once the writer has closed the file.)
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    pub volume: u64,
    /// Its number on the volume, which only this file has. None where the volume has none that
    /// lasts (FAT, exFAT, some servers).
    pub id: Option<u128>,
    pub size: u64,
    pub written: u64,
    /// The last change of anything in it. Unlike `written` no program sets it back. None where the
    /// volume does not keep it, and for a file that somebody goes on writing to.
    pub changed: Option<u64>,
    /// How many names it has.
    pub links: u32,
}

impl Facts {
    pub fn of(f: &File) -> Result<Facts> {
        Facts::and_attrs(f).map(|r| r.0)
    }

    /// Whether an equal reading later proves that nothing was written. Otherwise only the bytes do.
    pub fn sure(&self) -> bool {
        self.id.is_some() && self.changed.is_some()
    }

    /// The clock that gives files their times has not moved since the last change.
    fn just_changed(&self) -> bool {
        let now = unsafe { GetSystemTimeAsFileTime() };
        self.changed.is_some_and(|c| c >= (now.dwHighDateTime as u64) << 32 | now.dwLowDateTime as u64)
    }

    fn and_attrs(f: &File) -> Result<(Facts, u32)> {
        let h = HANDLE(f.as_raw_handle());
        let (mut id, mut b, mut s) = (FILE_ID_INFO::default(), FILE_BASIC_INFO::default(), FILE_STANDARD_INFO::default());
        let (mut serial, mut can) = (0, 0);
        unsafe {
            GetFileInformationByHandleEx(h, FileBasicInfo, (&raw mut b).cast(), size_of_val(&b) as u32)?;
            GetFileInformationByHandleEx(h, FileStandardInfo, (&raw mut s).cast(), size_of_val(&s) as u32)?;
            let known = GetVolumeInformationByHandleW(h, None, Some(&mut serial), None, Some(&mut can), None).is_ok()
                && !bare()
                && can & FILE_SUPPORTS_OPEN_BY_FILE_ID != 0
                && GetFileInformationByHandleEx(h, FileIdInfo, (&raw mut id).cast(), size_of_val(&id) as u32).is_ok();
            let facts = Facts {
                volume: if known { id.VolumeSerialNumber } else { serial as u64 },
                id: known.then(|| u128::from_le_bytes(id.FileId.Identifier)),
                size: s.EndOfFile as u64,
                written: b.LastWriteTime as u64,
                changed: (b.ChangeTime != 0 && !bare()).then_some(b.ChangeTime as u64),
                links: s.NumberOfLinks,
            };
            Ok((facts, b.FileAttributes))
        }
    }
}

/// A test pretends that the disk is one that knows as little as FAT.
fn bare() -> bool {
    #[cfg(test)]
    return tests::BARE.get();
    #[cfg(not(test))]
    false
}

/// A file open for reading, with its facts from before the first byte was read.
#[derive(Debug)]
pub struct Opened {
    pub file: File,
    pub facts: Facts,
}

#[derive(Debug)]
pub enum Refused {
    /// Only in the cloud: reading it would download it.
    Online,
    /// A link or a junction, which stands for something elsewhere.
    Link,
    /// (The search for duplicates only counts them.)
    Failed(#[allow(dead_code)] Error),
}

impl From<Error> for Refused {
    fn from(e: Error) -> Refused {
        Refused::Failed(e)
    }
}

/// Opens a file for reading and stands in nobody's way: others may write to it, rename and delete it.
pub fn open(p: &Path) -> std::result::Result<Opened, Refused> {
    open_sharing(p, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
}

/// The same, and as long as it is open others may do with the file only what `share` allows. What
/// another program is already doing that it does not allow is an error (the file is in use).
pub fn open_sharing(p: &Path, share: FILE_SHARE_MODE) -> std::result::Result<Opened, Refused> {
    if fsys::hung(p) {
        return Err(Error::from_raw_os_error(1460).into());
    }
    #[cfg(debug_assertions)]
    fsys::maybe_fake_hang(p);
    let p = exact(p);
    // The folder's list says what the file is without opening it, which alone could fetch it.
    refuse(listed_attrs(&p)?)?;
    let file = std::fs::OpenOptions::new().read(true).share_mode(share.0).custom_flags((FILE_FLAG_SEQUENTIAL_SCAN | FILE_FLAG_OPEN_NO_RECALL).0).open(&p)?;
    let (mut facts, mut attrs) = Facts::and_attrs(&file)?;
    // Windows' clock goes in steps of some 16 ms, and two writes in one step have the same time. So the
    // step of the last change has to be over before the first byte is read: the next write shows then.
    for _ in 0..3 {
        if !facts.just_changed() {
            break;
        }
        std::thread::sleep(Duration::from_millis(16));
        (facts, attrs) = Facts::and_attrs(&file)?;
    }
    if facts.just_changed() {
        facts.changed = None;
    }
    // It may have gone online in between.
    refuse(attrs)?;
    Ok(Opened { file, facts })
}

/// Whether the open file is what lies at `p`, as Windows' own functions read that path (unlike `exact`).
pub fn lies_at(f: &File, p: &Path) -> bool {
    let same = || {
        let now = std::fs::OpenOptions::new().access_mode(0).custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0).open(p)?;
        let (a, b) = (Facts::of(f)?, Facts::of(&now)?);
        Ok::<bool, Error>(if a.id.is_some() && b.id.is_some() { (a.volume, a.id) == (b.volume, b.id) } else { place(f)? == place(&now)? })
    };
    same().unwrap_or(false)
}

/// Where an open file is now: no two files are in one place.
fn place(f: &File) -> Result<Vec<u16>> {
    let mut buf = vec![0; 32_768];
    let n = unsafe { GetFinalPathNameByHandleW(HANDLE(f.as_raw_handle()), &mut buf, GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_NT.0)) } as usize;
    if n == 0 || n > buf.len() {
        return Err(Error::last_os_error());
    }
    buf.truncate(n);
    Ok(buf)
}

fn refuse(attrs: u32) -> std::result::Result<(), Refused> {
    match attrs {
        a if a & overlay::LINK != 0 => Err(Refused::Link),
        a if is_cloud_placeholder(a) => Err(Refused::Online),
        _ => Ok(()),
    }
}

fn listed_attrs(p: &Path) -> Result<u32> {
    let (w, mut d) = (fsys::wide_os(p), WIN32_FIND_DATAW::default());
    unsafe {
        let h = FindFirstFileExW(PCWSTR(w.as_ptr()), FindExInfoBasic, (&raw mut d).cast(), FindExSearchNameMatch, None, FIND_FIRST_EX_FLAGS(0));
        // The number std knows its errors by.
        let _ = FindClose(h.map_err(|e| Error::from_raw_os_error(e.code().0 & 0xFFFF))?);
    }
    Ok(overlay::attrs(&d))
}

/// The path as Windows takes it word for word: otherwise "a.txt." opens a.txt and "con" the console.
pub(crate) fn exact(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if s.starts_with(r"\\?\") {
        return p.to_path_buf();
    }
    let (head, skip) = if s.starts_with(r"\\") { (r"\\?\UNC\", 2) } else { (r"\\?\", 0) };
    let w: Vec<u16> = head.encode_utf16().chain(p.as_os_str().encode_wide().skip(skip)).collect();
    std::ffi::OsString::from_wide(&w).into()
}

const PIECE: u64 = 64 << 10;

/// Tells most files of one size apart by little reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Sample(u64, u64);

/// The key of the first, the middle and the last 64 kB. Different: so are the files. Equal means
/// nothing yet, only [`same_bytes`] proves it.
pub fn sample(f: &Opened) -> Result<Sample> {
    let size = f.facts.size;
    let mut keys = (DefaultHasher::new(), DefaultHasher::new());
    // One of them begins with a word more, so that they do not agree on everything.
    (size, size).hash(&mut keys.0);
    (size, size, 1).hash(&mut keys.1);
    let mut buf = vec![0; PIECE.min(size) as usize];
    let last = size.saturating_sub(PIECE);
    let mut at = [0, last / 2, last];
    at.sort();
    for (i, off) in at.into_iter().enumerate() {
        // Of a small file it is the same piece again.
        if i > 0 && off == at[i - 1] {
            continue;
        }
        let n = fill(&f.file, &mut buf, off)?;
        buf[..n].hash(&mut keys.0);
        buf[..n].hash(&mut keys.1);
    }
    Ok(Sample(keys.0.finish(), keys.1.finish()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Same,
    Different,
    /// Cancelled before it was known.
    Stopped,
    /// No verdict: the first, the second or both could not be read, or changed since they were opened.
    Unread(bool, bool),
}

const BLOCK: u64 = 4 << 20;

/// Compares two files byte by byte. A verdict counts only when neither has changed since it was
/// opened. `progress` gets how many more bytes of each have been gone through.
pub fn same_bytes(a: &Opened, b: &Opened, cancel: &CancelToken, mut progress: impl FnMut(u64)) -> Verdict {
    let size = a.facts.size;
    let mut same = size == b.facts.size;
    let (mut x, mut y) = (vec![0; BLOCK.min(size) as usize], vec![0; BLOCK.min(size) as usize]);
    let mut off = 0;
    while same && off < size {
        if cancel.is_cancelled() {
            return Verdict::Stopped;
        }
        let want = BLOCK.min(size - off) as usize;
        let read = (fill(&a.file, &mut x[..want], off), fill(&b.file, &mut y[..want], off));
        // The end came too early: it is being written to.
        let bad = (!matches!(read.0, Ok(n) if n == want), !matches!(read.1, Ok(n) if n == want));
        if bad.0 || bad.1 {
            return Verdict::Unread(bad.0, bad.1);
        }
        same = x[..want] == y[..want];
        off += want as u64;
        progress(want as u64);
    }
    let changed = |o: &Opened| Facts::of(&o.file).ok().as_ref() != Some(&o.facts);
    match (changed(a), changed(b)) {
        (false, false) if same => Verdict::Same,
        (false, false) => Verdict::Different,
        (a, b) => Verdict::Unread(a, b),
    }
}

/// Reads until the buffer is full or the file ends.
fn fill(f: &File, buf: &mut [u8], off: u64) -> Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.seek_read(&mut buf[n..], off + n as u64)? {
            0 => break,
            m => n += m,
        }
    }
    Ok(n)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::{cell::Cell, fs, io::Write};

    thread_local! {
        /// Files have no number and no time of change, as on FAT (on this thread).
        pub static BARE: Cell<bool> = const { Cell::new(false) };
    }

    struct Dir(PathBuf);
    impl Dir {
        fn new(name: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("fm-content-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
        fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let p = self.0.join(name);
            fs::write(&p, bytes).unwrap();
            p
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn compare(a: &Path, b: &Path) -> (Verdict, u64) {
        let mut read = 0;
        let v = same_bytes(&open(a).unwrap(), &open(b).unwrap(), &CancelToken::new(), |n| read += n);
        (v, read)
    }

    /// Longer than two blocks, and no two pieces alike.
    fn long() -> Vec<u8> {
        (0..(9 << 20) / 4u32).flat_map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()).collect()
    }

    #[test]
    fn one_other_byte_anywhere_is_a_difference() {
        let d = Dir::new("byte");
        let bytes = long();
        let (a, len) = (d.file("a", &bytes), bytes.len());
        assert_eq!(compare(&a, &d.file("b", &bytes)), (Verdict::Same, len as u64));
        for at in [0, len / 2, len - 1] {
            let mut other = bytes.clone();
            other[at] ^= 1;
            let b = d.file("c", &other);
            assert_eq!(compare(&a, &b).0, Verdict::Different, "{at}");
            assert_ne!(sample(&open(&a).unwrap()).unwrap(), sample(&open(&b).unwrap()).unwrap(), "{at}");
        }
        // Where the sample does not look only the comparison finds it.
        let mut other = bytes.clone();
        other[len / 4] ^= 1;
        let b = d.file("c", &other);
        assert_eq!(sample(&open(&a).unwrap()).unwrap(), sample(&open(&b).unwrap()).unwrap());
        assert_eq!(compare(&a, &b), (Verdict::Different, BLOCK));
        // Another length needs no reading.
        assert_eq!(compare(&a, &d.file("c", &bytes[..len - 1])), (Verdict::Different, 0));
    }

    #[test]
    fn small_and_empty_files_are_compared_whole() {
        let d = Dir::new("small");
        let (a, b, c) = (d.file("a", b"abc"), d.file("b", b"abc"), d.file("c", b"abd"));
        let key = |p: &Path| sample(&open(p).unwrap()).unwrap();
        assert_eq!(key(&a), key(&b));
        assert_ne!(key(&a), key(&c));
        assert_eq!(compare(&a, &b), (Verdict::Same, 3));
        assert_eq!(compare(&a, &c).0, Verdict::Different);
        let (e, f) = (d.file("e", b""), d.file("f", b""));
        assert_eq!(key(&e), key(&f));
        assert_eq!(compare(&e, &f), (Verdict::Same, 0));
    }

    #[test]
    fn a_file_that_changes_meanwhile_gives_no_verdict() {
        let d = Dir::new("grow");
        let bytes = long();
        let (a, b) = (d.file("a", &bytes), d.file("b", &bytes));
        let run = |change: &dyn Fn()| {
            let mut first = true;
            same_bytes(&open(&a).unwrap(), &open(&b).unwrap(), &CancelToken::new(), |_| {
                if std::mem::take(&mut first) {
                    change();
                }
            })
        };
        let append = |p: &Path| fs::OpenOptions::new().append(true).open(p).unwrap().write_all(b"x").unwrap();
        assert_eq!(run(&|| append(&b)), Verdict::Unread(false, true));
        assert_eq!(compare(&a, &b).0, Verdict::Different);
        fs::write(&b, &bytes).unwrap();
        assert_eq!(run(&|| append(&a)), Verdict::Unread(true, false));
        fs::write(&a, &bytes).unwrap();
        // Cut short, so that its end cannot be read any more.
        assert_eq!(run(&|| fs::OpenOptions::new().write(true).open(&b).unwrap().set_len(5 << 20).unwrap()), Verdict::Unread(false, true));
    }

    #[test]
    fn stops_when_cancelled() {
        let d = Dir::new("stop");
        let bytes = long();
        let (a, b) = (open(&d.file("a", &bytes)).unwrap(), open(&d.file("b", &bytes)).unwrap());
        let (token, mut read) = (CancelToken::new(), 0);
        let v = same_bytes(&a, &b, &token, |n| {
            read += n;
            token.cancel();
        });
        assert_eq!((v, read), (Verdict::Stopped, BLOCK));
    }

    #[test]
    fn a_change_is_seen_though_the_write_time_is_set_back() {
        let d = Dir::new("time");
        let p = d.file("a", b"abc");
        let before = open(&p).unwrap().facts;
        assert!(before.sure(), "the temp folder is on NTFS");
        assert_eq!(open(&p).unwrap().facts, before, "reading changes nothing");
        // Also when all of it comes within one step of Windows' clock.
        for _ in 0..50 {
            fs::write(&p, b"abc").unwrap();
            let before = open(&p).unwrap().facts;
            let at = fs::metadata(&p).unwrap().modified().unwrap();
            fs::write(&p, b"xyz").unwrap();
            fs::OpenOptions::new().write(true).open(&p).unwrap().set_modified(at).unwrap();
            let after = open(&p).unwrap().facts;
            assert_eq!((after.size, after.written, after.id), (before.size, before.written, before.id));
            assert_ne!(after, before);
        }
        assert!(!Facts { changed: None, ..before.clone() }.sure() && !Facts { id: None, ..before }.sure());
    }

    #[test]
    fn online_only_files_and_links_are_not_opened() {
        let d = Dir::new("refused");
        let p = d.file("a", b"abc");
        unsafe { SetFileAttributesW(PCWSTR(fsys::wide_path(&p).as_ptr()), FILE_ATTRIBUTE_OFFLINE).unwrap() };
        // Nobody else can open it now: whoever tried would get another error.
        let alone = fs::OpenOptions::new().read(true).share_mode(0).open(&p).unwrap();
        assert!(matches!(open(&p), Err(Refused::Online)));
        drop(alone);
        assert!(matches!(open(&p), Err(Refused::Online)));

        fs::create_dir(d.0.join("dir")).unwrap();
        let link = d.0.join("link");
        assert!(crate::helper::quiet("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(d.0.join("dir")).output().unwrap().status.success());
        assert!(matches!(open(&link), Err(Refused::Link)));
        // (Links to files need a right that not every user has.)
        if std::os::windows::fs::symlink_file(d.file("b", b"abc"), d.0.join("file link")).is_ok() {
            assert!(matches!(open(&d.0.join("file link")), Err(Refused::Link)));
        }
        assert!(matches!(open(&d.0.join("dir")), Err(Refused::Failed(_))));
        assert!(matches!(open(&d.0.join("není")), Err(Refused::Failed(e)) if e.kind() == std::io::ErrorKind::NotFound));
    }

    #[test]
    fn stands_in_nobodys_way_unless_asked_to() {
        let d = Dir::new("share");
        let (p, q) = (d.file("a", b"abc"), d.0.join("b"));
        let o = open(&p).unwrap();
        fs::write(&p, b"abcd").unwrap();
        fs::rename(&p, &q).unwrap();
        assert!(Facts::of(&o.file).unwrap().size == 4 && o.facts.size == 3);
        fs::remove_file(&q).unwrap();
        drop(o);

        fs::write(&p, b"abc").unwrap();
        let kept = open_sharing(&p, FILE_SHARE_READ).unwrap();
        assert!(fs::write(&p, b"x").is_err() && fs::rename(&p, &q).is_err() && fs::remove_file(&p).is_err());
        assert_eq!(fs::read(&p).unwrap(), b"abc");
        drop(kept);
        let writer = fs::OpenOptions::new().append(true).open(&p).unwrap();
        assert!(matches!(open_sharing(&p, FILE_SHARE_READ), Err(Refused::Failed(_))));
        assert!(open(&p).is_ok());
        drop(writer);
    }

    #[test]
    fn a_file_is_known_by_its_number_and_opened_by_its_exact_name() {
        let d = Dir::new("name");
        let (a, b) = (d.file("a.txt", b"abc"), d.0.join("a.txt."));
        fs::write(exact(&b), b"other").unwrap();
        assert_eq!((open(&a).unwrap().facts.size, open(&b).unwrap().facts.size), (3, 5));
        assert_ne!(open(&a).unwrap().facts.id, open(&b).unwrap().facts.id);
        fs::hard_link(&a, d.0.join("c")).unwrap();
        let (one, two) = (open(&a).unwrap().facts, open(&d.0.join("c")).unwrap().facts);
        assert!(one == two && one.links == 2);
        fs::remove_file(exact(&b)).unwrap();
        assert_eq!(exact(Path::new(r"\\s\share\a")), Path::new(r"\\?\UNC\s\share\a"));
        assert_eq!(exact(Path::new(r"\\?\C:\a")), Path::new(r"\\?\C:\a"));
    }
}
