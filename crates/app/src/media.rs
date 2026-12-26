//! What pictures, music and videos say about themselves (Rozměry, Datum pořízení, Délka,
//! Interpret, Album, Název skladby), read through Windows' property system. That opens the file, so
//! it happens on threads: for the rows on screen, and for the whole folder when it is sorted by
//! one of these. Files that are only online are left alone.
use crate::app::{App, Loc};
use crate::fileicons::Cat;
use crate::fsys::{self, Entry, SortKey};
use crate::props;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::Com::StructuredStorage::*;
use windows::Win32::UI::Shell::PropertiesSystem::{GPS_DEFAULT, GPS_FASTPROPERTIESONLY, IPropertyStore};
use windows::Win32::UI::Shell::*;
use windows::core::{GUID, PCWSTR};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Prop {
    Dimensions,
    Taken,
    Length,
    Artist,
    Album,
    Song,
    /// "Stav dostupnosti" (cloudstate.rs).
    Cloud,
    /// Any other property of Windows (props.rs).
    Win(u16),
}

#[derive(Default, Debug, PartialEq)]
struct Info {
    w: u64,
    h: u64,
    /// FILETIME.
    taken: u64,
    /// 100 ns.
    length: u64,
    artist: String,
    album: String,
    song: String,
}

/// By path, with the change time of the file that was read: the last two, as a list that nothing follows
/// (a tag, results) may still have the older one.
type Known = HashMap<PathBuf, Vec<(u64, Arc<Info>)>>;
static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(Default::default);

/// The other columns: what Windows said of a file, by the number of the property (props.rs). Last:
/// None when the file was opened for it, else whether its entry was `shut` then. (OneDrive downloads
/// and frees a file without changing its time.)
type Said = HashMap<PathBuf, Vec<(u64, Vec<(u16, String, u64, Option<bool>)>)>>;
static SAID: LazyLock<Mutex<Said>> = LazyLock::new(Default::default);

/// Something to be read of a file.
struct Want {
    p: PathBuf,
    modified: u64,
    /// One of the other columns; None: all of `Info`.
    prop: Option<u16>,
    /// A folder, or a file that is only online: only what Windows knows without opening it.
    shut: bool,
}

/// A list, whole: its entries, their number, the values it needs of each, and the `AGAIN` of that time.
type Whole = (usize, usize, Vec<Prop>, u64);

/// What a pane of a window knows of its list.
#[derive(Default)]
pub struct Reads {
    /// The list whose sorting, groups and filter have all they need.
    whole: Whole,
    /// The place where values nobody knows yet were missing when they were last looked for, and which.
    missing: Option<(crate::app::Loc, Vec<Prop>)>,
    /// Some of it is on a drive that does not answer: when that was found.
    stuck: Option<Instant>,
    /// The `LATE` of when it was put in order.
    late: u64,
    /// The first item that missed something then.
    from: usize,
}

thread_local! {
    /// Shown, and not read yet.
    static WANTED: RefCell<Vec<Want>> = RefCell::default();
    static BUSY: Cell<bool> = const { Cell::new(false) };
    /// How often `recheck` and `unsorted` were called.
    static AGAIN: Cell<u64> = const { Cell::new(0) };
    static LATE: Cell<u64> = const { Cell::new(0) };
}

/// Files that have any of this. The rest is never opened.
fn has(e: &Entry) -> bool {
    !e.is_dir && !e.is_placeholder() && e.shell.is_none() && matches!(crate::fileicons::category(&crate::fileicons::ext_of(e), &e.name), Cat::Image | Cat::Audio | Cat::Video)
}

/// Grows as values come (the open filter of a column counts them anew).
static NEWS: AtomicU64 = AtomicU64::new(0);

pub fn news() -> u64 {
    NEWS.load(Ordering::Relaxed)
}

pub fn came() {
    NEWS.fetch_add(1, Ordering::Relaxed);
}

/// The values the whole folder has to be read for: it is sorted, grouped or filtered by them.
fn demand(app: &App) -> Vec<Prop> {
    let t = app.tab();
    let mut v = vec![t.sort];
    v.extend(t.sieve.picks.iter().map(|p| p.0));
    v.extend(crate::sieve::menu(app).map(|m| m.col));
    if let crate::groups::GroupKey::By(c) = t.group
        && crate::groups::wanted(t)
    {
        v.push(c);
    }
    let mut v: Vec<Prop> = v.into_iter().filter_map(|c| if let SortKey::Media(p) = c { Some(p) } else { None }).collect();
    v.dedup();
    v
}

/// All of the place, also what a filter hides.
fn list_of(app: &App) -> Whole {
    let v = crate::sieve::whole(app.tab());
    (v.as_ptr() as usize, v.len(), demand(app), AGAIN.get())
}

pub fn whole(app: &App) -> bool {
    let r = &app.reads[app.tab().right as usize];
    r.whole == list_of(app) && r.stuck.is_none_or(|t| t.elapsed() < Duration::from_secs(30))
}

