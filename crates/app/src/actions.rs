//! „Rychlé akce“: what fm does itself with the selected pictures (turning, another size, another
//! format). Here is what a selection offers, the run over all its files as one step for undo, and
//! what is said at the end; the work on one file is `picture.rs`.
use crate::app::{App, Loc};
use crate::picture::{self, Format, Job, New, No, Turned};
use crate::progress::{self, Plan};
use crate::shell::ops::{self, Fact, Item, Kind, Report};
use crate::shell::{self, C_CROP, C_MERGE, C_RESIZE, C_TO_JPG, C_TO_PDF, C_TO_PNG, C_TURN_LEFT, C_TURN_RIGHT};
use crate::swap::{self, Stamp};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Imaging::WICRect;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::core::HRESULT;

pub mod merge;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Act {
    /// To the right by so many quarters.
    Turn(u8),
    /// The longer side has at most so many pixels.
    Resize(u32),
    Convert(Format),
    /// To this part of the picture in Quick Look, which was read from the file of then.
    Crop(WICRect, Option<Stamp>),
}

fn ext(p: &Path) -> String {
    p.extension().unwrap_or_default().to_string_lossy().to_lowercase()
}

/// By its name. An icon holds its picture in several sizes, which nobody wants turned or converted.
pub fn is_picture(p: &Path) -> bool {
    let e = ext(p);
    crate::preview::is_image(&e) && e != "ico"
}

fn is(p: &Path, f: Format) -> bool {
    match f {
        Format::Jpg => matches!(&*ext(p), "jpg" | "jpeg" | "jfif"),
        Format::Png => ext(p) == "png",
    }
}

/// Files to work with, and whether each is only online.
pub type Files = Vec<(PathBuf, bool)>;

/// The selected files, when every one of them is on a disk and `fits` by its name. What is in the Bin (a
/// search lists it) is none: a new file would lie there unseen, and one brought back would be turned.
fn chosen(app: &App, fits: fn(&Path) -> bool) -> Option<Files> {
    crate::shellns::selected_files(app)?;
    app.tab().sel.indices().into_iter().map(|i| row(app, fits, i)).collect()
}

/// Some of the selected files fit and some are something else.
fn mixed(app: &App, fits: fn(&Path) -> bool) -> bool {
    let (t, all) = (app.tab(), app.tab().sel.indices());
    crate::shellns::selected_files(app).is_some() && all.iter().any(|&i| row(app, fits, i).is_some()) && all.iter().any(|&i| t.entries[i].is_dir || !fits(&t.path_of(i)))
}

fn row(app: &App, fits: fn(&Path) -> bool, i: usize) -> Option<(PathBuf, bool)> {
    let t = app.tab();
    (!t.entries[i].is_dir && fits(&t.path_of(i)) && !crate::tags::binned(&t.path_of(i))).then(|| (t.path_of(i), fm_fs::attrs::is_cloud_placeholder(t.entries[i].attrs)))
}

/// Whether Quick Look may turn and crop this row: a picture on a disk, where fm changes files, and not
/// in the Bin, which a search lists too.
pub fn in_look(app: &App, i: usize) -> bool {
    let (t, e) = (app.tab(), &app.tab().entries[i]);
    let file = !e.is_dir && e.shell.is_none() && !matches!(t.loc, Loc::Shell { .. });
    let path = t.path_of(i);
    app.pick.is_none() && !t.loc.only_shows() && file && !e.is_placeholder() && is_picture(&path) && !crate::tags::binned(&path)
}

/// The rows of the menu „Rychlé akce“ for the selection, None for a line. Empty: it has none.
pub fn rows(app: &App) -> Vec<Option<(u32, &'static str)>> {
    if app.pick.is_some() || app.tab().loc.only_shows() {
        return Vec::new();
    }
    let merge = Some((C_MERGE, "Sloučit do PDF…"));
    let Some(paths) = chosen(app, is_picture) else {
        return if chosen(app, merge::fits).is_some_and(|p| p.len() > 1) { vec![merge] } else { Vec::new() };
    };
    let mut v = vec![Some((C_TURN_RIGHT, "Otočit doprava")), Some((C_TURN_LEFT, "Otočit doleva")), None];
    if paths.len() == 1 {
        v.push(Some((C_CROP, "Oříznout…")));
    }
    v.extend([Some((C_RESIZE, "Změnit velikost…")), None]);
    let to = [(Format::Jpg, C_TO_JPG, "Převést na JPG"), (Format::Png, C_TO_PNG, "Převést na PNG")];
    v.extend(to.into_iter().filter(|(f, ..)| !paths.iter().all(|p| is(&p.0, *f))).map(|(_, id, name)| Some((id, name))));
    v.extend([None, if paths.len() > 1 { merge } else { Some((C_TO_PDF, "Vytvořit PDF")) }]);
    v
}

/// A row of the menu or of the palette.
pub fn command(app: &mut App, id: u32) {
    match id {
        C_TURN_RIGHT => run(app, Act::Turn(1)),
        C_TURN_LEFT => run(app, Act::Turn(3)),
        C_RESIZE => crate::resize::open(app),
        C_CROP => match ready(app) {
            Some(p) if p.len() == 1 => crate::quicklook::crop(app),
            Some(_) => app.fail("Nejdřív vyberte jeden obrázek."),
            None => {}
        },
        C_TO_JPG => run(app, Act::Convert(Format::Jpg)),
        C_TO_PNG => run(app, Act::Convert(Format::Png)),
        C_MERGE => merge::open(app),
        C_TO_PDF => merge::one(app),
        _ => {}
    }
}

/// The pictures to work with, or the reason on screen.
pub fn ready(app: &mut App) -> Option<Files> {
    checked(app, is_picture, "obrázky", "obrázky")
}

