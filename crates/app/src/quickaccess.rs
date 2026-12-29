//! The favourites also in Windows' Quick access: Explorer's own panel and the Open and Save windows of
//! other programs show them. What fm pinned there goes again when it leaves the favourites; what the user
//! pinned there stays, and what they unpinned there does not come back. Only the resident fm does this;
//! pickers and test runs never touch the user's list.
use crate::shell::ops::key;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};
use windows::{
    Win32::{
        System::Com::CoTaskMemFree,
        UI::{
            Shell::{
                BHID_EnumItems, BHID_SFUIObject, CMF_NORMAL, CMINVOKECOMMANDINFO, IContextMenu, IEnumShellItems, IShellItem, IShellItem2, PropertiesSystem::PSGetPropertyKeyFromName,
                SEE_MASK_FLAG_NO_UI, SHCreateItemFromParsingName, SIGDN_DESKTOPABSOLUTEPARSING,
            },
            WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL},
        },
    },
    core::{HSTRING, Interface, PCSTR, Result, s, w},
};

/// A favourite that was handed over.
#[derive(Clone, Debug, PartialEq)]
struct Given {
    path: PathBuf,
    /// fm pinned it, and nobody has unpinned it since. In doubt it is the user's: that stays.
    ours: bool,
}

/// Windows' list, or a test's own.
trait List {
    /// What is pinned or may be; None when Windows does not say.
    fn pinned(&self) -> Option<Vec<PathBuf>>;
    /// Windows' own "Připnout": it takes the pin away from what is pinned already.
    fn toggle(&self, p: &Path);
    fn unpin(&self, p: &Path);
}

/// Where favourites were and are now, after one operation: two may have changed names with each other.
type Moves = Vec<(PathBuf, PathBuf)>;

/// What the next round is to do.
#[derive(Default)]
struct Next {
    favorites: Option<Vec<PathBuf>>,
    moved: Vec<Moves>,
    /// A thread is at it.
    busy: bool,
}

static NEXT: Mutex<Next> = Mutex::new(Next { favorites: None, moved: Vec::new(), busy: false });

/// Favourites are somewhere else now; [`refresh`] follows.
pub fn moved(moves: Moves) {
    if crate::win::is_resident() && !moves.is_empty() {
        NEXT.lock().unwrap().moved.push(moves);
    }
}

/// Brings Quick access in line with the favourites, off the UI thread.
pub fn refresh(favorites: Vec<PathBuf>) {
    if !crate::win::is_resident() {
        return;
    }
    let mut n = NEXT.lock().unwrap();
    n.favorites = Some(favorites);
    if std::mem::replace(&mut n.busy, true) {
        return;
    }
    std::thread::spawn(|| {
        loop {
            let mut n = NEXT.lock().unwrap();
            let Some(favorites) = n.favorites.take() else {
                n.busy = false;
                return;
            };
            let moved = std::mem::take(&mut n.moved);
            drop(n);
            crate::bg::in_com(|| round(&favorites, &moved));
        }
    });
}

fn round(favorites: &[PathBuf], moved: &[Moves]) {
    let file = crate::prefs::data_dir().join("quick.txt");
    let mut given = parse(&std::fs::read_to_string(&file).unwrap_or_default());
    // Windows follows a moved folder by itself, a moment later, and keeps its place in the list.
    if !moved.is_empty() {
        std::thread::sleep(Duration::from_secs(3));
    }
    let there = |p: &Path| {
        let p = p.to_path_buf();
        !crate::fsys::hung(&p) && crate::bg::within(Duration::from_secs(10), move || p.is_dir()) == Some(true)
    };
    sync(&Windows, favorites, moved, there, &mut given, |g| crate::prefs::write(&file, text(g)));
}

