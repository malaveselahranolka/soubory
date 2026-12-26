//! What is in a folder or an archive, for the preview: rows to look at, nothing to open or unfold.
use crate::fileicons::{Own, category, own_at};
use crate::flow::{Doc, Line, Look, Para, Piece};
use crate::fsys::{self, Entry};
use crate::helper::{Borrowed, Child, Refused};
use crate::preview::{Content, FAILED, Job, Made, WRITTEN, cannot, unread};
use crate::search::thousands;
use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, CString, c_void};
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::*,
    Globalization::*,
    Security::*,
    System::{LibraryLoader::*, SystemServices::SE_GROUP_INTEGRITY, Threading::*},
};
use windows::core::{BOOL, PCSTR, PCWSTR, w};

/// Rows of a folder; more are only counted.
const ROWS: usize = 500;

pub fn folder(j: &Job) -> Made {
    inside(&j.path, j.hidden, j.in_pane())
}

/// The pane has room for the counts only, and what is wrong with a folder is said when it opens.
fn inside(dir: &Path, hidden: bool, pane: bool) -> Made {
    let mut list = match fsys::list_guarded(dir, hidden, false) {
        Ok(v) => v,
        Err(_) if pane => return Content::Icon.into(),
        Err(e) => return cannot(crate::app::describe_io(&e)),
    };
    let folders = list.iter().filter(|e| e.is_dir).count();
    let note = if list.is_empty() { fsys::format_count(0) } else { counts(folders, list.len() - folders) };
    if pane {
        return Made { content: Content::Icon, note };
    }
    if list.is_empty() {
        return cannot("Složka je prázdná.");
    }
    fsys::sort(&mut list, fsys::SortKey::Name, true, true);
    let mut pieces: Vec<Piece> = list.iter().take(ROWS).map(|e| Piece::File(line(e, dir))).collect();
    if list.len() > ROWS {
        pieces.push(Piece::Text(Para::new(Look::Note, others(list.len() - ROWS))));
    }
    Made { content: Content::Flow(Doc { pieces, ..Default::default() }), note }
}

fn line(e: &Entry, dir: &Path) -> Line {
    // Icons of the shell belong to the window's thread: a program has the one of its kind here.
    let icon = own_at(e, dir, false).unwrap_or_else(|| if e.is_dir { Own::Folder(None) } else { Own::File(category(&e.ext().to_ascii_lowercase(), &e.name)) });
    let size = if e.is_dir { String::new() } else { fsys::format_size(e.size) };
    Line { icon, name: e.shown(true).to_string(), size, level: 0 }
}

/// „1 složka“, „3 složky“, „1 234 složek“.
fn count(n: usize, forms: [&str; 3]) -> String {
    format!("{} {}", thousands(n), forms[match n { 1 => 0, 2..=4 => 1, _ => 2 }])
}

const FILES: [&str; 3] = ["soubor", "soubory", "souborů"];

/// „3 složky, 9 souborů“, without what there is none of.
fn counts(folders: usize, files: usize) -> String {
    let parts = [(folders, ["složka", "složky", "složek"]), (files, FILES)];
    parts.into_iter().filter(|p| p.0 > 0).map(|p| count(p.0, p.1)).collect::<Vec<_>>().join(", ")
}

fn others(n: usize) -> String {
    let more = ["ještě", "další", "dalších"][match n { 1 => 0, 2..=4 => 1, _ => 2 }];
    format!("a {more} {}", count(n, ["položka", "položky", "položek"]))
}

// ---- archives, fm's side --------------------------------------------------------------------------

/// Rows of an archive: a folder is unfolded only while all of them fit.
const TREE: usize = 300;
/// Levels in Quick Look and in the pane. Further in the names have no room.
const DEEP: [u8; 2] = [12, 5];
/// Reading stops here, and what was read is shown.
const TIME: Duration = Duration::from_secs(8);
const ENTRIES: usize = 100_000;
const BYTES: usize = 32 << 20;
const MEMORY: usize = 1 << 30;

const PARTLY: &str = "Zobrazen jen začátek archivu, zbytek se nečetl.";
const LOCKED: &str = "Soubory jsou chráněné heslem.";
pub const NAMES: &str = "Názvy v archivu jsou chráněné heslem.";
const UNPACKED: &str = "Velikost se zjistí až po rozbalení.";

/// Windows' archive library reads files of strangers, so it does in a process of its own, which
/// may write nowhere and gets the one file open.
pub fn archive(j: &Job) -> Made {
    let start = Instant::now();
    // (With the last name, which may go past it.)
    let Ok(mut child) = Child::start("--list-archive", Some(MEMORY), (BYTES + (1 << 20)) as u32) else { return cannot(FAILED) };
    // The size and date of now: those of the list may be from the index.
    let lent = std::fs::symlink_metadata(&j.path).map_err(Refused::from).and_then(|m| child.lend(&j.path, m.file_size(), m.last_write_time()));
    let lent = match lent {
        Ok(l) => l,
        Err(Refused::Online) => return Content::Cloud.into(),
        Err(Refused::Unread(e)) => return unread(&e),
        Err(Refused::Changed) => return cannot(WRITTEN),
        Err(Refused::Ended) => return refused(Why::Broken),
    };
    // Only of these is a file without any names in it whole. Else a damaged one would look like an
    // archive of one file.
    let single = ["gz", "bz2", "xz", "zst"].contains(&j.entry.ext().to_ascii_lowercase().as_str());
    let left = TIME.saturating_sub(start.elapsed());
    let r = child.ask(&format!("{} {} {}", lent.handle(), single as u8, left.as_millis()), left + Duration::from_secs(1), || j.wanted());
    match r {
        Ok((0, b)) => shown(&b, &j.entry.name, j.in_pane()),
        Ok((why, _)) => refused(if why == Why::Names as u8 { Why::Names } else if why == Why::Unable as u8 { Why::Unable } else { Why::Broken }),
        Err(()) if start.elapsed() >= TIME => Content::Stuck.into(),
        // It crashed, or wanted more memory than any archive needs.
        Err(()) => refused(Why::Broken),
    }
}

