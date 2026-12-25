//! Shell icons (the user's real Windows icons) as Direct2D bitmaps.
//!
//! Icons are looked up by extension with SHGFI_USEFILEATTRIBUTES, which never touches the file.
//! Only local, non-placeholder items whose icon lives in the file itself (exe, lnk, ico, folders
//! customized by desktop.ini) are asked for by path. That can wait for a disk or a server, so it
//! runs in a pool and the general icon stands in until the answer comes (`Icon::settled`).
use crate::fsys::{Entry, wide};
use crate::gfx::Canvas;
use crate::pool::Pool;
use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        Graphics::{Direct2D::*, Imaging::*},
        Storage::FileSystem::*,
        UI::{Controls::*, Shell::*, WindowsAndMessaging::*},
    },
    core::*,
};

const PER_FILE_EXT: &[&str] = &["exe", "lnk", "ico", "url", "scr", "cpl", "msc", "appref-ms"];

struct Pixels {
    w: u32,
    h: u32,
    data: Vec<u8>,
}

/// What is asked of the shell off the UI thread.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Ask {
    /// Path, folder, changed: an updated program is asked again.
    Path(PathBuf, bool, u64),
    Shell(crate::shellns::ShellId),
}

/// Answers kept; past it all are asked again (fm stays resident).
const MAX_KNOWN: usize = 8192;
const MAX_QUEUE: usize = 400;
/// The answer to an `Ask` (hub): lparam = a boxed (Ask, index).
pub const WM_APP_ICON: u32 = WM_APP + 65;

#[derive(Default)]
struct Lookups {
    pool: Option<Pool<Ask, i32>>,
    /// None while under way.
    known: HashMap<Ask, Option<i32>>,
}

thread_local! {
    static LOOKUPS: RefCell<Lookups> = RefCell::default();
}

/// An index in the system image list. Not `settled`: a stand-in while the shell is asked, not to
/// be remembered by the caller.
#[derive(Clone, Copy)]
pub struct Icon {
    pub index: i32,
    pub settled: bool,
}

pub fn settled(index: i32) -> Icon {
    Icon { index, settled: true }
}

/// The answer when it is known, else None and the shell is asked. Offscreen renders and tests
/// have no message loop: they wait for it.
fn look_up(ask: Ask) -> Option<i32> {
    LOOKUPS.with(|l| {
        let mut l = l.borrow_mut();
        if let Some(i) = l.known.get(&ask) {
            return *i;
        }
        // Asked again once the drive answers.
        if matches!(&ask, Ask::Path(p, ..) if crate::fsys::hung(p)) {
            return None;
        }
        if l.known.len() >= MAX_KNOWN {
            l.known.retain(|_, i| i.is_none());
        }
        let hub = crate::win::hub();
        if hub.is_invalid() {
            let i = answer(&ask);
            l.known.insert(ask, Some(i));
            return Some(i);
        }
        l.known.insert(ask.clone(), None);
        let p = l.pool.get_or_insert_with(|| {
            let h = hub.0 as usize;
            Pool::new(2, path_of, answer, move |ask, i| unsafe {
                let r = Box::into_raw(Box::new((ask, i)));
                if PostMessageW(Some(HWND(h as *mut _)), WM_APP_ICON, WPARAM(0), LPARAM(r as isize)).is_err() {
                    drop(Box::from_raw(r));
                }
            })
        });
        if let Some(old) = p.push(ask, MAX_QUEUE) {
            l.known.remove(&old);
        }
        crate::win::watch_pools();
        None
    })
}

fn path_of(a: &Ask) -> &Path {
    match a {
        Ask::Path(p, ..) => p,
        Ask::Shell(_) => Path::new(""),
    }
}

fn answer(a: &Ask) -> i32 {
    match a {
        Ask::Path(p, ..) if crate::links::barred(p).is_some() => -1,
        Ask::Path(p, is_dir, _) => {
            crate::pool::maybe_fake_stuck(p);
            sys_index(&p.to_string_lossy(), *is_dir, false)
        }
        Ask::Shell(id) => crate::shellns::icon_index(id),
    }
}