/// Not all of the folder is read yet.
pub fn reading(app: &App) -> bool {
    let t = app.tab();
    app.reads[t.right as usize].missing.as_ref().is_some_and(|m| m.0 == t.loc && m.1 == demand(app))
}

/// How long something plays, as a class of a filter or a group: its place and label.
pub fn length_class(length: u64) -> (i64, String) {
    let (k, l) = match length / 10_000_000 {
        _ if length == 0 => (i64::MAX, crate::sieve::NONE),
        0..60 => (0, "Do 1 minuty"),
        60..300 => (1, "1 až 5 minut"),
        300..1800 => (2, "5 až 30 minut"),
        1800..3600 => (3, "30 až 60 minut"),
        _ => (4, "Nad 1 hodinu"),
    };
    (k, l.into())
}

fn known(p: &Path, e: &Entry) -> Option<Arc<Info>> {
    KNOWN.lock().unwrap().get(p)?.iter().find(|x| x.0 == e.modified).map(|x| x.1.clone())
}

fn said(p: &Path, e: &Entry, i: u16) -> Option<(String, u64)> {
    let k = SAID.lock().unwrap();
    k.get(p)?.iter().find(|x| x.0 == e.modified)?.1.iter().find(|v| v.0 == i && v.3.is_none_or(|s| s == shut(e))).map(|v| (v.1.clone(), v.2))
}

fn shut(e: &Entry) -> bool {
    e.is_dir || e.is_placeholder()
}

/// Only online now. When it was so already as it was to be read (`read_one`), it was taken for one
/// without values: that is forgotten, and it is read once it is here.
fn away(p: &Path, e: &Entry) -> bool {
    if e.is_placeholder() {
        let mut k = KNOWN.lock().unwrap();
        if k.get(p).is_some_and(|x| x.iter().any(|x| *x.1 == Info::default())) {
            k.remove(p);
        }
    }
    e.is_placeholder()
}

/// Everything about it that was asked for is known, or never will be.
fn settled(p: &Path, e: &Entry, prop: Prop) -> bool {
    match prop {
        Prop::Cloud => !crate::cloudstate::missing(p, e),
        Prop::Win(i) => e.shell.is_some() || said(p, e, i).is_some(),
        _ => away(p, e) || !has(e) || known(p, e).is_some(),
    }
}

pub fn is_date(prop: Prop) -> bool {
    prop == Prop::Taken || matches!(prop, Prop::Win(i) if props::sort(i) == props::Sort::Date)
}

/// Sorted by `number`; the others by their text.
pub fn is_number(prop: Prop) -> bool {
    matches!(prop, Prop::Dimensions | Prop::Length) || is_date(prop) || matches!(prop, Prop::Win(i) if props::sort(i) != props::Sort::Text)
}

/// A cell; empty until the file has been read (it is then painted again).
pub fn text(app: &App, p: &Path, e: &Entry, prop: Prop) -> String {
    match prop {
        Prop::Cloud => return crate::cloudstate::text(p, e),
        Prop::Win(_) if e.shell.is_some() => return String::new(),
        Prop::Win(i) => {
            if let Some(v) = said(p, e, i) {
                return v.0;
            }
            if app.offscreen {
                return props(p, &[i], shut(e)).remove(0).1;
            }
            WANTED.with(|w| w.borrow_mut().push(Want { p: p.to_path_buf(), modified: e.modified, prop: Some(i), shut: shut(e) }));
            return String::new();
        }
        _ if away(p, e) || !has(e) => return String::new(),
        _ => {}
    }
    match known(p, e) {
        Some(i) => shown(&i, prop),
        // A picture of the window has no second frame.
        None if app.offscreen => shown(&read(p), prop),
        None => {
            WANTED.with(|w| w.borrow_mut().push(Want { p: p.to_path_buf(), modified: e.modified, prop: None, shut: false }));
            String::new()
        }
    }
}

fn shown(i: &Info, prop: Prop) -> String {
    match prop {
        Prop::Dimensions if i.w > 0 && i.h > 0 => format!("{} × {}", i.w, i.h),
        Prop::Taken => fsys::format_date(i.taken),
        Prop::Length if i.length > 0 => clock((i.length + 5_000_000) / 10_000_000),
        Prop::Artist => i.artist.clone(),
        Prop::Album => i.album.clone(),
        Prop::Song => i.song.clone(),
        _ => String::new(),
    }
}

