//! Thumbnails and large icons via IShellItemImageFactory on background STA threads (`pool`).
//!
//! Cloud placeholders only get what is already in the thumbnail cache, or an icon; their content
//! is never read. Results come back as WM_APP_THUMB and are kept within a memory budget.
use crate::fsys::wide;
use crate::pool::Pool;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ffi::c_void,
    path::PathBuf,
    rc::Rc,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Direct2D::ID2D1Bitmap, Gdi::*},
        UI::{Shell::*, WindowsAndMessaging::*},
    },
    core::*,
};

const BUDGET: usize = 96 << 20;
const MAX_QUEUE: usize = 400;
const MAX_MISSES: usize = 4096;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Key {
    pub path: PathBuf,
    pub px: u32,
    pub mtime: u64,
    /// The shell's icon stands in when there is no thumbnail; false where fm draws its own.
    pub icon: bool,
    /// An online-only file: only the thumbnail cache is asked. Part of the key, so a miss is
    /// asked again once the file is downloaded.
    pub placeholder: bool,
}

pub struct Res {
    key: Key,
    img: Option<Img>,
    /// The drive did not answer: asked again after the next change instead of counting as a miss.
    unavailable: bool,
}

pub struct Img {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
    /// A real thumbnail (photo, document page) rather than an icon.
    pub thumb: bool,
}

enum Slot {
    /// When it was asked for last, and by which window (its device context).
    Pending(u64, usize),
    Ready(Rc<Img>, u64),
    Failed,
    /// Failed for now: `refresh` forgets it.
    Unavailable,
}

struct State {
    pool: Option<Pool<Key, (Option<Img>, bool)>>,
    slots: HashMap<Key, Slot>,
    bitmaps: HashMap<(usize, Key), ID2D1Bitmap>,
    /// Pixels held by the Ready slots; `put` keeps it exact.
    bytes: usize,
    tick: u64,
    /// The tick at the end of the last frame.
    frame: u64,
    /// Files whose provider ran over the limit, with the time they were changed: not asked again
    /// in any size until they change.
    stuck: HashSet<(PathBuf, u64)>,
}

thread_local! {
    static S: RefCell<State> = RefCell::new(State {
        pool: None,
        slots: HashMap::new(),
        bitmaps: HashMap::new(),
        bytes: 0,
        tick: 0,
        frame: 0,
        stuck: HashSet::new(),
    });
}

impl State {
    /// The only way a slot changes, so that `bytes` stays the sum of what is held.
    fn put(&mut self, key: Key, slot: Slot) {
        if let Slot::Ready(img, _) = &slot {
            self.bytes += img.data.len();
        }
        let old = self.slots.insert(key.clone(), slot);
        self.dropped(&key, old);
    }

    fn take(&mut self, key: &Key) {
        let old = self.slots.remove(key);
        self.dropped(key, old);
    }

    /// The window `dc` draws where this belongs. True when it is on its way from now on.
    fn ask(&mut self, key: Key, dc: usize) -> bool {
        match self.slots.get_mut(&key) {
            Some(Slot::Pending(asked, by)) => {
                (*asked, *by) = (self.tick, dc);
                return false;
            }
            Some(_) => return false,
            None if self.stuck.contains(&(key.path.clone(), key.mtime)) => return false,
            None => {}
        }
        self.put(key.clone(), Slot::Pending(self.tick, dc));
        let p = self.pool.get_or_insert_with(|| pool(crate::win::hub()));
        if let Some(old) = p.push(key, MAX_QUEUE) {
            self.take(&old);
        }
        true
    }

    fn dropped(&mut self, key: &Key, old: Option<Slot>) {
        if let Some(Slot::Ready(img, _)) = old {
            self.bytes -= img.data.len();
            self.bitmaps.retain(|k, _| k.1 != *key);
        }
        debug_assert_eq!(self.bytes, self.slots.values().map(|s| if let Slot::Ready(i, _) = s { i.data.len() } else { 0 }).sum::<usize>());
    }
}

