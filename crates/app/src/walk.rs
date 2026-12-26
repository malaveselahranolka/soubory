//! A search that reads the folders itself: places the index does not know (USB sticks, exFAT,
//! network folders, node_modules) and searches inside files. Runs on the search's own thread,
//! nearest folders first, and reports what it has found a few times a second.
use crate::contents::{Look, Reader};
use crate::fsys::{self, Entry};
use fm_index::{CancelToken, Query};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Hits kept; past this nobody scrolls, and the search says that it stopped.
pub const LIMIT: usize = 10_000;

/// How far a walk is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    pub dirs: usize,
    /// Files whose contents were read.
    pub files: usize,
    /// The part of the searched folder being read: its subfolder, or itself.
    pub at: String,
    /// Folders that could not be listed and files that could not be read.
    pub failed: usize,
    /// Files left out of a contents search because they are only in the cloud.
    pub online: usize,
    /// Stopped at LIMIT.
    pub cut: bool,
    pub done: bool,
}

/// A link or a junction: it leads elsewhere, perhaps back up. OneDrive's folders carry the same
/// attribute and are none.
pub fn is_link(dir: &Path, e: &Entry) -> bool {
    e.attrs & fm_fs::attrs::REPARSE_POINT != 0 && std::fs::symlink_metadata(dir.join(&e.name)).map_or(true, |m| m.file_type().is_symlink())
}

/// Walks `roots`. `send` gets the new hits with the progress and returns false when nobody waits
/// for them any more.
pub fn run(roots: &[PathBuf], q: &Query, hidden: bool, token: &CancelToken, mut send: impl FnMut(Vec<Entry>, &Progress) -> bool) {
    let mut reader = Reader::new(q.content(), token);
    let mut p = Progress::default();
    let (mut found, mut kept) = (Vec::new(), 0);
    let start = Instant::now();
    let mut sent = start;
    let mut queue = VecDeque::from(roots.to_vec());
    'walk: while let Some(dir) = queue.pop_front() {
        // (Of more than one nobody says where it is.)
        if let [root] = roots {
            let part = dir.strip_prefix(root).ok().and_then(|r| r.components().next());
            p.at = part.map_or_else(|| fsys::display_name(root), |c| c.as_os_str().to_string_lossy().into_owned());
        }
        let hold = crate::preview::reading([&*dir]);
        let entries = fsys::list_dir(&dir, hidden);
        drop(hold);
        let Ok(entries) = entries else {
            p.failed += 1;
            continue;
        };
        p.dirs += 1;
        // A folder that is only in the cloud would be fetched by listing it.
        let deeper = |e: &Entry| e.is_dir && !e.is_placeholder() && !is_link(&dir, e);
        queue.extend(entries.iter().filter(|e| deeper(e)).map(|e| dir.join(&e.name)));
        for mut e in entries {
            // Rarer as the search goes on: every report sorts and paints all hits again.
            let due = if found.is_empty() { Duration::from_millis(250) } else { Duration::from_millis(150).max(start.elapsed() / 10).min(Duration::from_secs(2)) };
            if sent.elapsed() > due {
                if !send(std::mem::take(&mut found), &p) {
                    return;
                }
                sent = Instant::now();
            }
            if token.is_cancelled() {
                return;
            }
            let path = dir.join(&e.name);
            if !q.matches(&e.name, || path.to_string_lossy().into_owned(), e.attrs, e.size, e.modified as i64) {
                continue;
            }
            let _hold = (!q.content().is_empty() && !e.is_dir).then(|| crate::preview::reading([&*path]));
            match reader.look(&path, &e) {
                Look::Yes => {}
                Look::No => {
                    p.files += usize::from(!q.content().is_empty() && !e.is_dir);
                    continue;
                }
                Look::Unread => {
                    p.failed += 1;
                    continue;
                }
                Look::Online => {
                    p.online += 1;
                    continue;
                }
            }
            p.files += usize::from(!q.content().is_empty());
            e.full = Some(path);
            found.push(e);
            kept += 1;
            if kept == LIMIT {
                p.cut = true;
                break 'walk;
            }
        }
    }
    p.done = true;
    send(found, &p);
}

