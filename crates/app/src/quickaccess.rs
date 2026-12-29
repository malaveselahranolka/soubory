//! The favourites also in Windows' Quick access: Explorer's own panel and the Open and Save windows of
//! other programs show them. What fm pinned there goes again when it leaves the favourites; what the user
//! pinned there stays, and what they unpinned there does not come back. Only the resident fm does this;
//! pickers and test runs never touch the user's list.
use crate::shell::ops::key;
use std::{
    collections::HashSet,
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Storage::FileSystem::QueryDosDeviceW,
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
    mark: Mark,
    /// Names it had until now: Windows may still have what fm pinned under them.
    was: Vec<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mark {
    /// fm pinned it, and nobody has unpinned it since.
    Ours,
    /// The user's to pin and unpin. So is one in doubt: it stays.
    Theirs,
    /// It could not be pinned. Tried again when fm starts anew.
    Tried,
}

/// Windows' list, or a test's own.
trait List {
    /// What is pinned or may be; None when Windows does not say.
    fn pinned(&self) -> Option<Vec<PathBuf>>;
    /// Windows' own "Připnout": it takes the pin away from what is pinned already. None when it did not end.
    fn toggle(&self, p: &Path) -> Option<()>;
    fn unpin(&self, p: &Path) -> Option<()>;
    /// The folder by its drive or share: `S:` may be a folder of `C:`, `Z:` a share.
    fn real(&self, p: &Path) -> String;
}

/// Where favourites were and are now, after one operation (two may have changed names with each other),
/// and whether that is a folder they were merged into.
type Moves = Vec<(PathBuf, PathBuf, bool)>;

/// What the next round is to do.
struct Next {
    favorites: Option<Vec<PathBuf>>,
    /// The way to these favourites.
    moved: Vec<Moves>,
    /// The way to the next ones.
    ahead: Vec<Moves>,
    /// A thread is at it.
    busy: bool,
}

static NEXT: Mutex<Next> = Mutex::new(Next { favorites: None, moved: Vec::new(), ahead: Vec::new(), busy: false });

/// Favourites are somewhere else now; [`refresh`] follows.
pub fn moved(moves: Moves) {
    if crate::win::is_resident() && !moves.is_empty() {
        NEXT.lock().unwrap().ahead.push(moves);
    }
}

fn file() -> PathBuf {
    crate::prefs::data_dir().join("quick.txt")
}

/// For a user who starts anew: what is pinned is theirs.
pub fn forget() {
    let _ = std::fs::remove_file(file());
}

/// Held while Windows is asked for one change, together with what is written down of it.
static CHANGE: Mutex<()> = Mutex::new(());
static ENDING: AtomicBool = AtomicBool::new(false);

/// None once fm ends.
fn change() -> Option<MutexGuard<'static, ()>> {
    CHANGE.lock().ok().filter(|_| !ENDING.load(SeqCst))
}