/// Seconds as „1:23“ or „1:02:33“.
pub fn clock(s: u64) -> String {
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// „Skladba – Interpret“, what is known of it.
pub fn song(p: &Path, e: &Entry) -> Option<String> {
    // A picture of the window has no second frame.
    let i = known(p, e).or_else(|| (crate::win::hub().is_invalid() && has(e)).then(|| Arc::new(read(p))))?;
    let both: Vec<&str> = [&i.song, &i.artist].into_iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    (!both.is_empty()).then(|| both.join(" – "))
}

/// Sorting: numbers as they are, the rest as text (any thread, from what has been read).
pub fn number(p: &Path, e: &Entry, prop: Prop) -> u64 {
    if let Prop::Win(i) = prop {
        return said(p, e, i).map_or(0, |v| v.1);
    }
    known(p, e).map_or(0, |i| match prop {
        Prop::Dimensions => i.w * i.h,
        Prop::Taken => i.taken,
        _ => i.length,
    })
}

pub fn label(p: &Path, e: &Entry, prop: Prop) -> String {
    match prop {
        Prop::Cloud => return crate::cloudstate::words(crate::cloudstate::known(p, e)),
        Prop::Win(i) => return said(p, e, i).map_or_else(String::new, |v| v.0),
        _ => {}
    }
    known(p, e).map_or_else(String::new, |i| shown(&i, prop))
}

fn lines(i: &Info, date: fn(u64) -> String) -> Vec<(&'static str, String)> {
    let all = [(Prop::Song, "Skladba"), (Prop::Artist, "Interpret"), (Prop::Album, "Album"), (Prop::Length, "Délka"), (Prop::Dimensions, "Rozměry"), (Prop::Taken, "Pořízeno")];
    all.into_iter().map(|(p, name)| (name, if p == Prop::Taken && i.taken != 0 { date(i.taken) } else { shown(i, p) })).filter(|l| !l.1.is_empty()).collect()
}

/// Lines for a file's tip, from what has been read.
pub fn tip(p: &Path, e: &Entry) -> Vec<String> {
    known(p, e).map_or(Vec::new(), |i| lines(&i, fsys::format_date).into_iter().map(|(name, s)| format!("{name}: {s}")).collect())
}

/// The preview's rows; none until the file has been read (it is then painted again).
pub fn facts(app: &App, p: &Path, e: &Entry) -> Vec<(&'static str, String)> {
    if !has(e) {
        return Vec::new();
    }
    match known(p, e) {
        Some(i) => lines(&i, fsys::format_date_long),
        None if app.offscreen => lines(&read(p), fsys::format_date_long),
        None => {
            WANTED.with(|w| w.borrow_mut().push(Want { p: p.to_path_buf(), modified: e.modified, prop: None, shut: false }));
            Vec::new()
        }
    }
}

/// The pointer is on this file, or Quick Look shows it: read by the time it is to be said.
pub fn soon(app: &mut App, p: &Path, e: &Entry) {
    if has(e) && known(p, e).is_none() {
        WANTED.with(|w| w.borrow_mut().push(Want { p: p.to_path_buf(), modified: e.modified, prop: None, shut: false }));
        ask(app);
    }
}

/// fm has turned these pictures, and their rows may keep the old time (`preview::changed`).
pub fn forget(paths: &HashSet<&Path>) {
    if !paths.is_empty() {
        KNOWN.lock().unwrap().retain(|p, _| !paths.contains(&**p));
        // A list sorted by their size has not all it needs any more.
        SAID.lock().unwrap().retain(|p, _| !paths.contains(&**p));
        recheck();
    }
}

/// Something may have to be asked again of a list that had all it needs.
pub fn recheck() {
    AGAIN.set(AGAIN.get() + 1);
}

/// Values have changed: a list that goes by them is put in order once it has all it needs.
pub fn unsorted() {
    LATE.set(LATE.get() + 1);
}

#[cfg(test)]
pub fn due() -> bool {
    LATE.take() > 0
}

/// Reads what was just painted without its values; the whole folder when it is sorted, grouped or
/// filtered by one.
pub fn ask(app: &mut App) {
    if app.offscreen {
        return;
    }
    let busy = BUSY.with(Cell::get);
    let mut more = Vec::new();
    let t = app.tab();
    let by = demand(app);
    let side = t.right as usize;
    if !by.is_empty() && !t.loading && !whole(app) && !(busy && reading(app)) {
        let dir = t.dir();
        let (mut cloud, mut stuck) = (Vec::new(), None);
        // Enough for this round and to know whether there is more: from where the last one began, and
        // all of it before nothing is said to be missing.
        let from = app.reads[side].from;
        let mut first = from;
        for (i, e) in crate::sieve::whole(t).iter().enumerate().skip(from).chain(crate::sieve::whole(t).iter().enumerate().take(from)) {
            let p = e.path_in(&dir);
            for &prop in by.iter().filter(|b| !settled(&p, e, **b)) {
                match prop {
                    _ if fsys::hung(&p) => stuck = Some(Instant::now()),
                    Prop::Cloud => cloud.push(p.clone()),
                    Prop::Win(i) => more.push(Want { p: p.clone(), modified: e.modified, prop: Some(i), shut: shut(e) }),
                    _ => more.push(Want { p: p.clone(), modified: e.modified, prop: None, shut: false }),
                }
            }
            if more.is_empty() && cloud.is_empty() {
                first = i + 1;
            }
            if more.len() >= 200 || cloud.len() >= 200 {
                break;
            }
        }
        // (A state on its way is asked about again and again: the last one is good enough to go by.)
        let missing = (!more.is_empty() || cloud.iter().any(|p| !crate::cloudstate::asked(p))).then(|| (t.loc.clone(), by));
        let all = more.is_empty() && cloud.is_empty();
        let now = if all { list_of(app) } else { Whole::default() };
        let r = &mut app.reads[side];
        (r.from, r.whole, r.stuck) = (first, now, stuck);
        let turned = std::mem::replace(&mut r.missing, missing.clone()) != missing;
        if all && std::mem::replace(&mut r.late, LATE.get()) != LATE.get() {
            in_order(app);
        }
        if !cloud.is_empty() {
            crate::cloudstate::want(cloud);
            crate::cloudstate::ask(app);
        }
        if turned {
            app.invalidate();
        }
    }
    if busy {
        return;
    }
    let mut list = WANTED.take();
    let known: HashSet<(PathBuf, Option<u16>)> = list.iter().map(|x| (x.p.clone(), x.prop)).collect();
    more.retain(|m| !known.contains(&(m.p.clone(), m.prop)));
    list.extend(more);
    list.retain(|x| !fsys::hung(&x.p));
    // What is on screen comes first and shows up as it is read.
    list.truncate(200);
    if list.is_empty() {
        return;
    }
    BUSY.with(|b| b.set(true));
    let free = Free;
    crate::bg::run(app, move || read_all(list), move |_, _| {
        came();
        // (Other panes and windows may show some of it.)
        unsorted();
        drop(free);
        crate::quicklook::repaint();
    });
}

/// The last part of the folder has come: now it can be put in order. Not from within a frame.
fn in_order(app: &mut App) {
    let loc = app.tab().loc.clone();
    crate::bg::run(app, || (), move |app, ()| {
        crate::panes::showing(app, &loc, |app| {
            app.tab_mut().resort_pending = true;
            app.flush_deferred();
        });
        app.invalidate();
    });
}

/// The next question may be asked: this one came back, or its window has closed.
struct Free;
impl Drop for Free {
    fn drop(&mut self) {
        BUSY.with(|b| b.set(false));
        crate::win::invalidate_all();
    }
}

/// All a picture needs, read at once (`--render`).
pub fn read_here(app: &mut App) {
    let (t, by) = (app.tab(), demand(app));
    let dir = t.dir();
    let want = |e: &Entry, prop| Want { p: e.path_in(&dir), modified: e.modified, prop, shut: shut(e) };
    let of = |e: &Entry, b: Prop| if let Prop::Win(i) = b { Some(want(e, Some(i))) } else { has(e).then(|| want(e, None)) };
    let list: Vec<Want> = t.entries.iter().flat_map(|e| by.iter().filter(|b| **b != Prop::Cloud).filter_map(move |b| of(e, *b))).collect();
    if !list.is_empty() {
        read_all(list);
        let folders_first = app.prefs.folders_first;
        app.tab_mut().resort(folders_first);
    }
}

/// On four threads: most of the time is the disk's.
fn read_all(list: Vec<Want>) {
    std::thread::scope(|s| {
        for part in list.chunks(list.len().div_ceil(4)) {
            s.spawn(move || {
                let com = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) }.is_ok();
                // The columns of one file come one after the other: it is opened once.
                part.chunk_by(|a, b| a.p == b.p && a.prop.is_some() == b.prop.is_some()).for_each(read_one);
                if com {
                    unsafe { windows::Win32::System::Com::CoUninitialize() };
                }
            });
        }
    });
}

