//! What OneDrive and other sync clients say of a file (only online, on this device, kept there,
//! synchronising, an error, shared), as Explorer shows it. They tell Windows, which hands it out
//! as properties of the item: read on a thread, for what is on screen in their folders, and only
//! from the store that never opens the file, or what is only online would be downloaded. Until it
//! is known, and where Windows says nothing, the file's attributes speak.
use crate::app::App;
use crate::fsys::{self, Entry};
use crate::geom::Rect;
use crate::gfx::Canvas;
use crate::paint::g;
use crate::phosphor::Weight;
use crate::theme::{Color, Theme};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::Duration;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, StructuredStorage::*};
use windows::Win32::System::Variant::VT_BLOB;
use windows::Win32::UI::Shell::PropertiesSystem::*;
use windows::Win32::UI::Shell::*;
use windows::core::{GUID, Interface, PCWSTR};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Online,
    Local,
    Always,
    Waits,
    Syncs,
    Error,
    Warning,
    Excluded,
}
use State::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Cloud {
    pub state: Option<State>,
    pub shared: bool,
}

const NONE: Cloud = Cloud { state: None, shared: false };

/// The folders of sync clients, in lower case.
static ROOTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// What Windows said of a path, and the round it was asked in. A big folder is sorted by it on a thread.
static KNOWN: LazyLock<Mutex<HashMap<PathBuf, (u32, Cloud)>>> = LazyLock::new(Default::default);

fn map() -> MutexGuard<'static, HashMap<PathBuf, (u32, Cloud)>> {
    KNOWN.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    static WANTED: RefCell<Vec<PathBuf>> = RefCell::default();
    static ROUND: Cell<u32> = const { Cell::new(1) };
    /// What was asked before this round is asked anew also where it is not on screen.
    static SINCE: Cell<u32> = const { Cell::new(1) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
    /// Something on screen is on its way: it is asked about again in a while.
    static AGAIN: Cell<bool> = const { Cell::new(false) };
}

/// The folders to ask in: those of the navigation pane (cloud.rs), and those registered with Windows.
/// On a worker.
pub fn learn(pane: &[PathBuf]) {
    let mut v: Vec<String> = pane.iter().cloned().chain(fsys::onedrives()).chain(registered()).map(|p| lower(&p)).filter(|p| p.len() > 3).collect();
    v.sort();
    v.dedup();
    *ROOTS.lock().unwrap_or_else(|e| e.into_inner()) = v;
}

fn lower(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

fn registered() -> Vec<PathBuf> {
    const KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";
    let of = |id: String| texts(&format!(r"{KEY}\{id}\UserSyncRoots"));
    crate::overlay::subkeys(KEY).into_iter().flat_map(of).map(PathBuf::from).filter(|p| p.is_absolute()).collect()
}

/// The texts among the values of a key of the machine.
fn texts(key: &str) -> Vec<String> {
    use windows::Win32::System::Registry::*;
    let w = fsys::wide(key);
    let mut out = Vec::new();
    unsafe {
        let mut h = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(w.as_ptr()), None, KEY_READ, &mut h).is_err() {
            return out;
        }
        for i in 0.. {
            let (mut name, mut n, mut kind) = ([0u16; 256], 256, 0);
            let mut b = [0u16; 1024];
            let mut size = size_of_val(&b) as u32 - 2;
            if RegEnumValueW(h, i, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut n, None, Some(&mut kind), Some(b.as_mut_ptr().cast()), Some(&mut size)).is_err() {
                break;
            }
            if kind == REG_SZ.0 {
                out.push(fsys::from_wide(&b));
            }
        }
        let _ = RegCloseKey(h);
    }
    out
}

fn in_cloud(p: &Path) -> bool {
    inside(&ROOTS.lock().unwrap_or_else(|e| e.into_inner()), p)
}

fn inside(roots: &[String], p: &Path) -> bool {
    if roots.is_empty() {
        return false;
    }
    let p = lower(p);
    roots.iter().any(|r| p.strip_prefix(r.as_str()).is_some_and(|rest| rest.starts_with('\\')))
}