/// What a walk with `q` would have found of `items`, which came since: they, and what is in the folders among them.
pub fn among(items: &[PathBuf], q: &Query, hidden: bool, token: &CancelToken) -> Vec<Entry> {
    let mut reader = Reader::new(q.content(), token);
    let (mut found, mut dirs) = (Vec::new(), Vec::new());
    for p in items {
        let Some(mut e) = fsys::entry_of(p).filter(|e| !fsys::left_out(e.attrs, hidden)) else { continue };
        if e.is_dir && !e.is_placeholder() && !is_link(p.parent().unwrap_or(p), &e) {
            dirs.push(p.clone());
        }
        let _hold = (!q.content().is_empty() && !e.is_dir).then(|| crate::preview::reading([&**p]));
        if q.matches(&e.name, || p.to_string_lossy().into_owned(), e.attrs, e.size, e.modified as i64) && reader.look(p, &e) == Look::Yes {
            e.full = Some(p.clone());
            found.push(e);
        }
    }
    if !dirs.is_empty() {
        run(&dirs, q, hidden, token, |v, _| {
            found.extend(v);
            true
        });
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_index::parse_query;
    use std::path::PathBuf;

    struct Tree(PathBuf);
    impl Tree {
        fn new(name: &str) -> Tree {
            let d = std::env::temp_dir().join(format!("fm-walk-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(d.join("a").join("b")).unwrap();
            Tree(d)
        }
        fn file(&self, rel: &str, text: &[u8]) {
            std::fs::write(self.0.join(rel), text).unwrap();
        }
    }
    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn walk(root: &Path, q: &str) -> (Vec<String>, Progress) {
        let (mut names, mut last) = (Vec::new(), Progress::default());
        run(&[root.to_path_buf()], &parse_query(q), false, &CancelToken::new(), |v, p| {
            names.extend(v.iter().map(|e| e.full.as_ref().unwrap().strip_prefix(root).unwrap().to_string_lossy().into_owned()));
            last = p.clone();
            true
        });
        (names, last)
    }

    #[test]
    fn a_folder_that_is_being_renamed_is_waited_for() {
        let t = Tree::new("waits");
        t.file(r"a\b\f.txt", b"x");
        let root = t.0.clone();
        crate::preview::hold::tests::waits(&t.0.join("a"), move || assert_eq!(walk(&root, "f").0, [r"a\b\f.txt"]));
    }

    #[test]
    fn finds_in_subfolders_nearest_first_and_never_follows_links() {
        let t = Tree::new("deep");
        t.file(r"a\b\smlouva hluboko.txt", b"x");
        t.file("Smlouva.pdf", b"x");
        t.file(r"a\smlouva.docx", b"x");
        t.file("jiné.txt", b"x");
        // A junction back to the top would never end.
        let ok = crate::helper::quiet("cmd").args(["/c", "mklink", "/J"]).arg(t.0.join(r"a\zpet")).arg(&t.0).output().unwrap();
        assert!(ok.status.success());
        let (v, p) = walk(&t.0, "smlouva");
        assert_eq!(v, ["Smlouva.pdf", r"a\smlouva.docx", r"a\b\smlouva hluboko.txt"]);
        assert_eq!((p.dirs, p.failed, p.done, p.cut), (3, 0, true, false));
        assert_eq!(walk(&t.0, "*.pdf").0, ["Smlouva.pdf"]);
        assert_eq!(walk(&t.0, "zpet").0, [r"a\zpet"]);
    }

    #[test]
    fn a_folder_that_cannot_be_read_is_counted() {
        let t = Tree::new("gone");
        let (v, p) = walk(&t.0.join("není"), "x");
        assert!(v.is_empty());
        assert_eq!((p.failed, p.done), (1, true));
    }

    #[test]
    fn stops_when_cancelled() {
        let t = Tree::new("stop");
        t.file("x1", b"");
        let token = CancelToken::new();
        token.cancel();
        run(std::slice::from_ref(&t.0), &parse_query("x"), false, &token, |_, _| panic!("reported"));
    }

    #[test]
    fn looks_inside_text_files() {
        let t = Tree::new("text");
        t.file("utf8.txt", "Faktura za prosinec\r\n  2026".as_bytes());
        t.file("ansi.txt", b"\x8elu\x9dou\xe8k\xfd k\xf9\xf2");
        t.file(r"a\utf16.csv", &[&[0xFF, 0xFE][..], &"faktura;1".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>()].concat());
        t.file("binary.dat", b"faktura\0\0\0");
        t.file("obrazek.jpg", b"faktura");
        t.file("faktura.txt", b"nic");
        assert_eq!(walk(&t.0, "obsah:faktura").0, ["utf8.txt", r"a\utf16.csv"]);
        // A phrase goes on over the end of a line, and the case and accents do not matter.
        assert_eq!(walk(&t.0, "obsah:\"PROSINEC 2026\"").0, ["utf8.txt"]);
        assert_eq!(walk(&t.0, "obsah:zlutoucky").0, ["ansi.txt"]);
        // Together with a name and a filter.
        assert_eq!(walk(&t.0, "utf16 obsah:faktura").0, [r"a\utf16.csv"]);
        assert_eq!(walk(&t.0, "obsah:faktura *.txt").0, ["utf8.txt"]);
    }
}