/// fm ends: a change under way is waited for, and no other one begins. What is still to do is done at the
/// next start.
pub fn end() {
    ENDING.store(true, SeqCst);
    for _ in 0..20 {
        if let Ok(held) = CHANGE.try_lock() {
            return std::mem::forget(held);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Brings Quick access in line with the favourites, off the UI thread.
pub fn refresh(favorites: Vec<PathBuf>) {
    // Settings that could not be read say nothing about the favourites.
    if !crate::win::is_resident() || !crate::prefs::known() {
        return;
    }
    let mut n = NEXT.lock().unwrap();
    n.favorites = Some(favorites);
    let mut ahead = std::mem::take(&mut n.ahead);
    n.moved.append(&mut ahead);
    if std::mem::replace(&mut n.busy, true) {
        return;
    }
    std::thread::spawn(|| {
        let mut first = !std::mem::replace(&mut *STARTED.lock().unwrap(), true);
        loop {
            let mut n = NEXT.lock().unwrap();
            let Some(job) = n.take() else {
                n.busy = false;
                return;
            };
            drop(n);
            let _ = std::panic::catch_unwind(|| round(job, first));
            first = false;
        }
    });
}

static STARTED: Mutex<bool> = Mutex::new(false);

impl Next {
    fn take(&mut self) -> Option<(Vec<PathBuf>, Vec<Moves>)> {
        Some((self.favorites.take()?, std::mem::take(&mut self.moved)))
    }
}

fn round((mut favorites, mut moved): (Vec<PathBuf>, Vec<Moves>), first: bool) {
    let file = file();
    let Some(mut given) = load(&file) else { return };
    let save = |g: &[Given]| crate::prefs::write(&file, text(g));
    if first {
        given.retain(|g| g.mark != Mark::Tried);
    }
    // Windows follows a moved folder by itself, a moment later, and keeps its place in the list.
    while !moved.is_empty() {
        moved.iter().for_each(|m| lead(&mut given, m));
        save(&given);
        std::thread::sleep(Duration::from_secs(3));
        moved.clear();
        if let Some(newer) = NEXT.lock().unwrap().take() {
            (favorites, moved) = newer;
        }
    }
    let there = |p: &Path| {
        let p = p.to_path_buf();
        !crate::fsys::hung(&p) && crate::bg::within(Duration::from_secs(5), move || p.is_dir()) == Some(true)
    };
    if sync(&Windows, &favorites, there, &mut given, save).is_none() && !ENDING.load(SeqCst) {
        crate::prefs::log("quick access: Windows did not answer");
    }
}

/// None when the file cannot be read now. Then nothing is known of whose the pins are.
fn load(file: &Path) -> Option<Vec<Given>> {
    if let Some(t) = crate::prefs::waiting(file) {
        return Some(parse(&t));
    }
    for _ in 0..5 {
        match std::fs::read_to_string(file) {
            Ok(t) => return Some(parse(&t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
            // A backup or an antivirus has it open: gone in a moment.
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    None
}

/// What was handed over goes along with the favourites.
fn lead(given: &mut Vec<Given>, moves: &Moves) {
    let mut led: Vec<Given> = Vec::new();
    for mut g in given.drain(..) {
        // The folder that fm's was merged into may be pinned by the user: it is looked at as a new one.
        let to = moves.iter().find(|m| key(&m.0) == key(&g.path)).filter(|m| !m.2 || g.mark != Mark::Ours);
        if let Some((from, to, _)) = to {
            if g.mark == Mark::Ours {
                g.was.push(from.clone());
            }
            g.path = to.clone();
        }
        match led.iter_mut().find(|l| key(&l.path) == key(&g.path)) {
            Some(l) => {
                l.was.append(&mut g.was);
                if l.mark != g.mark {
                    l.mark = Mark::Theirs;
                }
            }
            None => led.push(g),
        }
    }
    *given = led;
}

/// `there`: whether a folder can be reached now; one that cannot waits for a later round. None when
/// Windows stopped answering or fm ends.
fn sync(list: &impl List, favorites: &[PathBuf], there: impl Fn(&Path) -> bool, given: &mut Vec<Given>, save: impl Fn(&[Given])) -> Option<()> {
    let wanted: HashSet<String> = favorites.iter().map(|f| key(f)).collect();
    let new: Vec<&PathBuf> = favorites.iter().filter(|f| f.to_str().is_some() && !given.iter().any(|g| key(&g.path) == key(f))).collect();
    if new.is_empty() && given.iter().all(|g| g.mark != Mark::Ours && g.was.is_empty() && wanted.contains(&key(&g.path))) {
        return Some(());
    }
    let before = given.clone();
    let now = list.pinned()?;
    for g in given.iter_mut() {
        let was = std::mem::take(&mut g.was);
        // Windows did not follow. (Where it did, the old name may be another folder's by now.)
        let old: Vec<_> = was.iter().filter(|p| !has(&now, &g.path) && has(&now, p) && !wanted.contains(&key(p))).collect();
        if !old.is_empty() {
            let _change = change()?;
            old.into_iter().try_for_each(|p| list.unpin(p))?;
            if wanted.contains(&key(&g.path)) && there(&g.path) {
                g.mark = pin(list, &g.path, &list.pinned()?)?;
            }
        }
    }
    let gone = |g: &Given| !wanted.contains(&key(&g.path)) && g.mark == Mark::Ours && has(&now, &g.path);
    // Said before it is done, here and below: whatever ends fm in a change does not end it again at
    // every start.
    for i in (0..given.len()).rev().filter(|&i| gone(&given[i])).collect::<Vec<_>>() {
        let _change = change()?;
        let g = given.remove(i);
        save(given);
        list.unpin(&g.path)?;
        // One that would not go is tried again another time.
        if has(&list.pinned()?, &g.path) {
            given.insert(i, g);
            save(given);
        }
    }
    let now = list.pinned()?;
    given.retain(|g| wanted.contains(&key(&g.path)) || g.mark == Mark::Ours && has(&now, &g.path));
    for g in given.iter_mut().filter(|g| g.mark == Mark::Ours && !has(&now, &g.path)) {
        // Unpinned by the user; one that is gone from the disk may just be on its way elsewhere.
        if there(&g.path) {
            g.mark = Mark::Theirs;
        }
    }
    if *given != before {
        save(given);
    }
    for f in new {
        // The same folder may be among the favourites twice.
        if given.iter().any(|g| key(&g.path) == key(f)) || !there(f) {
            continue;
        }
        let _change = change()?;
        let now = list.pinned()?;
        let pinned = now.iter().any(|p| list.real(p) == list.real(f));
        given.push(Given { path: f.clone(), mark: if pinned { Mark::Theirs } else { Mark::Ours }, was: Vec::new() });
        save(given);
        if !pinned {
            given.last_mut()?.mark = pin(list, f, &now)?;
            save(given);
        }
    }
    Some(())
}

fn has(v: &[PathBuf], p: &Path) -> bool {
    v.iter().any(|q| key(q) == key(p))
}

/// Pins `p`, which is not among those pinned `before`, and says whose the pin is. None when Windows
/// stopped answering.
fn pin(list: &impl List, p: &Path, before: &[PathBuf]) -> Option<Mark> {
    // What is pinned under a name that fm does not recognize loses its pin at the first call and gets it
    // back at the second.
    for _ in 0..2 {
        list.toggle(p)?;
        for _ in 0..5 {
            let after = list.pinned()?;
            if has(&after, p) {
                return Some(if before.iter().all(|b| has(&after, b)) { Mark::Ours } else { Mark::Theirs });
            }
            std::thread::sleep(Duration::from_millis(if cfg!(test) { 0 } else { 200 }));
        }
    }
    crate::prefs::log("quick access: a favourite cannot be pinned");
    Some(Mark::Tried)
}

const MARKS: [(char, Mark); 3] = [('+', Mark::Ours), ('=', Mark::Theirs), ('?', Mark::Tried)];

fn text(given: &[Given]) -> String {
    given.iter().flat_map(|g| MARKS.iter().filter(|m| m.1 == g.mark).map(|m| format!("{}{}\n", m.0, g.path.display()))).collect()
}

fn parse(text: &str) -> Vec<Given> {
    text.lines().filter_map(|l| MARKS.iter().find_map(|m| Some(Given { path: l.strip_prefix(m.0)?.into(), mark: m.1, was: Vec::new() }))).collect()
}

/// What Windows needs longer for is given up.
const LIMIT: Duration = Duration::from_secs(30);

/// Runs `f` where the shell's menus are (shell/host.rs), None when it does not end: a menu brings in the
/// extensions of other programs, which may hang or crash. `f` is told till when somebody waits for it.
fn apart<T: Send + 'static>(f: impl FnOnce(Instant) -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    let till = Instant::now() + LIMIT;
    crate::shell::behind(move || drop(tx.send(f(till))));
    rx.recv_timeout(LIMIT).ok()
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
                let path = OsString::from_wide(name.as_wide());
                CoTaskMemFree(Some(name.0 as *const _));
                v.push((path.into(), i));
            }
        }
    }

    fn run(item: &IShellItem, verb: PCSTR, till: Instant) -> Result<()> {
        unsafe {
            let cm: IContextMenu = item.BindToHandler(None, &BHID_SFUIObject)?;
            // The menu learns its commands from being asked for them.
            let menu = CreatePopupMenu()?;
            let _ = cm.QueryContextMenu(menu, 0, 1, 0x7fff, CMF_NORMAL);
            // Too late: the user may have changed the list since.
            if Instant::now() >= till {
                return DestroyMenu(menu);
            }
            let r = cm.InvokeCommand(&CMINVOKECOMMANDINFO { cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32, fMask: SEE_MASK_FLAG_NO_UI, lpVerb: verb, nShow: SW_SHOWNORMAL.0, ..Default::default() });
            let _ = DestroyMenu(menu);
            r
        }
    }
}

impl List for Windows {
    fn pinned(&self) -> Option<Vec<PathBuf>> {
        crate::bg::within(LIMIT, || Windows::items().map(|v| v.into_iter().map(|i| i.0).collect::<Vec<_>>()))?.inspect_err(|e| crate::prefs::log(&format!("quick access: {}", e.message()))).ok()
    }

    // What came of it the list says, not the answer: an error may have changed it.
    fn toggle(&self, p: &Path) -> Option<()> {
        let p = HSTRING::from(p);
        apart(move |till| drop(unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(&p, None) }.and_then(|i| Windows::run(&i, s!("pintohome"), till))))
    }

    /// Through the item in the list: its folder may be gone.
    fn unpin(&self, p: &Path) -> Option<()> {
        let p = key(p);
        apart(move |till| {
            if let Some(i) = Windows::items().unwrap_or_default().into_iter().find(|i| key(&i.0) == p) {
                let _ = i.1.cast().and_then(|i| Windows::run(&i, s!("unpinfromhome"), till));
            }
        })
    }

    fn real(&self, p: &Path) -> String {
        let p = key(p);
        let Some((drive, rest)) = p.split_at_checked(2).filter(|s| s.0.ends_with(':')) else { return p };
        let mut buf = [0u16; 1024];
        let n = unsafe { QueryDosDeviceW(&HSTRING::from(drive), Some(&mut buf)) };
        let of = String::from_utf16_lossy(&buf[..buf[..n as usize].iter().position(|&c| c == 0).unwrap_or(0)]);
        let to = of.strip_prefix(r"\??\").map(str::to_string).or_else(|| crate::placebar::share(Path::new(drive)));
        to.map_or(p.clone(), |t| key(Path::new(&t)) + rest)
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
        /// Shown under no name that fm knows.
        unseen: Option<PathBuf>,
        /// Nothing comes of pinning it.
        dead: Option<PathBuf>,
        gone: Vec<PathBuf>,
        silent: bool,
        stuck: bool,
    }

    impl List for Fake {
        fn pinned(&self) -> Option<Vec<PathBuf>> {
            (!self.silent).then(|| self.pins.borrow().iter().filter(|p| Some(*p) != self.unseen.as_ref()).cloned().collect())
        }
        fn toggle(&self, p: &Path) -> Option<()> {
            let mut v = self.pins.borrow_mut();
            if self.stuck {
                return None;
            } else if self.dead.as_deref() == Some(p) {
            } else if has(&v, p) {
                v.retain(|q| key(q) != key(p));
            } else {
                v.push(p.into());
            }
            Some(())
        }
        fn unpin(&self, p: &Path) -> Option<()> {
            if self.stuck {
                return None;
            }
            self.pins.borrow_mut().retain(|q| key(q) != key(p));
            Some(())
        }
        fn real(&self, p: &Path) -> String {
            key(p).replace("s:", r"c:\d")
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
        fn moved(&mut self, favorites: &[&str], moved: &[&[(&str, &str, bool)]]) -> Vec<PathBuf> {
            let (mut given, saved) = (parse(&self.1), RefCell::new(self.1.clone()));
            for m in moved {
                lead(&mut given, &m.iter().map(|m| (m.0.into(), m.1.into(), m.2)).collect());
                *saved.borrow_mut() = text(&given);
            }
            let away = |p: &Path| p.starts_with("U:") || self.0.gone.iter().any(|g| g == p);
            sync(&self.0, &paths(favorites), |p| !away(p), &mut given, |g| *saved.borrow_mut() = text(g));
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
        // Any window that opens finds out.
        assert_eq!(r.go(&[r"C:\a", r"C:\b"]), paths(&[r"C:\b"]));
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
            let after = r.moved(&[r"C:\Moje2", r"C:\c"], &[&[(r"C:\Moje", r"C:\Moje2", false), (r"C:\a", r"C:\b", false)], &[(r"C:\b", r"C:\c", false)]]);
            // What the user pinned themself Windows follows or not, as it does without fm.
            assert_eq!(after, paths(&[if followed { r"C:\Moje2" } else { r"C:\Moje" }, r"C:\c"]));
            assert_eq!(r.go(&[]).len(), 1, "{followed}");
        }
        // Renamed and back before Windows was asked.
        let mut r = Run::new(&[]);
        r.go(&[r"C:\a"]);
        assert_eq!(r.moved(&[r"C:\a"], &[&[(r"C:\a", r"C:\b", false)], &[(r"C:\b", r"C:\a", false)]]), paths(&[r"C:\a"]));
        assert_eq!(r.1, "+C:\\a\n");
        // Windows was faster than fm's own news of it: nobody has unpinned it.
        *r.0.pins.borrow_mut() = paths(&[r"C:\b"]);
        r.0.gone = paths(&[r"C:\a"]);
        r.go(&[r"C:\a"]);
        assert_eq!(r.moved(&[r"C:\b"], &[&[(r"C:\a", r"C:\b", false)]]), paths(&[r"C:\b"]));
        assert_eq!(r.go(&[]), paths(&[]));
    }

    #[test]
    fn the_old_name_may_be_another_folders_by_now() {
        // The user's own takes the name that fm's had.
        let mut r = Run::new(&[r"C:\novy"]);
        r.go(&[r"C:\web"]);
        *r.0.pins.borrow_mut() = paths(&[r"C:\web", r"C:\stary"]);
        assert_eq!(r.moved(&[r"C:\stary"], &[&[(r"C:\web", r"C:\stary", false)]]), paths(&[r"C:\web", r"C:\stary"]));
        assert_eq!(r.go(&[]), paths(&[r"C:\web"]));
    }

    #[test]
    fn two_favourites_that_changed_names_keep_their_pins() {
        let mut r = Run::new(&[]);
        r.go(&[r"C:\a", r"C:\b"]);
        assert_eq!(r.moved(&[r"C:\b", r"C:\a"], &[&[(r"C:\a", r"C:\b", false), (r"C:\b", r"C:\a", false)]]).len(), 2);
        assert_eq!(r.go(&[]), paths(&[]));
    }

    #[test]
    fn a_favourite_merged_into_a_folder_of_the_users_takes_no_pin_from_them() {
        // The other folder is a favourite too, or only pinned.
        for favorites in [&[r"C:\f", r"D:\f"][..], &[r"C:\f"]] {
            let mut r = Run::new(&[r"D:\f"]);
            assert_eq!(r.go(favorites), paths(&[r"D:\f", r"C:\f"]));
            assert_eq!(r.moved(&[r"D:\f"], &[&[(r"C:\f", r"D:\f", true)]]), paths(&[r"D:\f"]));
            assert_eq!(r.go(&[]), paths(&[r"D:\f"]));
        }
        // Nobody has pinned that one.
        let mut r = Run::new(&[]);
        r.go(&[r"C:\f"]);
        assert_eq!(r.moved(&[r"D:\f"], &[&[(r"C:\f", r"D:\f", true)]]), paths(&[r"D:\f"]));
        assert_eq!(r.go(&[]), paths(&[]));
    }

    #[test]
    fn in_doubt_a_pin_is_the_users() {
        // The user's pin of the same folder under another name: Windows would write it over.
        let mut r = Run::new(&[r"C:\d\cil"]);
        assert_eq!(r.go(&[r"S:\cil"]), paths(&[r"C:\d\cil"]));
        assert_eq!(r.go(&[]), paths(&[r"C:\d\cil"]));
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

    #[test]
    fn what_cannot_be_pinned_is_left_until_the_next_start() {
        // A server went away meanwhile.
        let mut r = Run::new(&[]);
        r.0.dead = Some(r"C:\a".into());
        assert_eq!(r.go(&[r"C:\a", r"C:\b"]), paths(&[r"C:\b"]));
        assert_eq!(r.1, "?C:\\a\n+C:\\b\n");
        r.0.dead = None;
        assert_eq!(r.go(&[r"C:\a", r"C:\b"]), paths(&[r"C:\b"]));
        // An extension hangs or crashes in the menu: not once more at every start.
        let mut r = Run::new(&[]);
        r.0.stuck = true;
        r.go(&[r"C:\a"]);
        assert_eq!(r.1, "+C:\\a\n");
        r.0.stuck = false;
        assert_eq!(r.go(&[r"C:\a"]), paths(&[]));
        assert_eq!(r.1, "=C:\\a\n");
        r.0.stuck = true;
        r.1 = "+C:\\b\n+C:\\a\n".into();
        *r.0.pins.borrow_mut() = paths(&[r"C:\b", r"C:\a"]);
        r.go(&[]);
        // What it did not get to stays fm's.
        assert_eq!(r.1, "+C:\\b\n");
        r.0.stuck = false;
        assert_eq!(r.go(&[]), paths(&[r"C:\a"]));
        r.1 = "=C:\\a\n".into();
        r.0.unpin(Path::new(r"C:\a"));
        // It ended after all.
        r.1 = "+C:\\a\n".into();
        r.0.toggle(Path::new(r"C:\a"));
        assert_eq!(r.go(&[r"C:\a"]), paths(&[r"C:\a"]));
        assert_eq!(r.go(&[]), paths(&[]));
    }

    #[test]
    fn a_file_that_cannot_be_read_is_no_empty_one() {
        let dir = std::env::temp_dir().join(format!("fm-quick-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("quick.txt")).unwrap();
        assert!(load(&dir.join("quick.txt")).is_none());
        assert_eq!(load(&dir.join("neni.txt")), Some(Vec::new()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_hangs_or_panics_apart_is_given_up() {
        assert_eq!(apart(|_| 7), Some(7));
        assert_eq!(apart(|_| -> i32 { panic!("a test") }), None);
    }

    #[test]
    fn a_drive_that_stands_for_a_folder_is_that_folder() {
        assert_eq!(Windows.real(Path::new(r"C:\Windows")), r"c:\windows");
        assert_eq!(Windows.real(Path::new(r"\\Server\Share\x")), r"\\server\share\x");
        assert_eq!(Windows.real(Path::new(r"\\?\C:\x")), r"c:\x");
    }

    /// Reads the real list, changes nothing.
    #[test]
    fn windows_says_what_is_pinned() {
        assert!(Windows.pinned().is_some());
    }
}