/// As the attributes tell it, for a file of any client.
fn plain(attrs: u32) -> Cloud {
    use fm_fs::attrs::*;
    let state = if attrs & PINNED != 0 { Some(Always) } else if is_cloud_placeholder(attrs) { Some(Online) } else { None };
    Cloud { state, shared: false }
}

/// What is known of `e` at `p` now; Windows is asked with what else is on screen.
pub fn of(p: &Path, e: &Entry) -> Cloud {
    if map().get(p).is_none_or(|k| k.0 != ROUND.get()) && e.shell.is_none() && in_cloud(p) {
        WANTED.with_borrow_mut(|w| w.push(p.to_path_buf()));
    }
    known(p, e)
}

/// The same without asking.
pub fn known(p: &Path, e: &Entry) -> Cloud {
    #[cfg(debug_assertions)]
    if let Some(c) = fake(&e.name) {
        return c;
    }
    match map().get(p).copied() {
        // Pinned or freed since it was asked about: the listing is newer.
        Some((_, c)) if !matches!(c.state, None | Some(Online | Local | Always)) => c,
        Some((_, c)) => Cloud { state: plain(e.attrs).state.or(c.state.filter(|s| *s == Local)), ..c },
        None => plain(e.attrs),
    }
}

/// Debug builds: FM_FAKE_CLOUD_STATE="Faktury=6,Web=2s", numbers as Windows', "s" for shared.
#[cfg(debug_assertions)]
fn fake(name: &str) -> Option<Cloud> {
    static FAKE: std::sync::LazyLock<HashMap<String, Cloud>> = std::sync::LazyLock::new(|| {
        let v = std::env::var("FM_FAKE_CLOUD_STATE").unwrap_or_default();
        v.split(',').filter_map(|x| x.split_once('=')).map(|(n, s)| (n.into(), Cloud { state: state(s.trim_end_matches('s').parse().unwrap_or(0)), shared: s.ends_with('s') })).collect()
    });
    FAKE.get(name).copied()
}

/// Everything may have changed (`overlay::stale`).
pub fn stale() {
    ROUND.set(ROUND.get() + 1);
}

/// A place is opened, or F5. (Not with every change in the folder: a big one would be asked about
/// all the time while it synchronises.)
pub fn anew() {
    stale();
    SINCE.set(ROUND.get());
}

fn on_its_way(c: Cloud) -> bool {
    matches!(c.state, Some(Waits | Syncs))
}

/// What is on its way is asked about again when it is next painted or a list needs it, and nothing else.
fn again() {
    map().values_mut().filter(|v| on_its_way(v.1)).for_each(|v| v.0 = 0);
    crate::media::recheck();
}

/// Asks about what was just painted.
pub fn ask(app: &mut App) {
    let mut list = WANTED.take();
    list.sort();
    list.dedup();
    if app.offscreen || BUSY.get() {
        return;
    }
    let list: Vec<PathBuf> = list.into_iter().filter(|p| !fsys::hung(p) && !crate::links::remote(p)).collect();
    if list.is_empty() {
        return;
    }
    let round = ROUND.get();
    BUSY.set(true);
    let free = Free;
    crate::bg::run(app, move || read_all(list), move |app, got| {
        let moves = got.iter().any(|g| on_its_way(g.1));
        // Waiting may take days: a client that is paused or full.
        let wait = Duration::from_secs(if got.iter().any(|g| g.1.state == Some(Syncs)) { 2 } else { 10 });
        learned(got, round);
        if moves && !AGAIN.replace(true) {
            // No client tells when it is done.
            let later = Later;
            crate::bg::run(app, move || std::thread::sleep(wait), move |_, ()| drop(later));
        }
        drop(free);
    });
}

/// A client that is paused is asked every few seconds for days: its list is put in order anew only
/// when an answer is another one.
fn learned(got: Vec<(PathBuf, Cloud)>, round: u32) {
    let mut k = map();
    if got.iter().any(|(p, c)| k.get(p).is_none_or(|x| x.1 != *c)) {
        crate::media::unsorted();
    }
    // (A folder sorted by it needs all of its own.)
    if k.len() > 200_000 {
        k.clear();
    }
    k.extend(got.into_iter().map(|(p, c)| (p, (round, c))));
    crate::media::came();
}

