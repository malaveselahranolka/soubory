//! Tags of deleted items. In the Recycle Bin an item is called `$R…` and keeps its tags under that
//! name; Explorer, the desktop or another program may bring it back without a word to fm. While a
//! tagged item is in the bin, `bin.tsv` says which file it is and where it was, so that it is known
//! again wherever it comes out. Only on another disk it is a new file, which nothing connects to it.
use crate::app::App;
use crate::shell::ops;
use std::{
    collections::HashMap,
    fs::File,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
};
use windows::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER, ERROR_PATH_NOT_FOUND, HANDLE},
    Storage::FileSystem::*,
    System::SystemServices::FILE_SUPPORTS_OPEN_BY_FILE_ID,
};

/// What a file or folder is known by, whatever it is called.
#[derive(Clone, Debug, PartialEq)]
pub struct Id {
    disk: u32,
    /// Its number on the disk, which stays with it through renames and moves. None where the disk
    /// has none (exFAT), and for a file with more names: another of them may be all that is left.
    number: Option<u128>,
    size: u64,
    time: u64,
}

const JUST_LOOK: u32 = FILE_READ_ATTRIBUTES.0;
const ANY: FILE_FLAGS_AND_ATTRIBUTES = FILE_FLAGS_AND_ATTRIBUTES(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0);

/// Files, folders and links, also those another program has open; nothing in the cloud is fetched.
fn open(p: &Path) -> std::io::Result<File> {
    std::fs::OpenOptions::new().access_mode(JUST_LOOK).custom_flags(ANY.0).open(p)
}

impl Id {
    pub fn of(p: &Path) -> Option<Id> {
        let f = open(p).ok()?;
        let h = HANDLE(f.as_raw_handle());
        let (mut i, mut n, mut can) = (BY_HANDLE_FILE_INFORMATION::default(), FILE_ID_INFO::default(), 0);
        let number = unsafe {
            GetFileInformationByHandle(h, &mut i).ok()?;
            i.nNumberOfLinks == 1
                && GetVolumeInformationByHandleW(h, None, None, None, Some(&mut can), None).is_ok()
                && can & FILE_SUPPORTS_OPEN_BY_FILE_ID != 0
                && GetFileInformationByHandleEx(h, FileIdInfo, (&raw mut n).cast(), size_of_val(&n) as u32).is_ok()
        };
        Some(Id {
            disk: i.dwVolumeSerialNumber,
            number: number.then(|| u128::from_le_bytes(n.FileId.Identifier)),
            size: (i.nFileSizeHigh as u64) << 32 | i.nFileSizeLow as u64,
            time: (i.ftLastWriteTime.dwHighDateTime as u64) << 32 | i.ftLastWriteTime.dwLowDateTime as u64,
        })
    }

    fn is(&self, o: &Id) -> bool {
        self.disk == o.disk && if let (Some(a), Some(b)) = (self.number, o.number) { a == b } else { self.looks_like(o) }
    }

    /// A copy on another disk, which may keep times only to two seconds.
    pub fn looks_like(&self, o: &Id) -> bool {
        self.size == o.size && self.time.abs_diff(o.time) <= 20_000_000
    }

    /// Where the item is now: at `was`, or anywhere on the disk that `on` is on. None when it is
    /// gone, an error when that cannot be told.
    pub fn find(&self, was: &Path, on: &Path) -> std::io::Result<Option<PathBuf>> {
        if Id::of(was).is_some_and(|i| self.is(&i)) {
            return Ok(Some(was.to_path_buf()));
        }
        let Some(n) = self.number else { return Ok(None) };
        let disk = open(on)?;
        let id = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: ExtendedFileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 { ExtendedFileId: FILE_ID_128 { Identifier: n.to_le_bytes() } },
        };
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let f = match unsafe { OpenFileById(HANDLE(disk.as_raw_handle()), &id, JUST_LOOK, share, None, ANY) } {
            Ok(h) => unsafe { File::from_raw_handle(h.0) },
            // What NTFS says of a number no file has any more.
            Err(e) if [ERROR_INVALID_PARAMETER, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND].iter().any(|c| e.code() == c.to_hresult()) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut buf = vec![0u16; 32_768];
        let len = unsafe { GetFinalPathNameByHandleW(HANDLE(f.as_raw_handle()), &mut buf, FILE_NAME_NORMALIZED) } as usize;
        if len == 0 || len > buf.len() {
            return Err(std::io::Error::last_os_error());
        }
        let p: std::ffi::OsString = std::os::windows::ffi::OsStringExt::from_wide(&buf[..len]);
        Ok(Some(crate::shell::plain(Path::new(&p))))
    }
}

