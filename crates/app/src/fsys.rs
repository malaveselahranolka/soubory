//! Folder listing, Explorer-compatible sorting and localized formatting.
use std::{
    cell::RefCell,
    cmp::Ordering,
    collections::HashMap,
    ffi::c_void,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering as AtomicOrdering},
    },
    time::{Duration, Instant},
};
use crate::links;
use windows::{
    Win32::{
        Foundation::*,
        Globalization::*,
        Storage::FileSystem::*,
        System::{Com::*, SystemInformation::GetLocalTime, Time::*},
        UI::{Shell::*, WindowsAndMessaging::PostMessageW},
    },
    core::*,
};

const PROBE_DEADLINE: Duration = Duration::from_millis(300);
const DIR_DEADLINE: Duration = Duration::from_millis(200);
/// The tests share the drives and what is known of them, on a machine that may stop any of them for
/// longer than 3 s.
const HUNG_AFTER: Duration = Duration::from_secs(if cfg!(test) { 60 } else { 3 });
/// How long a list of paths waits for each drive, and for another list that asks there.
const ANSWER_FOR: Duration = Duration::from_secs(if cfg!(test) { 30 } else { 2 });
/// Time one listing may spend on localized folder names.
const LABELS_FOR: Duration = Duration::from_millis(300);

/// Drive root (`"X:\\"`, uppercase) or UNC share (`"\\\\server\\share"`, lowercase); `None` otherwise.
pub(crate) fn root_key(p: &Path) -> Option<String> {
    use std::path::{Component, Prefix};
    match p.components().next()? {
        Component::Prefix(pre) => match pre.kind() {
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                Some(format!("{}:\\", (d as char).to_ascii_uppercase()))
            }
            Prefix::UNC(srv, share) | Prefix::VerbatimUNC(srv, share)
                if !srv.is_empty() && !share.is_empty() =>
            {
                Some(format!(
                    r"\\{}\{}",
                    srv.to_string_lossy().to_ascii_lowercase(),
                    share.to_string_lossy().to_ascii_lowercase()
                ))
            }
            _ => None,
        },
        _ => None,
    }
}

/// `X:\`: a drive with a letter. (A share has no parent folder either.)
pub fn is_letter(p: &Path) -> bool {
    p.parent().is_none() && root_key(p).is_some_and(|k| !k.starts_with('\\'))
}

/// FM_FAKE_EXTERNAL=D: makes the drive look like one on a USB cable; "Vysunout" then only
/// pretends (removal.rs).
#[cfg(debug_assertions)]
pub fn fake_external(root: &str) -> bool {
    std::env::var("FM_FAKE_EXTERNAL").is_ok_and(|v| root.get(..2).is_some_and(|d| d.eq_ignore_ascii_case(&v)))
}

#[cfg(debug_assertions)]
pub(crate) fn maybe_fake_hang(p: &Path) {
    let Some(val) = std::env::var_os("FM_FAKE_HANG") else {
        return;
    };
    let Some(target) = links::key(p) else {
        return;
    };
    let val = val.to_string_lossy();
    let hit = val.split([',', ';']).any(|tok| {
        let tok = tok.trim();
        if tok.is_empty() {
            return false;
        }
        let norm = if tok.len() == 1 && tok.as_bytes()[0].is_ascii_alphabetic() {
            Some(format!("{}:\\", tok.to_ascii_uppercase()))
        } else {
            root_key(Path::new(tok))
        };
        norm.as_deref() == Some(target.as_str())
    });
    if hit {
        // A disk that only needs a while to spin up: FM_FAKE_HANG_MS=5000.
        let ms = std::env::var("FM_FAKE_HANG_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(60_000);
        std::thread::sleep(Duration::from_millis(ms));
    }
}

/// Debug builds: `FM_FAKE_DEAD=D:` makes every listing or capacity read on D: stall 5 s and then
/// fail, like a dying USB stick (`FM_FAKE_HANG` stalls once and then answers).
#[cfg(debug_assertions)]
fn fake_dead(p: &Path) -> bool {
    let hit = std::env::var("FM_FAKE_DEAD")
        .ok()
        .zip(links::key(p))
        .is_some_and(|(v, k)| k.len() == 3 && k[..2].eq_ignore_ascii_case(v.trim()));
    if hit {
        std::thread::sleep(Duration::from_secs(5));
    }
    hit
}

/// Local drives whose read stalled past HUNG_AFTER and then failed, and when. A dying USB stick
/// fails every read only after a long retry, so for a while nothing reads it on its own; a drive
/// event, F5 and going to a folder there ([`retry`]) ask it again.
static DEAD: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());
const DEAD_FOR: Duration = Duration::from_secs(30);

fn is_dead(key: &str) -> bool {
    DEAD.lock().unwrap().iter().any(|(k, at)| k == key && at.elapsed() < DEAD_FOR)
}

/// For the tests of those who ask whether it does.
#[cfg(test)]
pub fn pretend_dead(root: &str) {
    DEAD.lock().unwrap().push((root.into(), Instant::now()));
}

/// Its drive stalled and then failed a moment ago.
pub fn dead(p: &Path) -> bool {
    links::key(p).is_some_and(|k| is_dead(&k))
}

/// The user asks for `p` again: its drive gets another try, however it failed last time.
pub fn retry(p: &Path) {
    if let Some(k) = links::key(p) {
        DEAD.lock().unwrap().retain(|d| d.0 != k);
    }
}

/// Drives and servers that were asked whether they can be reached, each once. On a worker.
#[derive(Default)]
pub struct Ways(HashMap<String, Option<u32>>);

impl Ways {
    /// Why nothing at `p` can be reached now, as an error of Windows: its drive is out or does not
    /// answer, its server is off. None: what is not found there is not there. Windows says "not
    /// found" of both.
    pub fn blocked(&mut self, p: &Path) -> Option<u32> {
        let key = links::key(p)?;
        *self.0.entry(key.clone()).or_insert_with(|| if hung(p) { Some(1460) } else { root_says(&key) })
    }
}

/// Asks the root of a drive or a share ([`links::key`]): why there is no way to it, None when there is.
fn root_says(key: &str) -> Option<u32> {
    no_way(std::fs::metadata(format!("{}\\", key.trim_end_matches('\\'))).err()?.raw_os_error()? as u32, key.len() > 3 && !key.starts_with(r"\\?\"))
}

/// What a root that cannot be read says of the way to it. (No access is an answer.)
fn no_way(code: u32, server: bool) -> Option<u32> {
    match code {
        5 => None,
        2 | 3 => Some(if server { 53 } else { 15 }),
        c => Some(c),
    }
}

/// A drive letter nothing has here. The first is only away: a test for which one falls silent takes one of
/// its own (K:, P: and U: have theirs by name).
#[cfg(test)]
pub(crate) fn free_drive(n: usize) -> PathBuf {
    ["J:\\", "L:\\", "M:\\", "N:\\", "T:\\", "W:\\", "I:\\", "G:\\", "Z:\\"].iter().map(PathBuf::from).filter(|p| gone(p)).nth(n).unwrap()
}

/// The drive of `p` has kept a reader waiting for a minute, or answers.
#[cfg(test)]
pub(crate) fn hangs(p: &Path, on: bool) {
    let key = root_key(p).unwrap();
    if on {
        dir_tracker().map.lock().unwrap().insert(key, vec![(u64::MAX, Instant::now() - Duration::from_secs(60))]);
    } else {
        dir_tracker().forget(&key);
    }
}

/// The device itself failed (not ready, CRC, gone, I/O error…), as opposed to an answer about the
/// folder (no access, not found) that only came late because a disk had to spin up.
fn device_error(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(21 | 23 | 27 | 31 | 55 | 121 | 433 | 483 | 1117 | 1167))
}

/// False for network drives: no drive event would clear them, so they keep failing per call.
pub(crate) fn mark_dead(p: &Path) -> bool {
    let Some(k) = links::key(p).filter(|k| k.len() == 3) else { return false };
    let w = wide(&k);
    if unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) } == 4 {
        return false;
    }
    let mut dead = DEAD.lock().unwrap();
    dead.retain(|d| d.0 != k);
    dead.push((k, Instant::now()));
    true
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// FILETIME ticks (UTC).
    pub modified: u64,
    pub created: u64,
    pub attrs: u32,
    /// Full path for items outside the current folder (search results, Recents, drives).
    pub full: Option<PathBuf>,
    /// Shell locations (Recycle Bin, Network, devices): the item's absolute ID list.
    pub shell: Option<crate::shellns::ShellId>,
    /// Recycle Bin: where the item was deleted from.
    pub origin: Option<String>,
    /// A folder whose size the index reported (0 then means empty, not unknown).
    pub sized: bool,
    /// The name lists show when it is not `name`: a folder Windows localizes ("Dokumenty" for
    /// Documents). Only for showing, sorting and typing ahead; paths and renames use `name`.
    pub label: Option<String>,
}

impl Entry {
    /// Files always; a folder once the index has reported it (or when it carries a size).
    pub fn size_known(&self) -> bool {
        !self.missing() && (!self.is_dir || self.sized || self.size > 0)
    }
    /// A row of [`entries_kept`] with nothing at its path now: its drive may be unplugged. (No item
    /// on a disk is without attributes, and only folders are `sized`.)
    pub fn missing(&self) -> bool {
        self.attrs == 0 && self.sized
    }
    pub fn ext(&self) -> &str {
        if self.is_dir {
            return "";
        }
        match self.name.rfind('.') {
            Some(i) if i > 0 => &self.name[i + 1..],
            _ => "",
        }
    }
    /// The name as lists show it. Shortcuts never show their extension, as in Explorer; other
    /// files do when `ext` (the user's setting) is on.
    pub fn shown(&self, ext: bool) -> &str {
        if let Some(l) = &self.label {
            return l;
        }
        let e = self.ext();
        // A shell place's names are already the ones to show.
        if e.is_empty() || self.shell.is_some() {
            return &self.name;
        }
        let never = ["lnk", "url", "pif"].iter().any(|n| e.eq_ignore_ascii_case(n));
        if ext && !never { &self.name } else { &self.name[..self.name.len() - e.len() - 1] }
    }
    pub fn is_hidden(&self) -> bool {
        self.attrs & FILE_ATTRIBUTE_HIDDEN.0 != 0
    }
    /// OneDrive or other cloud file that is not on disk: never read its content.
    pub fn is_placeholder(&self) -> bool {
        fm_fs::attrs::is_cloud_placeholder(self.attrs)
    }
    /// Tells the item apart from the others of its list: its path, or its name in a folder.
    pub fn id(&self) -> &std::ffi::OsStr {
        self.full.as_deref().map_or(std::ffi::OsStr::new(&self.name), Path::as_os_str)
    }
    /// No path, only a shell ID (a phone, a file in a ZIP).
    pub fn id_only(&self) -> bool {
        self.full.is_none() && self.shell.is_some()
    }
    pub fn path_in(&self, dir: &Path) -> PathBuf {
        self.full.clone().unwrap_or_else(|| dir.join(&self.name))
    }
}

/// What the disk says about one path.
#[derive(Clone)]
enum Seen {
    There(Entry),
    /// Definitely not there (any more), or not for us.
    Gone,
    /// The drive or the server did not answer: nothing is known.
    Silent,
}

/// Not found, no access, not a name: an answer. Any other error came from the way there.
pub(crate) fn answers(code: i32) -> bool {
    matches!(code, 2 | 3 | 5 | 123 | 161)
}

/// Asks about one path by its attributes alone (never opens the file, so cloud placeholders
/// stay online-only).
fn see(p: &Path) -> Seen {
    // Of a link itself, wherever it leads.
    let dir = p.parent().unwrap_or(p);
    if hung(dir) {
        let mut owed = OWED.lock().unwrap();
        if !owed.iter().any(|o| links::key(o) == links::key(dir)) {
            owed.push(dir.to_path_buf());
        }
        // Written down first: one that answers in between is asked, nobody would say it again.
        if hung(dir) {
            return Seen::Silent;
        }
    }
    #[cfg(debug_assertions)]
    maybe_fake_hang(dir);
    let w = wide_path(p);
    let mut d = WIN32_FILE_ATTRIBUTE_DATA::default();
    let got = unsafe { GetFileAttributesExW(PCWSTR(w.as_ptr()), GetFileExInfoStandard, (&mut d as *mut WIN32_FILE_ATTRIBUTE_DATA).cast()) };
    if let Err(e) = got {
        return if answers(e.code().0 & 0xFFFF) { Seen::Gone } else { Seen::Silent };
    }
    let is_dir = d.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
    Seen::There(Entry {
        is_dir,
        // Of a folder NTFS says how long the list of its names is.
        size: if is_dir { 0 } else { ((d.nFileSizeHigh as u64) << 32) | d.nFileSizeLow as u64 },
        modified: ft(d.ftLastWriteTime),
        created: ft(d.ftCreationTime),
        attrs: d.dwFileAttributes,
        ..bare_entry(p)
    })
}

/// An item of which only the path is known.
pub(crate) fn bare_entry(p: &Path) -> Entry {
    Entry {
        name: p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string_lossy().into_owned()),
        is_dir: false,
        size: 0,
        modified: 0,
        created: 0,
        attrs: 0,
        full: Some(named(p)),
        shell: None,
        origin: None,
        sized: false,
        label: None,
    }
}

/// An entry for one path; `None` when it no longer exists or its drive does not answer.
pub fn entry_of(p: &Path) -> Option<Entry> {
    match see(p) {
        Seen::There(e) => Some(e),
        _ => None,
    }
}

/// Entries for paths all over the machine (Recents, a tag), in their order; what no longer exists
/// is left out. On a worker: each drive and share is asked on a thread of its own, and one that
/// does not answer within ANSWER_FOR gives what it said last time (at worst just the names).
/// When it answers after all and that changes the list, WM_APP_KNOWN (KNOWN_ITEMS) tells.
pub fn entries_of(paths: Vec<PathBuf>) -> Vec<Entry> {
    seen_of(paths).into_iter().filter_map(|(p, s)| match s {
        Some(Seen::There(e)) => Some(e),
        Some(Seen::Gone) => None,
        _ => Some(bare_entry(&p)),
    }).collect()
}

