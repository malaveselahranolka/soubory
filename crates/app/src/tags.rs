//! Finder colour tags, stored in `%LOCALAPPDATA%\fm\tags.tsv` (never written into the files).
//! One line per tagged item: `<mask>\t<full path>`. Our own renames and moves carry tags along.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

type Map = HashMap<String, (u8, PathBuf)>;

#[derive(Default)]
struct Store {
    /// None until the file was read. Nothing is ever saved over a file that could not be read.
    map: Option<Map>,
    tried: Option<Instant>,
    backed_up: bool,
    error: bool,
}

/// One store for the whole process: file operations finish on threads of their own.
static STORE: Mutex<Option<Store>> = Mutex::new(None);

fn file() -> PathBuf {
    crate::prefs::data_dir().join("tags.tsv")
}

fn key(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

/// Runs `f` on the tags; `f` says whether it changed them. An unreadable store (a lock by a
/// virus scan or a sync) looks empty, is asked again later and takes no changes.
fn with<R: Default>(f: impl FnOnce(&mut Map) -> (R, bool)) -> R {
    let mut s = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let s = s.get_or_insert_with(Store::default);
    if s.map.is_none() && s.tried.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
        s.tried = Some(Instant::now());
        match load(&file()) {
            Ok(m) => s.map = Some(m),
            Err(e) => crate::prefs::log(&format!("tags not read: {e}")),
        }
    }
    let Some(m) = &mut s.map else {
        s.error = true;
        return R::default();
    };
    let (r, changed) = f(m);
    if changed {
        s.error = false;
        if let Err(e) = save(&file(), m, !std::mem::replace(&mut s.backed_up, true)) {
            crate::prefs::log(&format!("tags not saved: {e}"));
            s.error = true;
        }
    }
    r
}

/// Whether the last change could not be kept.
pub fn failed() -> bool {
    STORE.lock().unwrap_or_else(|e| e.into_inner()).as_mut().is_some_and(|s| std::mem::take(&mut s.error))
}

fn load(file: &Path) -> std::io::Result<Map> {
    let mut tries = 0;
    let text = loop {
        match std::fs::read(file) {
            Ok(b) => break String::from_utf8_lossy(&b).into_owned(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
            Err(e) if tries == 3 => return Err(e),
            Err(_) => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(30));
            }
        }
    };
    let mut m = Map::new();
    for line in text.lines() {
        if let Some((mask, path)) = line.split_once('\t') {
            if let Ok(mask) = mask.parse::<u8>() {
                let p = PathBuf::from(path);
                m.insert(key(&p), (mask & 0x7F, p));
            }
        }
    }
    Ok(m)
}

/// Writes the whole file aside, flushes it and swaps it in; `backup` keeps the old one first.
fn save(file: &Path, m: &Map, backup: bool) -> std::io::Result<()> {
    use std::io::Write;
    let mut lines: Vec<String> = m
        .values()
        .filter(|(mask, _)| *mask != 0)
        .map(|(mask, p)| format!("{mask}\t{}", p.display()))
        .collect();
    lines.sort();
    std::fs::create_dir_all(file.parent().unwrap())?;
    if backup && file.exists() {
        std::fs::copy(file, file.with_extension("bak"))?;
    }
    let tmp = file.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(lines.join("\n").as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, file)
}

pub fn mask(p: &Path) -> u8 {
    with(|m| (m.get(&key(p)).map(|e| e.0).unwrap_or(0), false))
}

/// Tags present on every one of `paths` (for the checkmarks in the menu).
pub fn mask_of_all(paths: &[PathBuf]) -> u8 {
    paths.iter().map(|p| mask(p)).fold(0x7F, |a, b| a & b) & if paths.is_empty() { 0 } else { 0x7F }
}

/// Adds tag `i` to all paths, or removes it when all of them have it.
pub fn toggle(paths: &[PathBuf], i: usize) {
    let bit = 1u8 << i;
    let all = mask_of_all(paths) & bit != 0;
    with(|m| {
        for p in paths {
            let e = m.entry(key(p)).or_insert((0, p.clone()));
            if all { e.0 &= !bit } else { e.0 |= bit }
        }
        m.retain(|_, v| v.0 != 0);
        ((), true)
    });
}

/// Adds tag `i` to all paths (dropping items onto a tag in the sidebar).
pub fn add(paths: &[PathBuf], i: usize) {
    with(|m| {
        for p in paths {
            m.entry(key(p)).or_insert((0, p.clone())).0 |= 1 << i;
        }
        ((), true)
    });
}

