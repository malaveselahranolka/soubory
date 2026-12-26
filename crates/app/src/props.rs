//! Any property Windows knows of a file as a column of the list (Další… in the header's menu):
//! authors, the owner, a file's version, pages. Their names and texts are Windows' own, in the
//! user's language. When a file is read, and which never are, is in media.rs.
use crate::fsys;
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::*;
use windows::Win32::System::Variant::PSTF_UTC;
use windows::Win32::UI::Shell::PropertiesSystem::*;
use windows::core::{GUID, Interface, PCWSTR, PWSTR};

/// How its values sort.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sort {
    Text,
    Number,
    /// By a number, shown as a word (Hodnocení, Ano).
    Grade,
    Date,
}

struct Told {
    key: PROPERTYKEY,
    title: &'static str,
    sort: Sort,
}

/// Its name in Windows, as kept in views.txt; the rest once it is asked for. None: this computer
/// does not know it (any more).
struct One {
    id: &'static str,
    told: OnceLock<Option<Told>>,
}

/// Those met so far. A column has the number of its place here for this run of fm.
static MET: Mutex<Vec<&'static One>> = Mutex::new(Vec::new());

/// The property by its name, "System.Author". None for what cannot be one.
pub fn by_id(id: &str) -> Option<u16> {
    fits(id).then(|| met(id, OnceLock::new()))
}

/// It goes into a line of views.txt as it is.
fn fits(id: &str) -> bool {
    id.contains('.') && id.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

fn met(id: &str, told: OnceLock<Option<Told>>) -> u16 {
    let mut v = MET.lock().unwrap_or_else(|e| e.into_inner());
    v.iter().position(|o| o.id == id).unwrap_or_else(|| {
        v.push(Box::leak(Box::new(One { id: id.to_string().leak(), told })));
        v.len() - 1
    }) as u16
}

fn one(i: u16) -> &'static One {
    MET.lock().unwrap_or_else(|e| e.into_inner())[i as usize]
}

fn told(i: u16) -> Option<&'static Told> {
    let o = one(i);
    o.told.get_or_init(|| {
        let w = fsys::wide(o.id);
        tell(&got::<IPropertyDescription>(|iid, out| unsafe { PSGetPropertyDescriptionByName(PCWSTR(w.as_ptr()), iid, out) })?).map(|t| t.1)
    }).as_ref()
}

fn got<T: Interface>(ask: impl FnOnce(*const GUID, *mut *mut std::ffi::c_void) -> windows::core::Result<()>) -> Option<T> {
    let mut p = std::ptr::null_mut();
    ask(&T::IID, &mut p).ok()?;
    (!p.is_null()).then(|| unsafe { T::from_raw(p) })
}

fn taken(s: windows::core::Result<PWSTR>) -> Option<String> {
    let s = s.ok().filter(|s| !s.is_null())?;
    let out = unsafe { s.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(s.0 as *const _)) };
    out.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn tell(d: &IPropertyDescription) -> Option<(String, Told)> {
    unsafe {
        let mut key = PROPERTYKEY::default();
        d.GetPropertyKey(&mut key).ok()?;
        let sort = match d.GetDisplayType() {
            Ok(PDDT_DATETIME) => Sort::Date,
            Ok(PDDT_NUMBER) => Sort::Number,
            Ok(PDDT_BOOLEAN | PDDT_ENUMERATED) => Sort::Grade,
            _ => Sort::Text,
        };
        Some((taken(d.GetCanonicalName())?, Told { key, title: taken(d.GetDisplayName())?.leak(), sort }))
    }
}

pub fn id(i: u16) -> &'static str {
    one(i).id
}

pub fn title(i: u16) -> &'static str {
    told(i).map_or(one(i).id, |t| t.title)
}

pub fn sort(i: u16) -> Sort {
    told(i).map_or(Sort::Text, |t| t.sort)
}

/// What fm has a column of its own for.
const OWN: [&str; 16] = [
    "System.ItemNameDisplay",
    "System.ItemName",
    "System.FileName",
    "System.DateModified",
    "System.DateCreated",
    "System.Size",
    "System.ItemTypeText",
    "System.ItemType",
    "System.Kind",
    "System.FileExtension",
    "System.Image.Dimensions",
    "System.Photo.DateTaken",
    "System.Media.Duration",
    "System.Music.Artist",
    "System.Music.AlbumTitle",
    "System.StorageProviderUIStatus",
];