/// The same for a list that loses nothing by itself: what is not there, or does not answer, stays as
/// a row that says so ([`Entry::missing`]).
pub fn entries_kept(paths: Vec<PathBuf>) -> Vec<Entry> {
    seen_of(paths).into_iter().map(|(p, s)| if let Some(Seen::There(e)) = s { e } else { Entry { sized: true, ..bare_entry(&p) } }).collect()
}

/// Something on each drive or share that hung when a list of paths asked there.
static OWED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Whether one of them does not hang any more: the lists of paths have to ask again.
pub fn owed() -> bool {
    let mut owed = OWED.lock().unwrap();
    let before = owed.len();
    owed.retain(|p| hung(p));
    owed.len() < before
}

/// Drives and shares being asked, since when, and what lists that did not wait for that want to know
/// there: a dead server is not asked by a second thread meanwhile, the first one asks for them too.
static ASKING: Mutex<Vec<(String, Instant, Vec<PathBuf>)>> = Mutex::new(Vec::new());

/// What is known of each path after the wait.
fn seen_of(paths: Vec<PathBuf>) -> Vec<(PathBuf, Option<Seen>)> {
    static LAST: LazyLock<Mutex<HashMap<PathBuf, Seen>>> = LazyLock::new(Default::default);
    let mut groups: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let dir = |p: &Path| p.parent().unwrap_or(p).to_path_buf();
    for p in &paths {
        groups.entry(links::key(&dir(p)).unwrap_or_default()).or_default().push(p.clone());
    }
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let late = Arc::new(Mutex::new(false));
    for (key, mut group) in groups {
        // Another list asks there now: this one after it, unless that one waits for a dead server
        // (true). Then what was known last has to do, and the other list asks for the rest.
        let free = |key: &String, group: &mut Vec<PathBuf>| {
            let mut asking = ASKING.lock().unwrap();
            if let Some(a) = asking.iter_mut().find(|a| a.0 == *key) {
                let stuck = a.1.elapsed() >= ANSWER_FOR;
                if stuck {
                    a.2.append(group);
                }
                return Some(stuck);
            }
            asking.push((key.clone(), Instant::now(), Vec::new()));
            None
        };
        let mut taken = free(&key, &mut group);
        if taken == Some(true) {
            continue;
        }
        let (tx, late) = (tx.clone(), late.clone());
        std::thread::spawn(move || {
            while let Some(stuck) = taken {
                if stuck {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
                taken = free(&key, &mut group);
            }
            let (mut news, mut others, mut elsewhere) = (false, false, Vec::new());
            loop {
                for p in group {
                    // Through a link it is on another drive, which was not known.
                    if root_key(&p).as_ref() == Some(&key) && !hung(&dir(&p)) && links::place(&dir(&p)).as_ref() != Some(&key) {
                        elsewhere.push(p);
                        continue;
                    }
                    let seen = see(&p);
                    let mut last = LAST.lock().unwrap();
                    match (&seen, last.get(&p)) {
                        // Nothing new: what is shown stays.
                        (Seen::Silent, _) | (Seen::Gone, Some(Seen::Gone)) => continue,
                        (Seen::There(e), Some(Seen::There(o))) if (e.size, e.modified, e.attrs) == (o.size, o.modified, o.attrs) => continue,
                        _ => {}
                    }
                    news = true;
                    last.insert(p, seen);
                }
                let mut asking = ASKING.lock().unwrap();
                // It answers: whoever comes now waits again.
                group = asking.iter_mut().find(|a| a.0 == key).map(|a| (a.1 = Instant::now(), std::mem::take(&mut a.2)).1).unwrap_or_default();
                if group.is_empty() {
                    asking.retain(|a| a.0 != key);
                    break;
                }
                group.sort();
                group.dedup();
                others = true;
            }
            if !elsewhere.is_empty() {
                seen_of(elsewhere);
                news = true;
            }
            // Done and "too late" are told apart under one lock, so no news falls in between.
            let too_late = late.lock().unwrap();
            drop(tx);
            if (*too_late || others) && news {
                post_hub(crate::win::WM_APP_KNOWN, KNOWN_ITEMS);
            }
        });
    }
    drop(tx);
    // Every thread drops its sender when it is done; nothing is ever sent.
    if rx.recv_timeout(ANSWER_FOR) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
        *late.lock().unwrap() = true;
    }
    let last = LAST.lock().unwrap();
    paths.into_iter().map(|p| {
        let seen = last.get(&p).cloned();
        (p, seen)
    }).collect()
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// `wide` for a path or a name exactly as it is on the disk, also when it is no valid text.
pub fn wide_os(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    std::os::windows::ffi::OsStrExt::encode_wide(s.as_ref()).chain([0]).collect()
}

pub fn wide_path(p: &Path) -> Vec<u16> {
    // Long paths need the \\?\ prefix for the Find* APIs.
    if p.as_os_str().len() > 240 || odd(p) { wide_os(exact(p)) } else { wide_os(p) }
}

/// The path as Windows takes it word for word: otherwise "a.txt." is a.txt and "con" may be the console.
pub fn exact(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if s.starts_with(r"\\?\") {
        return p.to_path_buf();
    }
    let (head, skip) = if s.starts_with(r"\\") { (r"\\?\UNC\", 2) } else { (r"\\?\", 0) };
    let w: Vec<u16> = head.encode_utf16().chain(std::os::windows::ffi::OsStrExt::encode_wide(p.as_os_str()).skip(skip)).collect();
    <std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&w).into()
}

/// A name in `p` ends in a dot or a space (from Linux, a Mac, an archive), or is one Windows keeps for a
/// device: written as usual, the path leads to another item, "x.txt." to x.txt beside it. The shell and
/// most programs know no other way to write it, so nothing of theirs may get such a path.
pub fn odd(p: &Path) -> bool {
    let of = |n: &std::ffi::OsStr| matches!(n.as_encoded_bytes().last(), Some(b'.' | b' ')) || fm_fs::is_reserved(&n.to_string_lossy()) && is_device(p);
    p.is_absolute() && p.components().any(|c| matches!(c, std::path::Component::Normal(n) if of(n)))
}

/// Windows 11 takes only the bare name for the device, older ones do so in any folder.
fn is_device(p: &Path) -> bool {
    let (w, mut out) = (wide_os(crate::shell::plain(p)), [0u16; 16]);
    let n = unsafe { GetFullPathNameW(PCWSTR(w.as_ptr()), Some(&mut out), None) } as usize;
    n < out.len() && from_wide(&out).starts_with(r"\\.\")
}

/// The path that leads to this very item however it is asked about: the exact one of an [`odd`] name, the
/// usual one of any other. So paths in our lists compare, and `std` reads what is meant.
pub fn named(p: &Path) -> PathBuf {
    if odd(p) { exact(p) } else { crate::shell::plain(p) }
}

pub fn from_wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// The path of an item whose name is no valid text (a downloader cut it inside an emoji): `name`
/// only looks like it, and another file may really be called so. And of one Windows takes for another ([`odd`]).
fn odd_path(dir: &Path, raw: &[u16], name: &str) -> Option<PathBuf> {
    let n = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    let cut = name.contains('\u{FFFD}') && String::from_utf16(&raw[..n]).is_err();
    (cut || name.ends_with(['.', ' ']) || fm_fs::is_reserved(name)).then(|| named(&dir.join(<std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&raw[..n])))).filter(|p| cut || odd(p))
}

/// The setting "chráněné soubory systému", for every listing in the process (prefs.rs keeps it).
pub static SHOW_PROTECTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Windows' own files (hidden and system at once: pagefile.sys, desktop.ini) stay out of the lists
/// even with hidden files shown, unless the user asks for them too.
pub fn left_out(attrs: u32, show_hidden: bool) -> bool {
    let hidden = attrs & FILE_ATTRIBUTE_HIDDEN.0 != 0;
    let protected = hidden && attrs & FILE_ATTRIBUTE_SYSTEM.0 != 0;
    hidden && !show_hidden || protected && !SHOW_PROTECTED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Lists a folder without opening any file (safe for OneDrive placeholders).
pub fn list_dir(dir: &Path, show_hidden: bool) -> std::io::Result<Vec<Entry>> {
    if hung(dir) {
        return Err(std::io::Error::from_raw_os_error(1460));
    }
    list_dir_raw(dir, |a| !left_out(a, show_hidden))
}

/// Everything in a folder, also what lists leave out: for sums.
pub fn list_all(dir: &Path) -> std::io::Result<Vec<Entry>> {
    if hung(dir) {
        return Err(std::io::Error::from_raw_os_error(1460));
    }
    list_dir_raw(dir, |_| true)
}

/// A folder as lists show it: with the names Windows gives some of its folders.
pub fn list_shown(dir: &Path, show_hidden: bool) -> std::io::Result<Vec<Entry>> {
    let mut v = list_dir_raw(dir, |a| !left_out(a, show_hidden))?;
    links::learn(&v, dir);
    localize(&mut v, dir);
    Ok(v)
}

/// Localized names of the folders in `dir` (their desktop.ini has one). Bounded: a share full of
/// read-only folders must not hold its listing up; names read once are remembered.
pub(crate) fn localize(v: &mut [Entry], dir: &Path) {
    let start = Instant::now();
    for e in v.iter_mut().filter(|e| e.is_dir && e.attrs & (FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_SYSTEM.0) != 0) {
        let p = e.path_in(dir);
        let known = NAMES.lock().unwrap().get(&p).filter(|n| n.fresh && !n.missing).map(|n| n.name.clone());
        let name = match known {
            Some(n) => n,
            None if start.elapsed() > LABELS_FOR => continue,
            None => {
                if e.attrs & crate::overlay::LINK != 0 && links::leaves(&p) {
                    continue;
                }
                // Most read-only folders have no desktop.ini; one that is online-only is not downloaded.
                let a = unsafe { GetFileAttributesW(PCWSTR(wide_path(&p.join("desktop.ini")).as_ptr())) };
                if a == INVALID_FILE_ATTRIBUTES || fm_fs::attrs::is_cloud_placeholder(a) {
                    continue;
                }
                learn(&p);
                NAMES.lock().unwrap().get(&p).map_or_else(|| e.name.clone(), |n| n.name.clone())
            }
        };
        e.label = (name != e.name).then_some(name);
    }
}

fn list_dir_raw(dir: &Path, keep: impl Fn(u32) -> bool) -> std::io::Result<Vec<Entry>> {
    #[cfg(debug_assertions)]
    maybe_fake_hang(dir);
    #[cfg(debug_assertions)]
    if fake_dead(dir) {
        return Err(std::io::Error::from_raw_os_error(1117));
    }
    let pattern = wide_path(&dir.join("*"));
    let mut out = Vec::new();
    unsafe {
        let mut fd = WIN32_FIND_DATAW::default();
        let h = FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            (&mut fd as *mut WIN32_FIND_DATAW).cast(),
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        );
        let h = match h {
            Ok(h) => h,
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(out),
            Err(e) => {
                // BitLocker's "locked" is an HRESULT of its own, not a Win32 code.
                let c = e.code().0;
                let c = if c as u32 >> 16 == 0x8007 { c & 0xFFFF } else { c };
                // (Not by `Ways`: the disk has just answered, and this listing may count as one that waits.)
                return Err(std::io::Error::from_raw_os_error(if c == 3 { links::key(dir).and_then(|k| root_says(&k)).map_or(c, |w| w as i32) } else { c }));
            }
        };
        loop {
            let name = from_wide(&fd.cFileName);
            if name != "." && name != ".." {
                if keep(fd.dwFileAttributes) {
                    out.push(Entry {
                        is_dir: fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0,
                        size: ((fd.nFileSizeHigh as u64) << 32) | fd.nFileSizeLow as u64,
                        modified: ft(fd.ftLastWriteTime),
                        created: ft(fd.ftCreationTime),
                        attrs: crate::overlay::attrs(&fd),
                        full: odd_path(dir, &fd.cFileName, &name),
                        name,
                        shell: None,
                        origin: None,
                        sized: false,
                        label: None,
                    });
                }
            }
            if let Err(e) = FindNextFileW(h, &mut fd) {
                let _ = FindClose(h);
                if e.code() == ERROR_NO_MORE_FILES.to_hresult() {
                    return Ok(out);
                }
                // The drive or the share failed halfway: part of a folder must not pass for all of it.
                return Err(std::io::Error::from_raw_os_error((e.code().0 & 0xFFFF) as i32));
            }
        }
    }
}

fn ft(t: FILETIME) -> u64 {
    ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortKey {
    Name,
    Modified,
    Created,
    Size,
    /// "Co zabírá místo": the part of the whole folder or drive.
    Share,
    Kind,
    Ext,
    Tags,
    /// The folder of an item in a list from many places.
    Location,
    /// Nedávné: when the file was last opened.
    Opened,
    /// Duplicates: the box that sends a file to the Bin, and which copy to keep.
    Ticked,
    Advice,
    /// A drive's free space.
    Free,
    /// What a picture, a song or a video says about itself.
    Media(crate::media::Prop),
    /// Two panes compared: how the item differs from the one in the other pane.
    Compare,
}

/// Explorer's name order for the user's locale: case-insensitive, digits as numbers.
pub fn name_cmp(a: &str, b: &str) -> Ordering {
    // Both as Windows wants them, and which name the second is. A search compares a million names
    // with the same one: new strings each time were three quarters of the work.
    thread_local!(static WIDE: RefCell<(Vec<u16>, Vec<u16>, String)> = RefCell::default());
    let r = WIDE.with_borrow_mut(|(wa, wb, second)| {
        wa.clear();
        wa.extend(a.encode_utf16());
        if second != b {
            b.clone_into(second);
            wb.clear();
            wb.extend(b.encode_utf16());
        }
        unsafe {
            CompareStringEx(
                PCWSTR::null(),
                NORM_IGNORECASE | SORT_DIGITSASNUMBERS,
                wa,
                wb,
                None,
                None,
                None,
            )
        }
    });
    match r {
        COMPARESTRING_RESULT(1) => Ordering::Less,
        COMPARESTRING_RESULT(3) => Ordering::Greater,
        COMPARESTRING_RESULT(2) => a.cmp(b),
        _ => a.to_lowercase().cmp(&b.to_lowercase()),
    }
}

pub fn sort(entries: &mut [Entry], key: SortKey, ascending: bool, folders_first: bool) {
    crate::listsort::sort_in(entries, Path::new(""), key, ascending, folders_first);
}

#[cfg(test)]
pub fn sort_slow(entries: &mut [Entry], key: SortKey, ascending: bool, folders_first: bool) {
    entries.sort_by(|a, b| {
        if folders_first && a.is_dir != b.is_dir {
            return b.is_dir.cmp(&a.is_dir);
        }
        let primary = match key {
            SortKey::Name => Ordering::Equal,
            SortKey::Modified => a.modified.cmp(&b.modified),
            SortKey::Created => a.created.cmp(&b.created),
            // Folders carry their size once the index has reported it (0 until then).
            SortKey::Size => a.size.cmp(&b.size),
            _ => kind_name(a).cmp(&kind_name(b)),
        };
        let ord = primary.then_with(|| name_cmp(a.label.as_ref().unwrap_or(&a.name), b.label.as_ref().unwrap_or(&b.name)));
        if ascending { ord } else { ord.reverse() }
    });
}

thread_local! {
    static KINDS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

/// Localized type name ("Dokument PDF", "Složka souborů"), cached per extension.
pub fn kind_name(e: &Entry) -> String {
    if e.missing() {
        return "Nenalezeno".into();
    }
    let key = if e.is_dir {
        "\u{1}dir".to_string()
    } else {
        e.ext().to_lowercase()
    };
    if let Some(k) = KINDS.with(|m| m.borrow().get(&key).cloned()) {
        return k;
    }
    let probe = if e.is_dir {
        "x".to_string()
    } else if key.is_empty() {
        "x".to_string()
    } else {
        format!("x.{key}")
    };
    let attrs = if e.is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let mut info = SHFILEINFOW::default();
    let w = wide(&probe);
    unsafe {
        SHGetFileInfoW(
            PCWSTR(w.as_ptr()),
            attrs,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES,
        );
    }
    let mut k = from_wide(&info.szTypeName);
    if k.is_empty() {
        k = if key.is_empty() {
            "Soubor".into()
        } else {
            format!("Soubor {}", key.to_uppercase())
        };
    }
    KINDS.with(|m| m.borrow_mut().insert(key, k.clone()));
    k
}

/// Drive letters at the last drive event (or start), as a bit mask.
static LETTERS: AtomicU32 = AtomicU32::new(0);

/// Drives came, went or changed media: labels, icons, capacities and names are asked again (the
/// known ones stay until the answers come), and a drive that came or went starts afresh, whatever
/// is still stuck on the medium that was there before.
pub fn drives_changed() {
    let now = unsafe { GetLogicalDrives() };
    let changed = LETTERS.swap(now, AtomicOrdering::SeqCst) ^ now;
    for i in (0..26u32).filter(|i| changed & (1 << i) != 0) {
        let root = format!("{}:\\", (b'A' + i as u8) as char);
        snapshot().forget(&root);
        dir_tracker().forget(&root);
        SPACE.lock().unwrap().remove(&root);
        NAMES.lock().unwrap().retain(|p, _| root_key(p).as_deref() != Some(root.as_str()));
    }
    snapshot().forget_done();
    recheck_names();
    DEAD.lock().unwrap().clear();
}

/// The drive under a folder, its own or the one a link leads to, went away: its letter is gone, or
/// its disc is out.
pub fn gone(p: &Path) -> bool {
    root_key(p).is_some_and(|k| left(&k)) || links::key(p).is_some_and(|k| left(&k))
}

fn left(k: &str) -> bool {
    if k.len() != 3 {
        return false;
    }
    if unsafe { GetLogicalDrives() } & (1 << (k.as_bytes()[0] - b'A')) == 0 {
        return true;
    }
    let w = wide(k);
    let disc = unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) } == 5;
    disc && snapshot().done_total(k) == Some(0)
}

fn fallback_root_label(root: &str, kind: u32) -> String {
    let drive = root.get(..2).unwrap_or(root);
    match kind {
        2 => format!("Jednotka USB ({drive})"),
        3 | 6 => format!("Místní disk ({drive})"),
        5 => format!("Jednotka CD ({drive})"),
        4 => network_label(root),
        _ => format!("Místní disk ({drive})"),
    }
}

fn fallback_display_name(p: &Path) -> String {
    if p.parent().is_none()
        && let Some(key) = root_key(p)
        && key.len() == 3
    {
        let w = wide(&key);
        let kind = unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) };
        return fallback_root_label(&key, kind);
    }
    p.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.to_string_lossy().into_owned())
}

