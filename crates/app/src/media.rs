//! What pictures, music and videos say about themselves (Rozměry, Datum pořízení, Délka,
//! Interpret, Album, Název skladby), read through Windows' property system. That opens the file, so
//! it happens on threads: for the rows on screen, and for the whole folder when it is sorted by
//! one of these. Files that are only online are left alone.
use crate::app::{App, Loc};
use crate::fileicons::Cat;
use crate::fsys::{self, Entry, SortKey};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::StructuredStorage::*;
use windows::Win32::UI::Shell::PropertiesSystem::{GPS_DEFAULT, IPropertyStore};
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

/// By path, with the change time of the file that was read.
type Known = HashMap<PathBuf, (u64, Arc<Info>)>;
static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(Default::default);

thread_local! {
    /// Shown, and not read yet.
    static WANTED: RefCell<Vec<(PathBuf, u64)>> = RefCell::default();
    static BUSY: Cell<bool> = const { Cell::new(false) };
    /// The list whose sorting has all it needs, of either pane: its folder's entries, their
    /// number, the key.
    static WHOLE: [Cell<(usize, usize, Option<Prop>)>; 2] = const { [Cell::new((0, 0, None)), Cell::new((0, 0, None))] };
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

/// The value the whole folder has to be read for: it is sorted or filtered by it.
fn demand(app: &App) -> Option<Prop> {
    let t = app.tab();
    let col = |c: SortKey| if let SortKey::Media(p) = c { Some(p) } else { None };
    col(t.sort).or_else(|| t.sieve.picks.iter().find_map(|p| col(p.0))).or_else(|| crate::sieve::menu(app).and_then(|m| col(m.col)))
}

/// All of the place, also what a filter hides, for `WHOLE`.
fn list_of(app: &App) -> (usize, usize, Option<Prop>) {
    let v = crate::sieve::whole(app.tab());
    (v.as_ptr() as usize, v.len(), demand(app))
}

/// Not all of the folder is read yet.
pub fn reading(app: &App) -> bool {
    !app.offscreen && demand(app).is_some() && WHOLE.with(|w| w[app.tab().right as usize].get()) != list_of(app)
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
    KNOWN.lock().unwrap().get(p).filter(|x| x.0 == e.modified).map(|x| x.1.clone())
}

/// A cell; empty until the file has been read (it is then painted again).
pub fn text(app: &App, p: &Path, e: &Entry, prop: Prop) -> String {
    if !has(e) {
        return String::new();
    }
    match known(p, e) {
        Some(i) => shown(&i, prop),
        // A picture of the window has no second frame.
        None if app.offscreen => shown(&read(p), prop),
        None => {
            WANTED.with(|w| w.borrow_mut().push((p.to_path_buf(), e.modified)));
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
    known(p, e).map_or(0, |i| match prop {
        Prop::Dimensions => i.w * i.h,
        Prop::Taken => i.taken,
        _ => i.length,
    })
}

pub fn label(p: &Path, e: &Entry, prop: Prop) -> String {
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
            WANTED.with(|w| w.borrow_mut().push((p.to_path_buf(), e.modified)));
            Vec::new()
        }
    }
}

/// The pointer is on this file, or Quick Look shows it: read by the time it is to be said.
pub fn soon(app: &mut App, p: &Path, e: &Entry) {
    if has(e) && known(p, e).is_none() {
        WANTED.with(|w| w.borrow_mut().push((p.to_path_buf(), e.modified)));
        ask(app);
    }
}

/// fm has turned these pictures, and their rows may keep the old time (`preview::changed`).
pub fn forget(paths: &HashSet<&Path>) {
    if !paths.is_empty() {
        KNOWN.lock().unwrap().retain(|p, _| !paths.contains(&**p));
        // A list sorted by their size has not all it needs any more.
        WHOLE.with(|w| w.iter().for_each(|c| c.set((0, 0, None))));
    }
}

/// Reads what was just painted without its values; the whole folder when it is sorted by one.
pub fn ask(app: &mut App) {
    if app.offscreen || BUSY.with(Cell::get) {
        return;
    }
    let mut list = WANTED.with(|w| std::mem::take(&mut *w.borrow_mut()));
    let t = app.tab();
    let (side, whole) = (t.right as usize, list_of(app));
    let by = whole.2;
    let sorting = by.is_some() && !t.loading && WHOLE.with(|w| w[side].get()) != whole;
    if sorting {
        let dir = t.dir();
        let k = KNOWN.lock().unwrap();
        let shown: std::collections::HashSet<PathBuf> = list.iter().map(|x| x.0.clone()).collect();
        let missing = crate::sieve::whole(t).iter().filter(|e| has(e)).map(|e| (e.path_in(&dir), e.modified)).filter(|(p, m)| k.get(p).is_none_or(|x| x.0 != *m) && !shown.contains(p));
        // Enough for this round and to know whether there is more.
        list.extend(missing.take(200));
        if list.is_empty() {
            WHOLE.with(|w| w[side].set(whole));
        }
    }
    list.retain(|x| !fsys::hung(&x.0));
    // What is on screen comes first and shows up as it is read.
    list.truncate(200);
    if list.is_empty() {
        if sorting {
            WHOLE.with(|w| w[side].set(whole));
        }
        return;
    }
    BUSY.with(|b| b.set(true));
    let (free, loc) = (Free, t.loc.clone());
    crate::bg::run(app, move || read_all(list), move |app, _| {
        drop(free);
        NEWS.fetch_add(1, Ordering::Relaxed);
        // The last part of a sorted or filtered folder: now it can be put in order.
        crate::panes::showing(app, &loc, |app| {
            if !sorting || demand(app) != by || !complete(app) {
                return;
            }
            app.tab_mut().resort_pending = true;
            app.flush_deferred();
            let now = list_of(app);
            WHOLE.with(|w| w[app.tab().right as usize].set(now));
        });
        app.invalidate();
        crate::quicklook::repaint();
    });
}

fn complete(app: &App) -> bool {
    let (t, k) = (app.tab(), KNOWN.lock().unwrap());
    let dir = t.dir();
    crate::sieve::whole(t).iter().filter(|e| has(e)).all(|e| k.get(&e.path_in(&dir)).is_some_and(|x| x.0 == e.modified))
}

/// The next question may be asked: this one came back, or its window has closed.
struct Free;
impl Drop for Free {
    fn drop(&mut self) {
        BUSY.with(|b| b.set(false));
    }
}

/// On four threads: most of the time is the disk's.
fn read_all(list: Vec<(PathBuf, u64)>) {
    std::thread::scope(|s| {
        for part in list.chunks(list.len().div_ceil(4)) {
            s.spawn(move || unsafe {
                let com = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED).is_ok();
                for (p, m) in part {
                    // A drive that stopped answering is not asked for the rest.
                    let i = if fsys::hung(p) || crate::links::barred(p).is_some() { Info::default() } else { read(p) };
                    let mut k = KNOWN.lock().unwrap();
                    if k.len() > 200_000 {
                        k.clear();
                    }
                    k.insert(p.clone(), (*m, Arc::new(i)));
                }
                if com {
                    windows::Win32::System::Com::CoUninitialize();
                }
            });
        }
    });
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
    let w = fsys::wide(&p.to_string_lossy());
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
        read_all(["a.wav", "b.bmp", "gone.jpg"].map(|n| (d.join(n), 7)).to_vec());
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
                read_all(vec![(p.clone(), row.modified)]);
            }
            label(&p, &row, Prop::Dimensions)
        };
        assert_eq!(size(), "40 × 24");
        WHOLE.with(|w| w[0].set((1, 1, Some(Prop::Dimensions))));
        crate::shell::run_command(&mut app, crate::shell::C_TURN_RIGHT);
        assert_eq!((size().as_str(), WHOLE.with(|w| w[0].get())), ("24 × 40", (0, 0, None)));
        crate::undo::undo(&mut app);
        assert_eq!(size(), "40 × 24");
        crate::undo::redo(&mut app);
        assert_eq!(size(), "24 × 40");
    }
}