/// `what` is to be selected, and nothing but `only`.
fn checked(app: &mut App, fits: fn(&Path) -> bool, what: &str, only: &str) -> Option<Files> {
    if app.refuses() {
        return None;
    }
    let paths = chosen(app, fits);
    match &paths {
        None if mixed(app, fits) => app.fail(&format!("Vybrané jsou i jiné položky než {only}.")),
        None => app.fail(&format!("Nejdřív vyberte {what}.")),
        Some(p) if p.iter().any(|p| crate::fsys::hung(&p.0)) => {
            app.fail(shell::HUNG);
            return None;
        }
        _ => {}
    }
    paths
}

fn run(app: &mut App, act: Act) {
    let Some(mut files) = ready(app) else { return };
    let all = files.len();
    if let Act::Convert(f) = act {
        files.retain(|p| !is(&p.0, f));
        if files.is_empty() {
            return app.note(&already(all, f));
        }
    }
    go(app, act, files);
}

/// `act` on these, once what is only online may be downloaded.
pub fn go(app: &mut App, act: Act, files: Files) {
    let far = files.iter().filter(|f| f.1).count();
    if far == 0 || ask(app, &far_question(far)) {
        start(app, act, files.into_iter().map(|f| f.0).collect(), far > 0);
    }
}

fn ask(app: &App, text: &str) -> bool {
    #[cfg(test)]
    return tests::ANSWER.with(|a| a.replace(None)).is_some_and(|(want, yes)| {
        assert_eq!(text, want);
        !app.offscreen || yes
    });
    #[cfg(not(test))]
    crate::win::confirm(app, text)
}

/// `fetch`: files that are only online may be downloaded.
fn start(app: &mut App, act: Act, paths: Vec<PathBuf>, fetch: bool) {
    let told = Arc::new(Mutex::new(Told { all: paths.len(), ..Default::default() }));
    let plan = Plan { sources: paths.clone(), turns: matches!(act, Act::Turn(_)), ..Default::default() };
    let theirs = told.clone();
    let since = Instant::now();
    crate::undo::run_here(app, act.what(&paths), plan, move |owner| work(owner, act, &paths, fetch, &mut theirs.lock().unwrap()), Box::new(move |app, r| over(app, act, r, &told.lock().unwrap(), since)));
}

/// Turns or crops the picture `path` for Quick Look over the window `owner`. What came of it, and what
/// there is to say, goes there; to the window, when it does not show that picture any more.
pub fn look(owner: HWND, act: Act, path: PathBuf) {
    // A crop that has waited for this turn goes with it.
    let lost = |p: &Path, text: &str| format!("{text}{}", if crate::quicklook::saves(p) { " Výřez se neuložil." } else { "" }).trim_start().to_string();
    if crate::fsys::hung(&path) {
        let text = lost(&path, shell::HUNG);
        if crate::quicklook::over(owner, act, &path, false, None, None, &text).0 != Look::Here {
            to_window(crate::win::app_at(owner), |a| a.fail(&text));
        }
        return;
    }
    let told = Arc::new(Mutex::new((Told { all: 1, ..Default::default() }, None, None)));
    let (what, plan, asked) = (act.what(std::slice::from_ref(&path)), Plan { sources: vec![path.clone()], turns: matches!(act, Act::Turn(_)), ..Default::default() }, owner.0 as isize);
    let (theirs, one, since) = (told.clone(), path.clone(), Instant::now());
    let work = move |h| {
        let mut t = theirs.lock().unwrap();
        let r = work(h, act, std::slice::from_ref(&one), false, &mut t.0);
        t.1 = r.made.first().and_then(|p| Some((p.clone(), crate::fsys::entry_of(p)?)));
        t.2 = match r.facts.first() {
            Some(Fact::Turned { stamp, .. }) => Some(*stamp),
            _ => r.made.first().and_then(|p| p.metadata().ok()).and_then(|m| Some((m.len(), m.modified().ok()?))),
        };
        r
    };
    let after = move |mut app: Option<&mut App>, r: &Report| {
        let (told, new, left) = std::mem::take(&mut *told.lock().unwrap());
        let (done, said) = (!r.facts.is_empty(), words(act, &told, &r.made, None));
        let text = if done { said.clone() } else { lost(&path, &said) };
        let now = new.as_ref().map_or_else(|| path.clone(), |n| n.0.clone());
        let (look, then) = crate::quicklook::over(HWND(asked as *mut _), act, &path, done, new, left, &text);
        match look {
            Look::Here => _ = app.as_deref_mut().map(|a| select(a, r, since)),
            _ if text != said => to_window(app.as_deref_mut(), |a| a.fail(&text)),
            // The user is at another picture by now, and stays there.
            Look::Elsewhere => to_window(app.as_deref_mut(), |a| say(a, act, r, &told, true)),
            Look::Closed if app.is_some() => over(app.as_deref_mut(), act, r, &told, since),
            Look::Closed => to_window(None, |a| say(a, act, r, &told, true)),
        }
        if let Some(then) = then {
            crate::quicklook::after(some_window(app), HWND(asked as *mut _), now, left, then);
        }
    };
    crate::undo::run_plan(owner, what, plan, work, Box::new(after));
}

/// What Quick Look shows when an operation for it is over.
#[derive(PartialEq, Debug)]
pub enum Look {
    Here,
    Elsewhere,
    Closed,
}

/// The window that asked, or any other one when it has closed.
fn some_window(app: Option<&mut App>) -> Option<&mut App> {
    app.or_else(|| crate::win::windows().first().and_then(|&h| unsafe { crate::win::app_of(h).as_mut() }))
}

fn to_window(app: Option<&mut App>, f: impl FnOnce(&mut App)) {
    if let Some(a) = some_window(app) {
        f(a);
    }
}

// ---- on the worker -------------------------------------------------------------------------------

/// What came of the files, for the words at the end.
#[derive(Default, Debug, PartialEq)]
struct Told {
    all: usize,
    /// Changed or made anew.
    done: usize,
    /// Copies instead of a turned original: it would have lost something, or has more names.
    lossy: usize,
    linked: Vec<PathBuf>,
    /// Smaller already than asked for.
    small: usize,
    white: bool,
    first: bool,
    failed: Vec<(PathBuf, No)>,
}