fn read_one(w: &[Want]) {
    let (p, modified) = (&w[0].p, w[0].modified);
    // A drive that stopped answering is not asked for the rest, which stays unknown.
    if fsys::hung(p) {
        return;
    }
    let closed = crate::links::barred(p).is_some();
    if w[0].prop.is_none() {
        // The listing may be older than the moment the file was freed: it must not be downloaded.
        let i = if closed || online(p) { Info::default() } else { read(p) };
        let mut k = KNOWN.lock().unwrap();
        if k.len() > 200_000 {
            k.clear();
        }
        *of_time(k.entry(p.clone()).or_default(), modified) = Arc::new(i);
        return;
    }
    let ids: Vec<u16> = w.iter().filter_map(|w| w.prop).collect();
    let part = (closed || w[0].shut || online(p)).then_some(w[0].shut);
    let new = if closed { ids.iter().map(|&i| (i, String::new(), 0)).collect() } else { props(p, &ids, part.is_some()) };
    let mut k = SAID.lock().unwrap();
    if k.len() > 200_000 {
        k.clear();
    }
    let of = of_time(k.entry(p.clone()).or_default(), modified);
    // (Two lists may differ in whether it is online.)
    of.retain(|v| !ids.contains(&v.0) || part.is_some() && v.3 != part);
    of.extend(new.into_iter().map(|(i, text, n)| (i, text, n, part)));
}

/// What is known of a file as it was at `modified`.
fn of_time<T: Default>(v: &mut Vec<(u64, T)>, modified: u64) -> &mut T {
    let i = v.iter().position(|x| x.0 == modified).unwrap_or_else(|| {
        v.insert(0, (modified, T::default()));
        v.truncate(2);
        0
    });
    &mut v[i].1
}