/// The next question may be asked: this one came back, or its window has closed.
struct Free;
impl Drop for Free {
    fn drop(&mut self) {
        BUSY.set(false);
        crate::win::invalidate_all();
    }
}

/// The wait is over, or its window has closed.
struct Later;
impl Drop for Later {
    fn drop(&mut self) {
        AGAIN.set(false);
        again();
        crate::win::invalidate_all();
    }
}

fn read_all(list: Vec<PathBuf>) -> Vec<(PathBuf, Cloud)> {
    use windows::Win32::System::Com::*;
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    // A drive that stopped answering is not asked for the rest.
    let got = list.into_iter().map(|p| if fsys::hung(&p) || crate::links::barred(&p).is_some() { (p, NONE) } else { let c = read(&p); (p, c) }).collect();
    if com {
        unsafe { CoUninitialize() };
    }
    got
}

const fn key(a: u32, b: u16, c: u16, d: [u8; 8], pid: u32) -> PROPERTYKEY {
    PROPERTYKEY { fmtid: GUID { data1: a, data2: b, data3: c, data4: d }, pid }
}
const PROVIDER: [u8; 8] = [0x83, 0x4F, 0x2D, 0xD1, 0xF2, 0x45, 0xDD, 0xA4];
/// System.StorageProviderState, …UIStatus (a store packed into one value) and …ShareStatuses.
const STATE: PROPERTYKEY = key(0xE77E90DF, 0x6271, 0x4F5B, PROVIDER, 3);
const UI_STATUS: PROPERTYKEY = key(0xE77E90DF, 0x6271, 0x4F5B, PROVIDER, 2);
const SHARES: PROPERTYKEY = key(0xFCEFF153, 0xE839, 0x4CF3, [0xA9, 0xE7, 0xEA, 0x22, 0x83, 0x20, 0x94, 0xB8], 111);

/// The client's own store, else the one of what is at hand: neither reads the file.
fn read(p: &Path) -> Cloud {
    let w = fsys::wide(&p.to_string_lossy());
    let Ok(item) = (unsafe { SHCreateItemFromParsingName::<_, _, IShellItem2>(PCWSTR(w.as_ptr()), None) }) else { return NONE };
    [GPS_EXTRINSICPROPERTIESONLY, GPS_FASTPROPERTIESONLY].into_iter().filter_map(|f| from(&item, f).ok()).find(|c| *c != NONE).unwrap_or(NONE)
}

fn from(item: &IShellItem2, f: GETPROPERTYSTOREFLAGS) -> windows::core::Result<Cloud> {
    let s: IPropertyStore = unsafe { item.GetPropertyStore(f) }?;
    let own = told(&s);
    let inner = unsafe { s.GetValue(&UI_STATUS) }.ok().and_then(|v| unpacked(&v)).map_or(NONE, |s| told(&s));
    Ok(Cloud { state: own.state.or(inner.state), shared: own.shared || inner.shared })
}

fn told(s: &IPropertyStore) -> Cloud {
    let n = unsafe { s.GetValue(&STATE) }.map_or(0, |v| unsafe { PropVariantToUInt32WithDefault(&v, 0) });
    let with = unsafe { s.GetValue(&SHARES) }.ok().filter(|v| !v.is_empty()).and_then(|v| unsafe {
        let t = PropVariantToStringAlloc(&v).ok()?;
        let out = t.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(t.0 as *const _));
        out
    });
    let shared = with.is_some_and(|w| w.split(';').any(|w| ["Shared", "Public", "Group"].contains(&w.trim())));
    Cloud { state: state(n), shared }
}

/// The store inside the value of `UI_STATUS`.
fn unpacked(v: &PROPVARIANT) -> Option<IPropertyStore> {
    unsafe {
        let a = &v.Anonymous.Anonymous;
        if a.vt != VT_BLOB {
            return None;
        }
        let b = &a.Anonymous.blob;
        let s: IPersistSerializedPropStorage = CoCreateInstance(&InMemoryPropertyStore, None, CLSCTX_INPROC_SERVER).ok()?;
        s.SetPropertyStorage(PCUSERIALIZEDPROPSTORAGE(b.pBlobData as isize), b.cbSize).ok()?;
        s.cast().ok()
    }
}