enum Made {
    Turned(Fact),
    /// The same file as another one of the selected, and turned with it.
    Same,
    New(PathBuf),
    /// There are no rights for its folder: where it was written instead, and where the engine is to
    /// move it.
    Apart(PathBuf, PathBuf),
}

/// What else is to be said of one file.
#[derive(Clone, Copy, PartialEq)]
enum Why {
    Asked,
    Lossy,
    Linked,
}

/// The files that are being turned now, in all windows, by [`swap::key`].
static TURNING: (Mutex<BTreeSet<String>>, Condvar) = (Mutex::new(BTreeSet::new()), Condvar::new());

/// Nobody else turns the file while this lives.
struct Mine(String);

/// Waits for whoever turns the file now: a second turn has to begin with what the first one made.
/// None: the operation was stopped meanwhile.
fn mine(p: &Path) -> Option<Mine> {
    let key = swap::key(p);
    while !progress::stopped() {
        let mut now = TURNING.0.lock().unwrap_or_else(|e| e.into_inner());
        if now.insert(key.clone()) {
            return Some(Mine(key));
        }
        drop(TURNING.1.wait_timeout(now, Duration::from_millis(100)));
    }
    None
}

/// What began earlier, with its files by their keys.
type Before = Vec<(Arc<progress::Op>, BTreeSet<String>)>;

/// `turns`: only what turns its files. Whoever just reads a picture waits for that alone, for the user
/// has seen it turned since the key was pressed.
fn before(turns: bool) -> Before {
    let keys = |o: &progress::Op| o.sources().iter().filter(|p| !crate::fsys::hung(p)).map(|p| swap::key(p)).collect();
    progress::own_before().into_iter().filter(|o| !turns || o.turns()).map(|o| (o.clone(), keys(&o))).collect()
}