/// WM_APP_ICON in the hub.
pub fn arrived(l: LPARAM) {
    let (ask, i) = *unsafe { Box::from_raw(l.0 as *mut (Ask, i32)) };
    LOOKUPS.with(|l| {
        let mut l = l.borrow_mut();
        match &ask {
            Ask::Path(p, ..) if i < 0 && crate::fsys::hung(p) => l.known.remove(&ask),
            _ => l.known.insert(ask, Some(i)),
        }
    });
}

/// Gives up lookups that take too long; the stand-in stays. True while any is under way.
pub fn watch() -> bool {
    LOOKUPS.with(|l| {
        let mut l = l.borrow_mut();
        let Some(p) = &l.pool else { return false };
        let late = p.give_up(crate::pool::LIMIT);
        let busy = !p.idle();
        for a in late {
            l.known.insert(a, Some(-1));
        }
        busy
    })
}

#[derive(Default)]
pub struct Icons {
    by_ext: HashMap<String, i32>,
    lists: Vec<(i32, u32)>, // (SHIL_*, px)
    pixels: HashMap<(i32, i32), Option<Rc<Pixels>>>,
    bitmaps: HashMap<(usize, i32, i32), ID2D1Bitmap>,
}

impl Icons {
    pub fn new() -> Icons {
        let mut lists = Vec::new();
        for id in [SHIL_SMALL, SHIL_LARGE, SHIL_EXTRALARGE, SHIL_JUMBO] {
            if let Ok(il) = unsafe { SHGetImageList::<IImageList>(id as i32) } {
                let (mut cx, mut cy) = (0, 0);
                if unsafe { il.GetIconSize(&mut cx, &mut cy) }.is_ok() {
                    lists.push((id as i32, cx as u32));
                }
            }
        }
        lists.sort_by_key(|l| l.1);
        Icons {
            lists,
            ..Default::default()
        }
    }

    /// System image list index for an entry in `dir`.
    pub fn index(&mut self, dir: &Path, e: &Entry) -> Icon {
        let ext = e.ext().to_ascii_lowercase();
        let per_file = !e.is_placeholder()
            && ((e.is_dir && e.attrs & (FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_SYSTEM.0) != 0)
                || (!e.is_dir && PER_FILE_EXT.contains(&ext.as_str())));
        let asked = if per_file { look_up(Ask::Path(e.path_in(dir), e.is_dir, e.modified)) } else { Some(-1) };
        match asked {
            Some(i) if i >= 0 => settled(i),
            // -1: nothing of its own, or the shell could not say.
            _ => Icon { index: if e.is_dir { self.folder_index() } else { self.ext_index(ext) }, settled: asked.is_some() },
        }
    }

    fn ext_index(&mut self, ext: String) -> i32 {
        if let Some(&i) = self.by_ext.get(&ext) {
            return i;
        }
        let i = sys_index(&format!("x.{ext}"), false, true);
        self.by_ext.insert(ext, i);
        i
    }

    /// The plain folder's index (a folder without its own desktop.ini icon).
    pub fn folder_index(&mut self) -> i32 {
        let key = "\u{1}dir".to_string();
        if let Some(&i) = self.by_ext.get(&key) {
            return i;
        }
        let i = sys_index("folder", true, true);
        self.by_ext.insert(key, i);
        i
    }

    /// Index for a shell item without a file-system path (a network computer, a phone).
    pub fn index_for_shell(&mut self, id: &crate::shellns::ShellId, e: &Entry) -> Icon {
        match look_up(Ask::Shell(id.clone())) {
            Some(i) => settled(i),
            None => Icon { index: if e.is_dir { self.folder_index() } else { self.ext_index(e.ext().to_ascii_lowercase()) }, settled: false },
        }
    }

    /// Index for a path (drives, the current folder).
    pub fn index_for_path(&mut self, p: &Path) -> Icon {
        match crate::fsys::root_icon(p) {
            Some(crate::fsys::RootIcon::Done(i)) if i >= 0 => return settled(i),
            // Still probing, or the probe got no icon (a dead drive).
            Some(_) => return settled(sys_index(&p.to_string_lossy(), true, true)),
            None => {}
        }
        match look_up(Ask::Path(p.to_path_buf(), true, 0)) {
            Some(i) if i >= 0 => settled(i),
            asked => Icon { index: self.folder_index(), settled: asked.is_some() },
        }
    }