/// Why there is no list; the number is the kind of the child's answer.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Why {
    Names = 1,
    Broken,
    Unable,
}

fn refused(why: Why) -> Made {
    cannot(match why {
        Why::Names => NAMES,
        Why::Broken => "Archiv nelze přečíst. Může být poškozený.",
        Why::Unable => "Obsah tohoto archivu nelze zobrazit.",
    })
}

/// The child's answer as a list of rows.
fn shown(answer: &[u8], name: &str, pane: bool) -> Made {
    let note = |s: &str| Piece::Text(Para::new(Look::Note, s));
    let flags = answer.first().copied().unwrap_or(PART);
    if flags & SINGLE != 0 {
        let stem = name.rsplit_once('.').map_or(name, |n| n.0);
        let line = Line { icon: file_icon(stem), name: stem.into(), size: String::new(), level: 0 };
        return Made { content: Content::Flow(Doc { pieces: vec![Piece::File(line), note(UNPACKED)], ..Default::default() }), note: counts(0, 1) };
    }
    let (nodes, all) = tree(answer.get(1..).unwrap_or_default());
    let part = flags & PART != 0 || !all;
    if nodes[0].kids.is_empty() {
        // Nothing in all that time.
        return if part { Content::Stuck.into() } else { cannot("Archiv je prázdný.") };
    }
    let mut pieces: Vec<Piece> = [(flags & SECRET != 0, LOCKED), (part, PARTLY)].iter().filter(|n| n.0).map(|n| note(n.1)).collect();
    pieces.extend(rows(&nodes, DEEP[pane as usize]).into_iter().map(Piece::File));
    if nodes[0].kids.len() > TREE {
        pieces.push(note(&others(nodes[0].kids.len() - TREE)));
    }
    let folders = nodes.iter().filter(|n| n.dir).count() - 1;
    let mut said = counts(folders, nodes[0].files);
    if part {
        said.insert_str(0, "aspoň ");
    } else if let Some(n) = nodes[0].size.filter(|_| nodes[0].files > 0) {
        said.push_str(&format!(", po rozbalení {}", fsys::format_size(n)));
    }
    Made { content: Content::Flow(Doc { pieces, ..Default::default() }), note: said }
}

/// A file or a folder in an archive. The first one is the archive itself; a folder comes before
/// what is in it.
#[derive(Default)]
struct Node<'a> {
    name: &'a str,
    dir: bool,
    /// Of a folder all in it; None: not known.
    size: Option<u64>,
    files: usize,
    parent: usize,
    kids: Vec<usize>,
}

/// The names put together, and whether that was all of them. A folder may be there only as a part
/// of names, after what is in it or twice: it is one. Names that would lead out of the archive are
/// names like any other.
fn tree(mut answer: &[u8]) -> (Vec<Node<'_>>, bool) {
    let mut nodes = vec![Node { dir: true, size: Some(0), ..Default::default() }];
    let mut known: HashMap<(usize, &str, bool), usize> = HashMap::new();
    while let Some((item, rest)) = item(answer) {
        answer = rest;
        let mut at = 0;
        let mut parts = item.name.split('/').filter(|p| !p.is_empty() && *p != ".").peekable();
        while let Some(name) = parts.next() {
            let dir = item.dir || parts.peek().is_some();
            let new = nodes.len();
            at = *known.entry((at, name, dir)).or_insert_with(|| {
                nodes[at].kids.push(new);
                nodes.push(Node { name, dir, parent: at, files: !dir as usize, size: dir.then_some(0), ..Default::default() });
                new
            });
            // The same file again takes the place of the one before, as when it is unpacked.
            if !dir {
                nodes[at].size = item.size;
            }
        }
        // Thousands of folders in each name: no archive, a trap.
        if nodes.len() > 4 * ENTRIES {
            break;
        }
    }
    for i in (1..nodes.len()).rev() {
        let (up, size, files) = (nodes[i].parent, nodes[i].size, nodes[i].files);
        nodes[up].size = nodes[up].size.zip(size).map(|(a, b)| a.saturating_add(b));
        nodes[up].files += files;
    }
    (nodes, answer.is_empty())
}

fn rows(nodes: &[Node], deep: u8) -> Vec<Line> {
    let sorted = |of: usize| {
        let mut k = nodes[of].kids.clone();
        let order = |a: &usize, b: &usize| nodes[*b].dir.cmp(&nodes[*a].dir).then_with(|| fsys::name_cmp(nodes[*a].name, nodes[*b].name));
        // Of tens of thousands only the first are worth the comparing.
        if k.len() > TREE {
            k.select_nth_unstable_by(TREE, order);
            k.truncate(TREE);
        }
        k.sort_by(order);
        k
    };
    // Level by level, so that a big folder does not take the room of its neighbours.
    let mut open = HashMap::from([(0, sorted(0))]);
    let mut room = TREE.saturating_sub(nodes[0].kids.len());
    let mut next: VecDeque<(usize, u8)> = open[&0].iter().map(|&k| (k, 1)).collect();
    while let Some((i, level)) = next.pop_front() {
        let n = nodes[i].kids.len();
        if n > 0 && n <= room && level < deep {
            room -= n;
            let kids = sorted(i);
            next.extend(kids.iter().map(|&k| (k, level + 1)));
            open.insert(i, kids);
        }
    }
    let mut out = Vec::new();
    lines(nodes, &open, 0, 0, &mut out);
    out
}

