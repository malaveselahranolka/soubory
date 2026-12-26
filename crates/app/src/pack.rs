//! Packing to 7z and TAR by Windows' own library, the one its tar.exe and Explorer are built on.
//! (tar.exe itself ends with an access violation at a name outside the code page of the system,
//! "日本" or an emoji.) All or nothing: a file that cannot be read leaves no archive that looks whole.
use crate::fsys;
use crate::progress;
use crate::shell::{self, ops};
use std::ffi::{CStr, c_void};
use std::io::{Read, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use windows::Win32::{Foundation::HWND, System::LibraryLoader::*};
use windows::core::{PCSTR, w};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format {
    SevenZip,
    Tar,
}

impl Format {
    pub fn ext(self) -> &'static str {
        if self == Format::SevenZip { "7z" } else { "tar" }
    }
}

type Ptr = *mut c_void;
type OnWrite = unsafe extern "C" fn(Ptr, *mut Sink, *const u8, usize) -> isize;

macro_rules! library {
    ($($f:ident($($a:ty),*) $(-> $r:ty)?;)*) => {
        struct Lib { $($f: unsafe extern "C" fn($($a),*) $(-> $r)?,)* }
        impl Lib {
            #[allow(clippy::missing_transmute_annotations)]
            fn load() -> Option<Lib> {
                unsafe {
                    let h = LoadLibraryExW(w!("archiveint.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
                    Some(Lib { $($f: std::mem::transmute(GetProcAddress(h, PCSTR(concat!(stringify!($f), "\0").as_ptr()))?),)* })
                }
            }
        }
    };
}

library! {
    archive_write_new() -> Ptr;
    archive_write_free(Ptr) -> i32;
    archive_write_fail(Ptr) -> i32;
    archive_write_set_format_7zip(Ptr) -> i32;
    archive_write_set_format_pax_restricted(Ptr) -> i32;
    archive_write_set_options(Ptr, *const i8) -> i32;
    archive_write_set_bytes_in_last_block(Ptr, i32) -> i32;
    archive_write_open(Ptr, *mut Sink, Option<unsafe extern "C" fn()>, OnWrite, Option<unsafe extern "C" fn()>) -> i32;
    archive_write_header(Ptr, Ptr) -> i32;
    archive_write_data(Ptr, *const u8, usize) -> isize;
    archive_write_finish_entry(Ptr) -> i32;
    archive_write_close(Ptr) -> i32;
    archive_error_string(Ptr) -> *const i8;
    archive_errno(Ptr) -> i32;
    archive_entry_new() -> Ptr;
    archive_entry_free(Ptr);
    archive_entry_copy_pathname_w(Ptr, *const u16);
    archive_entry_set_size(Ptr, i64);
    archive_entry_set_filetype(Ptr, u32);
    archive_entry_set_perm(Ptr, u16);
    archive_entry_set_mtime(Ptr, i64, i32);
}

fn lib() -> Option<&'static Lib> {
    static LIB: OnceLock<Option<Lib>> = OnceLock::new();
    LIB.get_or_init(Lib::load).as_ref()
}

/// Whether this Windows can do it (11 with the updates of 2023, which has 7z in Explorer too).
pub fn can() -> bool {
    lib().is_some()
}

/// Where the archive's bytes go. `stopped`: asked here too, the last part of a 7z is written at once.
struct Sink {
    file: std::fs::File,
    err: Option<std::io::Error>,
}

unsafe extern "C" fn on_write(_: Ptr, s: *mut Sink, p: *const u8, n: usize) -> isize {
    let (s, b) = unsafe { (&mut *s, std::slice::from_raw_parts(p, n)) };
    if progress::stopped() {
        return -1;
    }
    match s.file.write_all(b) {
        Ok(()) => n as isize,
        Err(e) => {
            s.err = Some(e);
            -1
        }
    }
}

/// One item of the archive.
struct Item {
    path: PathBuf,
    /// Its path in the archive.
    name: String,
    dir: bool,
    size: u64,
    /// FILETIME.
    modified: u64,
}

/// What goes in.
#[derive(Default)]
struct Found {
    items: Vec<Item>,
    /// Links to other places: what they lead to is not a part of the folder.
    links: usize,
    /// Files whose contents are only in the cloud, and how much of it.
    far: (usize, u64),
}

impl Found {
    fn bytes(&self) -> u64 {
        self.items.iter().map(|i| i.size).sum()
    }

    /// How a 7z of it is made. LZMA2 at its higher levels takes many times longer for a few per cent;
    /// over photos, films and archives any level crawls (2 MB a second) and gains nothing.
    fn method(&self) -> &'static CStr {
        const SMALL: [&str; 29] = [
            "jpg", "jpeg", "heic", "heif", "avif", "png", "gif", "webp", "mp4", "m4v", "mov", "mkv", "avi", "webm", "wmv", "mp3", "m4a", "aac", "flac", "ogg", "wma", "zip", "7z", "rar", "gz", "xz",
            "zst", "cab", "pdf",
        ];
        let small = |i: &&Item| i.path.extension().is_some_and(|x| SMALL.iter().any(|s| x.eq_ignore_ascii_case(s)));
        if self.items.iter().filter(small).map(|i| i.size).sum::<u64>() > self.bytes() / 2 { c"compression=deflate" } else { c"compression=lzma2,compression-level=1" }
    }
}