fn online(p: &Path) -> bool {
    crate::shell::ops::attrs(p).is_some_and(fm_fs::attrs::is_cloud_placeholder)
}

/// `ids` of one file.
fn props(p: &Path, ids: &[u16], shut: bool) -> Vec<(u16, String, u64)> {
    let w = fsys::wide(&p.to_string_lossy());
    // (Of a folder the owner is not among the fast ones.)
    let folder = |a: u32| a & FILE_ATTRIBUTE_DIRECTORY.0 != 0 && !fm_fs::attrs::is_cloud_placeholder(a);
    let shut = shut && !(ids.iter().any(|&i| props::id(i) == "System.FileOwner") && crate::shell::ops::attrs(p).is_some_and(folder));
    let flags = if shut { GPS_FASTPROPERTIESONLY } else { GPS_DEFAULT };
    let store: Option<IPropertyStore> = unsafe { SHCreateItemFromParsingName::<_, _, IShellItem2>(PCWSTR(w.as_ptr()), None).and_then(|i| i.GetPropertyStore(flags)) }.ok();
    let of = |i: u16| store.as_ref().map_or_else(Default::default, |s| props::value(s, i));
    ids.iter().map(|&i| (i, of(i))).map(|(i, (text, n))| (i, text, n)).collect()
}

const fn key(a: u32, b: u16, c: u16, d: [u8; 8], pid: u32) -> PROPERTYKEY {
    PROPERTYKEY { fmtid: GUID::from_values(a, b, c, d), pid }
}
const IMAGE: [u8; 8] = [0x8B, 0x70, 0x08, 0x00, 0x36, 0xB1, 0x1A, 0x03];
const MUSIC: [u8; 8] = [0x9F, 0x0E, 0x00, 0x60, 0x97, 0xC6, 0x86, 0xF6];
const IMAGE_W: PROPERTYKEY = key(0x6444048F, 0x4C8B, 0x11D1, IMAGE, 3);
const IMAGE_H: PROPERTYKEY = key(0x6444048F, 0x4C8B, 0x11D1, IMAGE, 4);
const VIDEO_W: PROPERTYKEY = key(0x64440491, 0x4C8B, 0x11D1, IMAGE, 3);
const VIDEO_H: PROPERTYKEY = key(0x64440491, 0x4C8B, 0x11D1, IMAGE, 4);
const DURATION: PROPERTYKEY = key(0x64440490, 0x4C8B, 0x11D1, IMAGE, 3);
const ARTIST: PROPERTYKEY = key(0x56A3372E, 0xCE9C, 0x11D2, MUSIC, 2);
const ALBUM: PROPERTYKEY = key(0x56A3372E, 0xCE9C, 0x11D2, MUSIC, 4);
const TITLE: PROPERTYKEY = key(0xF29F85E0, 0x4FF9, 0x1068, [0xAB, 0x91, 0x08, 0x00, 0x2B, 0x27, 0xB3, 0xD9], 2);
const TAKEN: PROPERTYKEY = key(0x14B81DA1, 0x0135, 0x4D31, [0x96, 0xD9, 0x6C, 0xBF, 0xC9, 0x67, 0x1A, 0x99], 36867);

fn read(p: &Path) -> Info {
    let w = fsys::wide_os(p);
    unsafe {
        let store: Option<IPropertyStore> = SHCreateItemFromParsingName::<_, _, IShellItem2>(PCWSTR(w.as_ptr()), None).and_then(|i| i.GetPropertyStore(GPS_DEFAULT)).ok();
        let Some(s) = store else { return Info::default() };
        let num = |k: &PROPERTYKEY| s.GetValue(k).map_or(0, |v| PropVariantToUInt64WithDefault(&v, 0));
        let text = |k: &PROPERTYKEY| {
            let v = s.GetValue(k).ok().filter(|v| !v.is_empty())?;
            let t = PropVariantToStringAlloc(&v).ok()?;
            let out = t.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(t.0 as *const _));
            Some(out)
        };
        let taken = s.GetValue(&TAKEN).ok().filter(|v| !v.is_empty()).and_then(|v| PropVariantToFileTime(&v, windows::Win32::System::Variant::PSTF_UTC).ok());
        let either = |a, b| Some(num(a)).filter(|&n| n > 0).unwrap_or_else(|| num(b));
        Info {
            w: either(&IMAGE_W, &VIDEO_W),
            h: either(&IMAGE_H, &VIDEO_H),
            taken: taken.map_or(0, |t| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64),
            length: num(&DURATION),
            artist: text(&ARTIST).unwrap_or_default(),
            album: text(&ALBUM).unwrap_or_default(),
            song: text(&TITLE).unwrap_or_default(),
        }
    }
}

