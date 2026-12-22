//! Folder listing, Explorer-compatible sorting and localized formatting.
use std::{
    cell::RefCell,
    cmp::Ordering,
    collections::HashMap,
    ffi::c_void,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicIsize, AtomicU64, Ordering as AtomicOrdering},
    },
    time::{Duration, Instant},
};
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
const HUNG_AFTER: Duration = Duration::from_secs(3);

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

#[cfg(debug_assertions)]
fn maybe_fake_hang(p: &Path) {
    let Some(val) = std::env::var_os("FM_FAKE_HANG") else {
        return;
    };
    let Some(target) = root_key(p) else {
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
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// Debug builds: `FM_FAKE_DEAD=D:` makes every listing or capacity read on D: stall 5 s and then
/// fail, like a dying USB stick (`FM_FAKE_HANG` stalls once and then answers).
#[cfg(debug_assertions)]
fn fake_dead(p: &Path) -> bool {
    let hit = std::env::var("FM_FAKE_DEAD")
        .ok()
        .zip(root_key(p))
        .is_some_and(|(v, k)| k.len() == 3 && k[..2].eq_ignore_ascii_case(v.trim()));
    if hit {
        std::thread::sleep(Duration::from_secs(5));
    }
    hit
}

/// Local drives whose read stalled past HUNG_AFTER and then failed. A dying USB stick fails every
/// read only after a long retry, so it is not read again until the next drive event.
static DEAD: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// False for network drives: no drive event would clear them, so they keep failing per call.
fn mark_dead(p: &Path) -> bool {
    let Some(k) = root_key(p).filter(|k| k.len() == 3) else { return false };
    let w = wide(&k);
    if unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) } == 4 {
        return false;
    }
    let mut dead = DEAD.lock().unwrap();
    if !dead.contains(&k) {
        dead.push(k);
    }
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
}

impl Entry {
    /// Files always; a folder once the index has reported it (or when it carries a size).
    pub fn size_known(&self) -> bool {
        !self.is_dir || self.sized || self.size > 0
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
    pub fn path_in(&self, dir: &Path) -> PathBuf {
        self.full.clone().unwrap_or_else(|| dir.join(&self.name))
    }
}

/// An entry for one path from its attributes alone (never opens the file, so cloud placeholders
/// stay online-only). `None` when it no longer exists or its drive is hung.
pub fn entry_of(p: &Path) -> Option<Entry> {
    if hung(p) {
        return None;
    }
    use windows::Win32::Storage::FileSystem::{GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA};
    let w = wide_path(p);
    let mut d = WIN32_FILE_ATTRIBUTE_DATA::default();
    unsafe {
        GetFileAttributesExW(
            windows::core::PCWSTR(w.as_ptr()),
            GetFileExInfoStandard,
            (&mut d as *mut WIN32_FILE_ATTRIBUTE_DATA).cast(),
        )
        .ok()?;
    }
    let ft = |f: windows::Win32::Foundation::FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    Some(Entry {
        name: p
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| p.to_string_lossy().into_owned()),
        is_dir: d.dwFileAttributes & 0x10 != 0,
        size: ((d.nFileSizeHigh as u64) << 32) | d.nFileSizeLow as u64,
        modified: ft(d.ftLastWriteTime),
        created: ft(d.ftCreationTime),
        attrs: d.dwFileAttributes,
        full: Some(p.to_path_buf()),
        shell: None,
        origin: None,
        sized: false,
    })
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn wide_path(p: &Path) -> Vec<u16> {
    let s = p.to_string_lossy();
    // Long paths need the \\?\ prefix for the Find* APIs.
    if s.len() > 240 && !s.starts_with(r"\\?\") {
        if let Some(unc) = s.strip_prefix(r"\\") {
            return wide(&format!(r"\\?\UNC\{unc}"));
        }
        return wide(&format!(r"\\?\{s}"));
    }
    wide(&s)
}

fn from_wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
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
    list_dir_raw(dir, show_hidden)
}