/// A folder on a disk so busy that its name is not told before the sender is dropped.
#[cfg(test)]
static SLOW: Mutex<Vec<(PathBuf, std::sync::mpsc::Receiver<()>)>> = Mutex::new(Vec::new());
/// How often the windows were told of names.
#[cfg(test)]
static TOLD: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Explorer's name for a folder or a drive, and whether it is there at all. Reads the disk.
fn read_name(p: &Path) -> Name {
    #[cfg(test)]
    {
        let slow = SLOW.lock().unwrap().extract_if(.., |s| s.0 == p).next();
        slow.map(|s| s.1.recv_timeout(crate::bg::LONG));
    }
    let w = wide_path(p);
    let mut missing = false;
    // Only drive roots and customized folders (desktop.ini, which Windows flags with the
    // read-only or system attribute) show a name other than their own; asking the shell costs
    // milliseconds per breadcrumb.
    if let Some(own) = p.file_name() {
        #[cfg(debug_assertions)]
        maybe_fake_hang(p);
        let a = unsafe { GetFileAttributesW(PCWSTR(w.as_ptr())) };
        missing = a == INVALID_FILE_ATTRIBUTES && unsafe { GetLastError() } != ERROR_ACCESS_DENIED;
        let away = || a & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 && links::leaves(p);
        if missing || a & (FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_SYSTEM.0) == 0 || away() {
            return Name { name: own.to_string_lossy().into_owned(), missing, fresh: true };
        }
    }
    let name = shell_name(p).unwrap_or_else(|| {
        p.file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| p.to_string_lossy().into_owned())
    });
    Name { name, missing, fresh: true }
}

fn shell_name(p: &Path) -> Option<String> {
    let w = wide_os(p);
    let mut info = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(w.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_DISPLAYNAME,
        )
    };
    let n = from_wide(&info.szDisplayName);
    (ok != 0 && !n.is_empty()).then_some(n)
}

#[derive(Clone, PartialEq, Debug)]
struct Name {
    name: String,
    missing: bool,
    /// False after a drive event or F5: shown as it was, asked again.
    fresh: bool,
}

/// Names of folders as Explorer shows them, by path.
static NAMES: LazyLock<Mutex<HashMap<PathBuf, Name>>> = LazyLock::new(Default::default);
/// Folders whose names are being read off the UI thread, one queue and one thread per drive or share.
static NAME_JOBS: LazyLock<Mutex<HashMap<String, Vec<NameJob>>>> = LazyLock::new(Default::default);
/// A name was read, or its folder turned out to be on another drive (with [`NAMES`]).
static NAMED: Condvar = Condvar::new();
/// The system drive let the UI thread wait for a name: nothing waits for it before it has told all.
static NAMES_LATE: AtomicBool = AtomicBool::new(false);
/// KNOWN_NAMES is on its way: more names need no other.
static NAMES_TOLD: AtomicBool = AtomicBool::new(false);
/// How long one folder on the system drive may keep the names of the others waiting.
const NAME_LIMIT: Duration = Duration::from_secs(5);

struct NameJob {
    dir: PathBuf,
    /// The links on the way were looked for.
    looked: bool,
    /// The UI thread waits for a moment since then, and hears of it only when that was not enough.
    waits: Option<Instant>,
}

/// Names (and whether the folder is there) are read again when next asked for.
pub fn recheck_names() {
    NAMES.lock().unwrap().values_mut().for_each(|n| n.fresh = false);
    crate::shellns::recheck_names();
}

fn is_system(key: &str) -> bool {
    static SYSTEM: OnceLock<Option<String>> = OnceLock::new();
    SYSTEM.get_or_init(|| std::env::var("SystemDrive").ok().and_then(|d| root_key(Path::new(&d)))).as_deref() == Some(key)
}

/// Without a hub (tests, `--render`) nothing would paint the answer later: read it now. Off the UI thread
/// the system drive may be waited for as well; on it not even that one, a copy can keep it busy for seconds.
fn read_here(key: &str) -> bool {
    crate::win::hub().is_invalid() && (DRIVE_HUB.load(AtomicOrdering::SeqCst) == 0 || is_system(key))
}

/// What is known about a folder's name; asks for it when it is not known yet. Never waits for a
/// disk or a server: the answer comes as WM_APP_KNOWN. Only for the system drive, mostly instant, the UI
/// thread waits a moment, so that a folder does not come with one name and change it.
fn name_of(p: &Path) -> Option<Name> {
    name_on_way(p, &mut false)
}

/// `looked`: the links on the way to `p` were looked for already, with a folder below it. (Each folder of a
/// deep path would look for all of them above it once more.)
fn name_on_way(p: &Path, looked: &mut bool) -> Option<Name> {
    let known = NAMES.lock().unwrap().get(p).cloned();
    if known.as_ref().is_some_and(|n| n.fresh) {
        return known;
    }
    let Some(mut key) = links::key(p) else { return known };
    if read_here(&key) && !std::mem::replace(looked, true) {
        links::place(p);
        key = links::key(p).unwrap_or(key);
    }
    if hung(p) {
        return known;
    }
    if read_here(&key) {
        let n = read_name(p);
        NAMES.lock().unwrap().insert(p.to_path_buf(), n.clone());
        return Some(n);
    }
    let waits = known.is_none() && is_system(&key) && !NAMES_LATE.load(AtomicOrdering::SeqCst);
    let job = NameJob { dir: p.to_path_buf(), looked: *looked, waits: waits.then(Instant::now) };
    let mut jobs = NAME_JOBS.lock().unwrap();
    if let Some(q) = jobs.get_mut(&key) {
        if !q.iter().any(|x| x.dir == p) {
            q.push(job);
        }
        drop(jobs);
    } else {
        jobs.insert(key.clone(), vec![job]);
        drop(jobs);
        read_names(key.clone());
    }
    if !waits {
        return known;
    }
    let here = |n: &HashMap<PathBuf, Name>| !n.get(p).is_some_and(|n| n.fresh) && links::key(p).as_ref() == Some(&key);
    let (names, over) = NAMED.wait_timeout_while(NAMES.lock().unwrap(), crate::bg::MOMENT, |n| here(n)).unwrap();
    drop(names);
    if over.timed_out() {
        // (Under the lock its thread ends with, or it would never be taken back.)
        let jobs = NAME_JOBS.lock().unwrap();
        NAMES_LATE.store(jobs.contains_key(&key), AtomicOrdering::SeqCst);
    }
    *looked |= !over.timed_out();
    // (Also one that came just now: it is told no more.)
    NAMES.lock().unwrap().get(p).cloned()
}

/// Reads the names asked for on the drive `key`, on a thread that ends with the last one.
fn read_names(key: String) {
    std::thread::spawn(move || {
        let limit = if is_system(&key) { NAME_LIMIT } else { crate::bg::LONG };
        loop {
            let next = {
                let mut jobs = NAME_JOBS.lock().unwrap();
                let next = jobs.get_mut(&key).and_then(|q| q.pop());
                if next.is_none() {
                    jobs.remove(&key);
                    if is_system(&key) {
                        NAMES_LATE.store(false, AtomicOrdering::SeqCst);
                    }
                }
                next
            };
            let Some(job) = next else { break };
            let (dir, its) = (job.dir.clone(), key.clone());
            if crate::bg::within(limit, move || read_job(job, &its)).is_none() {
                // Left alone: it keeps the name it has until its own comes after all.
                NAMES.lock().unwrap().entry(dir).or_insert_with_key(|d| Name { name: fallback_display_name(d), missing: false, fresh: true }).fresh = true;
            }
        }
    });
}

fn read_job(job: NameJob, key: &str) {
    if is_system(key) && !job.looked {
        links::place(&job.dir);
        if links::key(&job.dir).as_deref() != Some(key) {
            // Behind a link to another drive: that one's thread asks there.
            name_of(&job.dir);
            NAMED.notify_all();
            return;
        }
    }
    if learn(&job.dir) && job.waits.is_none_or(|t| t.elapsed() >= crate::bg::MOMENT) && !NAMES_TOLD.swap(true, AtomicOrdering::SeqCst) {
        post_hub(crate::win::WM_APP_KNOWN, KNOWN_NAMES);
    }
}

/// The windows are about to show the names there are.
pub fn names_heard() {
    NAMES_TOLD.store(false, AtomicOrdering::SeqCst);
}

/// Reads a folder's name into the cache (on a worker). True when it says something new.
fn learn(p: &Path) -> bool {
    if NAMES.lock().unwrap().get(p).is_some_and(|n| n.fresh) {
        return false;
    }
    let n = read_name(p);
    let old = NAMES.lock().unwrap().insert(p.to_path_buf(), n.clone());
    NAMED.notify_all();
    old.is_none_or(|old| (old.name, old.missing) != (n.name, n.missing))
}