fn lines(nodes: &[Node], open: &HashMap<usize, Vec<usize>>, of: usize, level: u8, out: &mut Vec<Line>) {
    for &k in &open[&of] {
        let n = &nodes[k];
        let bytes = n.size.map(fsys::format_size);
        let size = match bytes {
            _ if open.contains_key(&k) => String::new(),
            bytes if !n.dir => bytes.unwrap_or_default(),
            Some(b) if n.files > 0 => format!("{}, {b}", count(n.files, FILES)),
            _ => count(n.files, FILES),
        };
        let icon = if n.dir { Own::Folder(None) } else { file_icon(n.name) };
        out.push(Line { icon, name: n.name.into(), size, level });
        if open.contains_key(&k) {
            lines(nodes, open, k, level + 1, out);
        }
    }
}

fn file_icon(name: &str) -> Own {
    let ext = Path::new(name).extension().map(|x| x.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    Own::File(category(&ext, name))
}

// ---- the answer -----------------------------------------------------------------------------------

/// Its first byte: not all of it was read, some files need a password, one file without a name.
const PART: u8 = 1;
const SECRET: u8 = 2;
const SINGLE: u8 = 4;

struct Item<'a> {
    name: &'a str,
    size: Option<u64>,
    dir: bool,
}

/// `u8` a folder, `u64` the size and one, 0 when it is not known, `u32` length of the name, the name.
fn put(out: &mut Vec<u8>, i: Item) {
    out.push(i.dir as u8);
    out.extend(i.size.map_or(0, |n| n.saturating_add(1)).to_le_bytes());
    out.extend((i.name.len() as u32).to_le_bytes());
    out.extend(i.name.as_bytes());
}

fn item(b: &[u8]) -> Option<(Item<'_>, &[u8])> {
    let (head, rest) = b.split_at_checked(13)?;
    let size = u64::from_le_bytes(head[1..9].try_into().ok()?).checked_sub(1);
    let (name, rest) = rest.split_at_checked(u32::from_le_bytes(head[9..].try_into().ok()?) as usize)?;
    Some((Item { name: std::str::from_utf8(name).ok()?, size, dir: head[0] == 1 }, rest))
}

// ---- the child: Windows' libarchive ---------------------------------------------------------------

/// `fm --list-archive`. A request is the lent handle, whether a single packed file will do, and the
/// milliseconds there are.
pub fn serve() -> i32 {
    if lower().is_err() {
        return 1;
    }
    let (file, lib) = (Borrowed::default(), Lib::load());
    crate::helper::serve(move |line| {
        // For tests/archive.rs.
        #[cfg(debug_assertions)]
        if line == "id" {
            return Some((0, std::process::id().to_string().into_bytes()));
        }
        crate::pool::maybe_fake_stuck(Path::new("--list-archive"));
        let mut n = line.split(' ').map_while(|w| w.parse::<u64>().ok());
        let (handle, single, ms) = (n.next()?, n.next()? == 1, n.next()?);
        let until = Instant::now() + Duration::from_millis(ms);
        let r = match (&lib, file.lend(handle as usize)) {
            (None, _) => Err(Why::Unable),
            (_, Err(_)) => Err(Why::Broken),
            // The file is given back before the answer.
            (Some(lib), Ok(_in_use)) => lib.list(&file, single, until),
        };
        Some(r.map_or_else(|why| (why as u8, Vec::new()), |b| (0, b)))
    })
}

/// Gives up the right to write anywhere the user can: the integrity of a page in a browser.
pub fn lower() -> windows::core::Result<()> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_DEFAULT | TOKEN_QUERY, &mut token)?;
        let token = OwnedHandle::from_raw_handle(token.0);
        let mut sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
        let psid = PSID(sid.as_mut_ptr().cast());
        CreateWellKnownSid(WinLowLabelSid, None, Some(psid), &mut SECURITY_MAX_SID_SIZE.clone())?;
        let label = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: psid, Attributes: SE_GROUP_INTEGRITY as u32 } };
        SetTokenInformation(HANDLE(token.as_raw_handle()), TokenIntegrityLevel, (&raw const label).cast(), size_of_val(&label) as u32)
    }
}

type Ptr = *mut c_void;

/// Each by its name and never `_all`: those include formats that read other files (mtree) and
/// filters that start programs (lrzip, lzop, grzip).
const SUPPORT: [&CStr; 14] = [
    c"archive_read_support_format_zip",
    c"archive_read_support_format_7zip",
    c"archive_read_support_format_rar",
    c"archive_read_support_format_rar5",
    c"archive_read_support_format_tar",
    c"archive_read_support_format_gnutar",
    c"archive_read_support_format_cab",
    c"archive_read_support_format_cpio",
    c"archive_read_support_filter_gzip",
    c"archive_read_support_filter_bzip2",
    c"archive_read_support_filter_xz",
    c"archive_read_support_filter_lzma",
    c"archive_read_support_filter_zstd",
    c"archive_read_support_filter_compress",
];