/// Waits for all of an earlier run that has the file too, not only for its turn: a file can be turned
/// back only in the order it was turned, and the steps lie in the order in which the runs end.
fn after(before: &Before, p: &Path, say: impl Fn(&str)) {
    if before.is_empty() {
        return;
    }
    let key = swap::key(p);
    for (op, _) in before.iter().filter(|b| b.1.contains(&key)) {
        while op.pending() && !progress::stopped() {
            say(&format!("čeká, až doběhne {}", op.what));
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Mine {
    fn drop(&mut self) {
        TURNING.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
        TURNING.1.notify_all();
    }
}

fn work(owner: HWND, act: Act, paths: &[PathBuf], fetch: bool, told: &mut Told) -> Report {
    progress::own(&act.title(paths));
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let apart = std::env::temp_dir().join(format!("fm-obrazky-{}-{}", std::process::id(), RUNS.fetch_add(1, Relaxed)));
    let (next, done, all) = (AtomicUsize::new(0), AtomicUsize::new(0), Mutex::new(Vec::new()));
    // By their keys, for those that come once more under another name.
    let turned = Mutex::new(BTreeSet::new());
    let before = match act {
        Act::Turn(_) => before(false),
        // (It knows what its picture looked like, and is told when a turn is to come first: `turn::Then`.)
        Act::Crop(..) => Vec::new(),
        _ => before(true),
    };
    let some = || {
        while !progress::stopped() {
            let i = next.fetch_add(1, Relaxed);
            let Some(p) = paths.get(i) else { return };
            progress::step(done.load(Relaxed), paths.len(), &ops::name(p));
            after(&before, p, |why| progress::step(done.load(Relaxed), paths.len(), why));
            if progress::stopped() {
                return;
            }
            let mine = if let Act::Turn(_) = act { mine(p).map(Some) } else { Some(None) };
            let Some(mine) = mine else { return };
            // The previews let go of what changes, until it has. (Not before its turn has come, which may
            // take minutes.)
            let _ours = mine.as_ref().map(|_| crate::preview::let_go([&**p]));
            let again = mine.as_ref().is_some_and(|m| turned.lock().unwrap().contains(&m.0));
            // One file must not take the record of the others with it.
            let one = || if again { Ok((Made::Same, Why::Asked, false, false)) } else { one(act, p, fetch, &apart) };
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(one)).unwrap_or(Err(No::Unread));
            match (&r, &mine) {
                (Ok((Made::Turned(_), ..)), Some(m)) => drop(turned.lock().unwrap().insert(m.0.clone())),
                (Ok((Made::Same, ..)), _) => shell::notify_changed(p),
                _ => {}
            }
            all.lock().unwrap().push((i, r));
            progress::step(done.fetch_add(1, Relaxed) + 1, paths.len(), &ops::name(p));
        }
    };
    std::thread::scope(|s| {
        for _ in 1..paths.len().min(4) {
            s.spawn(progress::helper(|| unsafe {
                let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
                some();
                if com {
                    CoUninitialize();
                }
            }));
        }
        some();
    });
    let mut all = all.into_inner().unwrap();
    all.sort_by_key(|r| r.0);
    let mut r = Report { cancelled: all.len() < paths.len(), ..Default::default() };
    let (mut late, mut taken) = (Vec::new(), std::collections::HashSet::new());
    for (i, made) in all {
        match made {
            Ok((made, why, white, first)) => {
                told.white |= white;
                told.first |= first;
                match why {
                    Why::Asked => {}
                    Why::Lossy => told.lossy += 1,
                    Why::Linked => told.linked.push(paths[i].clone()),
                }
                match made {
                    Made::Turned(f) => r.facts.push(f),
                    Made::Same => {}
                    Made::New(p) => r.facts.push(Fact::Created(p)),
                    Made::Apart(from, to) => {
                        let to = shell::free(to.parent().unwrap_or(&to), &ops::name(&to), &taken);
                        taken.insert(to.clone());
                        late.push(Item::onto(from, &to));
                    }
                }
            }
            Err(No::Small) => told.small += 1,
            Err(no) => told.failed.push((paths[i].clone(), no)),
        }
    }
    if !late.is_empty() {
        let moved = ops::run(owner, Kind::Move, late);
        r.facts.extend(moved.facts.into_iter().map(|f| if let Fact::Moved(_, to) = f { Fact::Created(to) } else { f }));
        // The engine has said why.
        r.failed.extend(moved.failed);
        r.cancelled |= moved.cancelled;
    }
    let _ = std::fs::remove_dir_all(&apart);
    told.done = r.facts.len();
    r.made = r.facts.iter().filter_map(|f| if let Fact::Created(p) = f { Some(p.clone()) } else { None }).collect();
    r.failed.extend(told.failed.iter().map(|(p, no)| ops::Failed { src: p.clone(), to: None, hr: if let No::Disk(hr) = no { hr.0 } else { windows::Win32::Foundation::E_FAIL.0 } }));
    r
}

/// Now, whatever it was when it was listed.
pub fn only_online(p: &Path) -> bool {
    ops::attrs(p).is_some_and(fm_fs::attrs::is_cloud_placeholder)
}

fn one(act: Act, p: &Path, fetch: bool, apart: &Path) -> Result<(Made, Why, bool, bool), No> {
    if !fetch && only_online(p) {
        // It has gone online since it was listed: nobody was asked.
        return Err(No::Disk(windows::Win32::Foundation::ERROR_CLOUD_FILE_NOT_IN_SYNC.to_hresult()));
    }
    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
    let (new, name, why) = match act {
        Act::Turn(quarters) => match picture::turn(p, quarters, None)? {
            Turned::Here(before, stamp) => return Ok((Made::Turned(turned(p, quarters, before, stamp)), Why::Asked, false, false)),
            Turned::Linked(new) => (new, format!("{stem} – otočené"), Why::Linked),
            Turned::Beside(new) => (new, format!("{stem} – otočené"), Why::Lossy),
        },
        Act::Resize(side) => (picture::made_of(p, &Job { side: Some(side), ..Default::default() })?, format!("{stem} – {side} px"), Why::Asked),
        Act::Convert(f) => (picture::made_of(p, &Job { format: Some(f), ..Default::default() })?, stem.into_owned(), Why::Asked),
        Act::Crop(part, was) => (picture::made_of(p, &Job { crop: Some(part), was, ..Default::default() })?, format!("{stem} – výřez"), Why::Asked),
    };
    let New { bytes, format, white, first } = new;
    let (dir, name) = (p.parent().ok_or(No::Unread)?, format!("{name}.{}", format.ext()));
    let made = match put_new(dir, &name, &bytes) {
        Ok(new) => {
            shell::notify_created(&new, false);
            Made::New(new)
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            std::fs::create_dir_all(apart)?;
            Made::Apart(shell::put_new(apart, &name, &bytes)?, dir.join(&name))
        }
        Err(e) => return Err(e.into()),
    };
    Ok((made, why, white, first))
}

fn put_new(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    #[cfg(test)]
    if ops::there(&dir.join("bez práv")) {
        return Err(std::io::Error::from_raw_os_error(5));
    }
    #[cfg(test)]
    if ops::there(&dir.join("dost")) {
        progress::tests::cancel_mine();
    }
    shell::put_new(dir, name, bytes)
}

/// The file `p` has just been turned: what undo has to know, and a word to the other programs.
fn turned(p: &Path, quarters: u8, before: SystemTime, stamp: Stamp) -> Fact {
    let _ = swap::step("turned");
    shell::notify_changed(p);
    Fact::Turned { path: p.to_path_buf(), quarters, stamp, before }
}

/// Takes a turn back for undo and redo. Why not comes with whether another try makes sense.
pub fn turn_back(p: &Path, quarters: u8, was: Stamp, before: SystemTime) -> Result<Fact, (bool, String)> {
    let name = ops::name(p);
    if std::fs::metadata(p).is_err() {
        return Err((ops::there(p), format!("„{name}“ tu už není")));
    }
    if only_online(p) {
        // It was freed from the disk since, and an undo does not ask.
        return Err((true, format!("„{name}“ je jen v cloudu")));
    }
    let Some(_mine) = mine(p) else { return Err((true, format!("„{name}“ se právě otáčí"))) };
    let _ours = crate::preview::let_go([p]);
    // The picture of then gets its time too: an earlier turn of the same file knows it by that.
    match picture::turn(p, 4 - quarters, Some((was, before))) {
        Ok(Turned::Here(now, stamp)) => Ok(turned(p, 4 - quarters, now, stamp)),
        // Something of it is not as it was: it got another name meanwhile. No copies are made here.
        Ok(_) => Err((false, format!("„{name}“ nejde otočit zpět"))),
        Err(No::Changed) => Err((false, format!("„{name}“ se mezitím změnil, otočení se nevrátilo"))),
        Err(no) => Err((true, reason(Act::Turn(1), p, &no).trim_end_matches('.').to_string())),
    }
}

// ---- words ---------------------------------------------------------------------------------------

/// 1 obrázek, 3 obrázky, 12 obrázků.
pub fn count(n: usize) -> String {
    match n {
        1 => "1 obrázek".into(),
        2..=4 => format!("{n} obrázky"),
        _ => format!("{n} obrázků"),
    }
}

/// The form that goes with so many.
fn by(n: usize, one: &'static str, few: &'static str, many: &'static str) -> &'static str {
    match n {
        1 => one,
        2..=4 => few,
        _ => many,
    }
}

impl Act {
    /// The step for undo.
    fn what(self, paths: &[PathBuf]) -> String {
        format!("{} {}", self.noun(), if let [p] = paths { format!("„{}“", ops::name(p)) } else { format!("{} obrázků", paths.len()) })
    }

    /// For undo: „otočení 12 obrázků“.
    fn noun(self) -> &'static str {
        match self {
            Act::Turn(_) => "otočení",
            Act::Resize(_) => "zmenšení",
            Act::Convert(_) => "převedení",
            Act::Crop(..) => "oříznutí",
        }
    }

    fn verb(self) -> &'static str {
        match self {
            Act::Turn(_) => "otočit",
            Act::Resize(_) => "zmenšit",
            Act::Convert(_) => "převést",
            Act::Crop(..) => "oříznout",
        }
    }

    /// For the panel: „Převádí se 12 obrázků“.
    fn title(self, paths: &[PathBuf]) -> String {
        let few = (2..=4).contains(&paths.len());
        let verb = match self {
            Act::Turn(_) if few => "Otáčejí",
            Act::Turn(_) => "Otáčí",
            Act::Resize(_) if few => "Zmenšují",
            Act::Resize(_) => "Zmenšuje",
            Act::Convert(_) if few => "Převádějí",
            Act::Convert(_) => "Převádí",
            Act::Crop(..) => "Ořezává",
        };
        format!("{verb} se {}", if let [p] = paths { format!("„{}“", ops::name(p)) } else { count(paths.len()) })
    }

    /// „Převedeno 38 obrázků.“
    fn done(self, n: usize) -> String {
        let end = by(n, "", "y", "o");
        let verb = match self {
            Act::Turn(_) => "Otočen",
            Act::Resize(_) => "Zmenšen",
            Act::Convert(_) => "Převeden",
            Act::Crop(..) => "Oříznut",
        };
        format!("{verb}{end} {}.", count(n))
    }
}

fn already(n: usize, f: Format) -> String {
    let f = if f == Format::Jpg { "JPG" } else { "PNG" };
    if n == 1 { format!("Obrázek už je {f}.") } else { format!("Obrázky už jsou {f}.") }
}

fn far_question(n: usize) -> String {
    match n {
        1 => "1 soubor je jen v cloudu. Stáhnout ho a pokračovat?".into(),
        2..=4 => format!("{n} soubory jsou jen v cloudu. Stáhnout je a pokračovat?"),
        _ => format!("{n} souborů je jen v cloudu. Stáhnout je a pokračovat?"),
    }
}

/// Why this one did not work, as a sentence.
fn reason(act: Act, p: &Path, no: &No) -> String {
    let name = ops::name(p);
    match no {
        No::ReadOnly => format!("„{name}“ je jen pro čtení."),
        No::Several => format!("„{name}“ má víc obrázků, otočit nejde."),
        No::Large => format!("„{name}“ je příliš velký obrázek."),
        No::Changed => format!("„{name}“ mezitím změnil jiný program."),
        No::Aside(at) => format!("„{name}“ se nepodařilo {}. Obrázek je ve stejné složce pod názvem „{at}“.", act.verb()),
        No::Unread | No::Small => format!("„{name}“ se nepodařilo přečíst."),
        No::Disk(hr) if matches!(hr.0 as u32, 0x8007_0020 | 0x8007_0021) => format!("„{name}“ používá jiný program."),
        No::Disk(hr) => format!("„{name}“ se nepodařilo {}: {}.", act.verb(), ops::reason(HRESULT(hr.0))),
    }
}

/// Everything there is to say at the end. Empty: it can be seen.
fn words(act: Act, t: &Told, made: &[PathBuf], saved: Option<&str>) -> String {
    let mut v = Vec::new();
    if let (Act::Crop(..), [p]) = (act, made) {
        v.push(format!("Uloženo jako „{}“. Originál zůstal beze změny.", ops::name(p)));
    }
    match &t.failed[..] {
        [] => {}
        [(p, no)] => {
            if t.done > 0 {
                v.push(act.done(t.done));
            }
            v.push(reason(act, p, no));
        }
        [(p, _), rest @ ..] => {
            let who = format!("„{}“ a {} {}", ops::name(p), rest.len(), by(rest.len(), "další", "další", "dalších"));
            if t.done > 0 {
                v.push(act.done(t.done));
                v.push(format!("{} se nepodařilo: {who}.", t.failed.len()));
            } else {
                v.push(format!("{} se nepodařilo {}: {who}.", count(t.failed.len()), act.verb()));
            }
            // Whoever looks for one of these has to know where.
            v.extend(t.failed.iter().filter(|f| matches!(f.1, No::Aside(_))).map(|(p, no)| reason(act, p, no)));
        }
    }
    if t.lossy > 0 {
        v.push(if t.all == 1 { "Tento formát nejde otočit beze ztráty.".into() } else { format!("{} nejde otočit beze ztráty.", count(t.lossy)) });
    }
    match &t.linked[..] {
        [] => {}
        [p] => v.push(format!("„{}“ má na disku víc názvů.", ops::name(p))),
        more => v.push(format!("{} {} na disku víc názvů.", count(more.len()), by(more.len(), "má", "mají", "má"))),
    }
    match t.lossy + t.linked.len() {
        0 => {}
        1 => v.push("Vedle originálu je otočená kopie.".into()),
        _ => v.push("Vedle originálů jsou otočené kopie.".into()),
    }
    if t.small > 0 {
        v.push(match t.small {
            1 if t.all == 1 => "Obrázek je menší, zůstal beze změny.".into(),
            n => format!("{} {}.", count(n), by(n, "je menší, zůstal beze změny", "jsou menší, zůstaly beze změny", "je menších, zůstalo beze změny")),
        });
    }
    if t.white {
        v.push("Průhledné části jsou v JPG bílé.".into());
    }
    if t.first {
        v.push("U animací a vícestránkových obrázků se uložil jen první obrázek.".into());
    }
    if let Some(dir) = saved {
        v.push(format!("Uloženo do složky „{dir}“."));
    }
    v.join(" ")
}

/// In the window that asked, once all is done.
fn over(app: Option<&mut App>, act: Act, r: &Report, told: &Told, since: Instant) {
    let Some(app) = app else { return };
    let shown = select(app, r, since);
    say(app, act, r, told, !shown);
}

/// The new files are selected where their folder is shown, unless the user has long gone on. False:
/// it is not shown.
fn select(app: &mut App, r: &Report, since: Instant) -> bool {
    let shown = crate::panes::with_folder(app, r.made.first().and_then(|p| p.parent())).is_some();
    if shown && !app.busy() && since.elapsed() < shell::SOON {
        shell::show(app, r.made.clone(), false);
    }
    shown
}

/// `place`: also where the new files are, when all are in one folder.
fn say(app: &mut App, act: Act, r: &Report, told: &Told, place: bool) {
    let dir = r.made.first().and_then(|p| p.parent());
    let one = dir.filter(|d| place && r.made.iter().all(|p| p.parent() == Some(*d))).map(crate::fsys::display_name);
    let text = words(act, told, &r.made, one.as_deref());
    // What was stopped says how far it got.
    if !told.failed.is_empty() {
        app.fail(&text);
    } else if !text.is_empty() && !r.cancelled {
        app.note(&text);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::picture::tests::{by_hand, jpeg, seen};
    use crate::swap::tests::{AT, Dir};

    thread_local! {
        /// The question that is expected next, and the answer to it.
        pub static ANSWER: std::cell::Cell<Option<(&'static str, bool)>> = const { std::cell::Cell::new(None) };
    }

    /// Selected is only what came while the user waited for it: later the next key is meant for
    /// something else.
    #[test]
    fn what_took_long_is_not_selected() {
        let d = Dir::new("late");
        let made = d.file("nový.png", b"");
        d.file("starý.txt", b"");
        let mut app = App::new(crate::app::Loc::Folder(d.0.clone()));
        app.offscreen = true;
        app.reload(None);
        let old = app.tab().entries.iter().position(|e| e.name == "starý.txt").unwrap();
        let r = Report { made: vec![made], ..Default::default() };
        for (since, name) in [(Instant::now().checked_sub(shell::SOON).unwrap(), "starý.txt"), (Instant::now(), "nový.png")] {
            app.tab_mut().sel.select_only(old);
            over(Some(&mut app), Act::Resize(100), &r, &Told { all: 1, done: 1, ..Default::default() }, since);
            assert_eq!(app.tab().focused_name().as_deref(), Some(name));
        }
        // The window is gone: there is nobody to tell.
        over(None, Act::Resize(100), &r, &Told::default(), Instant::now());
    }

    /// Whether undo may turn `p` back, and what the file holds then. `at`: where another program saves
    /// its own version into it, a picture of the same length.
    fn turned_back_after_a_save(d: &Dir, at: &'static str, during_undo: bool) -> (Result<(), (bool, String)>, bool) {
        let p = d.file("a.jpg", &jpeg(Some(1), 40, 24));
        let theirs = jpeg(Some(3), 40, 24);
        let save = |p: PathBuf, theirs: Vec<u8>| {
            let mut first = true;
            Some(Box::new(move |s: &str| {
                if s == at && std::mem::take(&mut first) {
                    std::fs::write(&p, &theirs).unwrap();
                }
                Ok(())
            }) as Box<dyn FnMut(&str) -> std::io::Result<()>>)
        };
        if !during_undo {
            AT.set(save(p.clone(), theirs.clone()));
        }
        let Ok((Made::Turned(Fact::Turned { quarters, stamp, before, .. }), ..)) = one(Act::Turn(1), &p, false, Path::new("")) else { panic!() };
        if during_undo {
            AT.set(save(p.clone(), theirs.clone()));
        }
        let r = turn_back(&p, quarters, stamp, before).map(drop);
        AT.set(None);
        (r, std::fs::read(&p).unwrap() == theirs)
    }

    /// A picture whose name Windows reads as another one, and one in such a folder.
    #[test]
    fn the_picture_itself_is_turned_and_copied_not_its_twin() {
        crate::picture::tests::com();
        let d = Dir::new("odd");
        for dir in ["D", "D."] {
            let dir = crate::fsys::exact(&d.0.join(dir));
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("a.jpg"), jpeg(Some(1), 40, 24)).unwrap();
        }
        let list = |n: &str| crate::fsys::list_dir(&crate::fsys::named(&d.0.join(n)), true).unwrap();
        let (twin, p) = (d.0.join(r"D\a.jpg"), list("D.")[0].path_in(&crate::fsys::named(&d.0.join("D."))));
        let was = std::fs::read(&twin).unwrap();
        for act in [Act::Turn(1), Act::Resize(20), Act::Convert(Format::Png)] {
            let r = work(HWND::default(), act, std::slice::from_ref(&p), false, &mut Told::default());
            assert!(r.failed.is_empty() && r.facts.len() == 1, "{act:?} {r:?}");
        }
        assert!(std::fs::read(&twin).unwrap() == was && std::fs::read(&p).unwrap() != was);
        assert_eq!(list("D").len(), 1);
        assert!(list("D.").iter().any(|e| e.name == "a.png"), "{:?}", list("D.").iter().map(|e| e.name.clone()).collect::<Vec<_>>());
    }

    /// Both while undo waits for the previews and right after the turn.
    #[test]
    fn what_others_save_is_never_turned_back() {
        crate::picture::tests::com();
        let d = Dir::new("undo-saved");
        let no = Err((false, "„a.jpg“ se mezitím změnil, otočení se nevrátilo".to_string()));
        assert_eq!(turned_back_after_a_save(&d, "open", true), (no.clone(), true));
        assert_eq!(turned_back_after_a_save(&d, "turned", false), (no, true));
    }

    /// The second one begins once the first is done with the file, and stops when it is told to.
    #[test]
    fn a_file_is_turned_by_one_at_a_time() {
        crate::picture::tests::com();
        let d = Dir::new("one-by-one");
        let p = d.file("a.jpg", &jpeg(Some(1), 40, 24));
        let was = seen(&p);
        let first = mine(&p).unwrap();
        let (say, hear) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                crate::picture::tests::com();
                let r = work(HWND::default(), Act::Turn(1), std::slice::from_ref(&p), false, &mut Told::default());
                say.send(r.facts.len()).unwrap();
            });
            assert!(hear.recv_timeout(Duration::from_millis(400)).is_err());
            assert!(seen(&p) == was);
            drop(first);
            assert_eq!(hear.recv().unwrap(), 1);
        });
        assert!(seen(&p) == by_hand(&was, 1) && TURNING.0.lock().unwrap().get(&swap::key(&p)).is_none());
    }

    /// Two commands one after another, the second one before the first is done.
    #[test]
    fn two_turns_of_one_file_are_two_quarters() {
        crate::picture::tests::com();
        let d = Dir::new("twice");
        let s = crate::png::Size { w: 400, h: 300, bits: 24 };
        let was = crate::png::tests::file(s, 8, 2, &crate::png::tests::pixels(s), &[], &[]);
        for _ in 0..5 {
            let p = d.file("a.png", &was);
            let before = seen(&p);
            let turn = || {
                crate::picture::tests::com();
                let mut told = Told::default();
                let r = work(HWND::default(), Act::Turn(1), std::slice::from_ref(&p), false, &mut told);
                (r.facts.len(), told.failed)
            };
            let made = std::thread::scope(|s| [s.spawn(turn), s.spawn(turn)].map(|t| t.join().unwrap()));
            assert_eq!(made, [(1, vec![]), (1, vec![])]);
            assert!(seen(&p) == by_hand(&before, 2));
        }
    }

    /// A file is turned again, on its own, while a long run over it and others goes on: it waits until
    /// the step of that one is there to be taken back, or the steps would lie in the wrong order and the
    /// file would stay turned for good. Under another name it is the same file.
    #[test]
    fn turns_of_one_file_are_taken_back_in_the_order_they_were_made() {
        crate::picture::tests::com();
        let d = Dir::new("overlap");
        for other_name in [false, true] {
            let [x, y] = ["x.jpg", "y.jpg"].map(|n| d.file(n, &jpeg(Some(1), 40, 24)));
            let again = if other_name { d.0.join("z.jpg") } else { x.clone() };
            if other_name {
                std::fs::hard_link(&x, &again).unwrap();
            }
            let was = [seen(&x), seen(&y)];
            let mut app = App::new(crate::app::Loc::Folder(d.0.clone()));
            app.offscreen = true;
            let begin = |files: &[PathBuf]| progress::begin(HWND::default(), "otočení".into(), None, Plan { sources: files.to_vec(), ..Default::default() });
            let turn = |p: &Path| work(HWND::default(), Act::Turn(1), &[p.to_path_buf()], false, &mut Told::default()).facts;
            let (long, short) = (begin(&[x.clone(), y.clone()]), begin(std::slice::from_ref(&again)));
            let record = |what: &str, op: &progress::Op, facts| {
                progress::end(op);
                crate::undo::record(what.into(), Report { facts, ..Default::default() });
            };
            let (say, hear) = std::sync::mpsc::channel();
            std::thread::scope(|s| {
                let mut facts = progress::work(&long, |_| {
                    let facts = turn(&x);
                    s.spawn(|| {
                        crate::picture::tests::com();
                        say.send(progress::work(&short, |_| turn(&again))).unwrap();
                    });
                    facts
                });
                // (Its work is over, but the word of it has not come to the windows yet.)
                let early = hear.recv_timeout(Duration::from_secs(2)).ok();
                let waited = early.is_none();
                if let Some(facts) = early {
                    record("krátké", &short, facts);
                }
                facts.extend(turn(&y));
                record("dlouhé", &long, facts);
                if waited {
                    record("krátké", &short, hear.recv().unwrap());
                }
            });
            assert!(seen(&x) == by_hand(&was[0], 2));
            crate::undo::undo(&mut app);
            crate::undo::undo(&mut app);
            assert!([seen(&x), seen(&y)] == was, "{:?}", app.status_note.take().map(|n| n.text));
            assert_eq!(crate::undo::next(true), None);
            let _ = std::fs::remove_file(d.0.join("z.jpg"));
        }
    }

    /// It can be stopped while it waits, and what others do with other files is nothing to wait for.
    #[test]
    fn a_turn_that_waits_can_be_stopped() {
        crate::picture::tests::com();
        let d = Dir::new("overlap-stop");
        let [x, y] = ["x.jpg", "y.jpg"].map(|n| d.file(n, &jpeg(Some(1), 40, 24)));
        let was = seen(&x);
        let plan = |p: &PathBuf| Plan { sources: vec![p.clone()], ..Default::default() };
        let _long = progress::begin(HWND::default(), "převedení 200 obrázků".into(), None, plan(&x));
        let turn = |p: &PathBuf| {
            let (says, words) = std::sync::mpsc::channel();
            progress::hook_next(move |o| {
                let _ = says.send(progress::tests::said(o));
                if progress::tests::said(o).contains("čeká") {
                    progress::tests::cancel_mine();
                }
            });
            let op = progress::begin(HWND::default(), "otočení".into(), None, plan(p));
            let r = progress::work(&op, |h| work(h, Act::Turn(1), std::slice::from_ref(p), false, &mut Told::default()));
            progress::end(&op);
            (r.cancelled, r.facts.len(), words.try_iter().any(|w| w.contains("čeká, až doběhne převedení 200 obrázků")))
        };
        assert_eq!(turn(&y), (false, 1, false));
        assert_eq!(turn(&x), (true, 0, true));
        assert!(seen(&x) == was);
    }

    /// What reads a picture waits for the turns of it that began earlier, and for nothing else: the user
    /// has seen it turned. Meanwhile it is none of its business who looks at the file.
    #[test]
    fn whoever_reads_a_picture_waits_for_its_turn() {
        crate::picture::tests::com();
        let d = Dir::new("overlap-read");
        let [x, y] = ["x.jpg", "y.jpg"].map(|n| d.file(n, &jpeg(Some(1), 40, 24)));
        for (turns, act, waits) in [(true, Act::Convert(Format::Png), true), (true, Act::Resize(9), true), (false, Act::Convert(Format::Png), false), (false, Act::Turn(1), true)] {
            let long = progress::begin(HWND::default(), "dlouhé".into(), None, Plan { sources: vec![x.clone()], turns, ..Default::default() });
            let run = |p: &PathBuf| {
                let (says, words) = std::sync::mpsc::channel();
                let its = p.clone();
                progress::hook_next(move |o| {
                    if progress::tests::said(o).contains("čeká, až doběhne dlouhé") {
                        let _ = says.send(crate::preview::away(&its));
                        progress::tests::cancel_mine();
                    }
                });
                let op = progress::begin(HWND::default(), "krátké".into(), None, Plan { sources: vec![p.clone()], ..Default::default() });
                let r = progress::work(&op, |h| work(h, act, std::slice::from_ref(p), false, &mut Told::default()));
                progress::end(&op);
                (r.cancelled, words.try_iter().next())
            };
            assert_eq!(run(&y), (false, None), "{act:?}");
            // While it only stands in line the file can be looked at.
            assert_eq!(run(&x), (waits, waits.then_some(false)), "{turns} {act:?}");
            progress::end(&long);
        }
    }

    #[test]
    fn what_is_said_at_the_end() {
        let p = |s: &str| PathBuf::from(format!(r"C:\Fotky\{s}"));
        let failed = |v: &[&str]| v.iter().map(|s| (p(s), No::Unread)).collect::<Vec<_>>();
        let jpg = Act::Convert(Format::Jpg);
        let say = |act, t: Told| words(act, &t, &[], None);
        assert_eq!(say(jpg, Told { all: 12, done: 12, ..Default::default() }), "");
        assert_eq!(say(jpg, Told { all: 40, done: 38, failed: failed(&["a.heic", "b.heic"]), ..Default::default() }), "Převedeno 38 obrázků. 2 se nepodařilo: „a.heic“ a 1 další.");
        assert_eq!(say(jpg, Told { all: 9, done: 3, failed: failed(&["a", "b", "c", "d", "e", "f"]), ..Default::default() }), "Převedeny 3 obrázky. 6 se nepodařilo: „a“ a 5 dalších.");
        assert_eq!(say(Act::Turn(1), Told { all: 2, failed: failed(&["a.jpg", "b.jpg"]), ..Default::default() }), "2 obrázky se nepodařilo otočit: „a.jpg“ a 1 další.");
        assert_eq!(say(Act::Resize(9), Told { all: 2, done: 1, failed: failed(&["a.jpg"]), ..Default::default() }), "Zmenšen 1 obrázek. „a.jpg“ se nepodařilo přečíst.");
        for (no, text) in [
            (No::ReadOnly, "„x.jpg“ je jen pro čtení."),
            (No::Several, "„x.jpg“ má víc obrázků, otočit nejde."),
            (No::Large, "„x.jpg“ je příliš velký obrázek."),
            (No::Aside("~fm-x (2).jpg".into()), "„x.jpg“ se nepodařilo otočit. Obrázek je ve stejné složce pod názvem „~fm-x (2).jpg“."),
            (No::Disk(HRESULT::from_win32(32)), "„x.jpg“ používá jiný program."),
            (No::Disk(HRESULT::from_win32(112)), "„x.jpg“ se nepodařilo otočit: na disku není dost místa."),
        ] {
            assert_eq!(say(Act::Turn(1), Told { all: 1, failed: vec![(p("x.jpg"), no)], ..Default::default() }), text);
        }
        let two = vec![(p("a.jpg"), No::Unread), (p("b.png"), No::Aside("~fm-b.png".into()))];
        assert_eq!(say(Act::Turn(1), Told { all: 2, failed: two, ..Default::default() }), "2 obrázky se nepodařilo otočit: „a.jpg“ a 1 další. „b.png“ se nepodařilo otočit. Obrázek je ve stejné složce pod názvem „~fm-b.png“.");
        assert_eq!(say(Act::Turn(1), Told { all: 1, done: 1, lossy: 1, ..Default::default() }), "Tento formát nejde otočit beze ztráty. Vedle originálu je otočená kopie.");
        assert_eq!(say(Act::Turn(1), Told { all: 9, done: 9, lossy: 3, linked: vec![p("x.png")], ..Default::default() }), "3 obrázky nejde otočit beze ztráty. „x.png“ má na disku víc názvů. Vedle originálů jsou otočené kopie.");
        assert_eq!(say(Act::Resize(9), Told { all: 5, done: 2, small: 3, ..Default::default() }), "3 obrázky jsou menší, zůstaly beze změny.");
        assert_eq!(say(Act::Resize(9), Told { all: 5, small: 5, ..Default::default() }), "5 obrázků je menších, zůstalo beze změny.");
        let t = Told { all: 2, done: 2, white: true, first: true, ..Default::default() };
        assert_eq!(words(jpg, &t, &[], Some("Dovolená")), "Průhledné části jsou v JPG bílé. U animací a vícestránkových obrázků se uložil jen první obrázek. Uloženo do složky „Dovolená“.");
    }

    #[test]
    fn what_is_under_way_is_said_in_czech() {
        let p = |n: usize| vec![PathBuf::from(r"C:\a\x.heic"); n];
        assert_eq!(Act::Convert(Format::Png).title(&p(12)), "Převádí se 12 obrázků");
        assert_eq!(Act::Turn(3).title(&p(3)), "Otáčejí se 3 obrázky");
        assert_eq!(Act::Resize(5).title(&p(1)), "Zmenšuje se „x.heic“");
        assert_eq!([1, 3, 12].map(far_question), ["1 soubor je jen v cloudu. Stáhnout ho a pokračovat?", "3 soubory jsou jen v cloudu. Stáhnout je a pokračovat?", "12 souborů je jen v cloudu. Stáhnout je a pokračovat?"]);
    }
}