fn failed(p: &Path, e: &std::io::Error) -> String {
    format!("„{}“ nelze přečíst: {}. Archiv nevznikl.", ops::name(p), crate::app::io_reason(e))
}

/// Everything below `paths`, by exact paths: as they are usually written, "x.txt." is the x.txt beside it.
/// None: stopped.
fn find(paths: &[PathBuf]) -> Result<Option<Found>, String> {
    let mut f = Found::default();
    let named = |p: &Path| match p.file_name() {
        Some(n) if n.to_str().is_none() => Err(format!("„{}“ nelze zabalit: název obsahuje neplatné znaky. Archiv nevznikl.", ops::name(p))),
        _ => Ok(ops::name(p)),
    };
    let mut todo = paths.iter().rev().map(|p| Ok((crate::content::exact(p), named(p)?))).collect::<Result<Vec<_>, String>>()?;
    while let Some((path, name)) = todo.pop() {
        if progress::stopped() {
            return Ok(None);
        }
        let m = std::fs::symlink_metadata(&path).map_err(|e| failed(&path, &e))?;
        if m.is_symlink() {
            f.links += 1;
            continue;
        }
        if m.is_dir() {
            let mut inside = Vec::new();
            for e in std::fs::read_dir(&path).map_err(|e| failed(&path, &e))? {
                let p = e.map_err(|e| failed(&path, &e))?.path();
                let n = format!("{name}/{}", named(&p)?);
                inside.push((p, n));
            }
            todo.extend(inside.into_iter().rev());
        } else if fm_fs::attrs::is_cloud_placeholder(m.file_attributes()) {
            f.far = (f.far.0 + 1, f.far.1 + m.len());
        }
        f.items.push(Item { path, name, dir: m.is_dir(), size: if m.is_dir() { 0 } else { m.len() }, modified: m.last_write_time() });
    }
    Ok(Some(f))
}

/// What was packed, and what the user should know of it.
pub struct Packed {
    pub path: PathBuf,
    pub links: usize,
}