/// `there`: whether a folder can be reached now; one that cannot waits for a later round.
fn sync(list: &impl List, favorites: &[PathBuf], moved: &[Moves], there: impl Fn(&Path) -> bool, given: &mut Vec<Given>, save: impl Fn(&[Given])) {
    let wanted: HashSet<String> = favorites.iter().map(|f| key(f)).collect();
    // Under these names Windows may still have what fm pinned.
    let mut old = vec![Vec::new(); given.len()];
    for moves in moved {
        for (g, old) in given.iter_mut().zip(&mut old) {
            if let Some((from, to)) = moves.iter().find(|m| key(&m.0) == key(&g.path)) {
                old.push(from.clone());
                g.path = to.clone();
            }
        }
    }
    let new: Vec<&PathBuf> = favorites.iter().filter(|f| f.to_str().is_some() && !given.iter().any(|g| key(&g.path) == key(f)) && there(f)).collect();
    if new.is_empty() && moved.is_empty() && given.iter().all(|g| wanted.contains(&key(&g.path))) {
        return;
    }
    let Some(mut now) = list.pinned() else { return };
    for (g, old) in given.iter().zip(old).filter(|(g, _)| g.ours && !has(&now, &g.path)) {
        for from in old.iter().filter(|p| has(&now, p) && !wanted.contains(&key(p))) {
            list.unpin(from);
            if wanted.contains(&key(&g.path)) && there(&g.path) {
                pin(list, &g.path);
            }
        }
    }
    for g in given.iter().filter(|g| g.ours && !wanted.contains(&key(&g.path)) && has(&now, &g.path)) {
        list.unpin(&g.path);
    }
    match list.pinned() {
        Some(n) => now = n,
        None => return,
    }
    // One that would not go is tried again another time.
    given.retain(|g| wanted.contains(&key(&g.path)) || g.ours && has(&now, &g.path));
    given.iter_mut().for_each(|g| g.ours &= has(&now, &g.path));
    save(given);
    for f in new {
        // The same folder may be among the favourites twice.
        if given.iter().any(|g| key(&g.path) == key(f)) {
            continue;
        }
        let Some(ours) = pin(list, f) else { return };
        given.push(Given { path: f.clone(), ours });
        save(given);
    }
}

fn has(v: &[PathBuf], p: &Path) -> bool {
    v.iter().any(|q| key(q) == key(p))
}

/// Pins `p` unless it is pinned. Whether that is fm's doing and changed nothing else; None when Windows
/// does not say what is pinned.
fn pin(list: &impl List, p: &Path) -> Option<bool> {
    let before = list.pinned()?;
    if has(&before, p) {
        return Some(false);
    }
    // What is pinned under a name that fm does not recognize loses its pin at the first call and gets it
    // back at the second.
    for _ in 0..2 {
        list.toggle(p);
        for _ in 0..5 {
            let after = list.pinned()?;
            if has(&after, p) {
                return Some(before.iter().all(|b| has(&after, b)));
            }
            std::thread::sleep(Duration::from_millis(if cfg!(test) { 0 } else { 200 }));
        }
    }
    crate::prefs::log("quick access: a favourite cannot be pinned");
    Some(false)
}

fn text(given: &[Given]) -> String {
    given.iter().map(|g| format!("{}{}\n", if g.ours { '+' } else { '=' }, g.path.display())).collect()
}

fn parse(text: &str) -> Vec<Given> {
    text.lines().filter_map(|l| Some(Given { ours: l.starts_with('+'), path: l.strip_prefix(['+', '='])?.into() })).collect()
}

struct Windows;

impl Windows {
    fn items() -> Result<Vec<(PathBuf, IShellItem2)>> {
        unsafe {
            let home: IShellItem = SHCreateItemFromParsingName(w!("shell:::{3936E9E4-D92C-4EEE-A85A-BC16D5EA0819}"), None)?;
            let items: IEnumShellItems = home.BindToHandler(None, &BHID_EnumItems)?;
            let mut key = Default::default();
            PSGetPropertyKeyFromName(w!("System.Home.IsPinned"), &mut key)?;
            let mut v = Vec::new();
            loop {
                let (mut one, mut n) = ([None], 0);
                items.Next(&mut one, Some(&mut n))?;
                let Some(i) = one[0].take() else { return Ok(v) };
                let i: IShellItem2 = i.cast()?;
                // The folders used often are among them, not pinned.
                if i.GetBool(&key).is_ok_and(|b| !b.as_bool()) {
                    continue;
                }
                let name = i.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)?;
                let path = name.to_string();
                CoTaskMemFree(Some(name.0 as *const _));
                v.push((path?.into(), i));
            }
        }
    }

    fn run(item: &IShellItem, verb: PCSTR) -> Result<()> {
        unsafe {
            let cm: IContextMenu = item.BindToHandler(None, &BHID_SFUIObject)?;
            // The menu learns its commands from being asked for them.
            let menu = CreatePopupMenu()?;
            let _ = cm.QueryContextMenu(menu, 0, 1, 0x7fff, CMF_NORMAL);
            let r = cm.InvokeCommand(&CMINVOKECOMMANDINFO { cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32, fMask: SEE_MASK_FLAG_NO_UI, lpVerb: verb, nShow: SW_SHOWNORMAL.0, ..Default::default() });
            let _ = DestroyMenu(menu);
            r
        }
    }
}

