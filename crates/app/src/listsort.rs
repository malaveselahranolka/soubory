//! Sorting a list of files. A comparison in the user's collation costs microseconds and a big
//! folder needs millions of them, so everything a comparison needs is worked out once per entry
//! first (on all processors), and the sort itself compares plain bytes and numbers.
use crate::app::{App, Tab};
use crate::fsys::{self, Entry, SortKey};
use crate::groups;
use crate::media::Prop;
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use windows::Win32::Foundation::LPARAM;
use windows::Win32::Globalization::{LCMAP_SORTKEY, LCMapStringEx, NORM_IGNORECASE, SORT_DIGITSASNUMBERS};
use windows::core::PCWSTR;

/// From here a folder is sorted off the UI thread.
pub const BIG: usize = 5000;

/// What a list is sorted and grouped by.
#[derive(Clone, PartialEq)]
pub struct Order {
    sort: SortKey,
    asc: bool,
    folders_first: bool,
    /// Its key and direction, when the view shows groups.
    group: Option<(crate::groups::GroupKey, Option<bool>)>,
    marks: crate::compare::By,
}

impl Order {
    pub fn of(t: &Tab, folders_first: bool) -> Order {
        let grouped = groups::wanted(t);
        Order { sort: t.sort, asc: t.asc, folders_first: folders_first && !crate::viewstore::newest_first(&t.loc, (t.sort, t.asc), grouped), group: grouped.then_some((t.group, t.group_asc)), marks: crate::compare::By::of(t) }
    }

    pub fn sort(&self, v: &mut [Entry], dir: &Path) {
        if self.sort == SortKey::Compare {
            sort_in(v, dir, SortKey::Name, true, false);
            return self.marks.sort(v, self.asc);
        }
        sort_in(v, dir, self.sort, self.asc, self.folders_first);
    }
}

/// Sorts a big folder's fresh listing on a thread; it comes back through `Tab::pending_list` and
/// `App::reload`. The rows shown so far stay until then.
pub fn away(app: &mut App, mut v: Vec<Entry>, select: Option<&str>) {
    static NO: AtomicU64 = AtomicU64::new(1);
    let no = NO.fetch_add(1, AtomicOrdering::Relaxed);
    let t = app.tab();
    let (id, dir, select) = (t.id, t.dir(), select.map(str::to_string));
    let order = Order::of(t, app.prefs.folders_first);
    let by = order.group.map(|_| groups::ctx(t, app.prefs.folders_first));
    if let Some(f) = crate::pick::filter_of(app) {
        v.retain(|e| crate::pick::shows(&f, e));
    }
    crate::search::known_sizes(&mut v, &dir);
    app.mark_dir_loading(&dir, select.as_deref());
    let (from, o) = (dir.clone(), order.clone());
    let work = move || {
        o.sort(&mut v, &from);
        let g = by.map_or(Vec::new(), |c| groups::make(&mut v, &c, &from));
        (v, g)
    };
    crate::bg::run(app, work, move |app, (v, g)| {
        let shown: Vec<usize> = crate::panes::shown(app).collect();
        for (k, t) in app.tabs.iter_mut().enumerate() {
            t.stale |= !shown.contains(&k) && t.loc.folder() == Some(&dir) && t.sorted_no < no;
        }
        if let Some(k) = shown.into_iter().find(|&k| app.tabs[k].id == id) {
            crate::panes::with_pane(app, k, |app| sorted(app, no, dir, v, (order, g), select.as_deref()));
            app.invalidate();
        }
    });
}

/// The listing number `no` of `dir`, sorted, is back in the pane that asked.
fn sorted(app: &mut App, no: u64, dir: PathBuf, v: Vec<Entry>, by: (Order, Vec<groups::Group>), select: Option<&str>) {
    let folders_first = app.prefs.folders_first;
    let t = app.tab_mut();
    // A later one may have overtaken this one, but an earlier one still counts: in a folder
    // that changes all the time each would otherwise be dropped for the next.
    if t.loc.folder() != Some(&dir) || no < t.sorted_no || by.0 != Order::of(t, folders_first) {
        return;
    }
    t.sorted_no = no;
    t.pending_list = Some((dir, Ok(v)));
    t.pending_order = Some(by);
    app.reload(select);
    crate::app::rename_listed(app);
}