/// A folder known to be gone (a favourite on an unplugged disk). False while nothing is known.
pub fn missing(p: &Path) -> bool {
    name_of(p).is_some_and(|n| n.missing)
}

/// Explorer's display name for a folder ("Dokumenty" for ...\Documents); its own name until a
/// slow disk or server has told.
pub fn display_name(p: &Path) -> String {
    label_on_way(p, &mut false)
}

fn label_on_way(p: &Path, looked: &mut bool) -> String {
    if p.parent().is_none()
        && let Some(key) = root_key(p)
    {
        if let Some(label) = snapshot().done_label(&key) {
            return label;
        }
        if snapshot().is_pending(&key) {
            return fallback_display_name(p);
        }
    }
    name_on_way(p, looked).map_or_else(|| fallback_display_name(p), |n| n.name)
}

/// "820 položek", "45 tis. položek", "4,2 mil. položek".
pub fn format_count(n: usize) -> String {
    if n >= 1_000_000 {
        format!("{} mil. položek", decimal(format!("{:.1}", n as f64 / 1e6)))
    } else if n >= 10_000 {
        format!("{} tis. položek", n / 1000)
    } else {
        match n {
            1 => "1 položka".into(),
            2..=4 => format!("{n} položky"),
            _ => format!("{n} položek"),
        }
    }
}

/// "1 bajt", "3 bajty", "512 bajtů".
pub fn bytes_word(n: u64) -> &'static str {
    match n {
        1 => "bajt",
        2..=4 => "bajty",
        _ => "bajtů",
    }
}

/// "1,17 MB" in the user's locale (Explorer's own formatter).
pub fn format_size(bytes: u64) -> String {
    // Windows says "2 bajtů".
    if bytes < 1024 {
        return format!("{bytes} {}", bytes_word(bytes));
    }
    let mut buf = [0u16; 64];
    unsafe {
        if StrFormatByteSizeEx(bytes, SFBS_FLAGS_ROUND_TO_NEAREST_DISPLAYED_DIGIT, &mut buf).is_ok()
        {
            return from_wide(&buf);
        }
    }
    format!("{bytes} B")
}

/// `s` with the decimal comma or point that [`format_size`] writes beside it.
pub fn decimal(s: String) -> String {
    static POINT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *POINT.get_or_init(|| format_size(1536).contains('.')) { s } else { s.replace('.', ",") }
}

pub fn local_time(t: u64) -> Option<SYSTEMTIME> {
    unsafe {
        let ft = FILETIME {
            dwLowDateTime: t as u32,
            dwHighDateTime: (t >> 32) as u32,
        };
        let mut utc = SYSTEMTIME::default();
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        let mut local = SYSTEMTIME::default();
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
        Some(local)
    }
}

fn fmt_date(st: &SYSTEMTIME, flags: ENUM_DATE_FORMATS_FLAGS) -> String {
    let mut buf = [0u16; 80];
    let n = unsafe {
        GetDateFormatEx(
            PCWSTR::null(),
            flags,
            Some(st),
            PCWSTR::null(),
            Some(&mut buf),
            PCWSTR::null(),
        )
    };
    if n > 0 {
        from_wide(&buf)
    } else {
        String::new()
    }
}

fn fmt_time(st: &SYSTEMTIME) -> String {
    let mut buf = [0u16; 40];
    let n = unsafe {
        GetTimeFormatEx(
            PCWSTR::null(),
            TIME_NOSECONDS,
            Some(st),
            PCWSTR::null(),
            Some(&mut buf),
        )
    };
    if n > 0 {
        from_wide(&buf)
    } else {
        String::new()
    }
}

/// The time now, "14:05".
pub fn clock() -> String {
    fmt_time(&unsafe { GetLocalTime() })
}

/// Finder-style relative date: "Dnes 9:41", "Včera 18:02", else the short date and time.
pub fn format_date(t: u64) -> String {
    if t == 0 {
        return String::new();
    }
    let Some(st) = local_time(t) else {
        return String::new();
    };
    let today = unsafe { GetLocalTime() };
    let day = |s: &SYSTEMTIME| (s.wYear as i32) * 400 + (s.wMonth as i32) * 32 + s.wDay as i32;
    let time = fmt_time(&st);
    if day(&st) == day(&today) {
        return format!("Dnes {time}");
    }
    // Yesterday: compare against today's date minus one day via FILETIME arithmetic.
    let mut ft_today = FILETIME::default();
    unsafe {
        let _ = SystemTimeToFileTime(&today, &mut ft_today);
    }
    let y = ft(ft_today).saturating_sub(24 * 3600 * 10_000_000);
    let y_st = unsafe {
        let f = FILETIME {
            dwLowDateTime: y as u32,
            dwHighDateTime: (y >> 32) as u32,
        };
        let mut s = SYSTEMTIME::default();
        let _ = FileTimeToSystemTime(&f, &mut s);
        s
    };
    if day(&st) == day(&y_st) {
        return format!("Včera {time}");
    }
    format!("{} {time}", fmt_date(&st, DATE_SHORTDATE))
}

/// Long date for Get Info / Quick Look: "pondělí 12. listopadu 2026 14:30".
pub fn format_date_long(t: u64) -> String {
    let Some(st) = local_time(t) else {
        return String::new();
    };
    format!("{} {}", fmt_date(&st, DATE_LONGDATE), fmt_time(&st))
}

pub struct Volume {
    pub root: PathBuf,
    pub label: String,
    pub removable: bool,
    /// "Vysunout" is offered: removable, or a disk on a USB cable.
    pub eject: bool,
    pub network: bool,
    pub total: u64,
    pub free: u64,
}

/// Explorer's "share (\\server) (Z:)" from the local connection table; the server is not asked.
fn network_label(root: &str) -> String {
    use windows::Win32::NetworkManagement::WNet::WNetGetConnectionW;
    let local = wide(&root[..2]);
    let mut buf = [0u16; 520];
    let mut n = buf.len() as u32;
    let ok = unsafe { WNetGetConnectionW(PCWSTR(local.as_ptr()), Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut n) } == windows::Win32::Foundation::NO_ERROR;
    net_label(if ok { from_wide(&buf) } else { String::new() }.as_str(), &root[..2])
}

pub fn net_label(remote: &str, drive: &str) -> String {
    match remote.trim_start_matches('\\').split_once('\\') {
        Some((server, share)) if !share.is_empty() => format!("{share} (\\\\{server}) ({drive})"),
        _ => format!("Síťová jednotka ({drive})"),
    }
}

/// True for network drives and UNC paths (decided locally, no I/O).
pub fn is_remote(p: &Path) -> bool {
    let s = p.to_string_lossy();
    if s.starts_with("\\\\") {
        return true;
    }
    let Some(root) = s.get(..3) else { return false };
    let w = wide(root);
    unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) == 4 }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DriveInfo {
    pub label: String,
    pub total: u64,
    pub free: u64,
    pub icon: i32,
    /// removal::external
    pub external: bool,
}

enum ProbeState {
    Pending {
        /// A probe the drive outlived (its letter went and came back) stores nothing.
        id: u64,
        started: Instant,
        deadline: Instant,
        timed_out: bool,
        /// What the last probe said, shown until this one answers.
        old: Option<DriveInfo>,
    },
    Done(DriveInfo),
    /// Answered before the last drive event: shown, and probed again when asked for.
    Stale(DriveInfo),
}

static PROBES: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
pub(crate) struct DriveCache {
    map: Mutex<HashMap<String, ProbeState>>,
    cvar: Condvar,
}

impl DriveCache {
    pub(crate) fn resolve<F, N>(
        self: &Arc<Self>,
        roots: &[(String, u32)],
        timeout: Duration,
        probe: F,
        on_late: N,
    ) -> Vec<(String, u32, DriveInfo)>
    where
        F: Fn(&str) -> DriveInfo + Send + Sync + 'static + Clone,
        N: Fn() + Send + Sync + 'static + Clone,
    {
        let mut map = self.map.lock().unwrap();
        let now = Instant::now();
        let mut started = Vec::new();
        let mut wait_until: Option<Instant> = None;

        for (root, _) in roots {
            if let Some(ProbeState::Stale(old)) = map.get(root) {
                let (id, old) = (PROBES.fetch_add(1, AtomicOrdering::Relaxed), Some(old.clone()));
                map.insert(root.clone(), ProbeState::Pending { id, started: now, deadline: now, timed_out: true, old });
                started.push((root.clone(), id));
                continue;
            }
            match map.get(root) {
                Some(ProbeState::Done(_) | ProbeState::Stale(_)) => {}
                Some(ProbeState::Pending {
                    deadline, timed_out, ..
                }) => {
                    if !*timed_out && *deadline > now {
                        wait_until = Some(wait_until.map_or(*deadline, |u| u.max(*deadline)));
                    }
                }
                None => {
                    let deadline = now + timeout;
                    let id = PROBES.fetch_add(1, AtomicOrdering::Relaxed);
                    map.insert(
                        root.clone(),
                        ProbeState::Pending {
                            id,
                            started: now,
                            deadline,
                            timed_out: false,
                            old: None,
                        },
                    );
                    started.push((root.clone(), id));
                    wait_until = Some(wait_until.map_or(deadline, |u| u.max(deadline)));
                }
            }
        }

        // Start every needed probe before waiting on the single shared deadline.
        for (root, id) in started {
            let cache = Arc::clone(self);
            let probe = probe.clone();
            let on_late = on_late.clone();
            std::thread::spawn(move || unsafe {
                let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let info = probe(&root);
                if hr.is_ok() {
                    CoUninitialize();
                }
                let late = {
                    let mut map = cache.map.lock().unwrap();
                    match map.get(&root) {
                        Some(ProbeState::Pending { id: now, timed_out, old, started, .. }) if *now == id => {
                            let late = *timed_out && (old.as_ref() != Some(&info) || started.elapsed() >= HUNG_AFTER);
                            map.insert(root, ProbeState::Done(info));
                            cache.cvar.notify_all();
                            late
                        }
                        _ => false,
                    }
                };
                if late {
                    on_late();
                }
            });
        }

        if let Some(until) = wait_until {
            loop {
                let pending_unexpired = roots.iter().any(|(r, _)| {
                    matches!(
                        map.get(r),
                        Some(ProbeState::Pending { timed_out: false, deadline, .. })
                            if Instant::now() < *deadline
                    )
                });
                if !pending_unexpired {
                    break;
                }
                let now = Instant::now();
                if now >= until {
                    break;
                }
                let (g, res) = self.cvar.wait_timeout(map, until - now).unwrap();
                map = g;
                if res.timed_out() {
                    break;
                }
            }
        }

        let mut out = Vec::with_capacity(roots.len());
        for (root, kind) in roots {
            let info = match map.get_mut(root) {
                Some(ProbeState::Done(info) | ProbeState::Stale(info)) => info.clone(),
                Some(ProbeState::Pending { timed_out, old, .. }) => {
                    *timed_out = true;
                    old.clone().unwrap_or_else(|| DriveInfo {
                        label: fallback_root_label(root, *kind),
                        total: 0,
                        free: 0,
                        icon: -1,
                        external: false,
                    })
                }
                None => DriveInfo {
                    label: fallback_root_label(root, *kind),
                    total: 0,
                    free: 0,
                    icon: -1,
                    external: false,
                },
            };
            out.push((root.clone(), *kind, info));
        }
        out
    }

    pub(crate) fn forget_done(&self) {
        let mut map = self.map.lock().unwrap();
        for v in map.values_mut() {
            if let ProbeState::Done(info) = v {
                *v = ProbeState::Stale(info.clone());
            }
        }
    }

    fn forget(&self, key: &str) {
        self.map.lock().unwrap().remove(key);
    }

    /// What the drive last told about itself.
    fn told<T>(&self, key: &str, f: impl FnOnce(&DriveInfo) -> T) -> Option<T> {
        match self.map.lock().unwrap().get(key) {
            Some(ProbeState::Done(info) | ProbeState::Stale(info) | ProbeState::Pending { old: Some(info), .. }) => Some(f(info)),
            _ => None,
        }
    }

    pub(crate) fn done_label(&self, key: &str) -> Option<String> {
        self.told(key, |i| i.label.clone())
    }

    fn done_total(&self, key: &str) -> Option<u64> {
        self.told(key, |i| i.total)
    }

    pub(crate) fn is_pending(&self, key: &str) -> bool {
        let map = self.map.lock().unwrap();
        matches!(map.get(key), Some(ProbeState::Pending { .. }))
    }

    pub(crate) fn is_hung(&self, key: &str, now: Instant, hung_after: Duration) -> bool {
        let map = self.map.lock().unwrap();
        matches!(
            map.get(key),
            Some(ProbeState::Pending { started, .. })
                if now.saturating_duration_since(*started) >= hung_after
        )
    }
}

static SNAPSHOT: OnceLock<Arc<DriveCache>> = OnceLock::new();
static DRIVE_HUB: AtomicIsize = AtomicIsize::new(0);

fn snapshot() -> &'static Arc<DriveCache> {
    SNAPSHOT.get_or_init(|| Arc::new(DriveCache::default()))
}

pub fn set_drive_hub(hwnd: isize) {
    DRIVE_HUB.store(hwnd, AtomicOrdering::SeqCst);
    LETTERS.store(unsafe { GetLogicalDrives() }, AtomicOrdering::SeqCst);
}

pub(crate) fn post_hub(msg: u32, w: usize) {
    #[cfg(test)]
    TOLD.fetch_add((msg, w).eq(&(crate::win::WM_APP_KNOWN, KNOWN_NAMES)) as usize, AtomicOrdering::SeqCst);
    let h = DRIVE_HUB.load(AtomicOrdering::SeqCst);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut c_void)), msg, WPARAM(w), LPARAM(0));
        }
    }
}

fn post_drives_ready() {
    post_hub(crate::win::WM_APP_DRIVES_READY, 0);
}