macro_rules! library {
    ($($f:ident($($a:ty),*) $(-> $r:ty)?;)*) => {
        /// archiveint.dll, which tar.exe and Explorer are built on.
        struct Lib {
            support: Vec<unsafe extern "C" fn(Ptr) -> i32>,
            $($f: unsafe extern "C" fn($($a),*) $(-> $r)?,)*
        }
        impl Lib {
            /// None: this Windows has another one.
            #[allow(clippy::missing_transmute_annotations)]
            fn load() -> Option<Lib> {
                unsafe {
                    let h = LoadLibraryExW(w!("archiveint.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
                    let get = |n: &CStr| GetProcAddress(h, PCSTR(n.as_ptr().cast()));
                    let support = SUPPORT.iter().map(|n| Some(std::mem::transmute(get(n)?))).collect::<Option<_>>()?;
                    Some(Lib { support, $($f: std::mem::transmute(GetProcAddress(h, PCSTR(concat!(stringify!($f), "\0").as_ptr()))?),)* })
                }
            }
        }
    };
}

library! {
    archive_read_new() -> Ptr;
    archive_read_free(Ptr) -> i32;
    archive_read_support_format_raw(Ptr) -> i32;
    archive_read_set_options(Ptr, *const i8) -> i32;
    archive_read_set_read_callback(Ptr, unsafe extern "C" fn(Ptr, *mut Source, *mut *const u8) -> isize) -> i32;
    archive_read_set_skip_callback(Ptr, unsafe extern "C" fn(Ptr, *mut Source, i64) -> i64) -> i32;
    archive_read_set_seek_callback(Ptr, unsafe extern "C" fn(Ptr, *mut Source, i64, i32) -> i64) -> i32;
    archive_read_set_callback_data(Ptr, *mut Source) -> i32;
    archive_read_open1(Ptr) -> i32;
    archive_read_next_header(Ptr, *mut Ptr) -> i32;
    archive_read_has_encrypted_entries(Ptr) -> i32;
    archive_filter_code(Ptr, i32) -> i32;
    archive_error_string(Ptr) -> *const i8;
    archive_entry_pathname_w(Ptr) -> *const u16;
    archive_entry_size(Ptr) -> i64;
    archive_entry_size_is_set(Ptr) -> i32;
    archive_entry_filetype(Ptr) -> u16;
    archive_entry_is_data_encrypted(Ptr) -> i32;
}

/// Its answers: these and all above mean an entry was read.
const OK: i32 = 0;
const END: i32 = 1;
const WARN: i32 = -20;
const FATAL: i32 = -30;

/// What libarchive reads from.
struct Source {
    file: Borrowed,
    at: u64,
    buf: Vec<u8>,
    until: Instant,
}

unsafe extern "C" fn on_read(_: Ptr, s: *mut Source, out: *mut *const u8) -> isize {
    let s = unsafe { &mut *s };
    // Out of time: also in the middle of unpacking, which asks for more all the time.
    if Instant::now() >= s.until {
        return -1;
    }
    let Ok(n) = s.file.read_at(s.at, &mut s.buf) else { return -1 };
    s.at += n as u64;
    unsafe { *out = s.buf.as_ptr() };
    n as isize
}

unsafe extern "C" fn on_skip(_: Ptr, s: *mut Source, by: i64) -> i64 {
    let s = unsafe { &mut *s };
    let to = s.file.size().min(s.at.saturating_add_signed(by));
    let by = to - s.at;
    s.at = to;
    by as i64
}

unsafe extern "C" fn on_seek(_: Ptr, s: *mut Source, by: i64, from: i32) -> i64 {
    let s = unsafe { &mut *s };
    let base = match from {
        0 => 0,
        1 => s.at,
        _ => s.file.size(),
    };
    match base.checked_add_signed(by) {
        Some(to) if to <= s.file.size() => {
            s.at = to;
            to as i64
        }
        _ => FATAL as i64,
    }
}

impl Lib {
    fn list(&self, file: &Borrowed, single: bool, until: Instant) -> Result<Vec<u8>, Why> {
        let mut source = Source { file: file.clone(), at: 0, buf: vec![0; 64 << 10], until };
        let open = |s: *mut Source, raw: bool| unsafe {
            let a = Reader(self, (self.archive_read_new)());
            for f in &self.support[if raw { 8 } else { 0 }..] {
                f(a.1);
            }
            if raw {
                (self.archive_read_support_format_raw)(a.1);
            } else if let Ok(o) = CString::new(format!("hdrcharset=CP{}", GetOEMCP())) {
                // Names in ZIPs of old programs are in the page of the command line.
                (self.archive_read_set_options)(a.1, o.as_ptr());
            }
            (*s).at = 0;
            (self.archive_read_set_read_callback)(a.1, on_read);
            (self.archive_read_set_skip_callback)(a.1, on_skip);
            (self.archive_read_set_seek_callback)(a.1, on_seek);
            (self.archive_read_set_callback_data)(a.1, s);
            ((self.archive_read_open1)(a.1), a)
        };
        let s = &raw mut source;
        let mut e = std::ptr::null_mut();
        let (opened, a) = open(s, false);
        if opened < WARN {
            if single {
                let (opened, a) = open(s, true);
                // Filter 0 is none: it was not packed at all.
                if opened >= WARN && unsafe { (self.archive_filter_code)(a.1, 0) != 0 && (self.archive_read_next_header)(a.1, &mut e) >= WARN } {
                    return Ok(vec![SINGLE]);
                }
            }
            // Out of time the first read fails, whatever is in the file.
            return if Instant::now() >= until { Ok(vec![PART]) } else { Err(a.why(false)) };
        }
        let mut out = vec![0];
        for n in 0.. {
            if n == ENTRIES || out.len() > BYTES || Instant::now() >= until {
                out[0] |= PART;
                break;
            }
            match unsafe { (self.archive_read_next_header)(a.1, &mut e) } {
                END => break,
                OK | WARN => unsafe {
                    let size = ((self.archive_entry_size_is_set)(e) != 0).then(|| (self.archive_entry_size)(e).max(0) as u64);
                    let name = readable(PCWSTR((self.archive_entry_pathname_w)(e)));
                    put(&mut out, Item { dir: (self.archive_entry_filetype)(e) & 0xF000 == 0x4000 || name.ends_with('/'), size, name: &name });
                    if (self.archive_entry_is_data_encrypted)(e) != 0 {
                        out[0] |= SECRET;
                    }
                },
                r if r <= FATAL => {
                    // The end is missing; what came before it counts.
                    if out.len() == 1 && Instant::now() < until {
                        return Err(a.why(true));
                    }
                    out[0] |= PART;
                    break;
                }
                // One damaged entry, the next may be whole.
                _ => out[0] |= PART,
            }
        }
        if out == [PART] && Instant::now() < until {
            return Err(Why::Broken);
        }
        Ok(out)
    }
}

struct Reader<'a>(&'a Lib, Ptr);

impl Reader<'_> {
    /// `known`: the format is. Asked about passwords without one, the library ends the process.
    fn why(&self, known: bool) -> Why {
        unsafe {
            let said = (self.0.archive_error_string)(self.1);
            if known && (self.0.archive_read_has_encrypted_entries)(self.1) > 0 {
                Why::Names
            } else if !said.is_null() && CStr::from_ptr(said).to_string_lossy().contains("nsupported") {
                Why::Unable
            } else {
                Why::Broken
            }
        }
    }
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        unsafe { (self.0.archive_read_free)(self.1) };
    }
}