/// What is written down of a tagged item in the bin.
type Notes = HashMap<String, (PathBuf, Id, PathBuf)>;

fn load(file: &Path) -> Notes {
    let line = |l: &str| {
        let mut c = l.split('\t');
        let mut next = || c.next();
        let (bin, disk, number, size, time) = (PathBuf::from(next()?), next()?.parse().ok()?, next()?, next()?.parse().ok()?, next()?.parse().ok()?);
        let number = if number == "-" { None } else { Some(number.parse().ok()?) };
        Some((ops::key(&bin), (bin, Id { disk, number, size, time }, PathBuf::from(next()?))))
    };
    std::fs::read_to_string(file).unwrap_or_default().lines().filter_map(line).collect()
}

fn save(file: &Path, notes: &Notes) -> std::io::Result<()> {
    let number = |i: &Id| i.number.map_or("-".into(), |n| n.to_string());
    let text: String = notes.values().map(|(bin, i, was)| format!("{}\t{}\t{}\t{}\t{}\t{}\n", bin.display(), i.disk, number(i), i.size, i.time, was.display())).collect();
    let tmp = file.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, file)
}

/// The bin's folder on its disk that `p` is in, and the deleted item `p` is or is inside of.
fn places(p: &Path) -> (PathBuf, PathBuf) {
    let item = crate::tags::bin_item(p).unwrap_or_else(|| p.to_path_buf());
    (item.parent().unwrap_or(p).to_path_buf(), item)
}

/// Writes down the tagged items that are in the bin, gives the tags back to those that came out
/// without fm, and forgets those that are gone for good. True when a file got its tags back.
pub fn sweep() -> bool {
    static WAITS: AtomicBool = AtomicBool::new(false);
    static TURN: Mutex<()> = Mutex::new(());
    // One that has not begun yet will see all there is to see. (Tests need their own result.)
    if WAITS.swap(true, SeqCst) && !cfg!(test) {
        return false;
    }
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    WAITS.store(false, SeqCst);
    let file = crate::tags::dir().join("bin.tsv");
    let known = load(&file);
    let mut notes = Notes::new();
    let (mut back, mut gone) = (Vec::new(), Vec::new());
    for p in crate::tags::in_bin() {
        let k = ops::key(&p);
        let note = known.get(&k).cloned();
        // A stuck drive must not hold up the others.
        if crate::fsys::hung(&p) {
            notes.extend(note.map(|n| (k, n)));
            continue;
        }
        // The backup of an old disk: a file there is one like any other.
        if note.is_none() && !crate::tags::real_bin(&p) {
            continue;
        }
        let (bin, item) = places(&p);
        if ops::there(&p) {
            let new = || {
                let was = crate::shell::long_form(&crate::undo::info_record(&item)?.0);
                Some((p.clone(), Id::of(&p)?, crate::tags::at(&was, p.strip_prefix(&item).ok()?)))
            };
            notes.extend(note.or_else(new).map(|n| (k, n)));
            continue;
        }
        // Its disk is unplugged, or another one has its letter now: it waits.
        let here = Id::of(&bin).filter(|b| note.as_ref().is_none_or(|n| n.1.disk == b.disk)).is_some();
        match note {
            _ if !here => notes.extend(note.map(|n| (k, n))),
            Some(n) => match n.1.find(&n.2, &bin) {
                Ok(Some(to)) => back.push((p, to)),
                Ok(None) => gone.push(p),
                Err(_) => {
                    notes.insert(k, n);
                }
            },
            None => gone.push(p),
        }
    }
    if notes != known
        && let Err(e) = save(&file, &notes)
    {
        crate::prefs::log(&format!("bin.tsv not saved: {e}"));
    }
    crate::tags::moved(&back);
    crate::tags::gone(&gone);
    !back.is_empty()
}

