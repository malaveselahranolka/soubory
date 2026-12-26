//! Symbolic links and junctions that lead to another drive or to a server. What lies behind one is
//! read there, so that drive is waited for and given up when it hangs, never the one the link is on.
//! And a server is asked once the user opens the link, not by the link being shown or selected.
use crate::fsys::{self, Entry, root_key};
use crate::overlay::LINK;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
use windows::core::PCWSTR;

/// In place of what a link to a server holds.
pub const SERVER: &str = "Odkaz vede na server. Načte se, až ho otevřete.";
/// The error that stands for it: none of Windows' own (its customer bit is set).
pub const UNOPENED: i32 = 0x2000_0001;

/// Time one listing may spend on where its links lead. Whoever goes through one looks again.
const LEARN_FOR: Duration = Duration::from_millis(100);

/// The links met so far that lead off their drive, in small letters, and where to.
static ELSEWHERE: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);

fn low(p: &Path) -> String {
    crate::shell::plain(p).to_string_lossy().trim_end_matches('\\').to_lowercase()
}

/// The drive or share at the beginning of a path; also a volume without a letter.
fn own(p: &Path) -> Option<String> {
    root_key(p).or_else(|| match p.components().next()? {
        Component::Prefix(v) => if let Prefix::Verbatim(v) = v.kind() { Some(format!(r"\\?\{}\", v.to_string_lossy().to_lowercase())) } else { None },
        _ => None,
    })
}

fn is_server(key: &str) -> bool {
    !key.starts_with(r"\\?\") && fsys::is_remote(Path::new(key))
}

/// The drive or share that is read for what is in `p`, as far as is known. No disk is asked.
pub fn key(p: &Path) -> Option<String> {
    let map = ELSEWHERE.lock().unwrap();
    if !map.is_empty() {
        let s = low(p);
        // The last link on the way decides.
        let ends = std::iter::once(s.len()).chain(s.rmatch_indices('\\').map(|m| m.0));
        if let Some(k) = ends.filter_map(|i| map.get(&s[..i])).next() {
            return Some(k.clone());
        }
    }
    drop(map);
    own(p)
}

/// Whether what is open at `p` is in the way when the drive `root` is to be removed: it is there by its
/// path, or behind a link.
pub fn on(p: &Path, root: &str) -> bool {
    root_key(p).as_deref() == Some(root) || key(p).as_deref() == Some(root)
}

/// What is in `p` comes from a server, as far as is known.
pub fn remote(p: &Path) -> bool {
    key(p).is_some_and(|k| is_server(&k))
}

/// `p` is a link that leads to a server from a drive of this computer, as far as is known.
pub fn to_server(p: &Path) -> bool {
    remote(p) && p.parent().and_then(key).is_some_and(|k| !is_server(&k))
}

/// A row that may be such a link. The index and a look at one path do not tell links from the other
/// reparse points, OneDrive's.
pub fn is(e: &Entry) -> bool {
    e.attrs & LINK != 0 || e.attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 && e.full.is_some() && e.shell.is_none() && !e.is_placeholder()
}

/// How often this thread asked a disk about a folder on the way.
#[cfg(test)]
thread_local!(pub static ASKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });

/// Where a link leads; None for anything else. Reads the link itself alone.
fn target(p: &Path) -> Option<PathBuf> {
    #[cfg(test)]
    ASKED.set(ASKED.get() + 1);
    let a = unsafe { GetFileAttributesW(PCWSTR(fsys::wide_path(p).as_ptr())) };
    if a == INVALID_FILE_ATTRIBUTES || a & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 {
        return None;
    }
    let mut out = PathBuf::new();
    for c in p.parent()?.join(std::fs::read_link(p).ok()?).components() {
        if c == Component::ParentDir { _ = out.pop() } else { out.push(c) }
    }
    Some(out)
}

/// A link is on the way to `p`, or is `p` itself.
pub fn behind(p: &Path) -> bool {
    p.ancestors().any(|a| target(a).is_some())
}

/// Goes through the links in `p` and remembers where they lead. `enter` hears of every other drive
/// or share before anything there is touched; on false it ends there. The last one reached. Behind
/// the name of a server the links are the server's matter.
pub fn follow(p: &Path, mut enter: impl FnMut(&str) -> bool) -> Option<String> {
    let home = own(p)?;
    let (mut at, mut path, mut whole) = (home.clone(), p.to_path_buf(), false);
    // The links on the way, and how much of `p` lies behind the last one.
    let (mut found, mut rest) = (Vec::new(), usize::MAX);
    // As many as Windows follows, more or less.
    for _ in 0..63 {
        let steps: Vec<&Path> = if is_server(&at) { Vec::new() } else { path.ancestors().collect() };
        let hop = steps.iter().enumerate().rev().skip(1).find_map(|(k, s)| Some((k, target(s)?.join(path.strip_prefix(s).ok()?))));
        let Some((k, next)) = hop else {
            whole = true;
            break;
        };
        let Some(key) = own(&next) else { break };
        rest = rest.min(k);
        found.push((low(p.ancestors().nth(rest)?), key.clone()));
        let other = key != at;
        (at, path) = (key, next);
        if other && !enter(&at) {
            break;
        }
    }
    let away = found.iter().any(|f| f.1 != home);
    let mut map = ELSEWHERE.lock().unwrap();
    for (k, a) in p.ancestors().map(low).enumerate() {
        // Not all the way: what is known already may say more. But nothing behind a link that leads
        // away is at home, or [`key`] would say so and whoever asks there would ask again and again.
        let more = !whole && map.get(&a).is_some_and(|k| *k != home);
        match found.iter().rev().find(|f| f.0 == a) {
            Some(f) if away => _ = (!more).then(|| map.insert(a, f.1.clone())),
            None if more && k < rest => {}
            _ => _ = map.remove(&a),
        }
    }
    Some(at)
}

/// Where what is in `p` is, when that is off its own drive, which is the only one read.
pub fn place(p: &Path) -> Option<String> {
    follow(p, |_| false)
}

/// `p` is itself a link that leads off the drive its folder is on.
pub fn leaves(p: &Path) -> bool {
    let Some(from) = p.parent().and_then(key).filter(|k| !is_server(k)) else { return false };
    follow(p, |k| k == from).is_some_and(|k| k != from)
}

/// The links of a folder that was just read.
pub fn learn(list: &[Entry], dir: &Path) {
    let start = Instant::now();
    list.iter().filter(|e| e.attrs & LINK != 0).take_while(|_| start.elapsed() < LEARN_FOR).for_each(|e| _ = leaves(&e.path_in(dir)));
}

/// For a worker, before it reads what an item merely on show holds: why it must not. It is a link
/// to a server, or to a drive that does not answer.
pub fn barred(p: &Path) -> Option<&'static str> {
    let from = p.parent().and_then(key).filter(|k| !is_server(k))?;
    target(p)?;
    let mut why = None;
    follow(p, |k| {
        why = if k != from && is_server(k) { Some(SERVER) } else { fsys::silent(k).then_some(crate::preview::NO_DRIVE) };
        why.is_none()
    });
    why
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use windows::Win32::Foundation::{CloseHandle, GENERIC_WRITE};
    use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, OPEN_EXISTING};
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;

    /// A junction to a place that need not exist, not even its drive (mklink would refuse). One to a
    /// server Windows does not follow, so no test can reach any; symbolic links need a right.
    pub fn junction(at: &Path, to: &str) {
        std::fs::create_dir(at).unwrap();
        let name = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        let real = name(&to.strip_prefix(r"\\").map_or_else(|| format!(r"\??\{to}"), |s| format!(r"\??\UNC\{s}")));
        let shown = name(to);
        let mut b: Vec<u8> = [0, real.len(), real.len() + 2, shown.len()].iter().flat_map(|&n| (n as u16).to_le_bytes()).collect();
        b.extend([real, vec![0; 2], shown, vec![0; 2]].concat());
        let all = [&0xA000_0003u32.to_le_bytes()[..], &(b.len() as u32).to_le_bytes(), &b].concat();
        unsafe {
            let h = CreateFileW(PCWSTR(fsys::wide_path(at).as_ptr()), GENERIC_WRITE.0, FILE_SHARE_READ, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, None).unwrap();
            DeviceIoControl(h, FSCTL_SET_REPARSE_POINT, Some(all.as_ptr().cast()), all.len() as u32, None, 0, None, None).unwrap();
            CloseHandle(h).unwrap();
        }
    }

    /// Folders of a test, away with it; the junctions in it go, not what they lead to.
    pub struct Dir(pub PathBuf);

    impl Dir {
        pub fn new(name: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("fm-links-{name}-{}", std::process::id()));
            _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A folder of the test, and a link in it to the drive N:, which there is none of.
    pub fn elsewhere(name: &str) -> (Dir, PathBuf) {
        let d = Dir::new(name);
        let link = d.0.join("odkaz");
        junction(&link, r"N:\nic");
        assert!(leaves(&link));
        (d, link)
    }

    pub const NOWHERE: &str = r"\\localhost\fm-none";

    #[test]
    fn a_path_is_where_its_links_lead() {
        let d = Dir::new("where");
        let d = &d.0;
        let home = root_key(d).unwrap();
        std::fs::create_dir_all(d.join(r"skutečná\uvnitř")).unwrap();
        junction(&d.join("sem"), &d.join("skutečná").to_string_lossy());
        junction(&d.join("Jinam"), r"Q:\nic");
        junction(&d.join(r"skutečná\ven"), r"q:\dál\hloub");
        junction(&d.join("server"), NOWHERE);
        junction(&d.join("zpět"), &d.join("zpět").to_string_lossy());
        let went = |p: &Path| {
            let mut all = Vec::new();
            let end = follow(p, |k| {
                all.push(k.to_string());
                true
            });
            assert_eq!(key(p), end, "{}", p.display());
            (end.unwrap(), all)
        };
        let q = || (r"Q:\".to_string(), vec![r"Q:\".to_string()]);
        assert_eq!(went(&d.join(r"skutečná\uvnitř\a.txt")), (home.clone(), vec![]));
        assert_eq!(went(&d.join(r"sem\uvnitř")), (home.clone(), vec![]));
        assert_eq!(went(&d.join(r"Jinam\a\b.txt")), q());
        assert_eq!(went(&d.join(r"sem\ven\a")), q(), "a link behind a link");
        assert_eq!(went(&d.join("server")), (NOWHERE.into(), vec![NOWHERE.into()]));
        assert_eq!(went(&d.join(r"zpět\a")).1, Vec::<String>::new(), "one that leads to itself ends");
        // Known from now on, however it is written; what is beside it stays where it is.
        assert_eq!(key(&PathBuf::from(d.to_string_lossy().to_uppercase()).join(r"JINAM\x")).unwrap(), r"Q:\");
        assert_eq!((key(&d.join("Jinam2")).unwrap(), key(&d.join(r"sem\ven2")).unwrap()), (home.clone(), home.clone()));
        assert!(remote(&d.join(r"server\a")) && to_server(&d.join("server")) && !to_server(&d.join(r"server\a")) && !remote(&d.join("Jinam")));
        assert!(!to_server(Path::new(NOWHERE)) && !to_server(&Path::new(NOWHERE).join("a")));
        assert_eq!([d.join("server"), d.join("Jinam"), d.join(r"sem\ven"), d.join("sem"), d.join("skutečná")].map(|p| leaves(&p)), [true, true, true, false, false]);
        // It leads elsewhere now, and what was known of it and of a link behind it was "home".
        junction(&d.join(r"skutečná\doma"), &d.join(r"skutečná\uvnitř").to_string_lossy());
        junction(&d.join(r"skutečná\uvnitř\ven"), r"Q:\nic");
        assert_eq!(went(&d.join(r"sem\doma\ven")), q());
        assert_eq!(key(&d.join(r"sem\doma\a")).unwrap(), home);
        std::fs::remove_dir(d.join("sem")).unwrap();
        junction(&d.join("sem"), r"R:\nic");
        let p = d.join(r"sem\doma\a");
        assert_eq!((place(&p), key(&p)), (Some(r"R:\".into()), Some(r"R:\".into())));
        // A folder took the place of the link.
        std::fs::remove_dir(d.join("Jinam")).unwrap();
        std::fs::create_dir(d.join("Jinam")).unwrap();
        assert_eq!((went(&d.join(r"Jinam\a")).0, went(&d.join("Jinam")).0), (home.clone(), home));
    }

    #[test]
    fn what_a_link_on_show_holds_is_not_read_from_a_server() {
        let d = Dir::new("barred");
        junction(&d.0.join("server"), NOWHERE);
        junction(&d.0.join("jinam"), r"Q:\nic");
        std::fs::write(d.0.join("a.txt"), "text").unwrap();
        assert_eq!(["server", "jinam", "a.txt", "není"].map(|n| barred(&d.0.join(n))), [Some(SERVER), None, None, None]);
        // In a folder that was opened through the link everything is as on the server itself.
        assert_eq!(barred(&d.0.join(r"server\obrázek.png")), None);
    }
}