/// Bytes that compare like [`fsys::name_cmp`]; empty when Windows refuses the text.
pub fn collation_key(s: &str) -> Vec<u8> {
    let w: Vec<u16> = s.encode_utf16().collect();
    if w.is_empty() {
        return Vec::new();
    }
    let flags = LCMAP_SORTKEY | NORM_IGNORECASE.0 | SORT_DIGITSASNUMBERS.0;
    let map = |dest: Option<&mut [u16]>| unsafe { LCMapStringEx(PCWSTR::null(), flags, &w, dest, None, None, LPARAM(0)) };
    // For sort keys Windows counts bytes, also in the buffer's length: this one is twice as large
    // as it is told. A key is mostly under four bytes a letter; a longer one asks for its size.
    let mut buf = vec![0u16; w.len() * 4 + 32];
    let mut n = map(Some(&mut buf));
    if n == 0 {
        buf = vec![0u16; map(None).max(0) as usize];
        n = if buf.is_empty() { 0 } else { map(Some(&mut buf)) };
    }
    buf.iter().flat_map(|u| u.to_ne_bytes()).take(n.max(0) as usize).collect()
}

/// What one entry sorts by: the column, then the name.
struct Keyed {
    dir: bool,
    /// Has none of what is sorted by: after the others in both directions.
    none: bool,
    num: u64,
    text: Vec<u8>,
    name: Vec<u8>,
    at: usize,
}

/// Each entry's label as its place in the user's collation (a big folder has many files, few
/// kinds, so only the distinct ones are collated).
fn ranks(labels: &[String]) -> Vec<u64> {
    let distinct: std::collections::HashSet<&str> = labels.iter().map(String::as_str).collect();
    let mut v: Vec<&str> = distinct.into_iter().collect();
    v.sort_by(|a, b| fsys::name_cmp(a, b).then_with(|| a.cmp(b)));
    let place: HashMap<&str, u64> = v.into_iter().enumerate().map(|(i, s)| (s, i as u64)).collect();
    labels.iter().map(|l| place[l.as_str()]).collect()
}