/// A name as text: no longer than a path can be, and nothing in it that moves the cursor or turns
/// the reading around („a<RLO>fdp.exe“ would look like „aexe.pdf“).
fn readable(name: PCWSTR) -> String {
    if name.is_null() {
        return "\u{FFFD}".into();
    }
    let w = unsafe { name.as_wide() };
    let w = &w[..w.len().min(32767)];
    utf8_in(CP_OEMCP, w).unwrap_or_else(|| String::from_utf16_lossy(w)).replace(|c: char| c.is_control() || turns(c), "\u{FFFD}")
}

/// Not seen itself, it orders the letters around it from right to left or back.
pub fn turns(c: char) -> bool {
    matches!(c, '\u{61C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// macOS and Linux write UTF-8 into a ZIP and do not say so: read by the old page, each letter with
/// an accent is two signs. Back in that page the bytes tell. A few letters with an accent may be
/// valid UTF-8 by chance („ěž“ of the Czech page is one letter of Arabic): they stay, for UTF-8 gives
/// signs that are no letters, or in other scripts long rows of them. (A row of Greek or Cyrillic
/// letters is a word of such a page.)
fn utf8_in(page: u32, w: &[u16]) -> Option<String> {
    let name = String::from_utf16_lossy(w);
    let mut words = name.split(|c: char| c.is_ascii());
    if words.all(|w| (w.chars().count() < 4 || w.chars().all(|c| c >= '\u{370}')) && w.chars().all(char::is_alphabetic)) {
        return None;
    }
    unsafe {
        let mut lossy = BOOL(0);
        let mut b = vec![0; w.len() * 2];
        let n = WideCharToMultiByte(page, WC_NO_BEST_FIT_CHARS, w, Some(&mut b), PCSTR::null(), Some(&mut lossy));
        b.truncate(n.max(0) as usize);
        String::from_utf8(b).ok().filter(|s| !lossy.as_bool() && !s.is_empty())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn dir(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("fm-listing-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        Dir(d)
    }

    /// The rows as „name|size“, the last line, and the note; or the reason.
    fn rows(m: Made) -> (Vec<String>, String, String) {
        match m.content {
            Content::Flow(d) => {
                let (mut v, mut last) = (Vec::new(), String::new());
                for p in d.pieces {
                    match p {
                        Piece::File(l) => v.push(format!("{}{}|{}", "  ".repeat(l.level as usize), l.name, l.size)),
                        Piece::Text(p) => last = p.text,
                        p => panic!("{p:?}"),
                    }
                }
                (v, last, m.note)
            }
            Content::Cannot(why) => (Vec::new(), why, m.note),
            _ => (Vec::new(), String::new(), m.note),
        }
    }

    #[test]
    fn counts_have_their_forms() {
        let cases = [(1, 0, "1 složka"), (2, 1, "2 složky, 1 soubor"), (0, 4, "4 soubory"), (5, 22, "5 složek, 22 souborů"), (0, 1234, "1\u{a0}234 souborů")];
        for (d, f, want) in cases {
            assert_eq!(counts(d, f), want);
        }
        assert_eq!([1, 3, 5, 1234].map(others), ["a ještě 1 položka", "a další 3 položky", "a dalších 5 položek", "a dalších 1\u{a0}234 položek"]);
    }

    #[test]
    fn a_folder_lists_its_items_in_the_order_of_a_list() {
        let d = dir("order");
        for n in ["b", "Á"] {
            fs::create_dir(d.0.join(n)).unwrap();
        }
        for (n, len) in [("10.txt", 3), ("9.txt", 2000), ("a.LNK", 0)] {
            fs::write(d.0.join(n), vec![b'x'; len]).unwrap();
        }
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new().write(true).create_new(true).attributes(2).open(d.0.join("skrytý.txt")).unwrap();
        let (v, last, note) = rows(inside(&d.0, false, false));
        assert_eq!((v, last.as_str(), note.as_str()), (["Á|", "b|", &format!("9.txt|{}", fsys::format_size(2000)), "10.txt|3 bajty", "a|0 bajtů"].map(String::from).to_vec(), "", "2 složky, 3 soubory"));
        assert_eq!(rows(inside(&d.0, true, false)).2, "2 složky, 4 soubory");
        // The pane has the counts only.
        let m = inside(&d.0, false, true);
        assert!(matches!(m.content, Content::Icon));
        assert_eq!(m.note, "2 složky, 3 soubory");
    }

    #[test]
    fn five_hundred_rows_and_a_count_of_the_rest() {
        let d = dir("many");
        for n in 0..501 {
            fs::write(d.0.join(format!("{n}")), "").unwrap();
        }
        let (v, last, note) = rows(inside(&d.0, false, false));
        assert_eq!((v.len(), v[499].as_str(), last.as_str(), note.as_str()), (500, "499|0 bajtů", "a ještě 1 položka", "501 souborů"));
    }

    #[test]
    fn a_folder_without_rows_says_why() {
        let d = dir("why");
        assert_eq!(rows(inside(&d.0, false, false)).1, "Složka je prázdná.");
        assert_eq!(rows(inside(&d.0, false, true)).2, "0 položek");
        let gone = d.0.join("není");
        assert_eq!(rows(inside(&gone, false, false)).1, "Složka neexistuje nebo byla přesunuta.");
        assert_eq!(rows(inside(&gone, false, true)), Default::default());
        let locked = d.0.join("zamčená");
        fs::create_dir(&locked).unwrap();
        let icacls = |args: &[&str]| assert!(crate::helper::quiet("icacls").arg(&locked).args(args).output().unwrap().status.success());
        icacls(&["/deny", "*S-1-1-0:(RD)"]);
        let said = rows(inside(&locked, false, false)).1;
        icacls(&["/remove:d", "*S-1-1-0"]);
        assert_eq!(said, "K této složce nemáte přístup.");
    }

    /// A junction is one folder more, whatever it leads to: also to the folder it is in.
    #[test]
    fn a_junction_is_listed_and_not_entered() {
        let d = dir("junction");
        assert!(crate::helper::quiet("cmd").args(["/c", "mklink", "/J"]).arg(d.0.join("sem")).arg(&d.0).output().unwrap().status.success());
        let (v, _, note) = rows(inside(&d.0, false, false));
        assert_eq!((v, note.as_str()), (vec!["sem|".to_string()], "1 složka"));
        fs::remove_dir(d.0.join("sem")).unwrap();
    }

    // ---- archives

    fn crc(b: &[u8]) -> u32 {
        !b.iter().fold(!0u32, |c, &x| (0..8).fold(c ^ x as u32, |c, _| (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg())))
    }

    /// A ZIP of stored files, each its name with a line end. `flags`: 1 a password, 0x800 UTF-8.
    pub fn zip(names: &[(&[u8], u16)]) -> Vec<u8> {
        let (mut out, mut index) = (Vec::new(), Vec::new());
        for (name, flags) in names {
            let data = if name.ends_with(b"/") { Vec::new() } else { [name, &b"\n"[..]].concat() };
            let mut head = Vec::new();
            for v in [20, *flags, 0, 0, 0x5A21] {
                head.extend(v.to_le_bytes());
            }
            for v in [crc(&data), data.len() as u32, data.len() as u32] {
                head.extend(v.to_le_bytes());
            }
            head.extend((name.len() as u32).to_le_bytes());
            index.extend(b"PK\x01\x02\x14\0");
            index.extend(&head);
            index.extend([0; 10]);
            index.extend((out.len() as u32).to_le_bytes());
            index.extend(*name);
            out.extend(b"PK\x03\x04");
            out.extend(&head);
            out.extend(*name);
            out.extend(&data);
        }
        let n = (names.len().min(0xFFFF) as u16).to_le_bytes();
        let (at, len) = ((out.len() as u32).to_le_bytes(), (index.len() as u32).to_le_bytes());
        out.extend(index);
        out.extend([&b"PK\x05\x06\0\0\0\0"[..], &n, &n, &len, &at, b"\0\0"].concat());
        out
    }

    /// Read here as the child does it.
    fn read(file: &Path, single: bool, until: Instant) -> Result<Vec<u8>, Why> {
        let (f, b) = (fs::File::open(file).unwrap(), Borrowed::default());
        let _in_use = b.lend(f.as_raw_handle() as usize).unwrap();
        Lib::load().unwrap().list(&b, single, until)
    }

    fn later() -> Instant {
        Instant::now() + Duration::from_secs(3600)
    }

    fn list(d: &Dir, name: &str, b: &[u8]) -> Result<Vec<u8>, Why> {
        let p = d.0.join(name);
        fs::write(&p, b).unwrap();
        read(&p, false, later())
    }

    #[test]
    fn names_are_read_by_their_page_and_shown_as_they_are() {
        let d = dir("names");
        let names: [(&[u8], u16); 12] = [
            // é in every page of the command line in Europe, then UTF-8 that says so and does not.
            (b"\x82.txt", 0),
            ("Příloha č. 1 😀.txt".as_bytes(), 0x800),
            ("Žluťoučký kůň.txt".as_bytes(), 0),
            (b"..\\x", 0),
            (b"C:\\x", 0),
            (b"../../y", 0),
            (b"/abs//z", 0),
            (b"a\x01b\x1B\n", 0),
            (b"plain.txt", 0),
            // Two letters with a hook that are a letter of Arabic in UTF-8.
            ("Soutěž.txt".as_bytes(), 0x800),
            // What turns the reading around makes a picture of a program.
            ("a\u{202E}fdp.exe".as_bytes(), 0x800),
            ("b\u{2067}\u{61C}c".as_bytes(), 0x800),
        ];
        let b = list(&d, "a.zip", &zip(&names)).unwrap();
        let (v, _, note) = rows(shown(&b, "a.zip", false));
        let mut v: Vec<&str> = v.iter().map(|l| l.split_once('|').unwrap().0).collect();
        v.sort();
        let mut want = vec!["é.txt", "Příloha č. 1 😀.txt", "Žluťoučký kůň.txt", "C:", "  x", "..", "  x", "  ..", "    y", "abs", "  z", "a\u{FFFD}b\u{FFFD}\u{FFFD}", "plain.txt", "Soutěž.txt", "a\u{FFFD}fdp.exe", "b\u{FFFD}\u{FFFD}c"];
        want.sort();
        assert_eq!(v, want);
        assert!(note.starts_with("4 složky, 12 souborů, po rozbalení "), "{note}");
    }

    /// By the page a Czech Windows has; [`readable`] asks this one for its own.
    #[test]
    fn letters_of_the_old_page_are_not_taken_for_utf_8() {
        let read = |name: &str| utf8_in(852, &name.encode_utf16().collect::<Vec<_>>());
        for kept in ["Soutěž", "děčko", "Ďábelská věž, běž", "oběť", "šíč", "plain", "příliš žluťoučký kůň"] {
            assert_eq!(read(kept), None, "{kept}");
        }
        // What the page makes of UTF-8: signs of a frame, or whole words of nothing but letters with marks.
        let page = |s: &str| {
            let b: Vec<u8> = s.bytes().collect();
            let mut w = vec![0; b.len()];
            let n = unsafe { MultiByteToWideChar(852, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), &b, Some(&mut w)) };
            String::from_utf16_lossy(&w[..n as usize])
        };
        for name in ["Žluťoučký kůň", "é", "Soutěž", "Souteˇz\u{30C}", "Привет", "你好", "Ελλάδα"] {
            assert_eq!(read(&page(name)).as_deref(), Some(name), "{}", page(name));
        }
    }

    /// Where the page is Cyrillic each word is a long row of letters, some of them valid UTF-8 by
    /// chance. What UTF-8 of any other script but Chinese looks like there has signs of a frame.
    #[test]
    fn words_of_a_cyrillic_page_are_not_taken_for_utf_8() {
        let read = |name: &str| utf8_in(866, &name.encode_utf16().collect::<Vec<_>>());
        for kept in ["фонтан.jpg", "самсон", "сапсан", "шалфей", "Привет, мир"] {
            assert_eq!(read(kept), None, "{kept}");
        }
        for name in ["Привет", "Žluťoučký kůň", "é"] {
            let b: Vec<u8> = name.bytes().collect();
            let mut w = vec![0; b.len()];
            let n = unsafe { MultiByteToWideChar(866, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), &b, Some(&mut w)) };
            assert_eq!(read(&String::from_utf16_lossy(&w[..n as usize])).as_deref(), Some(name));
        }
        // The American page has some Greek letters among the Latin ones: „πüéπüäπüå“.
        assert_eq!(utf8_in(437, &"πüéπüäπüå".encode_utf16().collect::<Vec<_>>()).as_deref(), Some("あいう"));
    }

    #[test]
    fn a_folder_is_one_however_often_it_is_named() {
        let d = dir("folders");
        let b = list(&d, "a.zip", &zip(&[(b"a/b/c.txt", 0), (b"a/", 0), (b"a/b/", 0), (b"a/d.txt", 0), (b"a/", 0), (b"e/", 0), (b"a/d.txt", 0)])).unwrap();
        let (v, last, note) = rows(shown(&b, "a.zip", false));
        assert_eq!((v, last.as_str()), (["a|", "  b|", "    c.txt|10 bajtů", "  d.txt|8 bajtů", "e|0 souborů"].map(String::from).to_vec(), ""));
        assert_eq!(note, "3 složky, 2 soubory, po rozbalení 18 bajtů");
    }

    #[test]
    fn a_big_folder_stays_closed() {
        let mut names: Vec<String> = (0..299).map(|n| format!("velká/{n}")).collect();
        names.extend((0..297).map(|n| format!("malá/{n}")));
        let mut b = vec![0];
        names.iter().for_each(|n| put(&mut b, Item { name: n, size: Some(1000), dir: false }));
        // Two folders are two rows: the 297 of one fit under them, the 299 of the other do not.
        let (v, last, note) = rows(shown(&b, "", false));
        assert_eq!((v.len(), v[1].as_str(), v[298].clone(), last), (299, "  0|1000 bajtů", format!("velká|299 souborů, {}", fsys::format_size(299_000)), String::new()));
        assert!(note.starts_with("2 složky, 596 souborů"));
        // Too many side by side are cut off, each only so deep.
        let mut b = vec![0];
        (0..60_000).for_each(|n| put(&mut b, Item { name: &format!("{n}"), size: None, dir: false }));
        let (v, last, note) = rows(shown(&b, "", false));
        assert_eq!((v.len(), v[299].as_str(), last.as_str(), note.as_str()), (300, "299|", "a dalších 59\u{a0}700 položek", "60\u{a0}000 souborů"));
        let mut b = vec![0];
        put(&mut b, Item { name: &"a/".repeat(100), size: None, dir: true });
        assert_eq!([false, true].map(|pane| rows(shown(&b, "", pane)).0.len()), [12, 5]);
    }

    /// A trap in place of an archive costs neither the memory nor the time of fm.
    #[test]
    fn a_trap_of_folders_is_left() {
        let mut b = vec![0];
        let deep: String = (0..16_000).map(|_| "a/").collect();
        (0..60).for_each(|n| put(&mut b, Item { name: &format!("{n}/{deep}"), size: None, dir: true }));
        assert!(!tree(&b[1..]).1);
        // Neither does an answer that is none.
        for cut in [0, 1, 5, 14, 20] {
            shown(&b[..cut], "a", false);
        }
    }

    #[test]
    fn passwords_are_said() {
        let d = dir("passwords");
        let b = list(&d, "a.zip", &zip(&[(b"a", 1), (b"b", 0)])).unwrap();
        let Content::Flow(doc) = shown(&b, "", false).content else { panic!() };
        assert!(matches!(&doc.pieces[..], [Piece::Text(p), Piece::File(_), Piece::File(_)] if p.text == LOCKED && p.look == Look::Note));
        // 7-Zip with „Encrypt file names“: the index of the archive is itself packed, with AES.
        let index = [0x17, 6, 0, 1, 9, 16, 0, 7, 0xB, 1, 0, 1, 0x24, 6, 0xF1, 7, 1, 2, 0x13, 0, 0xC, 16, 0, 0];
        let mut start = Vec::new();
        start.extend(16u64.to_le_bytes());
        start.extend((index.len() as u64).to_le_bytes());
        start.extend(crc(&index).to_le_bytes());
        let b = [&b"7z\xBC\xAF\x27\x1C\0\x04"[..], &crc(&start).to_le_bytes(), &start, &[7; 16], &index].concat();
        assert_eq!(list(&d, "a.7z", &b), Err(Why::Names));
        // Two that 7-Zip 26.02 made of složka/č.txt and b.txt: with the names encrypted, and without.
        let hex = |s: &str| s.as_bytes().chunks(2).map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap()).collect::<Vec<u8>>();
        let names = hex(
            "377abcaf271c0004e6a623fa90000000000000003d00000000000000e2ae0c94433a4a2a8ef4a6e582ba2f0c949f03b811c299e1ef48514e552e81dbbf8ab928dbcb58f3392a51821af09498c5d6c16a\
            a18e17d0635a9007e0e3b1ac59e4f3d34b6e61d596e80ca3c5437b19e4e899833e5ca842fea7a526c9e63c567d72e787a9f1f0d2fe5a581b145781f8fc7727db4553a3d3f5aacf9e99e0dede6fcb750b\
            552885859a9dbbc2c07c2a902e26d2501706100109808000070b0100022406f1070112530f51cad3d505d18906ce98be4c8561304223030101055d0010000001000c7680960a015d2993140000",
        );
        assert_eq!(list(&d, "b.7z", &names), Err(Why::Names));
        let content = hex(
            "377abcaf271c000466c7039185000000000000002100000000000000799f5b8c270402680dd07e7b95b938d06d3ab1e70000813307ae0fcef2b20c07b0c3daf75f458a98484af7d4a053e9636d0f63c0\
            a8969e78e4cc65fce948a046ff3931e84f5904a5cdeca7f2c54c47af4234ef3861c0b64264c19d3abfd8798bba38fd84672d6349ff6dc9cb860bbaad1124f4717a1ab7cccc3beb4f0f1288dc4769c554\
            5c64fa060017061001097500070b01000123030101055d001000000c80960a015e733b0b0000",
        );
        let (v, _, note) = rows(shown(&list(&d, "c.7z", &content).unwrap(), "", false));
        assert_eq!((v.len(), note.as_str()), (3, "1 složka, 2 soubory, po rozbalení 7 bajtů"), "{v:?}");
    }

    /// tar.exe is built on the same library, so what it packs is what it reads.
    #[test]
    fn packed_tars_and_7z_are_read() {
        let d = dir("packed");
        fs::create_dir_all(d.0.join("in/složka")).unwrap();
        fs::write(d.0.join("in/složka/č.txt"), "abc").unwrap();
        fs::write(d.0.join("in/b"), "").unwrap();
        for (name, how) in [("a.tar", "--format=pax"), ("a.tar.gz", "-z"), ("a.tbz2", "-j"), ("a.tar.xz", "-J"), ("a.tar.zst", "--zstd"), ("a.7z", "--format=7zip")] {
            let p = d.0.join(name);
            let r = crate::helper::quiet(r"C:\Windows\System32\tar.exe").args([how, "-cf"]).arg(&p).arg("-C").arg(d.0.join("in")).arg(".").output().unwrap();
            assert!(r.status.success(), "{name}: {r:?}");
            // A packed tar is no single file.
            let b = read(&p, true, later()).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            let (v, _, note) = rows(shown(&b, name, true));
            assert_eq!((v, note.as_str()), (["složka|", "  č.txt|3 bajty", "b|0 bajtů"].map(String::from).to_vec(), "1 složka, 2 soubory, po rozbalení 3 bajty"), "{name}");
        }
    }

    #[test]
    fn a_single_packed_file_has_a_name_and_no_size() {
        let d = dir("single");
        let p = d.0.join("data.csv.gz");
        fs::write(&p, [&b"\x1F\x8B\x08\0\0\0\0\0\0\x03\x01\x03\0\xFC\xFFabc"[..], &crc(b"abc").to_le_bytes(), &[3, 0, 0, 0]].concat()).unwrap();
        let (v, last, note) = rows(shown(&read(&p, true, later()).unwrap(), "data.csv.gz", false));
        assert_eq!((&v[..], last.as_str(), note.as_str()), (&["data.csv|".to_string()][..], UNPACKED, "1 soubor"));
        // Where a tar should be in it, or without any packing, it is damaged.
        assert_eq!(read(&p, false, later()), Err(Why::Broken));
        fs::write(&p, "abc").unwrap();
        assert_eq!(read(&p, true, later()), Err(Why::Broken));
    }

    #[test]
    fn a_damaged_archive_shows_what_was_read() {
        let d = dir("damaged");
        let names: Vec<String> = (0..50).map(|n| format!("{n}.txt")).collect();
        let whole = zip(&names.iter().map(|n| (n.as_bytes(), 0)).collect::<Vec<_>>());
        let b = list(&d, "a.zip", &whole[..700]).unwrap();
        let Made { content: Content::Flow(doc), note } = shown(&b, "", false) else { panic!() };
        assert!(matches!(&doc.pieces[0], Piece::Text(p) if p.text == PARTLY));
        assert!(note.starts_with("aspoň ") && !note.contains("rozbalení"), "{note}");
        let noise: Vec<u8> = (0..50_000u32).map(|n| (n.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        for (name, b) in [("noise.zip", &noise[..]), ("mtree.tar", b"#mtree\nwin.ini type=file contents=C:/Windows/win.ini\n"), ("short.zip", b"PK"), ("cut.7z", b"7z\xBC\xAF\x27\x1C\0\x04abc")] {
            assert_eq!(list(&d, name, b), Err(Why::Broken), "{name}");
        }
        let b = list(&d, "empty.zip", &zip(&[])).unwrap();
        assert_eq!(rows(shown(&b, "", false)).1, "Archiv je prázdný.");
    }

    #[test]
    fn reading_stops_after_a_hundred_thousand_entries_or_when_time_is_up() {
        let d = dir("limits");
        // A tar: names of all are one another's neighbours, and it has no limit of its own.
        let mut head = [0u8; 512];
        head[..1].copy_from_slice(b"a");
        head[100..108].copy_from_slice(b"0000644\0");
        head[124..136].copy_from_slice(b"00000000000\0");
        head[136..148].copy_from_slice(b"00000000000\0");
        head[156..265].copy_from_slice(&[&b"0"[..], &[0; 100], b"ustar\000"].concat());
        head[148..156].fill(b' ');
        let sum: u32 = head.iter().map(|&b| b as u32).sum();
        head[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        let p = d.0.join("a.tar");
        fs::write(&p, head.repeat(ENTRIES)).unwrap();
        let b = read(&p, false, later()).unwrap();
        assert_eq!((b[0], b.len()), (PART, 1 + ENTRIES * 14));
        // No time at all: nothing to show and nothing wrong with the archive.
        assert_eq!([false, true].map(|single| read(&p, single, Instant::now())), [Ok(vec![PART]), Ok(vec![PART])]);
        assert!(matches!(shown(&[PART], "", false).content, Content::Stuck));
    }
}