/// WM_APP_KNOWN (hub), wparam: folder names were read.
pub const KNOWN_NAMES: usize = 0;
/// WM_APP_KNOWN: a drive's free space changed.
pub const KNOWN_SPACE: usize = 1;
/// WM_APP_KNOWN: files in Recents or under a tag, on a slow drive, answered.
pub const KNOWN_ITEMS: usize = 3;
/// WM_APP_KNOWN: the tags were read or saved after all, or could not be.
pub const KNOWN_TAGS: usize = 4;
/// WM_APP_KNOWN: a drive or share that kept callers waiting answered or failed ([`dead`]).
pub const KNOWN_ANSWER: usize = 2;

pub enum RootIcon {
    Done(i32),
    Pending,
}

/// Snapshot icon state for a drive root; `None` for unprobed roots (network drives).
pub fn root_icon(p: &Path) -> Option<RootIcon> {
    if p.parent().is_some() {
        return None;
    }
    let key = root_key(p)?;
    let map = snapshot().map.lock().unwrap();
    match map.get(&key) {
        Some(ProbeState::Done(info) | ProbeState::Stale(info) | ProbeState::Pending { old: Some(info), .. }) => Some(RootIcon::Done(info.icon)),
        Some(ProbeState::Pending { .. }) => Some(RootIcon::Pending),
        None => None,
    }
}

pub struct DirListed {
    pub path: PathBuf,
    pub result: std::io::Result<Vec<Entry>>,
    /// The request it answers ([`next_request`]).
    pub id: u64,
    pub took: Duration,
}

pub enum ListOutcome {
    Ready(std::io::Result<Vec<Entry>>),
    /// The answer comes as WM_APP_DIRLIST.
    Late,
    /// Another read of this drive or share has been stuck for seconds: no second thread joins it.
    /// WM_APP_KNOWN (KNOWN_ANSWER) tells when it is over.
    Waiting,
}

/// Number of a listing request; a reply is taken only by who still waits for that number.
pub fn next_request() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, AtomicOrdering::Relaxed)
}

#[derive(Default)]
pub(crate) struct DirTracker {
    next_id: AtomicU64,
    map: Mutex<HashMap<String, Vec<(u64, Instant)>>>,
}

impl DirTracker {
    pub(crate) fn has_active(&self, key: &str) -> bool {
        let map = self.map.lock().unwrap();
        map.get(key).is_some_and(|v| !v.is_empty())
    }

    pub(crate) fn is_hung(&self, key: &str, now: Instant, hung_after: Duration) -> bool {
        self.stuck_for(key, now).is_some_and(|d| d >= hung_after)
    }

    /// How long the oldest listing there has been running.
    fn stuck_for(&self, key: &str, now: Instant) -> Option<Duration> {
        let map = self.map.lock().unwrap();
        map.get(key)?.iter().map(|&(_, started)| now.saturating_duration_since(started)).max()
    }

    /// The medium is another one now: what is stuck on the old one no longer counts.
    fn forget(&self, key: &str) {
        self.map.lock().unwrap().remove(key);
    }
}

static DIR_TRACKER: OnceLock<Arc<DirTracker>> = OnceLock::new();

fn dir_tracker() -> &'static Arc<DirTracker> {
    DIR_TRACKER.get_or_init(|| Arc::new(DirTracker::default()))
}

pub(crate) fn list_dir_timed_with<F, D>(
    tracker: &Arc<DirTracker>,
    dir: &Path,
    show_hidden: bool,
    timeout: Duration,
    hung_after: Duration,
    lister: F,
    deliver: D,
) -> ListOutcome
where
    F: FnOnce(&Path, bool) -> std::io::Result<Vec<Entry>> + Send + 'static,
    D: FnOnce(DirListed) + Send + 'static,
{
    let key = links::key(dir);
    let now = Instant::now();
    let id = tracker.next_id.fetch_add(1, AtomicOrdering::Relaxed);

    if let Some(k) = &key {
        let mut map = tracker.map.lock().unwrap();
        let is_hung = map.get(k).is_some_and(|v| {
            v.iter()
                .any(|&(_, started)| now.saturating_duration_since(started) >= hung_after)
        });
        if is_hung {
            return ListOutcome::Ready(Err(std::io::Error::from_raw_os_error(1460)));
        }
        map.entry(k.clone()).or_default().push((id, now));
    }

    // Nobody waits here: the reply is delivered, however fast.
    let waiting = Arc::new(Mutex::new(!timeout.is_zero()));
    let (tx, rx) = std::sync::mpsc::channel();
    let dir_owned = dir.to_path_buf();
    let tracker_owned = Arc::clone(tracker);
    let waiting_worker = Arc::clone(&waiting);
    std::thread::spawn(move || {
        struct Guard {
            key: Option<String>,
            id: u64,
            tracker: Arc<DirTracker>,
        }
        impl Guard {
            /// From now on it is this drive that is waited for. False: it hangs already.
            fn move_to(&mut self, key: &str, hung_after: Duration) -> bool {
                if self.key.as_deref() == Some(key) {
                    return true;
                }
                if is_dead(key) || self.tracker.is_hung(key, Instant::now(), hung_after) {
                    return false;
                }
                self.leave();
                self.tracker.map.lock().unwrap().entry(key.into()).or_default().push((self.id, Instant::now()));
                self.key = Some(key.into());
                true
            }

            fn leave(&mut self) {
                if let Some(k) = &self.key {
                    let mut map = self.tracker.map.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(v) = map.get_mut(k) {
                        v.retain(|&(id, _)| id != self.id);
                        if v.is_empty() {
                            map.remove(k);
                        }
                    }
                }
            }
        }
        impl Drop for Guard {
            fn drop(&mut self) {
                self.leave();
            }
        }
        let result = {
            let mut guard = Guard {
                key,
                id,
                tracker: tracker_owned,
            };
            // The links are read first, each on the drive it is on, and may lead to another one.
            let mut free = root_key(&dir_owned).is_none_or(|k| guard.move_to(&k, hung_after));
            let end = if free { links::follow(&dir_owned, |k| {
                free = guard.move_to(k, hung_after);
                free
            }) } else { None };
            if free && end.is_none_or(|k| guard.move_to(&k, hung_after)) {
                lister(&dir_owned, show_hidden)
            } else {
                Err(std::io::Error::from_raw_os_error(1460))
            }
        };
        let send_late = {
            let still = waiting_worker.lock().unwrap_or_else(|e| e.into_inner());
            if *still {
                let _ = tx.send(result);
                None
            } else {
                Some(result)
            }
        };
        if let Some(result) = send_late {
            deliver(DirListed {
                path: dir_owned,
                result,
                id: 0,
                took: now.elapsed(),
            });
        }
    });
    if timeout.is_zero() {
        return ListOutcome::Late;
    }

    match rx.recv_timeout(timeout) {
        Ok(res) => ListOutcome::Ready(res),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            let mut still = waiting.lock().unwrap_or_else(|e| e.into_inner());
            match rx.try_recv() {
                Ok(res) => ListOutcome::Ready(res),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    ListOutcome::Ready(Err(std::io::Error::other("listing worker failed")))
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    *still = false;
                    ListOutcome::Late
                }
            }
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            ListOutcome::Ready(Err(std::io::Error::other("listing worker failed")))
        }
    }
}

/// Lists a folder for a window on a worker: `first` runs there before the listing (the watch
/// arms), and the entries come with their localized names. Waits up to `wait` for a quick answer
/// (zero: never, the rows shown stay until the new ones come); a later one arrives as
/// WM_APP_DIRLIST with `id`. `opened`: the user went there, it is not only selected
/// ([`links::UNOPENED`]).
pub fn list_dir_timed(dir: &Path, show_hidden: bool, hwnd: usize, id: u64, wait: bool, opened: bool, first: impl FnOnce() + Send + 'static) -> ListOutcome {
    if dead(dir) {
        return ListOutcome::Ready(Err(std::io::Error::from_raw_os_error(1460)));
    }
    if hung(dir) {
        return ListOutcome::Waiting;
    }
    let wait = if wait { DIR_DEADLINE } else { Duration::ZERO };
    list_dir_timed_with(
        dir_tracker(),
        dir,
        show_hidden,
        wait,
        HUNG_AFTER,
        move |d: &Path, hidden| {
            if !opened && links::to_server(d) {
                return Err(std::io::Error::from_raw_os_error(links::UNOPENED));
            }
            let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
            first();
            let start = Instant::now();
            let mut r = list_shown(d, hidden);
            let slow = start.elapsed() >= HUNG_AFTER;
            match &r {
                // The breadcrumb and the title of a folder off the system drive come with its rows.
                Ok(_) => d.ancestors().for_each(|a| {
                    learn(a);
                }),
                Err(e) if slow && device_error(e) && mark_dead(d) => r = Err(std::io::Error::from_raw_os_error(1460)),
                Err(_) => {}
            }
            if com {
                unsafe { CoUninitialize() };
            }
            r
        },
        move |listed| {
            let slow = listed.took >= HUNG_AFTER;
            post_listed(hwnd, DirListed { id, ..listed });
            if slow {
                post_hub(crate::win::WM_APP_KNOWN, KNOWN_ANSWER);
            }
        },
    )
}

/// [`list_shown`] for a worker that waits for it, under the same guard as a window's listing: a
/// drive that hangs is not asked, and while this one hangs nobody else joins it.
pub fn list_guarded(dir: &Path, show_hidden: bool, opened: bool) -> std::io::Result<Vec<Entry>> {
    let silent = || Err(std::io::Error::from_raw_os_error(1460));
    if hung(dir) {
        return silent();
    }
    let start = Instant::now();
    let list = move |d: &Path, hidden| {
        if !opened && links::to_server(d) {
            return Err(std::io::Error::from_raw_os_error(links::UNOPENED));
        }
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let r = list_shown(d, hidden);
        if com {
            unsafe { CoUninitialize() };
        }
        r
    };
    let day = Duration::from_secs(24 * 3600);
    let mut r = match list_dir_timed_with(dir_tracker(), dir, show_hidden, day, HUNG_AFTER, list, |_| {}) {
        ListOutcome::Ready(r) => r,
        _ => silent(),
    };
    if start.elapsed() >= HUNG_AFTER {
        if r.as_ref().is_err_and(device_error) && mark_dead(dir) {
            r = silent();
        }
        // For the windows that met this one on its way.
        post_hub(crate::win::WM_APP_KNOWN, KNOWN_ANSWER);
    }
    r
}

/// Asks the drive of the file `p` whether it still answers, for whoever waited in vain for what another
/// process reads there: only what fm lists and probes itself tells [`hung`]. Waits until that is known,
/// [`HUNG_AFTER`] at most, so not on the UI thread.
pub fn ask_drive(p: &Path) {
    use std::{io::Read, os::windows::fs::{MetadataExt, OpenOptionsExt}};
    let read = |p: &Path, _| {
        // An operation of fm's works with it: nobody waits for its preview.
        let Some(_held) = crate::preview::hold(p, None) else { return Ok(Vec::new()) };
        #[cfg(debug_assertions)]
        crate::helper::maybe_fake_hang(p);
        // Never fetches one that is only online.
        if !fm_fs::attrs::is_cloud_placeholder(std::fs::metadata(p)?.file_attributes()) {
            // Its beginning, from the drive itself: Windows remembers folders and what was read last.
            #[repr(align(4096))]
            struct Block([u8; 4096]);
            let mut b = Box::new(Block([0; 4096]));
            _ = std::fs::File::options().read(true).custom_flags(FILE_FLAG_NO_BUFFERING.0).open(p)?.read(&mut b.0)?;
        }
        Ok(Vec::new())
    };
    list_dir_timed_with(dir_tracker(), p, false, HUNG_AFTER, HUNG_AFTER, read, |late| {
        if late.result.is_err_and(|e| device_error(&e)) {
            mark_dead(&late.path);
        }
        post_hub(crate::win::WM_APP_KNOWN, KNOWN_ANSWER);
    });
}

/// A listing that is not a folder (Recents, a tag), made on a worker and delivered the same way.
pub fn list_place(hwnd: usize, id: u64, wait: bool, list: impl FnOnce() -> Vec<Entry> + Send + 'static) -> ListOutcome {
    let wait = if wait { DIR_DEADLINE } else { Duration::ZERO };
    let list = move |_: &Path, _| {
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let v = list();
        if com {
            unsafe { CoUninitialize() };
        }
        Ok(v)
    };
    list_dir_timed_with(dir_tracker(), Path::new(""), false, wait, HUNG_AFTER, list, move |listed| post_listed(hwnd, DirListed { id, ..listed }))
}

fn post_listed(hwnd: usize, listed: DirListed) {
    let b = Box::into_raw(Box::new(listed));
    unsafe {
        if PostMessageW(Some(HWND(hwnd as *mut c_void)), crate::win::WM_APP_DIRLIST, WPARAM(0), LPARAM(b as isize)).is_err() {
            drop(Box::from_raw(b));
        }
    }
}

// So many times the disks do not answer the work of this thread.
#[cfg(test)]
thread_local!(pub(crate) static HANGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });

/// True when the drive or share that `p` is read from ([`links::key`]) has a probe or folder listing
/// running for at least 3 s, or the drive stalled and then failed (DEAD).
pub fn hung(p: &Path) -> bool {
    #[cfg(test)]
    if let Some(n) = HANGS.get().checked_sub(1) {
        HANGS.set(n);
        return true;
    }
    links::key(p).is_some_and(|k| silent(&k))
}

/// The same for a drive or share.
pub fn silent(key: &str) -> bool {
    let now = Instant::now();
    is_dead(key)
        || snapshot().is_hung(key, now, HUNG_AFTER)
        || dir_tracker().is_hung(key, now, HUNG_AFTER)
}