fn list_dir_raw(dir: &Path, show_hidden: bool) -> std::io::Result<Vec<Entry>> {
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
                return Err(std::io::Error::from_raw_os_error(
                    (e.code().0 & 0xFFFF) as i32,
                ));
            }
        };
        loop {
            let name = from_wide(&fd.cFileName);
            if name != "." && name != ".." {
                if !left_out(fd.dwFileAttributes, show_hidden) {
                    out.push(Entry {
                        is_dir: fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0,
                        size: ((fd.nFileSizeHigh as u64) << 32) | fd.nFileSizeLow as u64,
                        modified: ft(fd.ftLastWriteTime),
                        created: ft(fd.ftCreationTime),
                        attrs: fd.dwFileAttributes,
                        name,
                        full: None,
                        shell: None,
                        origin: None,
                        sized: false,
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
    Kind,
}

/// Explorer's name order for the user's locale: case-insensitive, digits as numbers.
pub fn name_cmp(a: &str, b: &str) -> Ordering {
    let (wa, wb): (Vec<u16>, Vec<u16>) = (a.encode_utf16().collect(), b.encode_utf16().collect());
    let r = unsafe {
        CompareStringEx(
            PCWSTR::null(),
            NORM_IGNORECASE | SORT_DIGITSASNUMBERS,
            &wa,
            &wb,
            None,
            None,
            None,
        )
    };
    match r {
        COMPARESTRING_RESULT(1) => Ordering::Less,
        COMPARESTRING_RESULT(3) => Ordering::Greater,
        COMPARESTRING_RESULT(2) => a.cmp(b),
        _ => a.to_lowercase().cmp(&b.to_lowercase()),
    }
}

pub fn sort(entries: &mut [Entry], key: SortKey, ascending: bool, folders_first: bool) {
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
            SortKey::Kind => kind_name(a).cmp(&kind_name(b)),
        };
        let ord = primary.then_with(|| name_cmp(&a.name, &b.name));
        if ascending { ord } else { ord.reverse() }
    });
}

thread_local! {
    static KINDS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
    static DISPLAY: RefCell<HashMap<PathBuf, String>> = RefCell::new(HashMap::new());
}

/// Localized type name ("Dokument PDF", "Složka souborů"), cached per extension.
pub fn kind_name(e: &Entry) -> String {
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

/// Explorer's display name for a folder ("Dokumenty" for ...\Documents), cached.
/// Drive labels change when media changes (another USB stick on the same letter).
pub fn forget_volume_names() {
    DISPLAY.with(|m| m.borrow_mut().retain(|p, _| p.parent().is_some()));
    snapshot().forget_done();
    DEAD.lock().unwrap().clear();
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

fn display_name_raw(p: &Path) -> String {
    let w = wide(&p.to_string_lossy());
    // Only drive roots and customized folders (desktop.ini, which Windows flags with the
    // read-only or system attribute) show a name other than their own; asking the shell costs
    // milliseconds per breadcrumb.
    if let Some(own) = p.file_name() {
        let a = unsafe { GetFileAttributesW(PCWSTR(w.as_ptr())) };
        if a != INVALID_FILE_ATTRIBUTES && a & (FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_SYSTEM.0) == 0 {
            return own.to_string_lossy().into_owned();
        }
    }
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
    let mut n = from_wide(&info.szDisplayName);
    if ok == 0 || n.is_empty() {
        n = p
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| p.to_string_lossy().into_owned());
    }
    n
}

pub fn display_name(p: &Path) -> String {
    if p.parent().is_none()
        && let Some(key) = root_key(p)
    {
        if let Some(label) = snapshot().done_label(&key) {
            DISPLAY.with(|m| m.borrow_mut().insert(p.to_path_buf(), label.clone()));
            return label;
        }
        if snapshot().is_pending(&key) {
            return fallback_display_name(p);
        }
    }
    if let Some(n) = DISPLAY.with(|m| m.borrow().get(p).cloned()) {
        return n;
    }
    if hung(p) {
        return fallback_display_name(p);
    }
    let n = display_name_raw(p);
    DISPLAY.with(|m| m.borrow_mut().insert(p.to_path_buf(), n.clone()));
    n
}

/// "1,17 MB" in the user's locale (Explorer's own formatter).
/// "820 položek", "45 tis. položek", "4,2 mil. položek".
pub fn format_count(n: usize) -> String {
    if n >= 1_000_000 {
        format!("{} mil. položek", format!("{:.1}", n as f64 / 1e6).replace('.', ","))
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

pub fn format_size(bytes: u64) -> String {
    let mut buf = [0u16; 64];
    unsafe {
        if StrFormatByteSizeEx(bytes, SFBS_FLAGS_ROUND_TO_NEAREST_DISPLAYED_DIGIT, &mut buf).is_ok()
        {
            return from_wide(&buf);
        }
    }
    format!("{bytes} B")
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

fn net_label(remote: &str, drive: &str) -> String {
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
}

enum ProbeState {
    Pending {
        started: Instant,
        deadline: Instant,
        timed_out: bool,
    },
    Done(DriveInfo),
}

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
            match map.get(root) {
                Some(ProbeState::Done(_)) => {}
                Some(ProbeState::Pending {
                    deadline, timed_out, ..
                }) => {
                    if !*timed_out && *deadline > now {
                        wait_until = Some(wait_until.map_or(*deadline, |u| u.max(*deadline)));
                    }
                }
                None => {
                    let deadline = now + timeout;
                    map.insert(
                        root.clone(),
                        ProbeState::Pending {
                            started: now,
                            deadline,
                            timed_out: false,
                        },
                    );
                    started.push(root.clone());
                    wait_until = Some(wait_until.map_or(deadline, |u| u.max(deadline)));
                }
            }
        }

        // Start every needed probe before waiting on the single shared deadline.
        for root in started {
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
                    let was_late = matches!(
                        map.get(&root),
                        Some(ProbeState::Pending {
                            timed_out: true,
                            ..
                        })
                    );
                    map.insert(root, ProbeState::Done(info));
                    cache.cvar.notify_all();
                    was_late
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
                Some(ProbeState::Done(info)) => info.clone(),
                Some(ProbeState::Pending { timed_out, .. }) => {
                    *timed_out = true;
                    DriveInfo {
                        label: fallback_root_label(root, *kind),
                        total: 0,
                        free: 0,
                        icon: -1,
                    }
                }
                None => DriveInfo {
                    label: fallback_root_label(root, *kind),
                    total: 0,
                    free: 0,
                    icon: -1,
                },
            };
            out.push((root.clone(), *kind, info));
        }
        out
    }

    pub(crate) fn forget_done(&self) {
        let mut map = self.map.lock().unwrap();
        map.retain(|_, v| matches!(v, ProbeState::Pending { .. }));
    }

    pub(crate) fn done_label(&self, key: &str) -> Option<String> {
        let map = self.map.lock().unwrap();
        match map.get(key) {
            Some(ProbeState::Done(info)) => Some(info.label.clone()),
            _ => None,
        }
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
}

fn post_drives_ready() {
    let h = DRIVE_HUB.load(AtomicOrdering::SeqCst);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(h as *mut c_void)),
                crate::win::WM_APP_DRIVES_READY,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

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
        Some(ProbeState::Done(info)) => Some(RootIcon::Done(info.icon)),
        Some(ProbeState::Pending { .. }) => Some(RootIcon::Pending),
        None => None,
    }
}