/// The numbers of System.StorageProviderState.
fn state(n: u32) -> Option<State> {
    Some(match n {
        1 => Online,
        2 => Local,
        3 => Always,
        4 | 5 | 10 => Waits,
        6 => Syncs,
        7 => Error,
        8 => Warning,
        9 => Excluded,
        _ => return None,
    })
}

/// "Stav dostupnosti" in Explorer's words; empty where nothing is known.
pub fn text(p: &Path, e: &Entry) -> String {
    words(of(p, e))
}

/// Not asked about yet, or too long ago: a list sorted by it is not complete.
pub fn missing(p: &Path, e: &Entry) -> bool {
    // (`ask` leaves those on a server out.)
    e.shell.is_none() && in_cloud(p) && map().get(p).is_none_or(|k| k.0 < SINCE.get()) && !crate::links::remote(p)
}

/// Some state of it is known, though it may be another one by now.
pub fn asked(p: &Path) -> bool {
    map().contains_key(p)
}

/// These too, though not on screen.
pub fn want(list: Vec<PathBuf>) {
    WANTED.with_borrow_mut(|w| w.extend(list));
}

pub fn words(c: Cloud) -> String {
    let s = c.state.map(|s| match s {
        Online => "K dispozici online",
        Local => "K dispozici na tomto zařízení",
        Always => "Vždy k dispozici na tomto zařízení",
        Waits => "Čekající synchronizace",
        Syncs => "Synchronizace",
        Error => "Chyba synchronizace",
        Warning => "Upozornění synchronizace",
        Excluded => "Vyloučeno ze synchronizace",
    });
    s.into_iter().chain(c.shared.then_some("Sdíleno")).collect::<Vec<_>>().join(", ")
}

// ---- marks ---------------------------------------------------------------------------------------------

/// Head and shoulders, in a box of 256 as the other glyphs.
const PERSON: &str = "M128,28A52,52,0,1,0,128,132A52,52,0,1,0,128,28ZM128,152C70,152,30,186,24,228H232C226,186,186,152,128,152Z";

/// The marks at the right end of `r`; how much of it they took. `ink`: of the plain ones, on `ground`.
pub fn marks(c: &mut Canvas, t: &Theme, r: Rect, cloud: Cloud, ink: Color, on: Option<Color>, ground: Color) -> f32 {
    let mut left = r;
    if let Some(s) = cloud.state {
        glyph(c, t, left.right(18.0), s, 12.0, ink, on, ground);
        left = left.cut_right(18.0);
    }
    if cloud.shared {
        let b = left.right(18.0).center(11.0, 11.0);
        c.path(PERSON, 256.0, b, ink, None);
        left = left.cut_right(18.0);
    }
    if left.w < r.w { r.w - left.w + 4.0 } else { 0.0 }
}

/// `on`: the one ink of a selected row, for all of them.
#[allow(clippy::too_many_arguments)]
fn glyph(c: &mut Canvas, t: &Theme, r: Rect, s: State, px: f32, ink: Color, on: Option<Color>, ground: Color) {
    let of = |own: Color| on.unwrap_or(own);
    let mut disc = |fill: Color, i| {
        c.circle(r.cx(), r.cy(), px * 0.54, fill);
        c.icon(i, Weight::Bold, r, px * 0.66, ground);
    };
    match s {
        // Explorer's too: outlined is here for now, filled stays.
        Always => disc(ink, g::PINNED),
        Error => disc(of(t.danger), crate::phosphor::Ico::X),
        Online => c.icon(g::CLOUD, Weight::Bold, r, px, ink),
        Local => c.icon(g::PINNED, Weight::Bold, r, px, ink),
        Waits => c.icon(crate::phosphor::Ico::ArrowClockwise, Weight::Bold, r, px, ink),
        Syncs => c.icon(crate::phosphor::Ico::ArrowClockwise, Weight::Bold, r, px, of(t.accent_glyph)),
        Warning => c.icon(g::WARN, Weight::Bold, r, px, of(t.danger)),
        Excluded => c.icon(crate::phosphor::Ico::Minus, Weight::Bold, r, px, ink),
    }
}