fn pool(hub: HWND) -> Pool<Key, (Option<Img>, bool)> {
    let h = hub.0 as usize;
    let work = |k: &Key| {
        if crate::fsys::hung(&k.path) {
            return (None, true);
        }
        if let Some(why) = crate::links::barred(&k.path) {
            return (None, why == crate::preview::NO_DRIVE);
        }
        (load(&k.path, k.px, k.placeholder, k.icon), false)
    };
    Pool::new(2, |k| k.path.as_path(), work, move |key, (img, unavailable)| unsafe {
        let res = Box::into_raw(Box::new(Res { key, img, unavailable }));
        if PostMessageW(Some(HWND(h as *mut c_void)), crate::win::WM_APP_THUMB, WPARAM(0), LPARAM(res as isize)).is_err() {
            drop(Box::from_raw(res));
        }
    })
}

/// Gives up thumbnails that take too long (a hub timer asks while any is under way). True while
/// there is something to watch.
pub fn watch() -> bool {
    S.with(|s| {
        let mut s = s.borrow_mut();
        let Some(p) = &s.pool else { return false };
        let late = p.give_up(crate::pool::LIMIT);
        let busy = !p.idle();
        for k in late {
            crate::prefs::log(&format!("thumbnail given up after {} s: {}", crate::pool::LIMIT.as_secs(), k.path.extension().unwrap_or_default().to_string_lossy()));
            s.stuck.insert((k.path.clone(), k.mtime));
            s.put(k, Slot::Failed);
        }
        busy
    })
}

/// Bucketed pixel size so nearby zoom levels share images.
pub fn bucket(px: f32) -> u32 {
    let px = px.ceil() as u32;
    [48, 64, 96, 128, 160, 192, 256, 384, 512, 768, 1024, 1600].into_iter().find(|&b| b >= px).unwrap_or(1600)
}

/// The image for `path` at `dip` size, or None while it loads (the caller draws the icon).
/// `own`: fm draws this item's icon, so only a real thumbnail is wanted.
/// Returns (bitmap, width DIP, height DIP, is_thumbnail).
pub fn image(c: &crate::gfx::Canvas, path: &std::path::Path, mtime: u64, attrs: u32, dip: f32, own: bool) -> Option<(ID2D1Bitmap, f32, f32, bool)> {
    if crate::win::hub().is_invalid() {
        // Offscreen renders load synchronously so the PNG shows the final state.
        let key = Key { path: path.to_path_buf(), px: bucket(dip * c.scale), mtime, icon: !own, placeholder: fm_fs::attrs::is_cloud_placeholder(attrs) };
        let img = S.with(|s| match s.borrow().slots.get(&key) {
            Some(Slot::Ready(img, _)) => Some(img.clone()),
            _ => None,
        });
        let img = match img {
            Some(i) => i,
            None => {
                let i = Rc::new(load(path, key.px, fm_fs::attrs::is_cloud_placeholder(attrs), key.icon)?);
                S.with(|s| s.borrow_mut().put(key, Slot::Ready(i.clone(), 0)));
                i
            }
        };
        let bmp = c.bitmap_from_bgra(img.w, img.h, &img.data)?;
        return Some((bmp, img.w as f32 / c.scale, img.h as f32 / c.scale, img.thumb));
    }
    let key = Key { path: path.to_path_buf(), px: bucket(dip * c.scale), mtime, icon: !own, placeholder: fm_fs::attrs::is_cloud_placeholder(attrs) };
    let dc = c.dc.as_raw() as usize;
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.tick += 1;
        let tick = s.tick;
        match s.slots.get_mut(&key) {
            Some(Slot::Ready(img, used)) => {
                *used = tick;
                let img = img.clone();
                let bmp = match s.bitmaps.get(&(dc, key.clone())) {
                    Some(b) => b.clone(),
                    None => {
                        let b = c.bitmap_from_bgra(img.w, img.h, &img.data)?;
                        s.bitmaps.insert((dc, key.clone()), b.clone());
                        b
                    }
                };
                Some((bmp, img.w as f32 / c.scale, img.h as f32 / c.scale, img.thumb))
            }
            _ => {
                if s.ask(key, dc) {
                    crate::win::watch_pools();
                }
                None
            }
        }
    })
}