pub struct DirListed {
    pub path: PathBuf,
    pub result: std::io::Result<Vec<Entry>>,
}

pub enum ListOutcome {
    Ready(std::io::Result<Vec<Entry>>),
    Late,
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
        let map = self.map.lock().unwrap();
        map.get(key).is_some_and(|v| {
            v.iter()
                .any(|&(_, started)| now.saturating_duration_since(started) >= hung_after)
        })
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
    let key = root_key(dir);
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

    let waiting = Arc::new(Mutex::new(true));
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
        impl Drop for Guard {
            fn drop(&mut self) {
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
        let result = {
            let _guard = Guard {
                key,
                id,
                tracker: tracker_owned,
            };
            lister(&dir_owned, show_hidden)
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
            });
        }
    });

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

pub fn list_dir_timed(dir: &Path, show_hidden: bool, hwnd: usize) -> ListOutcome {
    if hung(dir) {
        return ListOutcome::Ready(Err(std::io::Error::from_raw_os_error(1460)));
    }
    list_dir_timed_with(
        dir_tracker(),
        dir,
        show_hidden,
        DIR_DEADLINE,
        HUNG_AFTER,
        |d: &Path, hidden| {
            let start = Instant::now();
            let r = list_dir_raw(d, hidden);
            if r.is_err() && start.elapsed() >= HUNG_AFTER && mark_dead(d) {
                return Err(std::io::Error::from_raw_os_error(1460));
            }
            r
        },
        move |listed| {
            let b = Box::into_raw(Box::new(listed));
            unsafe {
                if PostMessageW(
                    Some(HWND(hwnd as *mut c_void)),
                    crate::win::WM_APP_DIRLIST,
                    WPARAM(0),
                    LPARAM(b as isize),
                )
                .is_err()
                {
                    drop(Box::from_raw(b));
                }
            }
        },
    )
}