/// How long a drive or share has kept a reader waiting.
pub fn stuck_for(p: &Path) -> Duration {
    links::key(p).and_then(|k| dir_tracker().stuck_for(&k, Instant::now())).unwrap_or_default()
}

/// Not to be asked from the UI thread right now: hung, or its drive probe has not answered yet.
pub fn busy(p: &Path) -> bool {
    hung(p) || links::key(p).is_some_and(|k| snapshot().is_pending(&k))
}

fn root_icon_raw(root: &str) -> i32 {
    let mut info = SHFILEINFOW::default();
    let w = wide(root);
    let r = unsafe {
        SHGetFileInfoW(
            PCWSTR(w.as_ptr()),
            FILE_ATTRIBUTE_DIRECTORY,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX,
        )
    };
    if r == 0 { -1 } else { info.iIcon }
}

fn probe_drive(root: &str) -> DriveInfo {
    #[cfg(debug_assertions)]
    maybe_fake_hang(Path::new(root));
    let p = Path::new(root);
    let start = Instant::now();
    let space = disk_space_raw(p);
    let slow = start.elapsed() >= HUNG_AFTER;
    if slow && space.as_ref().is_err_and(device_error) && mark_dead(p) {
        // Its label and icon would be two more stalled reads.
        let w = wide(root);
        let kind = unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) };
        return DriveInfo { label: fallback_root_label(root, kind), total: 0, free: 0, icon: -1, external: false };
    }
    let (total, free) = space.unwrap_or((0, 0));
    let label = read_name(p).name;
    let icon = root_icon_raw(root);
    DriveInfo { label, total, free, icon, external: crate::removal::external(root) }
}

/// Mounted drives with Explorer's names ("Místní disk (C:)"). Waits only the first time, so the
/// first window comes with real names; later a new drive starts as "Jednotka USB (E:)" and
/// WM_APP_DRIVES_READY brings the rest.
pub fn volumes() -> Vec<Volume> {
    static ASKED: AtomicBool = AtomicBool::new(false);
    let mask = unsafe { GetLogicalDrives() };
    let mut entries: Vec<(String, u32)> = Vec::new();
    let mut local_roots: Vec<(String, u32)> = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + i as u8) as char);
        let w = wide(&root);
        let kind = unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) };
        // GetDriveTypeW: 0 unknown, 1 no root, 2 removable, 3 fixed, 4 remote, 5 cdrom, 6 ramdisk.
        if kind <= 1 {
            continue;
        }
        if kind != 4 {
            local_roots.push((root.clone(), kind));
        }
        entries.push((root, kind));
    }
    let mut probed: HashMap<String, DriveInfo> = if local_roots.is_empty() {
        HashMap::new()
    } else {
        snapshot()
            .resolve(&local_roots, if ASKED.swap(true, AtomicOrdering::Relaxed) { Duration::ZERO } else { PROBE_DEADLINE }, probe_drive, post_drives_ready)
            .into_iter()
            .map(|(root, _, info)| (root, info))
            .collect()
    };
    let mut out = Vec::new();
    for (root, kind) in entries {
        if kind == 4 {
            // shortcut: no capacity for network drives — an unreachable server would block the UI
            // thread for many seconds; read it off-thread if This PC should show it.
            out.push(Volume {
                label: network_label(&root),
                removable: false,
                eject: false,
                network: true,
                root: PathBuf::from(root),
                total: 0,
                free: 0,
            });
            continue;
        }
        let info = probed.remove(&root).unwrap_or_else(|| DriveInfo {
            label: fallback_root_label(&root, kind),
            total: 0,
            free: 0,
            icon: -1,
            external: false,
        });
        let p = PathBuf::from(&root);
        // Capacity stays current like sidebar::refresh_usage; a drive that reported none (dead
        // or still probing) is not asked on the UI thread.
        let (total, free) = if info.total > 0 { disk_space(&p).unwrap_or((info.total, info.free)) } else { (0, 0) };
        out.push(Volume {
            root: p,
            label: info.label,
            removable: kind == 2 || kind == 5,
            eject: kind == 2 || kind == 5 || info.external,
            network: false,
            total,
            free,
        });
    }
    out
}

struct Space {
    /// (total, free), None while the drive has not told.
    now: Option<(u64, u64)>,
    asked: Instant,
    running: bool,
    /// Asked for while a read was running: that one may have missed what just changed.
    again: bool,
}

static SPACE: LazyLock<Mutex<HashMap<String, Space>>> = LazyLock::new(Default::default);

/// Capacity and free space of the drive under `p`, as last read. Every call has it read again off
/// the UI thread, at most once a second; WM_APP_KNOWN tells when the shown value changed.
pub fn disk_space(p: &Path) -> Option<(u64, u64)> {
    let key = links::key(p)?;
    // A drive that already keeps a probe or a listing waiting is not asked for this as well.
    if busy(p) || dir_tracker().has_active(&key) {
        return SPACE.lock().unwrap().get(&key).and_then(|s| s.now).or_else(|| snapshot().told(&key, |i| (i.total, i.free)).filter(|t| t.0 > 0));
    }
    if DRIVE_HUB.load(AtomicOrdering::SeqCst) == 0 {
        return disk_space_raw(p).ok();
    }
    let mut space = SPACE.lock().unwrap();
    let s = space.entry(key.clone()).or_insert_with(|| Space { now: None, asked: Instant::now().checked_sub(Duration::from_secs(1)).unwrap_or_else(Instant::now), running: false, again: false });
    let now = s.now.or_else(|| snapshot().told(&key, |i| (i.total, i.free)).filter(|t| t.0 > 0));
    if s.running {
        s.again = true;
        return now;
    }
    s.running = true;
    std::thread::spawn(move || {
        let set = |f: &mut dyn FnMut(&mut Space)| {
            if let Some(s) = SPACE.lock().unwrap().get_mut(&key) {
                f(s);
            }
        };
        loop {
            let mut asked = None;
            set(&mut |s| asked = Some(s.asked));
            let Some(asked) = asked else { return };
            std::thread::sleep(Duration::from_secs(1).saturating_sub(asked.elapsed()));
            set(&mut |s| (s.asked, s.again) = (Instant::now(), false));
            let new = disk_space_raw(Path::new(&key)).ok();
            let (mut told, mut more) = (false, false);
            set(&mut |s| {
                // Painted as "123 GB": bytes that do not change that would repaint for nothing.
                told = new.is_some() && s.now.map(|n| (n.0, format_size(n.1))) != new.map(|n| (n.0, format_size(n.1)));
                s.now = new.or(s.now);
                more = s.again && !told;
                s.running = more;
            });
            if told {
                post_hub(crate::win::WM_APP_KNOWN, KNOWN_SPACE);
            }
            if !more {
                return;
            }
        }
    });
    now
}

pub(crate) fn disk_space_raw(p: &Path) -> std::io::Result<(u64, u64)> {
    #[cfg(debug_assertions)]
    if fake_dead(p) {
        return Err(std::io::Error::from_raw_os_error(1117));
    }
    let w = wide(&p.to_string_lossy());
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(w.as_ptr()),
            Some(&mut avail),
            Some(&mut total),
            Some(&mut free),
        )
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))?
    };
    Ok((total, avail))
}

/// Where a known folder is, if it is there. Asks its disk or server: not on the UI thread for a
/// folder that can be moved off the system drive.
pub fn known_folder(id: &GUID) -> Option<PathBuf> {
    known_path(id, KF_FLAG_DEFAULT)
}

/// Where a known folder is, or would be once something makes it; no disk is asked.
pub fn known_place(id: &GUID) -> Option<PathBuf> {
    known_path(id, KF_FLAG_DONT_VERIFY)
}

fn known_path(id: &GUID, flags: KNOWN_FOLDER_FLAG) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, flags, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// The user's OneDrive folders: one, or a personal and a work one.
pub fn onedrives() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"].iter().filter_map(std::env::var_os).map(PathBuf::from) {
        if !out.contains(&p) && !missing(&p) {
            out.push(p);
        }
    }
    out
}

/// Parent of a folder; `None` at a drive root. As lists know it, also when `p` is [`odd`] and it is not.
pub fn parent(p: &Path) -> Option<PathBuf> {
    p.parent()
        .map(named)
        .filter(|q| !q.as_os_str().is_empty())
}