/// The room `marks` take beside a name.
pub fn width(c: Cloud) -> f32 {
    match c.state.is_some() as u8 + c.shared as u8 {
        0 => 0.0,
        n => n as f32 * 18.0 + 4.0,
    }
}

/// The room to keep beside a name that is measured before Windows has answered.
pub fn room(p: &Path, e: &Entry) -> f32 {
    let least = if in_cloud(p) { 22.0 } else { 0.0 };
    width(known(p, e)).max(least)
}

/// On a big icon: a small plate at its lower right corner, where Windows' arrow of a link is not.
pub fn over_icon(app: &App, c: &mut Canvas, p: &Path, e: &Entry, r: Rect) {
    if r.w < 32.0 {
        return;
    }
    let cloud = of(p, e);
    let n = cloud.state.is_some() as u8 + cloud.shared as u8;
    if n == 0 {
        return;
    }
    let t = &app.theme;
    let plate = Rect::new(r.r() - 18.0 * n as f32 + 2.0, r.b() - 16.0, 18.0 * n as f32, 18.0).snap(c.scale);
    c.round(plate, 9.0, t.card);
    c.round_stroke(plate, 9.0, t.edge, 0.0);
    marks(c, t, plate, cloud, t.ink2, None, t.card);
}

/// Debug builds, step `cloudstate`: what each store of Windows' says of `p`, for who looks at a real
/// sync folder.
#[cfg(debug_assertions)]
pub fn told_raw(p: &Path) -> String {
    let w = fsys::wide(&p.to_string_lossy());
    let item = unsafe { SHCreateItemFromParsingName::<_, _, IShellItem2>(PCWSTR(w.as_ptr()), None) };
    let of = |f| item.as_ref().map_err(Clone::clone).and_then(|i| from(i, f));
    let attrs = crate::shell::ops::attrs(p).unwrap_or(0);
    format!("{} in_cloud={} attrs={attrs:#x}\n  extrinsic only: {:?}\n  fast: {:?}\n", crate::shell::ops::name(p), in_cloud(p), of(GPS_EXTRINSICPROPERTIESONLY), of(GPS_FASTPROPERTIESONLY))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_fs::attrs::{ARCHIVE, OFFLINE, PINNED};

    #[test]
    fn attributes_speak_until_windows_does_and_the_newer_wins() {
        let e = |attrs| Entry { attrs, ..crate::app::tests::test_entry("a.txt") };
        let p = Path::new(r"C:\Mrak\a.txt");
        assert_eq!([PINNED | ARCHIVE, OFFLINE, ARCHIVE].map(|a| of(p, &e(a)).state), [Some(Always), Some(Online), None]);
        let says = |state| _ = map().insert(p.into(), (ROUND.get(), Cloud { state, shared: true }));
        says(Some(Local));
        assert_eq!(text(p, &e(ARCHIVE)), "K dispozici na tomto zařízení, Sdíleno");
        // Freed since: the listing knows.
        assert_eq!(of(p, &e(OFFLINE)), Cloud { state: Some(Online), shared: true });
        says(Some(Online));
        assert_eq!(of(p, &e(ARCHIVE)).state, None, "downloaded since");
        says(Some(Error));
        assert_eq!(of(p, &e(OFFLINE)).state, Some(Error));
    }

    /// A client that is paused has files waiting for days: only those are asked about again and again.
    #[test]
    fn only_what_is_on_its_way_is_asked_about_again() {
        let all = [Local, Waits, Error, Syncs, Online].map(|s| (PathBuf::from(format!("{s:?}")), s));
        map().extend(all.iter().map(|(p, s)| (p.clone(), (ROUND.get(), Cloud { state: Some(*s), shared: false }))));
        again();
        assert_eq!(all.map(|(p, _)| map()[&p].0 == ROUND.get()), [true, false, true, false, true]);
    }

    /// A list sorted or filtered by the state needs it of what is not on screen, too.
    #[test]
    fn states_off_the_screen_are_asked_about_anew() {
        let dir = Path::new(r"C:\fm-mrak-stavy");
        let (p, e) = (dir.join("a.txt"), crate::app::tests::test_entry("a.txt"));
        let mut app = App::new(crate::app::Loc::Folder(dir.into()));
        let t = app.tab_mut();
        (t.view, t.sort, t.entries, t.loading) = (crate::app::View::List, fsys::SortKey::Media(crate::media::Prop::Cloud), vec![e.clone()], false);
        let says = |app: &mut App, state| {
            // (Another test may have the real ones looked up.)
            ROOTS.lock().unwrap().push(lower(dir));
            map().insert(p.clone(), (ROUND.get(), Cloud { state: Some(state), shared: false }));
            crate::media::ask(app);
            assert!(!missing(&p, &e) && crate::media::whole(app), "all is known");
        };
        says(&mut app, Local);
        again();
        assert!(!missing(&p, &e));
        map().insert(p.clone(), (ROUND.get(), Cloud { state: Some(Syncs), shared: false }));
        again();
        assert!(missing(&p, &e) && !crate::media::whole(&app), "it may be done by now");
        says(&mut app, Local);
        app.ask_again();
        assert!(missing(&p, &e), "F5");
        says(&mut app, Local);
        crate::viewstore::enter(app.tab_mut(), false);
        assert!(missing(&p, &e), "opened anew");
    }

    #[test]
    fn a_list_is_put_in_order_only_for_another_state() {
        let p = PathBuf::from(r"C:\fm-mrak-poradi\a.txt");
        let says = |s| {
            learned(vec![(p.clone(), Cloud { state: Some(s), shared: false })], 1);
            crate::media::due()
        };
        assert_eq!([Waits, Waits, Waits, Local, Local].map(says), [true, false, false, true, false]);
    }

    #[test]
    fn only_the_folders_of_sync_clients_are_asked_about() {
        let asked = [r"C:\MRAK\a\b.txt", r"C:\Mrak 2\a.txt", r"C:\jinde\a.txt", r"C:\Mrak"].map(|p| inside(&[r"c:\mrak".into()], Path::new(p)));
        assert_eq!(asked, [true, false, false, false]);
    }

    /// The states as Windows packs them, and a plain file, of which it says nothing.
    #[test]
    fn states_come_out_of_the_property_store() {
        let _ = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
        let packed = |n: u32| unsafe {
            let s: IPersistSerializedPropStorage = CoCreateInstance(&InMemoryPropertyStore, None, CLSCTX_INPROC_SERVER).unwrap();
            let store: IPropertyStore = s.cast().unwrap();
            store.SetValue(&STATE, &PROPVARIANT::from(n)).unwrap();
            store.SetValue(&SHARES, &InitPropVariantFromStringVector(Some(&[windows::core::w!("Private"), windows::core::w!("Shared")])).unwrap()).unwrap();
            let (mut b, mut size) = (std::ptr::null_mut(), 0);
            s.GetPropertyStorage(&mut b, &mut size).unwrap();
            let mut v = PROPVARIANT::default();
            let a = &mut v.Anonymous.Anonymous;
            a.vt = VT_BLOB;
            // (Freed with the value.)
            a.Anonymous.blob = windows::Win32::System::Com::BLOB { cbSize: size, pBlobData: b.cast() };
            told(&unpacked(&v).unwrap())
        };
        assert_eq!([1, 2, 3, 4, 5, 6, 7, 8, 9, 10].map(|n| packed(n).state.unwrap()), [Online, Local, Always, Waits, Waits, Syncs, Error, Warning, Excluded, Waits]);
        assert_eq!(packed(0), Cloud { state: None, shared: true });
        let p = std::env::temp_dir().join(format!("fm-cloud-{}.txt", std::process::id()));
        std::fs::write(&p, "x").unwrap();
        assert_eq!(read(&p), NONE);
        std::fs::remove_file(&p).unwrap();
    }
}