/// Sorts the entries of `dir` (a list from many places has full paths and needs none).
pub fn sort_in(entries: &mut [Entry], dir: &Path, key: SortKey, ascending: bool, folders_first: bool) {
    // (The place has sorted by its own two itself.)
    if entries.len() < 2 || matches!(key, SortKey::Ticked | SortKey::Advice) {
        return;
    }
    // The column first. Text of which there is little becomes a rank; every location its own key.
    let nums: Vec<u64> = match key {
        // (What was compared has an order of its own: `Order::sort`.)
        SortKey::Name | SortKey::Location | SortKey::Compare | SortKey::Ticked | SortKey::Advice => Vec::new(),
        SortKey::Modified => entries.iter().map(|e| e.modified).collect(),
        SortKey::Created => entries.iter().map(|e| e.created).collect(),
        // Folders carry their size once the index has reported it (0 until then).
        SortKey::Size | SortKey::Share => entries.iter().map(|e| e.size).collect(),
        SortKey::Kind => ranks(&entries.iter().map(fsys::kind_name).collect::<Vec<_>>()),
        SortKey::Ext => ranks(&entries.iter().map(|e| e.ext().to_lowercase()).collect::<Vec<_>>()),
        // By the first tag; what has none comes after.
        SortKey::Tags => entries.iter().map(|e| crate::tags::mask(&e.path_in(dir))).map(|m| if m == 0 { 99 } else { m.trailing_zeros() as u64 }).collect(),
        SortKey::Opened => entries.iter().map(|e| crate::facts::opened(&e.path_in(dir))).collect(),
        SortKey::Media(p @ (Prop::Dimensions | Prop::Taken | Prop::Length)) => entries.iter().map(|e| crate::media::number(&e.path_in(dir), e, p)).collect(),
        SortKey::Media(p) => {
            let l: Vec<String> = entries.iter().map(|e| crate::media::label(&e.path_in(dir), e, p)).collect();
            ranks(&l).into_iter().zip(&l).map(|(r, l)| if l.is_empty() { 0 } else { r + 1 }).collect()
        }
        SortKey::Free => entries.iter().map(|e| crate::facts::free(&e.path_in(dir)).unwrap_or(0)).collect(),
    };
    let make = |(i, e): (usize, &Entry)| Keyed {
        dir: folders_first && e.is_dir,
        none: matches!(key, SortKey::Media(_)) && nums[i] == 0,
        num: nums.get(i).copied().unwrap_or(0),
        text: if key == SortKey::Location { collation_key(&crate::columns::location(e)) } else { Vec::new() },
        name: collation_key(e.label.as_ref().unwrap_or(&e.name)),
        at: i,
    };
    let mut k: Vec<Keyed> = if entries.len() < 1000 { entries.iter().enumerate().map(make).collect() } else { entries.par_iter().enumerate().map(make).collect() };
    k.par_sort_by(|a, b| {
        if a.dir != b.dir {
            return b.dir.cmp(&a.dir);
        }
        if a.none != b.none {
            return a.none.cmp(&b.none);
        }
        let ord = a.num.cmp(&b.num).then_with(|| a.text.cmp(&b.text)).then_with(|| a.name.cmp(&b.name)).then_with(|| entries[a.at].name.cmp(&entries[b.at].name));
        if ascending { ord } else { ord.reverse() }
    });
    let mut order: Vec<usize> = k.into_iter().map(|x| x.at).collect();
    permute(entries, &mut order);
}