/// A listing is shown: what another program took out of the bin may be in it.
pub fn look(app: &mut App) {
    // A picture of the window (`--render`) changes nothing.
    if (app.offscreen && !cfg!(test)) || crate::tags::in_bin().is_empty() {
        return;
    }
    crate::bg::run(app, sweep, |app, back| {
        if back {
            crate::shell::tags_changed(app);
        }
    });
}

/// Something was deleted: written down before the program may end.
pub fn deleted() {
    if crate::tags::in_bin().is_empty() {
        return;
    }
    if crate::win::hub().is_invalid() {
        sweep(); // tests
        return;
    }
    let guard = crate::win::OpGuard::new();
    std::thread::spawn(move || {
        let _guard = guard;
        sweep();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_deleted_item_in_the_bin() {
        // The last two are a disk connected as a folder, and Dokumenty on a server.
        for bin in [r"C:\$Recycle.Bin\S-1-5-21-1", r"F:\$RECYCLE.BIN", r"D:\disky\foto\$RECYCLE.BIN\S-1-5-21-1", r"\\server\lide\jana\Dokumenty\$RECYCLE.BIN"] {
            assert!(!crate::undo::deleted(Path::new(bin)) && crate::tags::bin_item(Path::new(bin)).is_none(), "{bin}");
            for tail in ["", r"d\$Rx.txt"] {
                let item = Path::new(bin).join("$RABC123");
                let p = crate::tags::at(&item, Path::new(tail));
                assert_eq!((crate::tags::binned(&p), crate::undo::deleted(&p)), (true, tail.is_empty()), "{bin} {tail}");
                assert_eq!(places(&p), (bin.into(), item), "{tail}");
            }
        }
        for p in [r"C:\$Recycle.Bin", r"C:\$Recycle.Bin\S-1-5-21-1\$IABC123", r"C:\x\$RABC123", r"C:\$RABC123"] {
            assert!(!crate::undo::deleted(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn a_file_is_known_again_by_its_number_or_by_its_looks() {
        let d = std::env::temp_dir().join(format!("fm-trace-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (a, b) = (d.join("a.txt"), d.join("ž b.txt"));
        std::fs::write(&a, "one").unwrap();
        let id = Id::of(&a).unwrap();
        let unnumbered = Id { number: None, ..id.clone() };
        assert!(id.number.is_some());
        for i in [&id, &unnumbered] {
            assert_eq!(i.find(&a, &d).unwrap(), Some(a.clone()));
        }
        // Under another name only the number tells; the same name with other contents is another file.
        std::fs::rename(&a, &b).unwrap();
        std::fs::write(&a, "other").unwrap();
        assert_eq!((id.find(&a, &d).unwrap(), unnumbered.find(&a, &d).unwrap()), (Some(b.clone()), None));
        std::fs::remove_file(&b).unwrap();
        assert_eq!(id.find(&a, &d).unwrap(), None);
        // The disk is not there: nothing can be said.
        assert!(id.find(&b, &d.join("nowhere")).is_err());
        // Another disk with the same letter has nothing to do with it.
        assert!(!Id { disk: id.disk ^ 1, ..id.clone() }.is(&id));

        let file = d.join("bin.tsv");
        let notes: Notes = [(a.clone(), id, b.clone()), (b.clone(), unnumbered, a.clone())].into_iter().map(|n| (ops::key(&n.0), n)).collect();
        save(&file, &notes).unwrap();
        assert!(load(&file) == notes);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