/// True when `p`'s drive or share has a probe or folder listing running for at least 3 s, or its
/// drive stalled and then failed (DEAD).
pub fn hung(p: &Path) -> bool {
    let Some(key) = root_key(p) else {
        return false;
    };
    let now = Instant::now();
    DEAD.lock().unwrap().contains(&key)
        || snapshot().is_hung(&key, now, HUNG_AFTER)
        || dir_tracker().is_hung(&key, now, HUNG_AFTER)
}

/// Not to be asked from the UI thread right now: hung, or its drive probe has not answered yet.
pub fn busy(p: &Path) -> bool {
    hung(p) || root_key(p).is_some_and(|k| snapshot().is_pending(&k))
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
    if space.is_none() && start.elapsed() >= HUNG_AFTER && mark_dead(p) {
        // Its label and icon would be two more stalled reads.
        let w = wide(root);
        let kind = unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) };
        return DriveInfo { label: fallback_root_label(root, kind), total: 0, free: 0, icon: -1 };
    }
    let (total, free) = space.unwrap_or((0, 0));
    let label = display_name_raw(p);
    let icon = root_icon_raw(root);
    DriveInfo { label, total, free, icon }
}

/// Mounted drives with Explorer's names ("Místní disk (C:)").
pub fn volumes() -> Vec<Volume> {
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
            .resolve(&local_roots, PROBE_DEADLINE, probe_drive, post_drives_ready)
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
        });
        if kind == 5 && info.total == 0 {
            continue;
        }
        let p = PathBuf::from(&root);
        if !snapshot().is_pending(&root) {
            DISPLAY.with(|m| m.borrow_mut().insert(p.clone(), info.label.clone()));
        }
        // Capacity stays current like sidebar::refresh_usage; a drive that reported none (dead
        // or still probing) is not asked on the UI thread.
        let (total, free) = if info.total > 0 { disk_space(&p).unwrap_or((info.total, info.free)) } else { (0, 0) };
        out.push(Volume {
            root: p,
            label: info.label,
            removable: kind == 2 || kind == 5,
            network: false,
            total,
            free,
        });
    }
    out
}

pub fn disk_space(p: &Path) -> Option<(u64, u64)> {
    // Skip status/usage queries whenever a probe or folder listing on this drive is already stalled off-thread.
    if busy(p) || root_key(p).is_some_and(|k| dir_tracker().has_active(&k)) {
        return None;
    }
    disk_space_raw(p)
}

fn disk_space_raw(p: &Path) -> Option<(u64, u64)> {
    #[cfg(debug_assertions)]
    if fake_dead(p) {
        return None;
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
        .ok()?
    };
    Some((total, avail))
}

pub fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

pub fn onedrive() -> Option<PathBuf> {
    ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
        .iter()
        .filter_map(|v| std::env::var_os(v))
        .map(PathBuf::from)
        .find(|p| p.is_dir())
}

/// Parent of a folder; `None` at a drive root.
pub fn parent(p: &Path) -> Option<PathBuf> {
    p.parent()
        .map(Path::to_path_buf)
        .filter(|q| !q.as_os_str().is_empty())
}