/// Breadcrumb components from the root: (path, label).
pub fn crumbs(p: &Path) -> Vec<(PathBuf, String)> {
    let mut looked = false;
    let mut v: Vec<(PathBuf, String)> = p
        .ancestors()
        .map(named)
        .map(|a| (a.clone(), label_on_way(&a, &mut looked)))
        .collect();
    v.reverse();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every folder of a path is on the way to the ones below it: it is asked once whether it is a link.
    #[test]
    fn the_names_on_a_deep_path_cost_no_more_than_its_folders() {
        let d = std::env::temp_dir().join(format!("fm-deep-{}", std::process::id()));
        let p = d.join(vec!["a"; 60].join(r"\"));
        std::fs::create_dir_all(exact(&p)).unwrap();
        let deep = p.ancestors().count();
        let asks = |f: &dyn Fn()| {
            links::ASKED.set(0);
            f();
            links::ASKED.get()
        };
        let first = asks(&|| assert_eq!(crumbs(&p).len(), deep));
        let again = asks(&|| drop(crumbs(&p)));
        // (Other tests may forget the names meanwhile.)
        std::fs::remove_dir_all(exact(&d)).unwrap();
        assert!(first < 2 * deep && again < 2 * deep, "{deep} folders: {first}, then {again}");
    }

    /// The first paint of a folder asks for its name, on the system drive too: that drive may be busy with a
    /// copy. The answer is used at once when it comes at once, and otherwise when it comes.
    #[test]
    fn a_busy_system_drive_holds_nobody_who_wants_a_name() {
        crate::win::stand_in_hub();
        let d = std::env::temp_dir().join(format!("fm-busy-{}", std::process::id()));
        let known = |p: &Path| NAMES.lock().unwrap().contains_key(p);
        links::ASKED.set(0);
        std::fs::create_dir_all(&d).unwrap();
        let (tx, told) = std::sync::mpsc::channel();
        SLOW.lock().unwrap().push((d.clone(), told));
        assert_eq!(display_name(&d), d.file_name().unwrap().to_string_lossy());
        assert!(!known(&d) && !missing(&d));
        drop(tx);
        while !known(&d) {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::fs::remove_dir(&d).unwrap();
        assert_eq!(links::ASKED.get(), 0);
    }

    /// What is read stands in the sidebar at once, whatever a folder after it does. One that does not answer
    /// (its name has to come from OneDrive, or from a server that is gone) is left alone.
    #[test]
    fn a_folder_that_does_not_answer_keeps_no_name_from_the_others() {
        crate::win::stand_in_hub();
        let root = std::env::temp_dir().join(format!("fm-stuck-{}", std::process::id()));
        let [first, stuck, quick, last] = ["first", "stuck", "quick", "last"].map(|n| root.join(n));
        for d in [&first, &stuck, &quick, &last] {
            std::fs::create_dir_all(d).unwrap();
        }
        let hold = |d: &Path| {
            let (tx, told) = std::sync::mpsc::channel();
            SLOW.lock().unwrap().push((d.to_path_buf(), told));
            tx
        };
        let known = |p: &Path| NAMES.lock().unwrap().contains_key(p);
        let until = |what: &str, f: &dyn Fn() -> bool| {
            let since = Instant::now();
            while !f() {
                assert!(since.elapsed() < Duration::from_secs(60), "{what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let told_of = |d: &Path, tx: std::sync::mpsc::Sender<()>| {
            std::fs::remove_dir(d).unwrap();
            let told = TOLD.load(AtomicOrdering::SeqCst);
            crate::win::known(KNOWN_NAMES);
            assert!(tx.send(()).is_ok(), "it answered before");
            until("its own answer is not told", &|| missing(d) && TOLD.load(AtomicOrdering::SeqCst) > told);
        };
        let alone = hold(&last);
        display_name(&last);
        until("not given up", &|| known(&last));
        until("not over", &|| !NAMES_LATE.load(AtomicOrdering::SeqCst));
        told_of(&last, alone);
        std::fs::create_dir(&last).unwrap();
        NAMES.lock().unwrap().remove(&last);
        let (a, b) = (hold(&first), hold(&stuck));
        // (The newest is read first.)
        for d in [&first, &stuck, &quick] {
            display_name(d);
        }
        assert!(!known(&quick));
        let told = std::cell::Cell::new(TOLD.load(AtomicOrdering::SeqCst));
        crate::win::known(KNOWN_NAMES);
        drop(a);
        // As the windows do: they look when they are told.
        until("told late", &|| {
            let news = told.replace(TOLD.load(AtomicOrdering::SeqCst)) < told.get();
            if news {
                crate::win::known(KNOWN_NAMES);
            }
            news && known(&quick)
        });
        display_name(&last);
        until("not read", &|| known(&last));
        until("not given up either", &|| known(&stuck));
        assert!(!missing(&stuck));
        told_of(&stuck, b);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The names with a number are longer than the others. (By itself every Windows takes it for the port.)
    #[test]
    fn every_name_of_a_device_is_known() {
        for n in ["con", "nul", "com1", "LPT9"] {
            assert!(is_device(Path::new(n)), "{n}");
        }
        assert!(!is_device(Path::new("com10")) && !is_device(Path::new(r"C:\x\a.txt")));
    }

    fn e(name: &str, dir: bool, size: u64, m: u64) -> Entry {
        Entry {
            name: name.into(),
            is_dir: dir,
            size,
            modified: m,
            created: 0,
            attrs: 0,
            full: None,
            shell: None,
            origin: None,
            sized: false,
            label: None,
        }
    }

    #[test]
    fn counts_follow_the_region_as_sizes_do() {
        assert_eq!(super::format_count(4_230_000), format!("{} mil. položek", super::decimal("4.2".into())));
        assert_eq!([2, 5, 45_678].map(super::format_count), ["2 položky", "5 položek", "45 tis. položek"]);
    }

    #[test]
    fn network_drive_labels() {
        assert_eq!(super::net_label(r"\\nas\fotky", "Z:"), r"fotky (\\nas) (Z:)");
        assert_eq!(super::net_label(r"\\nas\fotky\2024", "Y:"), r"fotky\2024 (\\nas) (Y:)");
        assert_eq!(super::net_label("", "X:"), "Síťová jednotka (X:)");
        assert!(super::is_remote(std::path::Path::new(r"\\server\share\a")));
        assert!(!super::is_remote(std::path::Path::new("relative")));
    }

    /// [`name_cmp`] keeps strings between two calls; the order is that of new ones each time.
    #[test]
    fn a_name_compares_the_same_whatever_was_compared_before() {
        let fresh = |a: &str, b: &str| {
            let (wa, wb): (Vec<u16>, Vec<u16>) = (a.encode_utf16().collect(), b.encode_utf16().collect());
            match unsafe { CompareStringEx(PCWSTR::null(), NORM_IGNORECASE | SORT_DIGITSASNUMBERS, &wa, &wb, None, None, None) }.0 {
                1 => Ordering::Less,
                3 => Ordering::Greater,
                2 => a.cmp(b),
                _ => a.to_lowercase().cmp(&b.to_lowercase()),
            }
        };
        let long = "Příloha č. 7 ".repeat(40);
        let names = [
            "", "a", "A", "á", "a2", "a10", "a010", "a 2", "a-2", "a_2", "ab", "AB", "c", "C", "ch", "Ch", "CH", "cz", "č", "h", "ß", "ss", "x\u{301}", "ý", "İ", "i",
            "Faktura 2.pdf", "faktura 2.pdf", "Faktura 02.pdf", "Faktura 10.pdf", "Žluťoučký kůň", "žluťoučký kůň", "北京.txt", "Пример", "\u{1F600}.png", "a\0b", "\u{200B}", "(kopie)", &long, &long[..long.len() - 1],
        ];
        for (i, a) in names.iter().enumerate() {
            for (k, b) in names.iter().enumerate() {
                assert_eq!(name_cmp(a, b), fresh(a, b), "{a:?} {b:?}");
                assert_eq!(name_cmp(b, a), fresh(b, a), "{b:?} {a:?}");
                // The same second name again, as a search asks.
                let c = names[(i * 7 + k) % names.len()];
                assert_eq!(name_cmp(c, a), fresh(c, a), "{c:?} {a:?}");
            }
        }
    }

    #[test]
    fn natural_name_order() {
        let mut v = vec![
            e("file10.txt", false, 0, 0),
            e("File2.txt", false, 0, 0),
            e("file1.txt", false, 0, 0),
            e("Ábc", false, 0, 0),
            e("abd", false, 0, 0),
        ];
        sort(&mut v, SortKey::Name, true, true);
        let names: Vec<_> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names[..3], ["Ábc", "abd", "file1.txt"]);
        assert_eq!(names[3..], ["File2.txt", "file10.txt"]);
    }

    #[test]
    fn folders_first_and_descending() {
        let mut v = vec![e("b", false, 5, 1), e("a", true, 0, 2), e("c", false, 9, 3)];
        sort(&mut v, SortKey::Size, false, true);
        assert_eq!(
            v.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["a", "c", "b"]
        );
    }

    #[test]
    fn lists_temp_dir_with_hidden_toggle() {
        let dir = std::env::temp_dir().join(format!("fm-list-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), b"hello").unwrap();
        std::fs::write(dir.join("h.txt"), b"").unwrap();
        let hw = wide(&dir.join("h.txt").to_string_lossy());
        unsafe { SetFileAttributesW(PCWSTR(hw.as_ptr()), FILE_ATTRIBUTE_HIDDEN).unwrap() };
        let v = list_dir(&dir, false).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v.iter().find(|e| e.name == "a.txt").unwrap().size, 5);
        assert!(v.iter().find(|e| e.name == "sub").unwrap().is_dir);
        assert_eq!(list_dir(&dir, true).unwrap().len(), 3);
        // Hidden and system: shown only with its own setting, never by it alone.
        unsafe { SetFileAttributesW(PCWSTR(hw.as_ptr()), FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM).unwrap() };
        assert_eq!(list_dir(&dir, true).unwrap().len(), 2);
        SHOW_PROTECTED.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!((list_dir(&dir, true).unwrap().len(), list_dir(&dir, false).unwrap().len()), (3, 2));
        SHOW_PROTECTED.store(false, std::sync::atomic::Ordering::Relaxed);
        unsafe { SetFileAttributesW(PCWSTR(hw.as_ptr()), FILE_ATTRIBUTE_NORMAL).unwrap() };
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn size_and_date_format() {
        assert!(format_size(1_234_567).contains("MB"));
        assert!(format_date(0).is_empty());
    }

    #[test]
    fn root_key_normalizes_drive_and_unc() {
        assert_eq!(root_key(Path::new("d:")).as_deref(), Some("D:\\"));
        assert_eq!(root_key(Path::new(r"d:\foo\bar")).as_deref(), Some("D:\\"));
        assert_eq!(root_key(Path::new(r"\\?\e:\dir")).as_deref(), Some("E:\\"));
        assert_eq!(
            root_key(Path::new(r"\\Server\Share\sub")).as_deref(),
            Some(r"\\server\share")
        );
        assert_eq!(root_key(Path::new("relative\\path")), None);
        assert_eq!(root_key(Path::new("")), None);
    }

    #[test]
    fn drive_snapshot_fallback_dedupes_and_updates_when_done() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache = Arc::new(DriveCache::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let late_notified = Arc::new(AtomicUsize::new(0));

        let calls_p = Arc::clone(&calls);
        // The drive answers when the test lets it: a busy computer changes no order of things.
        let (answer, wait) = std::sync::mpsc::channel::<()>();
        let wait = Arc::new(Mutex::new(wait));
        let probe = move |root: &str| {
            calls_p.fetch_add(1, Ordering::SeqCst);
            let _ = wait.lock().unwrap().recv();
            let info = DriveInfo {
                label: format!("Moje USB ({})", &root[..2]),
                total: 1000,
                free: 400,
                icon: 77,
                external: false,
            };
            let _ = done_tx.send(());
            info
        };
        let late_n = Arc::clone(&late_notified);
        let on_late = move || {
            late_n.fetch_add(1, Ordering::SeqCst);
        };

        let roots = vec![("Y:\\".to_string(), 2u32)];
        let first = cache.resolve(
            &roots,
            Duration::from_millis(150),
            probe.clone(),
            on_late.clone(),
        );
        assert_eq!(first[0].2.label, "Jednotka USB (Y:)");
        assert_eq!(first[0].2.total, 0);
        assert_eq!(first[0].2.free, 0);
        // Timed out past 150 ms deadline, but not hung until HUNG_AFTER elapses.
        assert!(!cache.is_hung("Y:\\", Instant::now(), HUNG_AFTER));
        assert!(cache.is_hung("Y:\\", Instant::now() + HUNG_AFTER, HUNG_AFTER));

        // Second request while still pending: immediate fallback, no second probe.
        let t1 = Instant::now();
        let second = cache.resolve(
            &roots,
            Duration::from_secs(60),
            probe.clone(),
            on_late.clone(),
        );
        assert!(t1.elapsed() < Duration::from_secs(30), "waited for the drive again");
        assert_eq!(second[0].2.label, "Jednotka USB (Y:)");

        // forget_done keeps Pending entries.
        cache.forget_done();
        assert!(cache.is_pending("Y:\\"));

        answer.send(()).unwrap();
        done_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        let wait_start = Instant::now();
        while late_notified.load(Ordering::SeqCst) == 0
            && wait_start.elapsed() < Duration::from_secs(30)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(late_notified.load(Ordering::SeqCst), 1);
        assert!(!cache.is_hung("Y:\\", Instant::now() + HUNG_AFTER, HUNG_AFTER));

        let third = cache.resolve(&roots, Duration::from_millis(150), probe, on_late);
        assert_eq!(third[0].2.label, "Moje USB (Y:)");
        assert_eq!(third[0].2.total, 1000);
        assert_eq!(third[0].2.free, 400);
        assert_eq!(third[0].2.icon, 77);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn slow_lister_is_not_hung_before_threshold_and_rejects_after() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let tracker = Arc::new(DirTracker::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let (delivered_tx, delivered_rx) = std::sync::mpsc::channel();
        // The slow folders answer when the test lets them, and time passes by the clock it passes on:
        // a busy computer changes no order of things.
        let timeout = Duration::from_millis(80);
        let hung_after = Duration::from_secs(3600);
        let (answer_1, wait_1) = std::sync::mpsc::channel::<()>();
        let (answer_3, wait_3) = std::sync::mpsc::channel::<()>();

        // Phase 1: slow folder past deadline is Late, not hung, and lets another listing run.
        let calls_1 = Arc::clone(&calls);
        let done_1 = done_tx.clone();
        let del_1 = delivered_tx.clone();
        let first = list_dir_timed_with(
            &tracker,
            Path::new(r"X:\slow"),
            false,
            timeout,
            hung_after,
            move |_, _| {
                calls_1.fetch_add(1, Ordering::SeqCst);
                let _ = wait_1.recv();
                let _ = done_1.send(());
                Ok(vec![e("ok.txt", false, 3, 0)])
            },
            move |listed| {
                let _ = del_1.send(listed);
            },
        );
        assert!(matches!(first, ListOutcome::Late));
        assert!(tracker.has_active("X:\\"));
        assert!(!tracker.is_hung("X:\\", Instant::now(), hung_after));
        assert!(!hung(Path::new(r"X:\a")));
        assert!(!hung(Path::new("relative")));

        let calls_2 = Arc::clone(&calls);
        let second = list_dir_timed_with(
            &tracker,
            Path::new(r"X:\fast"),
            false,
            Duration::from_secs(30),
            hung_after,
            move |_, _| {
                calls_2.fetch_add(1, Ordering::SeqCst);
                Ok(vec![e("two.txt", false, 1, 0)])
            },
            |_| {},
        );
        match second {
            ListOutcome::Ready(Ok(v)) => assert_eq!(v.len(), 1),
            _ => panic!("second listing on non-hung root must succeed"),
        }
        answer_1.send(()).unwrap();
        done_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        let listed = delivered_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(listed.path, PathBuf::from(r"X:\slow"));
        assert_eq!(listed.result.unwrap().len(), 1);

        // Phase 2: stuck listing exceeding hung_after marks the root hung and rejects new requests with 1460.
        let (done3_tx, done3_rx) = std::sync::mpsc::channel();
        let calls_3 = Arc::clone(&calls);
        let stuck = list_dir_timed_with(
            &tracker,
            Path::new(r"X:\stuck"),
            false,
            timeout,
            hung_after,
            move |_, _| {
                calls_3.fetch_add(1, Ordering::SeqCst);
                let _ = wait_3.recv();
                let _ = done3_tx.send(());
                Ok(Vec::new())
            },
            move |listed| {
                let _ = delivered_tx.send(listed);
            },
        );
        assert!(matches!(stuck, ListOutcome::Late));
        assert!(!tracker.is_hung("X:\\", Instant::now(), hung_after));

        assert!(tracker.is_hung("X:\\", Instant::now() + hung_after, hung_after));

        let calls_4 = Arc::clone(&calls);
        let rejected = list_dir_timed_with(
            &tracker,
            Path::new(r"x:\blocked"),
            false,
            Duration::from_secs(60),
            timeout,
            move |_, _| {
                calls_4.fetch_add(1, Ordering::SeqCst);
                Ok(Vec::new())
            },
            |_| {},
        );
        match rejected {
            ListOutcome::Ready(Err(err)) => assert_eq!(err.raw_os_error(), Some(1460)),
            _ => panic!("expected error 1460"),
        }

        answer_3.send(()).unwrap();
        done3_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        let listed3 = delivered_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3, "the hung one was not asked");
        assert_eq!(listed3.path, PathBuf::from(r"X:\stuck"));
        assert!(!tracker.is_hung("X:\\", Instant::now(), hung_after));

        // Phase 3: panicking worker unregisters via Drop guard and reports an error without marking hung.
        let panicked = list_dir_timed_with(
            &tracker,
            Path::new(r"X:\panic"),
            false,
            Duration::from_secs(30),
            hung_after,
            |_, _| -> std::io::Result<Vec<Entry>> { panic!("boom") },
            |_| {},
        );
        match panicked {
            ListOutcome::Ready(Err(err)) => assert_eq!(err.kind(), std::io::ErrorKind::Other),
            _ => panic!("expected worker error on panic"),
        }
        assert!(!tracker.is_hung("X:\\", Instant::now() + hung_after, hung_after));
    }

    /// A bad stick is pulled and a good one gets its letter: what is stuck on the old one neither
    /// blocks the new one nor gives it its name.
    #[test]
    fn a_new_medium_starts_afresh() {
        let cache = Arc::new(DriveCache::default());
        let roots = vec![("Y:\\".to_string(), 2u32)];
        let info = |n: &str| DriveInfo { label: n.into(), total: 10, free: 5, icon: 1, external: false };
        // Answers when it is let: the test does not depend on how fast the machine is.
        let gated = |i: DriveInfo| {
            let (go, wait) = std::sync::mpsc::channel::<()>();
            let wait = Arc::new(Mutex::new(wait));
            (go, move |_: &str| {
                let _ = wait.lock().unwrap().recv();
                i.clone()
            })
        };
        let long = Duration::from_secs(60);
        let (old, slow) = gated(info("Vadný"));
        cache.resolve(&roots, Duration::from_millis(20), slow, || {});
        assert!(cache.is_pending("Y:\\"));
        cache.forget("Y:\\");
        assert!(!cache.is_hung("Y:\\", Instant::now() + HUNG_AFTER, HUNG_AFTER));
        let good = info("Dobrý");
        let v = cache.resolve(&roots, long, move |_| good.clone(), || {});
        assert_eq!(v[0].2.label, "Dobrý");
        drop(old);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(cache.done_label("Y:\\").as_deref(), Some("Dobrý"), "the old probe stores nothing");
        // After a drive event the known name stays until the new answer, and nobody waits.
        cache.forget_done();
        let t = Instant::now();
        let (tx, rx) = std::sync::mpsc::channel();
        let (new, probe) = gated(info("Přejmenovaný"));
        let v = cache.resolve(&roots, long, probe, move || tx.send(()).unwrap());
        assert!(t.elapsed() < long / 2);
        assert_eq!(v[0].2.label, "Dobrý");
        drop(new);
        rx.recv_timeout(long).expect("told when it changed");
        assert_eq!(cache.done_label("Y:\\").as_deref(), Some("Přejmenovaný"));

        let tracker = Arc::new(DirTracker::default());
        tracker.map.lock().unwrap().insert("Y:\\".into(), vec![(1, Instant::now())]);
        assert!(tracker.is_hung("Y:\\", Instant::now() + HUNG_AFTER, HUNG_AFTER));
        tracker.forget("Y:\\");
        assert!(!tracker.is_hung("Y:\\", Instant::now() + HUNG_AFTER, HUNG_AFTER));
    }

    #[test]
    fn only_a_failing_device_is_dead_and_the_user_can_ask_again() {
        let err = std::io::Error::from_raw_os_error;
        assert!([21, 23, 1117, 1167].into_iter().all(|c| device_error(&err(c))));
        assert!([2, 3, 5, 53, 64, 67].into_iter().all(|c| !device_error(&err(c))), "a late answer is an answer");
        let p = Path::new(r"B:\nic");
        DEAD.lock().unwrap().push(("B:\\".into(), Instant::now()));
        assert!(dead(p) && hung(p));
        retry(p);
        assert!(!dead(p) && !hung(p));
        DEAD.lock().unwrap().push(("B:\\".into(), Instant::now().checked_sub(DEAD_FOR).unwrap()));
        assert!(!dead(p), "it expires");
        // A folder that is not there, a drive that is out, a server that is off.
        let code = |p: &Path| list_dir(p, false).err().and_then(|e| e.raw_os_error());
        assert_eq!((code(&std::env::temp_dir().join("fm-neni")), code(&free_drive(0).join("a"))), (Some(3), Some(15)));
        assert_eq!([(2, true), (3, false), (5, true), (21, false), (67, true)].map(|(c, s)| no_way(c, s)), [Some(53), Some(15), None, Some(21), Some(67)]);
    }

    /// The listing that waited for the disk to wake up has its answer: the disk is not silent, also when
    /// this very listing still counts as one that waits.
    #[test]
    fn a_disk_that_has_just_answered_is_not_silent() {
        let p = free_drive(5).join("neni");
        let key = root_key(&p).unwrap();
        dir_tracker().map.lock().unwrap().insert(key.clone(), vec![(u64::MAX, Instant::now() - Duration::from_secs(60))]);
        assert!(hung(&p));
        let r = list_shown(&p, false);
        dir_tracker().forget(&key);
        assert_eq!(r.unwrap_err().raw_os_error(), Some(15));
    }

    #[test]
    fn a_refresh_never_waits() {
        let (tx, rx) = std::sync::mpsc::channel();
        let out = list_dir_timed_with(
            &Arc::new(DirTracker::default()),
            Path::new(r"X:\a"),
            false,
            Duration::ZERO,
            HUNG_AFTER,
            |_, _| Ok(vec![e("a", false, 0, 0)]),
            move |l| tx.send(l).unwrap(),
        );
        assert!(matches!(out, ListOutcome::Late), "however fast the answer is");
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap().result.unwrap().len(), 1);
    }

    /// A junction to a drive that hangs: that one is not asked again, and the drive with the
    /// junction works on.
    #[test]
    fn a_link_does_not_take_the_blame_for_where_it_leads() {
        use crate::links::tests::{Dir, junction};
        const LONG: Duration = Duration::from_secs(300);
        let d = Dir::new("hung");
        let (here, there) = (root_key(&d.0).unwrap(), d.0.join(r"jinam\a"));
        junction(&d.0.join("jinam"), r"O:\nic");
        std::fs::write(d.0.join("b.txt"), "xyz").unwrap();
        let tracker = Arc::new(DirTracker::default());
        let (open, gate) = std::sync::mpsc::channel::<()>();
        let (began, begun) = std::sync::mpsc::channel();
        let (tx, rx) = std::sync::mpsc::channel();
        let stuck = move |_: &Path, _| {
            began.send(()).unwrap();
            let _ = gate.recv();
            Ok(Vec::new())
        };
        let first = list_dir_timed_with(&tracker, &there, false, Duration::ZERO, HUNG_AFTER, stuck, move |l| tx.send(l.result.is_ok()).unwrap());
        assert!(matches!(first, ListOutcome::Late));
        begun.recv_timeout(LONG).unwrap();
        let later = Instant::now() + HUNG_AFTER;
        assert_eq!([r"O:\", &here].map(|k| tracker.is_hung(k, later, HUNG_AFTER)), [true, false]);
        // From now on whoever is there for a moment hangs.
        let second = list_dir_timed_with(&tracker, &there, false, LONG, Duration::ZERO, |_, _| Ok(Vec::new()), |_| {});
        assert!(matches!(second, ListOutcome::Ready(Err(e)) if e.raw_os_error() == Some(1460)));
        let beside = list_dir_timed_with(&tracker, &d.0, false, LONG, Duration::ZERO, |d, h| list_dir_raw(d, |a| !left_out(a, h)), |_| {});
        assert!(matches!(beside, ListOutcome::Ready(Ok(v)) if v.len() == 2));
        open.send(()).unwrap();
        assert!(rx.recv_timeout(LONG).unwrap());
        assert!(!tracker.has_active(r"O:\") && !tracker.has_active(&here));
        // Nor the other way round: the drive the link itself is on hangs, and O: is not to blame.
        tracker.map.lock().unwrap().insert(here.clone(), vec![(0, Instant::now().checked_sub(HUNG_AFTER).unwrap())]);
        let third = list_dir_timed_with(&tracker, &there, false, LONG, HUNG_AFTER, |_, _| Ok(Vec::new()), |_| {});
        assert!(matches!(third, ListOutcome::Ready(Err(e)) if e.raw_os_error() == Some(1460)));
        assert!(!tracker.has_active(r"O:\"));

        // The same for a list of items from everywhere.
        dir_tracker().map.lock().unwrap().insert(r"O:\".into(), vec![(0, Instant::now().checked_sub(HUNG_AFTER).unwrap())]);
        let v = entries_of(vec![there.join("c.txt"), d.0.join("b.txt"), d.0.join("jinam")]);
        dir_tracker().map.lock().unwrap().remove(r"O:\");
        assert_eq!(v.iter().map(|e| (e.name.as_str(), e.size, e.is_dir)).collect::<Vec<_>>(), [("c.txt", 0, false), ("b.txt", 3, false), ("jinam", 0, true)]);
    }

    /// Windows says "not found" of what is behind a link to a drive that is out. That is no reason to
    /// call it deleted.
    #[test]
    fn behind_a_link_the_drive_is_asked_that_it_leads_to() {
        let (d, link) = crate::links::tests::elsewhere("ways");
        let mut ways = Ways::default();
        assert_eq!([link.join("a.txt"), d.0.join("a.txt")].map(|p| ways.blocked(&p)), [Some(15), None]);
        assert_eq!(list_dir_raw(&link, |_| true).unwrap_err().raw_os_error(), Some(15));
    }

    /// A tab behind the link leaves with the drive, also when it was not fm that ejected it.
    #[test]
    fn a_drive_that_is_out_is_gone_behind_a_link_too() {
        use crate::app::Loc;
        let (d, link) = crate::links::tests::elsewhere("gone");
        assert_eq!([&link, &link.join("a"), Path::new(r"N:\"), &d.0].map(gone), [true, true, true, false]);
        for (dir, left) in [(link.join("a"), true), (d.0.clone(), false)] {
            let mut app = crate::app::App::new(Loc::Folder(dir));
            app.offscreen = true;
            crate::win::follow_drives_in(&mut app, gone);
            assert_eq!(app.tab().loc == Loc::Computer, left);
        }
    }

    #[test]
    fn items_from_everywhere_keep_their_order_and_a_silent_drive_keeps_its_items() {
        let dir = std::env::temp_dir().join(format!("fm-items-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("b.txt"), "xyz").unwrap();
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        // V: has kept a listing waiting for long: it is not asked.
        dir_tracker().map.lock().unwrap().insert("V:\\".into(), vec![(0, Instant::now().checked_sub(HUNG_AFTER).unwrap())]);
        let far = PathBuf::from(r"V:\zakázky\nabídka.pdf");
        let v = entries_of(vec![dir.join("b.txt"), far.clone(), dir.join("pryč.txt"), dir.join("a.txt")]);
        dir_tracker().map.lock().unwrap().remove("V:\\");
        let names: Vec<_> = v.iter().map(|e| (e.name.as_str(), e.size)).collect();
        assert_eq!(names, [("b.txt", 3), ("nabídka.pdf", 0), ("a.txt", 1)]);
        assert_eq!(v[1].full.as_deref(), Some(far.as_path()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// In Recents and under a tag: the 4 kB or more NTFS gives are not what the folder holds.
    #[test]
    fn a_folder_seen_alone_has_no_size() {
        let dir = std::env::temp_dir().join(format!("fm-dirsize-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..40 {
            std::fs::write(dir.join(format!("{i} {}", "dlouhý název ".repeat(8).trim())), "").unwrap();
        }
        use std::os::windows::fs::MetadataExt;
        assert!(std::fs::metadata(&dir).unwrap().file_size() > 0, "nothing to test here");
        let e = entry_of(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(e.is_dir && e.size == 0 && !e.size_known());
    }

    /// Two lists ask the same drive at once (the shelf in two windows): the second one asks after the
    /// first and gets its own answers. One that does not answer is not waited for again.
    #[test]
    fn a_drive_asked_by_another_list_is_asked_after_it() {
        let f = std::env::temp_dir().join(format!("fm-asked-{}.txt", std::process::id()));
        std::fs::write(&f, "x").unwrap();
        let key = root_key(&f).unwrap();
        ASKING.lock().unwrap().push((key.clone(), Instant::now(), Vec::new()));
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            ASKING.lock().unwrap().retain(|a| a.0 != key);
        });
        assert!(!entries_kept(vec![f.clone()])[0].missing());
        std::fs::remove_file(&f).unwrap();
        let q = PathBuf::from(r"Q:\nic\a.txt");
        ASKING.lock().unwrap().push((r"Q:\".into(), Instant::now() - Duration::from_secs(60), Vec::new()));
        let t = Instant::now();
        assert!(entries_kept(vec![q.clone()])[0].missing());
        assert!(t.elapsed() < ANSWER_FOR);
        // The one that asks there does it for this list as well.
        let mut asking = ASKING.lock().unwrap();
        let i = asking.iter().position(|a| a.0 == r"Q:\").unwrap();
        assert_eq!(asking.swap_remove(i).2, [q]);
    }

    /// A list of paths that found a drive hanging is owed its answer, once.
    #[test]
    fn a_drive_that_hung_is_asked_again_by_the_lists() {
        let p = free_drive(4).join(r"nic\a.txt");
        let key = root_key(&p).unwrap();
        // Another test's drive may be owed too.
        let owes = || OWED.lock().unwrap().contains(&p.parent().unwrap().to_path_buf());
        dir_tracker().map.lock().unwrap().insert(key.clone(), vec![(u64::MAX, Instant::now() - Duration::from_secs(60))]);
        assert!(entries_kept(vec![p.clone()])[0].missing() && owes());
        owed();
        assert!(owes());
        dir_tracker().forget(&key);
        assert!(owed() && !owes());
        assert!(entries_kept(vec![p.clone()])[0].missing() && !owes());
    }

    /// A folder whose desktop.ini names it: shown and sorted by that name, opened by its own.
    #[test]
    fn localized_folders_show_their_name() {
        let dir = std::env::temp_dir().join(format!("fm-label-{}", std::process::id()));
        for d in ["Zdroje", "Doc", "Prosté"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        let set = |p: &Path, a| unsafe { SetFileAttributesW(PCWSTR(wide_path(p).as_ptr()), a).unwrap() };
        std::fs::write(dir.join("Doc").join("desktop.ini"), "[.ShellClassInfo]\r\nLocalizedResourceName=Žlutá složka\r\n".encode_utf16().flat_map(|c| c.to_le_bytes()).fold(vec![0xFF, 0xFE], |mut v, b| { v.push(b); v })).unwrap();
        set(&dir.join("Doc").join("desktop.ini"), FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM);
        set(&dir.join("Doc"), FILE_ATTRIBUTE_READONLY);
        set(&dir.join("Prosté"), FILE_ATTRIBUTE_READONLY);
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let mut v = list_shown(&dir, false).unwrap();
        sort(&mut v, SortKey::Name, true, true);
        let shown: Vec<_> = v.iter().map(|e| (e.name.as_str(), e.shown(true))).collect();
        assert_eq!(shown, [("Prosté", "Prosté"), ("Zdroje", "Zdroje"), ("Doc", "Žlutá složka")]);
        assert_eq!(v[2].path_in(&dir), dir.join("Doc"));
        assert_eq!(display_name(&dir.join("Doc")), "Žlutá složka");
        assert!(missing(&dir.join("není")) && !missing(&dir.join("Doc")));
        if com.is_ok() {
            unsafe { CoUninitialize() };
        }
        set(&dir.join("Doc"), FILE_ATTRIBUTE_NORMAL);
        set(&dir.join("Prosté"), FILE_ATTRIBUTE_NORMAL);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