impl AsRef<Path> for Packed {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

/// Packs `paths` into a new archive `name` in `dir`. None when the user stopped it. On the thread of an
/// operation; the archive lies aside until it is whole.
pub fn pack(owner: HWND, dir: &Path, name: &str, format: Format, paths: &[PathBuf]) -> Result<Option<Packed>, String> {
    let l = lib().ok_or("Tato verze Windows do 7z a TAR balit neumí.")?;
    progress::own(&format!("Balí se do {}", format.ext().to_uppercase()));
    let Some(found) = find(paths)? else { return Ok(None) };
    if found.items.is_empty() {
        return Err("Odkazy samotné se zabalit nedají.".into());
    }
    if let (n @ 1.., size) = found.far {
        let (files, are) = if n == 1 { ("soubor", "je") } else if n < 5 { ("soubory", "jsou") } else { ("souborů", "je") };
        let text = format!("{n} {files} ({}) {are} jen v cloudu. Před zabalením se musí stáhnout.", fsys::format_size(size));
        if ops::task_dialog(owner, "Stáhnout soubory z cloudu?", &text, &[(100, "Stáhnout a zabalit")], windows::Win32::UI::Controls::TD_WARNING_ICON) != 100 {
            return Ok(None);
        }
    }
    if let Some(free) = (format == Format::SevenZip).then(|| short_of_room(found.bytes())).flatten() {
        let text = format!("Při balení do 7Z vzniká na disku {} dočasný soubor velký jako celý archiv. Volných je tam jen {}, balí se {}. Formát TAR ho nepotřebuje.", temp_drive(), fsys::format_size(free), fsys::format_size(found.bytes()));
        if ops::task_dialog(owner, "Archiv se nemusí vejít", &text, &[(100, "Přesto zabalit")], windows::Win32::UI::Controls::TD_WARNING_ICON) != 100 {
            return Ok(None);
        }
    }
    let name = format!("{name}.{}", format.ext());
    let here = |e: std::io::Error| format!("Archiv tu nelze vytvořit: {}.", crate::app::io_reason(&e));
    let (tmp, file) = shell::open_aside(dir, &name).map_err(here)?;
    match write(l, format, file, &found) {
        Ok(true) => {
            let path = place(&tmp, dir, &name)?;
            shell::notify_created(&path, false);
            Ok(Some(Packed { path, links: found.links }))
        }
        r => {
            let _ = std::fs::remove_file(&tmp);
            r.map(|_| None)
        }
    }
}

// Closed after the first try that fails.
#[cfg(test)]
thread_local!(pub(crate) static HELD: std::cell::Cell<Option<std::fs::File>> = const { std::cell::Cell::new(None) });

/// `settle` for a whole archive. A program that reads every new file (a scanner, a sync client) may hold it
/// for a moment; if it does not let go, the archive stays under the name it has, and that is said.
fn place(tmp: &Path, dir: &Path, name: &str) -> Result<PathBuf, String> {
    let mut tries = 0;
    loop {
        match shell::settle(tmp, dir, name) {
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) && tries < 20 => {
                tries += 1;
                #[cfg(test)]
                HELD.take();
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            Err(e) => {
                shell::notify_created(tmp, false);
                return Err(format!("Archiv je hotový, ale zůstal pod názvem „{}“: {}.", ops::name(tmp), crate::app::io_reason(&e)));
            }
            Ok(p) => return Ok(p),
        }
    }
}

/// Where the library keeps a whole 7z before it writes any of it.
fn temp_drive() -> String {
    std::env::temp_dir().components().next().map(|c| c.as_os_str().to_string_lossy().into_owned()).unwrap_or_default()
}

/// What is free there, when that is less than `size`.
fn short_of_room(size: u64) -> Option<u64> {
    fsys::disk_space_raw(&std::env::temp_dir()).ok().map(|d| d.1).filter(|&free| free < size)
}

/// False: stopped.
fn write(l: &Lib, format: Format, file: std::fs::File, found: &Found) -> Result<bool, String> {
    let mut sink = Box::new(Sink { file, err: None });
    /// Freed however it ends; `archive_write_free` alone would write the end of a broken archive.
    struct Out<'a>(&'a Lib, Ptr, bool);
    impl Drop for Out<'_> {
        fn drop(&mut self) {
            unsafe {
                if !self.2 {
                    (self.0.archive_write_fail)(self.1);
                }
                (self.0.archive_write_free)(self.1);
            }
        }
    }
    struct Head<'a>(&'a Lib, Ptr);
    impl Drop for Head<'_> {
        fn drop(&mut self) {
            unsafe { (self.0.archive_entry_free)(self.1) };
        }
    }
    let mut out = Out(l, unsafe { (l.archive_write_new)() }, false);
    let a = out.1;
    let to: *mut Sink = &mut *sink;
    // (A warning is a failure too: it is about a name that did not go in as it is.) Why the library gave up: the archive's disk, or the one 7z keeps its temporary part on.
    let why = |to: *mut Sink| {
        let (code, text) = unsafe {
            let s = (l.archive_error_string)(a);
            ((l.archive_errno)(a), if s.is_null() { String::new() } else { CStr::from_ptr(s.cast()).to_string_lossy().into_owned() })
        };
        crate::prefs::log(&format!("packing: {code} {text}"));
        match unsafe { (*to).err.take() } {
            Some(e) => format!("Archiv se nepodařilo zapsat: {}.", crate::app::io_reason(&e)),
            // ENOSPC
            None if code == 28 => format!("Archiv se nepodařilo zapsat: na disku {} není dost místa pro dočasný soubor.", temp_drive()),
            None => "Archiv se nepodařilo vytvořit.".into(),
        }
    };
    let ok = |r: i32| if r >= 0 { Ok(()) } else if progress::stopped() { Err(None) } else { Err(Some(why(to))) };
    let run = || -> Result<(), Option<String>> {
        unsafe {
            match format {
                Format::SevenZip => {
                    ok((l.archive_write_set_format_7zip)(a))?;
                    ok((l.archive_write_set_options)(a, found.method().as_ptr().cast()))?;
                }
                Format::Tar => ok((l.archive_write_set_format_pax_restricted)(a))?,
            }
            ok((l.archive_write_set_bytes_in_last_block)(a, 1))?;
            ok((l.archive_write_open)(a, to, None, on_write, None))?;
        }
        let (all, mut at) = (found.bytes(), 0);
        let mut buf = vec![0u8; 1 << 20];
        for (n, i) in found.items.iter().enumerate() {
            if progress::stopped() {
                return Err(None);
            }
            let short = ops::name(&i.path);
            progress::part((n, found.items.len()), (at, all), &short);
            let no = |e: std::io::Error| Some(failed(&i.path, &e));
            let mut f = if i.dir { None } else { Some(std::fs::File::open(&i.path).map_err(no)?) };
            // As it is now: a log goes on growing, what is written after this is not in the archive.
            let size = f.as_ref().map(|f| f.metadata().map(|m| m.len())).transpose().map_err(no)?.unwrap_or(0);
            let head = Head(l, unsafe { (l.archive_entry_new)() });
            let name: Vec<u16> = format!("{}{}", i.name, if i.dir { "/" } else { "" }).encode_utf16().chain([0]).collect();
            let since = (i.modified / 10_000_000) as i64 - 11_644_473_600;
            unsafe {
                (l.archive_entry_copy_pathname_w)(head.1, name.as_ptr());
                (l.archive_entry_set_size)(head.1, size as i64);
                (l.archive_entry_set_filetype)(head.1, if i.dir { 0o040_000 } else { 0o100_000 });
                (l.archive_entry_set_perm)(head.1, if i.dir { 0o755 } else { 0o644 });
                (l.archive_entry_set_mtime)(head.1, since, (i.modified % 10_000_000) as i32 * 100);
                ok((l.archive_write_header)(a, head.1))?;
            }
            let mut left = size;
            while let Some(f) = f.as_mut().filter(|_| left > 0) {
                if progress::stopped() {
                    return Err(None);
                }
                let part = left.min(buf.len() as u64) as usize;
                let got = f.read(&mut buf[..part]).map_err(no)?;
                if got == 0 {
                    return Err(Some(format!("„{short}“ se během balení zkrátil. Archiv nevznikl.")));
                }
                let mut b = &buf[..got];
                while !b.is_empty() {
                    let n = unsafe { (l.archive_write_data)(a, b.as_ptr(), b.len()) };
                    ok(n.min(0) as i32)?;
                    if n == 0 {
                        return Err(Some(why(to)));
                    }
                    b = &b[n as usize..];
                }
                left -= got as u64;
                at += got as u64;
                progress::part((n, found.items.len()), (at, all.max(at)), &short);
            }
            ok(unsafe { (l.archive_write_finish_entry)(a) })?;
        }
        ok(unsafe { (l.archive_write_close)(a) })
    };
    let r = run();
    out.2 = r.is_ok();
    drop(out);
    match r {
        Ok(()) => sink.file.sync_all().map(|_| true).map_err(|e| format!("Archiv se nepodařilo zapsat: {}.", crate::app::io_reason(&e))),
        Err(None) => Ok(false),
        Err(Some(e)) => Err(e),
    }
}