/// What people look for first.
const FIRST: [&str; 22] = [
    "System.Author",
    "System.Title",
    "System.Comment",
    "System.Keywords",
    "System.Rating",
    "System.FileOwner",
    "System.Document.PageCount",
    "System.Document.LastAuthor",
    "System.Document.DateSaved",
    "System.FileVersion",
    "System.FileDescription",
    "System.Company",
    "System.Copyright",
    "System.Photo.CameraModel",
    "System.Photo.CameraManufacturer",
    "System.Image.HorizontalResolution",
    "System.Video.FrameRate",
    "System.Audio.EncodingBitrate",
    "System.Video.TotalBitrate",
    "System.Music.Genre",
    "System.Media.Year",
    "System.Music.TrackNumber",
];

/// Every property Windows offers as a column: the usual ones, then all others by their names.
pub fn all() -> &'static [u16] {
    static ALL: OnceLock<Vec<u16>> = OnceLock::new();
    ALL.get_or_init(|| {
        // (Windows' own list of columns leaves out some that Explorer offers, the version of a file.)
        let mut v: Vec<u16> = FIRST.iter().filter_map(|f| by_id(f)).filter(|&i| told(i).is_some()).collect();
        let first = v.len();
        unsafe {
            let Some(list) = got::<IPropertyDescriptionList>(|iid, out| PSEnumeratePropertyDescriptions(PDEF_COLUMN, iid, out)) else { return v };
            for k in 0..list.GetCount().unwrap_or(0) {
                let Some((id, t)) = list.GetAt::<IPropertyDescription>(k).ok().and_then(|d| tell(&d)) else { continue };
                if !OWN.contains(&id.as_str()) && !FIRST.contains(&id.as_str()) && fits(&id) {
                    v.push(met(&id, OnceLock::from(Some(t))));
                }
            }
        }
        v[first..].sort_by(|a, b| fsys::name_cmp(title(*a), title(*b)));
        v
    })
}

/// The value as Windows shows it, and a number that sorts it (0 where there is none).
pub fn value(s: &IPropertyStore, i: u16) -> (String, u64) {
    let none = (String::new(), 0);
    let Some(t) = told(i) else { return none };
    let Some(v) = unsafe { s.GetValue(&t.key) }.ok().filter(|v| !v.is_empty()) else { return none };
    if t.sort == Sort::Date
        && let Ok(when) = unsafe { PropVariantToFileTime(&v, PSTF_UTC) }
    {
        let when = ((when.dwHighDateTime as u64) << 32) | when.dwLowDateTime as u64;
        return (fsys::format_date(when), when);
    }
    let Some(text) = taken(unsafe { PSFormatForDisplayAlloc(&t.key, &v, PDFF_DEFAULT) }) else { return none };
    let n = if t.sort != Sort::Text { unsafe { PropVariantToDouble(&v) }.unwrap_or(0.0) } else { 0.0 };
    // Windows puts marks of the direction of writing around numbers.
    (text.replace(['\u{200e}', '\u{200f}'], ""), ordered(n))
}

/// The bits of a number so that they compare as it does, never 0.
fn ordered(n: f64) -> u64 {
    if n < 0.0 { !n.to_bits() | 1 } else { n.to_bits() | 1 << 63 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_keep_their_order() {
        let v = [-1e9, -2.5, -0.5, 0.0, 0.5, 2.0, 24.0, 1e12].map(ordered);
        assert!(v.is_sorted() && v.iter().all(|n| *n != 0), "{v:x?}");
    }

    #[test]
    fn names_that_can_be_properties() {
        assert!(by_id("name").is_none() && by_id("System.A|b").is_none() && by_id("System.A:b").is_none());
        let a = by_id("System.Author").unwrap();
        assert_eq!((by_id("System.Author"), id(a)), (Some(a), "System.Author"));
        // One this computer does not know keeps its name.
        assert_eq!(title(by_id("Nikdo.Nezná").unwrap_or_else(|| by_id("Nikdo.Nezna").unwrap())), "Nikdo.Nezna");
    }

    /// What Windows offers here, for a look: `-- --ignored --nocapture`.
    #[test]
    #[ignore = "prints"]
    fn list_them() {
        let _ = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
        let at = std::time::Instant::now();
        let v = all();
        println!("{} in {:?}", v.len(), at.elapsed());
        v.iter().for_each(|&i| println!("{} | {} | {:?}", title(i), id(i), sort(i)));
    }
}