/// The window with this device context has drawn a frame: what waits and was not asked for in it is not
/// on screen any more, and each picture that comes has every window drawn again.
pub fn drawn(dc: usize) {
    S.with(|s| {
        let State { pool, slots, tick, frame, .. } = &mut *s.borrow_mut();
        let before = std::mem::replace(frame, *tick);
        let Some(p) = pool else { return };
        for k in p.withdraw(|k| matches!(slots.get(k), Some(&Slot::Pending(asked, by)) if by == dc && asked <= before)) {
            slots.remove(&k);
        }
    });
}

/// `image` for the same found no real thumbnail, and none is on its way.
pub fn none(c: &crate::gfx::Canvas, path: &std::path::Path, mtime: u64, attrs: u32, dip: f32, own: bool) -> bool {
    if crate::win::hub().is_invalid() {
        return image(c, path, mtime, attrs, dip, own).is_none_or(|i| !i.3);
    }
    let key = Key { path: path.to_path_buf(), px: bucket(dip * c.scale), mtime, icon: !own, placeholder: fm_fs::attrs::is_cloud_placeholder(attrs) };
    S.with(|s| match s.borrow().slots.get(&key) {
        Some(Slot::Failed) => true,
        Some(Slot::Ready(img, _)) => !img.thumb,
        _ => false,
    })
}

pub fn arrived(_w: WPARAM, l: LPARAM) {
    let res = unsafe { Box::from_raw(l.0 as *mut Res) };
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.tick += 1;
        let tick = s.tick;
        let slot = match res.img {
            Some(img) => Slot::Ready(Rc::new(img), tick),
            None if res.unavailable => Slot::Unavailable,
            None => Slot::Failed,
        };
        s.put(res.key, slot);
        if s.bytes > BUDGET {
            evict(&mut s);
        }
    });
}

fn evict(s: &mut State) {
    let mut ready: Vec<(u64, Key)> = s
        .slots
        .iter()
        .filter_map(|(k, v)| match v {
            Slot::Ready(_, used) => Some((*used, k.clone())),
            _ => None,
        })
        .collect();
    ready.sort_by_key(|r| r.0);
    for (_, k) in ready {
        // Little at a time: what is on screen can take most of the budget on a large monitor, and
        // must not be thrown out to be asked for again.
        if s.bytes <= BUDGET / 8 * 7 {
            break;
        }
        s.take(&k);
    }
}

/// Folder changed: drop failed lookups so they are retried. What is under way stays marked, or it
/// would be asked for twice.
pub fn refresh() {
    // A file without a thumbnail that fm draws itself stays a miss: its key carries the mtime and
    // the online-only state, so a changed or downloaded file is asked again anyway. Misses are
    // kept up to MAX_MISSES (each new mtime of a growing log adds one), then all asked again.
    // shortcut: a thumbnail provider installed while fm runs is seen at the next bound or restart.
    S.with(|s| {
        let mut s = s.borrow_mut();
        let misses = s.slots.iter().filter(|(k, v)| !k.icon && matches!(v, Slot::Failed)).count();
        let keep = misses <= MAX_MISSES;
        // An online-only file's miss only means "not in the thumbnail cache yet" (Explorer may
        // fill it); that lookup never downloads, so it is asked again.
        s.slots.retain(|k, v| matches!(v, Slot::Ready(..) | Slot::Pending(..)) || (keep && !k.icon && !k.placeholder && matches!(v, Slot::Failed)));
    });
}

/// These files have other pictures now, and their times may not say so: asked for again in every size.
/// All in one pass, for there may be thousands of both.
pub fn forget(paths: &HashSet<&std::path::Path>) {
    S.with(|s| {
        let State { slots, bitmaps, bytes, stuck, .. } = &mut *s.borrow_mut();
        slots.retain(|k, v| {
            let gone = paths.contains(&*k.path);
            if let (true, Slot::Ready(img, _)) = (gone, v) {
                *bytes -= img.data.len();
            }
            !gone
        });
        bitmaps.retain(|k, _| !paths.contains(&*k.1.path));
        stuck.retain(|k| !paths.contains(&*k.0));
    });
}

/// A window closed or lost its device: its bitmaps, by its device context.
pub fn forget_dc(dc: usize) {
    S.with(|s| s.borrow_mut().bitmaps.retain(|k, _| k.0 != dc));
}