/// The columns of the user's Hudba and Videa and what is in them, which say more than the kind.
pub fn columns_of(loc: &Loc) -> Option<&'static [SortKey]> {
    static PLACES: LazyLock<Vec<(PathBuf, &'static [SortKey])>> = LazyLock::new(|| {
        let music: &[SortKey] = &[SortKey::Name, SortKey::Media(Prop::Artist), SortKey::Media(Prop::Album), SortKey::Media(Prop::Length), SortKey::Size];
        let videos: &[SortKey] = &[SortKey::Name, SortKey::Modified, SortKey::Media(Prop::Length), SortKey::Media(Prop::Dimensions), SortKey::Size];
        let pictures: &[SortKey] = &[SortKey::Name, SortKey::Modified, SortKey::Media(Prop::Dimensions), SortKey::Size, SortKey::Kind];
        [(&FOLDERID_Music, music), (&FOLDERID_Videos, videos), (&FOLDERID_Pictures, pictures)].into_iter().filter_map(|(id, c)| Some((fsys::known_place(id)?, c))).collect()
    });
    let p = loc.folder()?;
    PLACES.iter().find(|x| p.starts_with(&x.0)).map(|x| x.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The version of a program is in the file, its attributes are not: a file that is only online
    /// is asked for no more than what Windows knows without opening it.
    #[test]
    fn a_file_that_is_only_online_is_not_opened_for_a_column() {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let p = Path::new(r"C:\Windows\System32\where.exe");
        let ids = ["System.FileVersion", "System.Size"].map(|i| props::by_id(i).unwrap());
        let of = |shut| props(p, &ids, shut).into_iter().map(|v| !v.1.is_empty()).collect::<Vec<_>>();
        assert_eq!(of(false), [true, true]);
        assert_eq!(of(true), [false, true]);
    }

    /// OneDrive downloads a file without changing its time: what was read of it before was not all.
    #[test]
    fn a_file_that_has_come_down_is_asked_again() {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let app = App::new(Loc::Computer);
        let p = Path::new(r"C:\Windows\System32\where.exe");
        let version = Prop::Win(props::by_id("System.FileVersion").unwrap());
        let here = Entry { modified: 7, ..crate::app::tests::test_entry("where.exe") };
        let online = Entry { attrs: fm_fs::attrs::OFFLINE, ..here.clone() };
        let ask = |e: &Entry| {
            assert_eq!(text(&app, p, e, version), "");
            read_all(WANTED.take());
        };
        ask(&online);
        assert_eq!((settled(p, &online, version), settled(p, &here, version)), (true, false));
        ask(&here);
        let read = text(&app, p, &here, version);
        assert!(!read.is_empty() && settled(p, &here, version));
        assert_eq!(label(p, &online, version), read, "freed again: it stays known");
    }

    /// Freed between the listing and the reading, it was taken for one without values.
    #[test]
    fn a_picture_that_was_online_when_it_was_to_be_read_is_read_once_it_is_here() {
        let (p, here) = (Path::new(r"Q:\mrak\a.jpg"), Entry { modified: 7, ..crate::app::tests::test_entry("a.jpg") });
        KNOWN.lock().unwrap().insert(p.into(), vec![(7, Default::default())]);
        assert!(settled(p, &here, Prop::Dimensions), "not over and over");
        assert!(settled(p, &Entry { attrs: fm_fs::attrs::OFFLINE, ..here.clone() }, Prop::Dimensions));
        assert!(!settled(p, &here, Prop::Dimensions));
    }

    /// By their names, not by how long the songs are.
    #[test]
    fn groups_of_a_text_go_by_the_text() {
        let dir = Path::new(r"Q:\hudba-skupiny");
        let songs = [("a.mp3", "Queen", 80), ("b.mp3", "ABBA", 190), ("c.mp3", "Beatles", 125), ("d.mp3", "ABBA", 200)];
        let mut v: Vec<Entry> = songs.iter().map(|s| Entry { modified: 7, ..crate::app::tests::test_entry(s.0) }).collect();
        for (n, artist, s) in songs {
            KNOWN.lock().unwrap().insert(dir.join(n), vec![(7, Arc::new(Info { artist: artist.into(), length: s * 10_000_000, ..Default::default() }))]);
        }
        let mut groups = |p| {
            let ctx = crate::groups::Ctx { key: crate::groups::GroupKey::By(SortKey::Media(p)), sort: SortKey::Name, asc: true, group_asc: Some(true), ranked: false, folders_first: true, today: (0, 2026, 1) };
            crate::groups::make(&mut v, &ctx, dir).into_iter().map(|g| g.label).collect::<Vec<_>>()
        };
        assert_eq!(groups(Prop::Artist), ["ABBA", "Beatles", "Queen"]);
        assert_eq!(groups(Prop::Length), ["1 až 5 minut"]);
    }

    /// Two windows with lists of their own, one of them not read yet: the other is not looked through again,
    /// and only the one says that it reads.
    #[test]
    fn each_window_knows_its_own_list() {
        let window = |dir: &str| {
            let mut app = App::new(crate::app::Loc::Folder(dir.into()));
            let t = app.tab_mut();
            (t.view, t.sort, t.entries, t.loading) = (crate::app::View::List, SortKey::Media(Prop::Artist), vec![crate::app::tests::test_entry("a.mp3")], false);
            app
        };
        let mut a = window(r"Q:\hudba-a");
        let e = a.tab().entries[0].clone();
        KNOWN.lock().unwrap().insert(PathBuf::from(r"Q:\hudba-a\a.mp3"), vec![(e.modified, Arc::new(Info::default()))]);
        let mut b = window(r"Q:\hudba-b");
        ask(&mut a);
        ask(&mut b);
        assert_eq!([&a, &b].map(|w| (whole(w), reading(w))), [(true, false), (false, true)]);
        // The same place anew: nothing is said before something is found to be missing.
        a.tab_mut().entries = vec![e];
        assert_eq!((whole(&a), reading(&a)), (false, false));
        // One of them reads what both miss: the other says so meanwhile, and is put in order as well.
        let d = crate::swap::tests::Dir::new("media-two");
        for (n, w) in [("a.png", 40), ("b.png", 10)] {
            let s = crate::png::Size { w, h: 8, bits: 24 };
            d.file(n, &crate::png::tests::file(s, 8, 2, &crate::png::tests::pixels(s), &[], &[]));
        }
        let mut two = [Prop::Dimensions, Prop::Dimensions].map(|p| {
            let mut app = App::new(crate::app::Loc::Folder(d.0.clone()));
            let t = app.tab_mut();
            (t.view, t.sort, t.asc, t.entries, t.loading) = (crate::app::View::List, SortKey::Media(p), true, fsys::list_dir(&d.0, false).unwrap(), false);
            app
        });
        let names = |app: &App| app.tab().entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        BUSY.with(|b| b.set(true));
        ask(&mut two[1]);
        BUSY.with(|b| b.set(false));
        assert!(reading(&two[1]) && !reading(&two[0]) && names(&two[1]) == ["a.png", "b.png"]);
        for app in &mut two {
            for _ in 0..2 {
                ask(app);
            }
            assert_eq!((whole(app), reading(app), names(app)), (true, false, vec!["b.png".to_string(), "a.png".into()]));
        }
    }

    /// A file changed under a list that nothing follows: its old row and the new one elsewhere both keep what
    /// was read for them, or two windows would read it in turns for ever.
    #[test]
    fn an_old_row_and_a_new_one_of_a_file_are_both_known() {
        let d = crate::swap::tests::Dir::new("media-rows");
        let p = d.file("a.txt", b"x");
        let mut row = crate::app::tests::test_entry("a.txt");
        let i = props::by_id("System.Size").unwrap();
        let both = |row: &Entry| (known(&p, row).is_some(), said(&p, row, i).is_some());
        for modified in [1, 2, 1] {
            row.modified = modified;
            if both(&row) != (true, true) {
                read_all([None, Some(i)].map(|prop| Want { p: p.clone(), modified, prop, shut: false }).into());
            }
        }
        assert_eq!([1, 2, 3].map(|modified| both(&Entry { modified, ..row.clone() })), [(true, true), (true, true), (false, false)]);
    }

    /// A drive stops answering while it is read: what was not read is neither taken for empty nor keeps the
    /// rest from being put in order.
    #[test]
    fn a_silent_drive_is_asked_again_later() {
        let mut app = App::new(crate::app::Loc::Folder(r"Y:\hudba".into()));
        let t = app.tab_mut();
        let all = ["a.mp3", "b.mp3", "c.mp3"].map(crate::app::tests::test_entry);
        (t.view, t.sort, t.asc, t.entries, t.loading) = (crate::app::View::List, SortKey::Media(Prop::Artist), true, all.to_vec(), false);
        for (n, artist) in [("b.mp3", "Queen"), ("c.mp3", "ABBA")] {
            KNOWN.lock().unwrap().insert(Path::new(r"Y:\hudba").join(n), vec![(0, Arc::new(Info { artist: artist.into(), ..Default::default() }))]);
        }
        fsys::pretend_dead(r"Y:\");
        let p = PathBuf::from(r"Y:\hudba\a.mp3");
        read_all([None, Some(1)].map(|prop| Want { p: p.clone(), modified: 0, prop, shut: false }).into());
        assert!(known(&p, &all[0]).is_none() && said(&p, &all[0], 1).is_none());
        unsorted();
        ask(&mut app);
        assert_eq!((whole(&app), reading(&app)), (true, false));
        assert_eq!(app.tab().entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["c.mp3", "b.mp3", "a.mp3"]);
        recheck();
        assert!(!whole(&app), "it has answered");
    }

    /// Sorted by a column of Windows, as `ask` reads it.
    #[test]
    fn a_list_sorts_by_what_windows_says() {
        let d = crate::swap::tests::Dir::new("props-sort");
        for (n, len) in [("a.bin", 30), ("b.bin", 4), ("c.bin", 200)] {
            d.file(n, &vec![0u8; len]);
        }
        let i = props::by_id("System.Size").unwrap();
        let mut v: Vec<Entry> = crate::fsys::list_dir(&d.0, false).unwrap();
        let key = SortKey::Media(Prop::Win(i));
        assert!(v.iter().all(|e| !settled(&e.path_in(&d.0), e, Prop::Win(i))));
        read_all(v.iter().map(|e| Want { p: e.path_in(&d.0), modified: e.modified, prop: Some(i), shut: false }).collect());
        assert!(v.iter().all(|e| settled(&e.path_in(&d.0), e, Prop::Win(i))));
        crate::listsort::sort_in(&mut v, &d.0, key, true, true);
        assert_eq!(v.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["b.bin", "a.bin", "c.bin"]);
    }

    /// A second of silence as a WAV file, and a 3 × 2 picture: the lengths and sizes come back.
    #[test]
    fn windows_reads_length_and_dimensions() {
        let d = std::env::temp_dir().join(format!("fm-media-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mut wav = b"RIFF".to_vec();
        wav.extend((36u32 + 16000).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        for v in [16u32, 1 | 1 << 16, 8000, 16000, 2 | 16 << 16] {
            wav.extend(v.to_le_bytes());
        }
        wav.extend(b"data");
        wav.extend(16000u32.to_le_bytes());
        wav.extend(vec![0u8; 16000]);
        std::fs::write(d.join("a.wav"), wav).unwrap();
        let mut bmp = b"BM".to_vec();
        for v in [54u32 + 24, 0, 54, 40, 3, 2, 1 | 24 << 16, 0, 24, 0, 0, 0, 0] {
            bmp.extend(v.to_le_bytes());
        }
        bmp.extend([0u8; 24]);
        std::fs::write(d.join("b.bmp"), bmp).unwrap();
        let want = |p: PathBuf, modified| Want { p, modified, prop: None, shut: false };
        read_all(["a.wav", "b.bmp", "gone.jpg"].map(|n| want(d.join(n), 7)).into());
        std::fs::remove_dir_all(&d).unwrap();
        let e = |n: &str| Entry { name: n.into(), is_dir: false, size: 1, modified: 7, created: 0, attrs: 0, full: None, shell: None, origin: None, sized: false, label: None };
        let l = |n: &str, p| label(&d.join(n), &e(n), p);
        assert_eq!((l("a.wav", Prop::Length).as_str(), l("b.bmp", Prop::Dimensions).as_str(), l("gone.jpg", Prop::Dimensions).as_str()), ("0:01", "3 × 2", ""));
        let app = App::new(Loc::Computer);
        assert_eq!(facts(&app, &d.join("b.bmp"), &e("b.bmp")), [("Rozměry", "3 × 2".to_string())], "the preview's rows");
        assert_eq!(tip(&d.join("a.wav"), &e("a.wav")), ["Délka: 0:01"]);
        assert!(facts(&app, &d.join("a.txt"), &e("a.txt")).is_empty() && WANTED.with(|w| w.borrow().is_empty()), "other files are not opened");
        let mut v = vec![Entry { is_dir: true, ..e("d") }, e("gone.jpg"), e("b.bmp"), e("a.wav")];
        for (asc, order) in [(true, ["d", "b.bmp", "a.wav", "gone.jpg"]), (false, ["d", "b.bmp", "gone.jpg", "a.wav"])] {
            crate::listsort::sort_in(&mut v, &d, SortKey::Media(Prop::Dimensions), asc, true);
            assert_eq!(v.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), order, "what has no size comes last");
        }
        // A file changed since then is read again.
        assert!(known(&d.join("a.wav"), &Entry { modified: 8, ..e("a.wav") }).is_none());
    }

    /// The rows of a search outside the index keep the old time, and the size of a turned picture is
    /// another one: also in a list that is sorted by it.
    #[test]
    fn a_folder_has_an_owner() {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let owner = props::by_id("System.FileOwner").unwrap();
        assert!(!props(Path::new(r"C:\Windows"), &[owner], true)[0].1.is_empty());
    }

    #[test]
    fn a_turned_picture_is_read_again_whatever_its_row_says() {
        let d = crate::swap::tests::Dir::new("media-turn");
        let s = crate::png::Size { w: 40, h: 24, bits: 24 };
        let p = d.file("a.png", &crate::png::tests::file(s, 8, 2, &crate::png::tests::pixels(s), &[], &[]));
        let mut app = App::new(Loc::Folder(d.0.clone()));
        app.offscreen = true;
        app.reload(None);
        app.tab_mut().sel.select_only(0);
        let row = app.tab().entries[0].clone();
        let size = || {
            if known(&p, &row).is_none() {
                read_all(vec![Want { p: p.clone(), modified: row.modified, prop: None, shut: false }]);
            }
            label(&p, &row, Prop::Dimensions)
        };
        assert_eq!(size(), "40 × 24");
        let again = AGAIN.get();
        crate::shell::run_command(&mut app, crate::shell::C_TURN_RIGHT);
        assert_eq!((size().as_str(), AGAIN.get()), ("24 × 40", again + 1));
        crate::undo::undo(&mut app);
        assert_eq!(size(), "40 × 24");
        crate::undo::redo(&mut app);
        assert_eq!(size(), "24 × 40");
    }
}