/// Moves each entry to where `order` wants it: position i gets the entry that was at `order[i]`.
fn permute<T>(v: &mut [T], order: &mut [usize]) {
    for i in 0..order.len() {
        let mut j = i;
        while order[j] != i {
            let next = order[j];
            v.swap(j, next);
            order[j] = j;
            j = next;
        }
        order[j] = j;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The other pane asked for its big folder to be sorted; the one in use shows the same folder.
    #[test]
    fn a_sorted_folder_goes_to_the_pane_that_asked() {
        let (mut app, d) = crate::panes::tests::real("sorted");
        crate::panes::open(&mut app, crate::app::Loc::Folder(d.join("a")));
        let new = || fsys::list_dir(&d.join("a"), false).unwrap().into_iter().take(1).collect::<Vec<_>>();
        crate::panes::beside(&mut app, |a| away(a, new(), None));
        assert_eq!((app.tabs[0].entries.len(), app.tabs[1].entries.len()), (3, 1));
        away(&mut app, new(), None);
        assert_eq!((app.tabs[0].entries.len(), app.cur), (1, 0));
        std::fs::remove_dir_all(&d).unwrap();
    }

    use std::cmp::Ordering;
    use std::time::Instant;

    fn entry(name: String, i: u64) -> Entry {
        Entry { is_dir: i % 50 == 0, size: i * 7919 % 100_003, modified: 133_000_000_000_000_000 + i * 86_400_0000 * (i % 977), created: i, name, attrs: 0, full: None, shell: None, origin: None, sized: false, label: None }
    }

    /// Names as they come: Czech, digits, case, punctuation, other scripts.
    fn names(n: u64) -> Vec<Entry> {
        const W: [&str; 16] = ["Faktura", "faktura", "Čtvrtletní přehled", "cesta", "Ch", "chata", "IMG_", "žába", "Zebra", "a-b", "a b", "ab", "(kopie)", "北京", "Résumé", "_"];
        const X: [&str; 7] = ["txt", "PDF", "jpg", "docx", "řízek", "", "mp3"];
        (0..n)
            .map(|i| {
                let r = i.wrapping_mul(2_654_435_761) % 1_000_003;
                entry(format!("{} {}{}.{}", W[(r % 16) as usize], if r % 3 == 0 { "0" } else { "" }, r / 16 % 5000, X[(r % 7) as usize]), i)
            })
            .collect()
    }

    /// Same order as comparing every pair in Windows' collation, for every key and direction.
    #[test]
    fn keys_order_like_the_system() {
        let mut base = names(1500);
        base.extend(["", "a", "A", "á", "file2", "file10", "file02", "ß", "ss", "x\u{301}"].iter().map(|n| entry(n.to_string(), 3)));
        for key in [SortKey::Name, SortKey::Modified, SortKey::Created, SortKey::Size, SortKey::Kind] {
            for asc in [true, false] {
                for folders in [true, false] {
                    let (mut a, mut b) = (base.clone(), base.clone());
                    sort_in(&mut a, Path::new(""), key, asc, folders);
                    b.sort_by(|a, b| {
                        if folders && a.is_dir != b.is_dir {
                            return b.is_dir.cmp(&a.is_dir);
                        }
                        let o = match key {
                            SortKey::Name => Ordering::Equal,
                            SortKey::Modified => a.modified.cmp(&b.modified),
                            SortKey::Created => a.created.cmp(&b.created),
                            SortKey::Size => a.size.cmp(&b.size),
                            _ => fsys::name_cmp(&fsys::kind_name(a), &fsys::kind_name(b)),
                        }
                        .then_with(|| fsys::name_cmp(&a.name, &b.name));
                        if asc { o } else { o.reverse() }
                    });
                    let n = |v: &[Entry]| v.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
                    assert_eq!(n(&a), n(&b), "{key:?} asc {asc} folders first {folders}");
                }
            }
        }
    }

    #[test]
    fn the_new_keys_sort_too() {
        let mut v: Vec<Entry> = ["b.TXT", "a.zip", "č.Pdf", "c", "d.txt"].iter().map(|n| entry(n.to_string(), 1)).collect();
        let by = |v: &mut Vec<Entry>, k, asc| {
            sort_in(v, Path::new(r"Q:\x"), k, asc, true);
            v.iter().map(|e| e.name.clone()).collect::<Vec<_>>()
        };
        assert_eq!(by(&mut v, SortKey::Ext, true), ["c", "č.Pdf", "b.TXT", "d.txt", "a.zip"]);
        for (e, dir) in v.iter_mut().zip(["Zeta", "alfa", "Dům", "alfa", "cop"]) {
            e.full = Some(std::path::PathBuf::from(format!(r"Q:\{dir}\{}", e.name)));
        }
        assert_eq!(by(&mut v, SortKey::Location, true), ["č.Pdf", "d.txt", "a.zip", "b.TXT", "c"]);
        crate::facts::set_opened(Path::new(r"Q:\alfa\d.txt"), 9);
        assert_eq!(by(&mut v, SortKey::Opened, false)[0], "d.txt");
        // Kinds go in the user's collation, not byte order (Č is before Z).
        assert_eq!(ranks(&["Čtečka", "Zip", "Žurnál", "Archiv"].map(String::from)), [1, 2, 3, 0]);
    }

    /// `cargo test --release -p fm-app sort_speed -- --ignored --nocapture`
    #[test]
    #[ignore = "measurement"]
    fn sort_speed() {
        let base = names(100_000);
        for key in [SortKey::Name, SortKey::Modified, SortKey::Kind] {
            let (mut a, mut b) = (base.clone(), base.clone());
            let s = Instant::now();
            fsys::sort_slow(&mut a, key, true, true);
            let old = s.elapsed();
            let s = Instant::now();
            sort_in(&mut b, Path::new(""), key, true, true);
            println!("{key:?}: before {:.0} ms, now {:.0} ms", old.as_secs_f64() * 1000.0, s.elapsed().as_secs_f64() * 1000.0);
        }
    }
}