/// Breadcrumb components from the root: (path, label).
pub fn crumbs(p: &Path) -> Vec<(PathBuf, String)> {
    let mut v: Vec<(PathBuf, String)> = p
        .ancestors()
        .map(|a| (a.to_path_buf(), display_name(a)))
        .collect();
    v.reverse();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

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
        }
    }

    #[test]
    fn network_drive_labels() {
        assert_eq!(super::net_label(r"\\nas\fotky", "Z:"), r"fotky (\\nas) (Z:)");
        assert_eq!(super::net_label(r"\\nas\fotky\2024", "Y:"), r"fotky\2024 (\\nas) (Y:)");
        assert_eq!(super::net_label("", "X:"), "Síťová jednotka (X:)");
        assert!(super::is_remote(std::path::Path::new(r"\\server\share\a")));
        assert!(!super::is_remote(std::path::Path::new("relative")));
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
        let probe = move |root: &str| {
            calls_p.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(500));
            let info = DriveInfo {
                label: format!("Moje USB ({})", &root[..2]),
                total: 1000,
                free: 400,
                icon: 77,
            };
            let _ = done_tx.send(());
            info
        };
        let late_n = Arc::clone(&late_notified);
        let on_late = move || {
            late_n.fetch_add(1, Ordering::SeqCst);
        };

        let roots = vec![("Y:\\".to_string(), 2u32)];
        let t0 = Instant::now();
        let first = cache.resolve(
            &roots,
            Duration::from_millis(150),
            probe.clone(),
            on_late.clone(),
        );
        assert!(
            t0.elapsed() <= Duration::from_millis(400),
            "elapsed {:?}",
            t0.elapsed()
        );
        assert_eq!(first[0].2.label, "Jednotka USB (Y:)");
        assert_eq!(first[0].2.total, 0);
        assert_eq!(first[0].2.free, 0);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // Timed out past 150 ms deadline, but not hung until HUNG_AFTER elapses.
        assert!(!cache.is_hung("Y:\\", Instant::now(), HUNG_AFTER));
        assert!(cache.is_hung("Y:\\", Instant::now() + HUNG_AFTER, HUNG_AFTER));

        // Second request while still pending: immediate fallback, no second probe.
        let t1 = Instant::now();
        let second = cache.resolve(
            &roots,
            Duration::from_millis(150),
            probe.clone(),
            on_late.clone(),
        );
        assert!(
            t1.elapsed() < Duration::from_millis(50),
            "elapsed {:?}",
            t1.elapsed()
        );
        assert_eq!(second[0].2.label, "Jednotka USB (Y:)");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // forget_done keeps Pending entries.
        cache.forget_done();
        assert!(cache.is_pending("Y:\\"));

        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let wait_start = Instant::now();
        while late_notified.load(Ordering::SeqCst) == 0
            && wait_start.elapsed() < Duration::from_secs(1)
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
        let timeout = Duration::from_millis(80);
        let hung_after = Duration::from_millis(350);

        // Phase 1: slow folder past deadline (220 ms) is Late, not hung, and lets another listing run.
        let calls_1 = Arc::clone(&calls);
        let done_1 = done_tx.clone();
        let del_1 = delivered_tx.clone();
        let t0 = Instant::now();
        let first = list_dir_timed_with(
            &tracker,
            Path::new(r"X:\slow"),
            false,
            timeout,
            hung_after,
            move |_, _| {
                calls_1.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(220));
                let _ = done_1.send(());
                Ok(vec![e("ok.txt", false, 3, 0)])
            },
            move |listed| {
                let _ = del_1.send(listed);
            },
        );
        assert!(matches!(first, ListOutcome::Late));
        assert!(t0.elapsed() <= Duration::from_millis(200), "elapsed {:?}", t0.elapsed());
        assert!(tracker.has_active("X:\\"));
        assert!(!tracker.is_hung("X:\\", Instant::now(), hung_after));
        assert!(!hung(Path::new(r"X:\a")));
        assert!(!hung(Path::new("relative")));

        let calls_2 = Arc::clone(&calls);
        let second = list_dir_timed_with(
            &tracker,
            Path::new(r"X:\fast"),
            false,
            timeout,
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
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let listed = delivered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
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
                std::thread::sleep(Duration::from_millis(550));
                let _ = done3_tx.send(());
                Ok(Vec::new())
            },
            move |listed| {
                let _ = delivered_tx.send(listed);
            },
        );
        assert!(matches!(stuck, ListOutcome::Late));
        assert!(!tracker.is_hung("X:\\", Instant::now(), hung_after));

        std::thread::sleep(Duration::from_millis(300));
        assert!(tracker.is_hung("X:\\", Instant::now(), hung_after));

        let calls_4 = Arc::clone(&calls);
        let t_rej = Instant::now();
        let rejected = list_dir_timed_with(
            &tracker,
            Path::new(r"x:\blocked"),
            false,
            timeout,
            hung_after,
            move |_, _| {
                calls_4.fetch_add(1, Ordering::SeqCst);
                Ok(Vec::new())
            },
            |_| {},
        );
        assert!(t_rej.elapsed() < Duration::from_millis(50), "elapsed {:?}", t_rej.elapsed());
        match rejected {
            ListOutcome::Ready(Err(err)) => assert_eq!(err.raw_os_error(), Some(1460)),
            _ => panic!("expected error 1460"),
        }
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        done3_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let listed3 = delivered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(listed3.path, PathBuf::from(r"X:\stuck"));
        assert!(!tracker.is_hung("X:\\", Instant::now(), hung_after));

        // Phase 3: panicking worker unregisters via Drop guard and reports an error without marking hung.
        let panicked = list_dir_timed_with(
            &tracker,
            Path::new(r"X:\panic"),
            false,
            Duration::from_millis(300),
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
}