    /// Draws icon `index` into `r` (DIPs), picking the image list closest to the physical size.
    pub fn draw(&mut self, c: &mut Canvas, index: i32, r: crate::geom::Rect, opacity: f32) {
        if index < 0 {
            return;
        }
        let px = (r.w * c.scale).round() as u32;
        let list = self
            .lists
            .iter()
            .find(|l| l.1 >= px)
            .or(self.lists.last())
            .map(|l| l.0)
            .unwrap_or(SHIL_SMALL as i32);
        let dc_key = c.dc.as_raw() as usize;
        let key = (dc_key, list, index);
        if !self.bitmaps.contains_key(&key) {
            let px = self
                .pixels
                .entry((list, index))
                .or_insert_with(|| icon_pixels(list, index).map(Rc::new))
                .clone();
            let Some(px) = px else { return };
            let Some(bmp) = c.bitmap_from_bgra(px.w, px.h, &px.data) else {
                return;
            };
            self.bitmaps.insert(key, bmp);
        }
        let bmp = &self.bitmaps[&key];
        // Snap to whole pixels so small icons stay crisp.
        let r = r.snap(c.scale);
        c.bitmap(bmp, r, opacity);
    }

    /// Drops bitmaps of a device that went away (or of an offscreen PNG target).
    pub fn forget_device(&mut self, dc: usize) {
        self.bitmaps.retain(|k, _| k.0 != dc);
    }
}

fn sys_index(path: &str, is_dir: bool, by_attrs: bool) -> i32 {
    let mut info = SHFILEINFOW::default();
    let w = wide(path);
    let mut flags = SHGFI_SYSICONINDEX;
    if by_attrs {
        flags |= SHGFI_USEFILEATTRIBUTES;
    }
    let attrs = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let r = unsafe {
        SHGetFileInfoW(
            PCWSTR(w.as_ptr()),
            attrs,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        )
    };
    if r == 0 { -1 } else { info.iIcon }
}

fn icon_pixels(list: i32, index: i32) -> Option<Pixels> {
    unsafe {
        let il: IImageList = SHGetImageList(list).ok()?;
        let hicon = il.GetIcon(index, ILD_TRANSPARENT.0).ok()?;
        let wic: IWICImagingFactory = windows::Win32::System::Com::CoCreateInstance(
            &CLSID_WICImagingFactory,
            None,
            windows::Win32::System::Com::CLSCTX_INPROC_SERVER,
        )
        .ok()?;
        let src = wic.CreateBitmapFromHICON(hicon);
        let _ = DestroyIcon(hicon);
        let src = src.ok()?;
        let conv = wic.CreateFormatConverter().ok()?;
        conv.Initialize(
            &src,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .ok()?;
        let (mut w, mut h) = (0, 0);
        conv.GetSize(&mut w, &mut h).ok()?;
        let mut data = vec![0u8; (w * h * 4) as usize];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut data).ok()?;
        Some(Pixels { w, h, data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_program_is_asked_again_and_the_cache_is_bounded() {
        let dir = std::env::temp_dir();
        let mut e = crate::fsys::entry_of(&std::env::current_exe().unwrap()).unwrap();
        e.full = None;
        e.name = "fm-no-such-program.exe".into();
        let mut icons = Icons::new();
        let by_ext = icons.ext_index("exe".into());
        assert_eq!((icons.index(&dir, &e).index, icons.index(&dir, &e).settled), (by_ext, true), "no such file: the general icon");
        let n = || LOOKUPS.with(|l| l.borrow().known.len());
        assert_eq!(n(), 1);
        e.modified += 1;
        icons.index(&dir, &e);
        assert_eq!(n(), 2);
        LOOKUPS.with(|l| {
            let mut l = l.borrow_mut();
            for i in 0..MAX_KNOWN as u64 {
                l.known.insert(Ask::Path("x".into(), false, i), Some(0));
            }
        });
        e.modified += 1;
        icons.index(&dir, &e);
        assert_eq!(n(), 1);
    }
}