pub fn clear(paths: &[PathBuf]) {
    with(|m| {
        for p in paths {
            m.remove(&key(p));
        }
        ((), true)
    });
}

/// Tags follow items fm moved or renamed (from, to), with everything under a moved folder. In
/// the order given: a swap goes a → x, b → a, x → b.
pub fn moved(pairs: &[(PathBuf, PathBuf)]) {
    if !pairs.is_empty() {
        with(|m| ((), follow(m, pairs)));
    }
}

fn follow(m: &mut Map, pairs: &[(PathBuf, PathBuf)]) -> bool {
    let mut changed = false;
    let mut rest = pairs;
    while !rest.is_empty() && !m.is_empty() {
        // Pairs that do not build on each other are applied at once.
        let mut from: HashMap<String, &Path> = HashMap::new();
        let mut to: std::collections::HashSet<String> = Default::default();
        let mut n = 0;
        for (a, b) in rest {
            let k = key(a);
            if to.contains(&k) || from.contains_key(&k) {
                break;
            }
            to.insert(key(b));
            from.insert(k, b);
            n += 1;
        }
        rest = &rest[n..];
        let hits: Vec<(String, PathBuf)> = m
            .iter()
            .filter_map(|(k, (_, p))| {
                let (old, new) = p.ancestors().find_map(|d| from.get(&key(d)).map(|n| (d, *n)))?;
                let tail = p.strip_prefix(old).ok()?;
                Some((k.clone(), if tail.as_os_str().is_empty() { new.to_path_buf() } else { new.join(tail) }))
            })
            .collect();
        let taken: Vec<(u8, PathBuf)> = hits.into_iter().filter_map(|(k, new)| m.remove(&k).map(|e| (e.0, new))).collect();
        changed |= !taken.is_empty();
        m.extend(taken.into_iter().map(|(mask, p)| (key(&p), (mask, p))));
    }
    changed
}

/// Every item carrying tag `i` that still exists.
pub fn items_with(i: usize) -> Vec<PathBuf> {
    let all: Vec<PathBuf> = with(|m| (m.values().filter(|(mask, _)| mask & (1 << i) != 0).map(|(_, p)| p.clone()).collect(), false));
    all.into_iter().filter(|p| !crate::fsys::hung(p) && p.exists()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(v: &[(&str, u8)]) -> Map {
        v.iter().map(|(p, m)| (key(Path::new(p)), (*m, PathBuf::from(p)))).collect()
    }
    fn pairs(v: &[(&str, &str)]) -> Vec<(PathBuf, PathBuf)> {
        v.iter().map(|(a, b)| (a.into(), b.into())).collect()
    }

    #[test]
    fn tags_follow_moves_folders_swaps_and_odd_letters() {
        let mut m = map(&[(r"C:\x\a.txt", 1), (r"C:\x\b.txt", 2), (r"C:\İ složka\sub\Ž.txt", 4), (r"C:\xy\c.txt", 8)]);
        // a and b swap names; the folder moves with what is in it; "xy" is not under "x".
        let p = pairs(&[(r"C:\x\a.txt", r"C:\x\t"), (r"c:\X\b.txt", r"C:\x\a.txt"), (r"C:\x\t", r"C:\x\b.txt"), (r"C:\İ složka", r"D:\Nová"), (r"C:\x\n", r"C:\x\m")]);
        assert!(follow(&mut m, &p));
        assert_eq!(m, map(&[(r"C:\x\b.txt", 1), (r"C:\x\a.txt", 2), (r"D:\Nová\sub\Ž.txt", 4), (r"C:\xy\c.txt", 8)]));
        assert!(!follow(&mut m, &pairs(&[(r"C:\q", r"C:\r")])));
    }

    #[test]
    fn a_locked_file_is_an_error_not_an_empty_store() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = std::env::temp_dir().join(format!("fm-tags-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("tags.tsv");
        assert!(load(&f).unwrap().is_empty());
        let m = map(&[(r"C:\x\a.txt", 5)]);
        save(&f, &m, true).unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&f).unwrap();
        assert!(load(&f).is_err());
        drop(held);
        assert_eq!(load(&f).unwrap(), m);
        save(&f, &map(&[]), true).unwrap();
        assert_eq!(load(&d.join("tags.bak")).unwrap(), m);
        let _ = std::fs::remove_dir_all(&d);
    }
}