fn load(path: &std::path::Path, px: u32, placeholder: bool, icon: bool) -> Option<Img> {
    crate::pool::maybe_fake_stuck(path);
    unsafe {
        let w = wide(&path.to_string_lossy());
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None).ok()?;
        let size = SIZE { cx: px as i32, cy: px as i32 };
        let thumb_flags = if placeholder { SIIGBF_THUMBNAILONLY | SIIGBF_INCACHEONLY } else { SIIGBF_THUMBNAILONLY };
        if let Ok(h) = item.GetImage(size, thumb_flags) {
            let img = pixels(h, true);
            let _ = DeleteObject(h.into());
            if img.is_some() {
                return img;
            }
        }
        if !icon {
            return None;
        }
        let h = item.GetImage(size, SIIGBF_ICONONLY).ok()?;
        let img = pixels(h, false);
        let _ = DeleteObject(h.into());
        img
    }
}

/// Reads a 32-bpp HBITMAP as premultiplied BGRA, top-down.
fn pixels(h: HBITMAP, thumb: bool) -> Option<Img> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(h.into(), std::mem::size_of::<BITMAP>() as i32, Some((&mut bm as *mut BITMAP).cast())) == 0 {
            return None;
        }
        let (w, hgt) = (bm.bmWidth as u32, bm.bmHeight.unsigned_abs());
        if w == 0 || hgt == 0 {
            return None;
        }
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(hgt as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut data = vec![0u8; (w * hgt * 4) as usize];
        let dc = GetDC(None);
        let n = GetDIBits(dc, h, 0, hgt, Some(data.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if n == 0 {
            return None;
        }
        fix_alpha(&mut data);
        Some(Img { w, h: hgt, data, thumb })
    }
}

/// Shell bitmaps come either without alpha (all 0: opaque photo) or with straight alpha.
fn fix_alpha(data: &mut [u8]) {
    if data.chunks_exact(4).all(|p| p[3] == 0) {
        data.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        return;
    }
    let straight = data.chunks_exact(4).any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]);
    if straight {
        for p in data.chunks_exact_mut(4) {
            let a = p[3] as u32;
            for c in &mut p[..3] {
                *c = ((*c as u32 * a + 127) / 255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

    fn key(name: &str, px: u32) -> Key {
        Key { path: name.into(), px, mtime: 1, icon: false, placeholder: false }
    }

    fn arrive(key: Key, bytes: usize) {
        let img = Some(Img { w: 1, h: 1, data: vec![0; bytes], thumb: true });
        arrived(WPARAM(0), LPARAM(Box::into_raw(Box::new(Res { key, img, unavailable: false })) as isize));
    }

    /// (bytes counted, bytes held, slots)
    fn held() -> (usize, usize, usize) {
        S.with(|s| {
            let s = s.borrow();
            (s.bytes, s.slots.values().map(|v| if let Slot::Ready(i, _) = v { i.data.len() } else { 0 }).sum(), s.slots.len())
        })
    }

    #[test]
    fn memory_is_counted_exactly() {
        // The same picture arriving again (asked twice across a refresh) replaces, not adds.
        for _ in 0..200 {
            arrive(key("a", 64), 1 << 20);
        }
        assert_eq!(held(), (1 << 20, 1 << 20, 1));
        // Over the budget only the oldest go, and most of it stays.
        for i in 0..200 {
            arrive(key(&format!("b{i}"), 64), 1 << 20);
        }
        let (counted, real, n) = held();
        assert_eq!(counted, real);
        assert!(counted <= BUDGET && counted > BUDGET / 2 && n > 60, "{counted} in {n}");
        S.with(|s| assert!(s.borrow().slots.contains_key(&key("b199", 64)) && !s.borrow().slots.contains_key(&key("a", 64))));
    }

    #[test]
    fn a_refresh_does_not_ask_twice() {
        S.with(|s| {
            let mut s = s.borrow_mut();
            s.put(key("pending", 64), Slot::Pending(0, 0));
            s.put(key("offline", 64), Slot::Unavailable);
            s.put(key("none", 64), Slot::Failed);
        });
        refresh();
        S.with(|s| {
            let s = s.borrow();
            assert!(matches!(s.slots.get(&key("pending", 64)), Some(Slot::Pending(..))));
            assert!(!s.slots.contains_key(&key("offline", 64)), "an unavailable drive is asked again");
            assert!(s.slots.contains_key(&key("none", 64)));
        });
    }

    /// Fast scrolling passes hundreds of rows: they are not worked off once nobody sees them.
    #[test]
    fn what_is_not_on_screen_any_more_is_not_waited_for() {
        let (go, gate) = std::sync::mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(gate);
        let (began, begun) = std::sync::mpsc::channel();
        let work = move |k: &Key| {
            began.send(k.path.clone()).unwrap();
            let _ = gate.lock().unwrap().recv();
            (None, false)
        };
        S.with(|s| s.borrow_mut().pool = Some(Pool::new(1, |k: &Key| k.path.as_path(), work, |_, _| ())));
        let frame = |dc: usize, names: &[&str]| {
            for n in names {
                S.with(|s| {
                    let mut s = s.borrow_mut();
                    s.tick += 1;
                    s.ask(key(n, 64), dc);
                });
            }
            drawn(dc);
            let mut v: Vec<String> = S.with(|s| s.borrow().slots.keys().map(|k| k.path.to_string_lossy().into_owned()).collect());
            v.sort();
            v.join(" ")
        };
        assert_eq!(frame(1, &["a"]), "a");
        assert_eq!(begun.recv().unwrap(), PathBuf::from("a"));
        assert_eq!(frame(1, &["b", "c"]), "a b c");
        assert_eq!(frame(2, &["g"]), "a b c g");
        // What is under way comes; the other window still shows its row.
        assert_eq!(frame(1, &["c", "d"]), "a c d g");
        // Back again.
        assert_eq!(frame(1, &["b", "c"]), "a b c g");
        drop(go);
        assert_eq!([(); 3].map(|_| begun.recv().unwrap().to_string_lossy().into_owned()), ["b", "g", "c"]);
        S.with(|s| s.borrow_mut().pool = None);
    }

    #[test]
    fn a_turned_picture_is_asked_for_again() {
        arrive(key("turned", 64), 100);
        arrive(key("turned", 256), 100);
        arrive(key("other", 64), 100);
        S.with(|s| s.borrow_mut().stuck.extend([("turned".into(), 1), ("other".into(), 1)]));
        forget(&HashSet::from([std::path::Path::new("turned"), std::path::Path::new("nowhere")]));
        assert_eq!(held(), (100, 100, 1));
        S.with(|s| assert_eq!(s.borrow().stuck, HashSet::from([("other".into(), 1)])));
    }

    #[test]
    fn a_long_path_gets_its_thumbnail() {
        let dir = std::env::temp_dir().join(format!("fm-test-long-{}", std::process::id()));
        let deep = (0..12).fold(dir.clone(), |d, i| d.join(format!("slozka s dlouhym jmenem {i:02}")));
        std::fs::create_dir_all(&deep).unwrap();
        let png = deep.join("obrazek.png");
        std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/wizard-small-100.png"), &png).unwrap();
        assert!(png.as_os_str().len() > 300);
        let img = std::thread::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            load(&png, 64, false, false).map(|i| (i.w, i.thumb))
        });
        let img = img.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(img.is_some_and(|(w, thumb)| w > 0 && thumb), "{img:?}");
    }

    #[test]
    fn alpha_fixups() {
        let mut opaque = vec![10, 20, 30, 0, 40, 50, 60, 0];
        fix_alpha(&mut opaque);
        assert_eq!(opaque, vec![10, 20, 30, 255, 40, 50, 60, 255]);
        let mut straight = vec![255, 255, 255, 128, 0, 0, 0, 0];
        fix_alpha(&mut straight);
        assert_eq!(straight[..4], [128, 128, 128, 128]);
        let mut pre = vec![100, 100, 100, 128];
        fix_alpha(&mut pre);
        assert_eq!(pre, vec![100, 100, 100, 128]);
        assert_eq!(bucket(60.0), 64);
        assert_eq!(bucket(5000.0), 1600);
    }
}