impl List for Windows {
    fn pinned(&self) -> Option<Vec<PathBuf>> {
        let v = Windows::items().inspect_err(|e| crate::prefs::log(&format!("quick access: {}", e.message()))).ok()?;
        Some(v.into_iter().map(|i| i.0).collect())
    }

    // What came of it the list says, not the answer: an error may have changed it.
    fn toggle(&self, p: &Path) {
        let _ = unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(p), None) }.and_then(|i| Windows::run(&i, s!("pintohome")));
    }

    /// Through the item in the list: its folder may be gone.
    fn unpin(&self, p: &Path) {
        if let Some(i) = Windows::items().unwrap_or_default().into_iter().find(|i| key(&i.0) == key(p)) {
            let _ = i.1.cast().and_then(|i| Windows::run(&i, s!("unpinfromhome")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Behaves as Windows was seen to.
    #[derive(Default)]
    struct Fake {
        pins: RefCell<Vec<PathBuf>>,
        /// One folder under two names.
        alias: Option<(PathBuf, PathBuf)>,
        /// Shown under no name that fm knows.
        unseen: Option<PathBuf>,
        silent: bool,
    }

    impl List for Fake {
        fn pinned(&self) -> Option<Vec<PathBuf>> {
            (!self.silent).then(|| self.pins.borrow().iter().filter(|p| Some(*p) != self.unseen.as_ref()).cloned().collect())
        }
        fn toggle(&self, p: &Path) {
            let mut v = self.pins.borrow_mut();
            if let Some((_, other)) = self.alias.as_ref().filter(|a| a.0 == p)
                && let Some(i) = v.iter().position(|q| q == other)
            {
                v[i] = p.into();
            } else if has(&v, p) {
                v.retain(|q| key(q) != key(p));
            } else {
                v.push(p.into());
            }
        }
        fn unpin(&self, p: &Path) {
            self.pins.borrow_mut().retain(|q| key(q) != key(p));
        }
    }

    fn paths(v: &[&str]) -> Vec<PathBuf> {
        v.iter().map(PathBuf::from).collect()
    }

    /// A list, what was handed over (as the file says it) and rounds over both.
    struct Run(Fake, String);

    impl Run {
        fn new(pins: &[&str]) -> Run {
            Run(Fake { pins: paths(pins).into(), ..Default::default() }, String::new())
        }
        fn moved(&mut self, favorites: &[&str], moved: &[&[(&str, &str)]]) -> Vec<PathBuf> {
            let (mut given, saved) = (parse(&self.1), RefCell::new(self.1.clone()));
            let moved: Vec<Moves> = moved.iter().map(|v| v.iter().map(|m| (m.0.into(), m.1.into())).collect()).collect();
            sync(&self.0, &paths(favorites), &moved, |p| !p.starts_with("U:"), &mut given, |g| *saved.borrow_mut() = text(g));
            self.1 = saved.into_inner();
            self.0.pins.borrow().clone()
        }
        fn go(&mut self, favorites: &[&str]) -> Vec<PathBuf> {
            self.moved(favorites, &[])
        }
    }

    #[test]
    fn favourites_go_there_and_away_but_the_users_own_pins_stay() {
        let mut r = Run::new(&[r"C:\Moje", r"\\?\C:\Dlouhá"]);
        // Pinned by the user under another case, or as a long path: a second "Připnout" would unpin it.
        let all = [r"c:\moje", r"C:\Dlouhá", r"C:\Faktury", r"C:\Faktury"];
        let there = paths(&[r"C:\Moje", r"\\?\C:\Dlouhá", r"C:\Faktury"]);
        assert_eq!(r.go(&all), there);
        assert_eq!(r.go(&all), there);
        assert_eq!(r.1, "=c:\\moje\n=C:\\Dlouhá\n+C:\\Faktury\n");
        assert_eq!(r.go(&[]), there[..2]);
        assert_eq!(r.1, "");
        assert_eq!(r.go(&all[2..]), there);
    }

    #[test]
    fn what_the_user_unpins_in_windows_does_not_come_back() {
        let mut r = Run::new(&[]);
        r.go(&[r"C:\a", r"C:\b"]);
        r.0.unpin(Path::new(r"C:\a"));
        assert_eq!(r.go(&[r"C:\a", r"C:\b", r"C:\c"]), paths(&[r"C:\b", r"C:\c"]));
        // Pinned by them again, it is theirs.
        r.0.toggle(Path::new(r"C:\a"));
        assert_eq!(r.go(&[]), paths(&[r"C:\a"]));
    }

    #[test]
    fn a_moved_favourite_stays_fms() {
        for followed in [true, false] {
            let mut r = Run::new(&[r"C:\Moje"]);
            r.go(&[r"C:\Moje", r"C:\a"]);
            if followed {
                *r.0.pins.borrow_mut() = paths(&[r"C:\Moje2", r"C:\c"]);
            }
            let after = r.moved(&[r"C:\Moje2", r"C:\c"], &[&[(r"C:\Moje", r"C:\Moje2"), (r"C:\a", r"C:\b")], &[(r"C:\b", r"C:\c")]]);
            // What the user pinned themself Windows follows or not, as it does without fm.
            assert_eq!(after, paths(&[if followed { r"C:\Moje2" } else { r"C:\Moje" }, r"C:\c"]));
            assert_eq!(r.go(&[]).len(), 1, "{followed}");
        }
    }

    #[test]
    fn two_favourites_that_changed_names_keep_their_pins() {
        let mut r = Run::new(&[]);
        r.go(&[r"C:\a", r"C:\b"]);
        assert_eq!(r.moved(&[r"C:\b", r"C:\a"], &[&[(r"C:\a", r"C:\b"), (r"C:\b", r"C:\a")]]).len(), 2);
        assert_eq!(r.go(&[]), paths(&[]));
    }

    #[test]
    fn in_doubt_a_pin_is_the_users() {
        // The user's pin of the same folder under another name: Windows writes it over.
        let mut r = Run::new(&[r"C:\d\cil"]);
        r.0.alias = Some((r"S:\cil".into(), r"C:\d\cil".into()));
        assert_eq!(r.go(&[r"S:\cil"]), paths(&[r"S:\cil"]));
        assert_eq!(r.go(&[]), paths(&[r"S:\cil"]));
        // Pinned, but not to be recognized: it is not lost.
        let mut r = Run::new(&[r"C:\jinak"]);
        r.0.unseen = Some(r"C:\jinak".into());
        assert_eq!(r.go(&[r"C:\jinak"]), paths(&[r"C:\jinak"]));
        assert_eq!(r.go(&[]), paths(&[r"C:\jinak"]));
        // The file with what was handed over is lost.
        let mut r = Run::new(&[]);
        r.go(&[r"C:\a"]);
        r.1.clear();
        r.go(&[r"C:\a"]);
        assert_eq!(r.go(&[]), paths(&[r"C:\a"]));
    }

    #[test]
    fn nothing_is_done_blindly() {
        // Windows does not say what is pinned: nothing changes, and it is tried again.
        let mut r = Run::new(&[r"C:\a"]);
        r.0.silent = true;
        assert_eq!(r.go(&[r"C:\a", r"C:\b"]), paths(&[r"C:\a"]));
        assert_eq!(r.1, "");
        r.0.silent = false;
        assert_eq!(r.go(&[r"C:\a", r"C:\b"]), paths(&[r"C:\a", r"C:\b"]));
        r.0.silent = true;
        r.go(&[r"C:\a"]);
        r.0.silent = false;
        assert_eq!(r.go(&[r"C:\a"]), paths(&[r"C:\a"]));
        // A folder that is away waits.
        assert_eq!(r.go(&[r"C:\a", r"U:\x"]), paths(&[r"C:\a"]));
        assert_eq!(r.1, "=C:\\a\n");
    }

    /// Reads the real list, changes nothing.
    #[test]
    fn windows_says_what_is_pinned() {
        crate::bg::in_com(|| assert!(Windows::items().is_ok())).unwrap();
    }
}
