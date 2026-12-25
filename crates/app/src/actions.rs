//! „Rychlé akce“: what fm does itself with the selected pictures (turning, another size, another
//! format). Here is what a selection offers, the run over all its files as one step for undo, and
//! what is said at the end; the work on one file is `picture.rs`.
use crate::app::App;
use crate::picture::{self, Format, Job, New, No, Turned};
use crate::progress::{self, Plan};
use crate::shell::ops::{self, Fact, Item, Kind, Report};
use crate::shell::{self, C_RESIZE, C_TO_JPG, C_TO_PNG, C_TURN_LEFT, C_TURN_RIGHT};
use std::fs::OpenOptions;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::FILE_WRITE_ATTRIBUTES;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::core::HRESULT;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Act {
    /// To the right by so many quarters.
    Turn(u8),
    /// The longer side has at most so many pixels.
    Resize(u32),
    Convert(Format),
}

fn ext(p: &Path) -> String {
    p.extension().unwrap_or_default().to_string_lossy().to_lowercase()
}

/// By its name. An icon holds its picture in several sizes, which nobody wants turned or converted.
fn is_picture(p: &Path) -> bool {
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

/// The selected files, when every one of them is a picture on a disk.
fn pictures(app: &App) -> Option<Files> {
    crate::shellns::selected_files(app)?;
    let t = app.tab();
    let one = |i: usize| (!t.entries[i].is_dir && is_picture(&t.path_of(i))).then(|| (t.path_of(i), fm_fs::attrs::is_cloud_placeholder(t.entries[i].attrs)));
    t.sel.indices().into_iter().map(one).collect()
}

/// The rows of the menu „Rychlé akce“ for the selection, None for a line. Empty: it has none.
pub fn rows(app: &App) -> Vec<Option<(u32, &'static str)>> {
    if app.pick.is_some() || app.tab().loc.only_shows() {
        return Vec::new();
    }
    let Some(paths) = pictures(app) else { return Vec::new() };
    let mut v = vec![Some((C_TURN_RIGHT, "Otočit doprava")), Some((C_TURN_LEFT, "Otočit doleva")), None, Some((C_RESIZE, "Změnit velikost…")), None];
    let to = [(Format::Jpg, C_TO_JPG, "Převést na JPG"), (Format::Png, C_TO_PNG, "Převést na PNG")];
    v.extend(to.into_iter().filter(|(f, ..)| !paths.iter().all(|p| is(&p.0, *f))).map(|(_, id, name)| Some((id, name))));
    v
}

/// A row of the menu or of the palette.
pub fn command(app: &mut App, id: u32) {
    match id {
        C_TURN_RIGHT => run(app, Act::Turn(1)),
        C_TURN_LEFT => run(app, Act::Turn(3)),
        C_RESIZE => crate::resize::open(app),
        C_TO_JPG => run(app, Act::Convert(Format::Jpg)),
        C_TO_PNG => run(app, Act::Convert(Format::Png)),
        _ => {}
    }
}

/// The pictures to work with, or the reason on screen.
pub fn ready(app: &mut App) -> Option<Files> {
    if app.refuses() {
        return None;
    }
    let paths = pictures(app);
    match &paths {
        None => app.fail("Nejdřív vyberte obrázky."),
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
    let plan = Plan { sources: paths.clone(), ..Default::default() };
    let theirs = told.clone();
    let what = format!("{} {}", act.noun(), if let [p] = &paths[..] { format!("„{}“", ops::name(p)) } else { format!("{} obrázků", paths.len()) });
    crate::undo::run_here(app, what, plan, move |owner| work(owner, act, &paths, fetch, &mut theirs.lock().unwrap()), Box::new(move |app, r| over(app, act, r, &told.lock().unwrap())));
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

fn work(owner: HWND, act: Act, paths: &[PathBuf], fetch: bool, told: &mut Told) -> Report {
    progress::own(&act.title(paths));
    // The previews let go of what changes, until it has.
    let _ours = matches!(act, Act::Turn(_)).then(|| crate::preview::let_go(paths.iter().map(|p| &**p)));
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let apart = std::env::temp_dir().join(format!("fm-obrazky-{}-{}", std::process::id(), RUNS.fetch_add(1, Relaxed)));
    let (next, done, all) = (AtomicUsize::new(0), AtomicUsize::new(0), Mutex::new(Vec::new()));
    let some = || {
        while !progress::stopped() {
            let i = next.fetch_add(1, Relaxed);
            let Some(p) = paths.get(i) else { return };
            progress::step(done.load(Relaxed), paths.len(), &ops::name(p));
            // One file must not take the record of the others with it.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| one(act, p, fetch, &apart))).unwrap_or(Err(No::Unread));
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

fn one(act: Act, p: &Path, fetch: bool, apart: &Path) -> Result<(Made, Why, bool, bool), No> {
    if !fetch && ops::attrs(p).is_some_and(fm_fs::attrs::is_cloud_placeholder) {
        // It has gone online since it was listed: nobody was asked.
        return Err(No::Disk(windows::Win32::Foundation::ERROR_CLOUD_FILE_NOT_IN_SYNC.to_hresult()));
    }
    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
    let (new, name, why) = match act {
        Act::Turn(quarters) => {
            let before = stamp(p)?.1;
            match picture::turn(p, quarters)? {
                Turned::Here => return Ok((Made::Turned(turned(p, quarters, before)), Why::Asked, false, false)),
                Turned::Linked(new) => (new, format!("{stem} – otočené"), Why::Linked),
                Turned::Beside(new) => (new, format!("{stem} – otočené"), Why::Lossy),
            }
        }
        Act::Resize(side) => (picture::made_of(p, &Job { side: Some(side), ..Default::default() })?, format!("{stem} – {side} px"), Why::Asked),
        Act::Convert(f) => (picture::made_of(p, &Job { format: Some(f), ..Default::default() })?, stem.into_owned(), Why::Asked),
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
fn turned(p: &Path, quarters: u8, before: SystemTime) -> Fact {
    shell::notify_changed(p);
    // Of a file that has gone in this moment nothing is taken back.
    Fact::Turned { path: p.to_path_buf(), quarters, stamp: stamp(p).unwrap_or((0, SystemTime::UNIX_EPOCH)), before }
}

/// The size of the file itself, also behind a link, and when it was written.
fn stamp(p: &Path) -> std::io::Result<(u64, SystemTime)> {
    let m = std::fs::metadata(p)?;
    Ok((m.len(), m.modified()?))
}

/// Takes a turn back for undo and redo. Why not comes with whether another try makes sense.
pub fn turn_back(p: &Path, quarters: u8, was: (u64, SystemTime), before: SystemTime) -> Result<Fact, (bool, String)> {
    let name = ops::name(p);
    match stamp(p) {
        Err(_) => return Err((ops::there(p), format!("„{name}“ tu už není"))),
        Ok(now) if now != was => return Err((false, format!("„{name}“ se mezitím změnil, otočení se nevrátilo"))),
        _ => {}
    }
    let _ours = crate::preview::let_go([p]);
    match picture::turn(p, 4 - quarters) {
        Ok(Turned::Here) => {
            // The picture of then, and its time: an earlier turn of the same file knows it by that.
            let _ = OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES.0).open(p).and_then(|f| f.set_modified(before));
            Ok(turned(p, 4 - quarters, was.1))
        }
        // Something of it is not as it was: it got another name meanwhile. No copies are made here.
        Ok(_) => Err((false, format!("„{name}“ nejde otočit zpět"))),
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
    /// For undo: „otočení 12 obrázků“.
    fn noun(self) -> &'static str {
        match self {
            Act::Turn(_) => "otočení",
            Act::Resize(_) => "zmenšení",
            Act::Convert(_) => "převedení",
        }
    }

    fn verb(self) -> &'static str {
        match self {
            Act::Turn(_) => "otočit",
            Act::Resize(_) => "zmenšit",
            Act::Convert(_) => "převést",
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
        No::Unread | No::Small => format!("„{name}“ se nepodařilo přečíst."),
        No::Disk(hr) if matches!(hr.0 as u32, 0x8007_0020 | 0x8007_0021) => format!("„{name}“ používá jiný program."),
        No::Disk(hr) => format!("„{name}“ se nepodařilo {}: {}.", act.verb(), ops::reason(HRESULT(hr.0))),
    }
}

/// Everything there is to say at the end. Empty: it can be seen.
fn words(act: Act, t: &Told, saved: Option<&str>) -> String {
    let mut v = Vec::new();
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
fn over(app: Option<&mut App>, act: Act, r: &Report, told: &Told) {
    let Some(app) = app else { return };
    let dir = r.made.first().and_then(|p| p.parent());
    let shown = crate::panes::with_folder(app, dir).is_some();
    if shown && !app.busy() {
        shell::show(app, r.made.clone(), false);
    }
    let one = dir.filter(|d| !shown && r.made.iter().all(|p| p.parent() == Some(*d))).map(crate::fsys::display_name);
    let text = words(act, told, one.as_deref());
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

    thread_local! {
        /// The question that is expected next, and the answer to it.
        pub static ANSWER: std::cell::Cell<Option<(&'static str, bool)>> = const { std::cell::Cell::new(None) };
    }

    #[test]
    fn what_is_said_at_the_end() {
        let p = |s: &str| PathBuf::from(format!(r"C:\Fotky\{s}"));
        let failed = |v: &[&str]| v.iter().map(|s| (p(s), No::Unread)).collect::<Vec<_>>();
        let jpg = Act::Convert(Format::Jpg);
        let say = |act, t: Told| words(act, &t, None);
        assert_eq!(say(jpg, Told { all: 12, done: 12, ..Default::default() }), "");
        assert_eq!(say(jpg, Told { all: 40, done: 38, failed: failed(&["a.heic", "b.heic"]), ..Default::default() }), "Převedeno 38 obrázků. 2 se nepodařilo: „a.heic“ a 1 další.");
        assert_eq!(say(jpg, Told { all: 9, done: 3, failed: failed(&["a", "b", "c", "d", "e", "f"]), ..Default::default() }), "Převedeny 3 obrázky. 6 se nepodařilo: „a“ a 5 dalších.");
        assert_eq!(say(Act::Turn(1), Told { all: 2, failed: failed(&["a.jpg", "b.jpg"]), ..Default::default() }), "2 obrázky se nepodařilo otočit: „a.jpg“ a 1 další.");
        assert_eq!(say(Act::Resize(9), Told { all: 2, done: 1, failed: failed(&["a.jpg"]), ..Default::default() }), "Zmenšen 1 obrázek. „a.jpg“ se nepodařilo přečíst.");
        for (no, text) in [
            (No::ReadOnly, "„x.jpg“ je jen pro čtení."),
            (No::Several, "„x.jpg“ má víc obrázků, otočit nejde."),
            (No::Large, "„x.jpg“ je příliš velký obrázek."),
            (No::Disk(HRESULT::from_win32(32)), "„x.jpg“ používá jiný program."),
            (No::Disk(HRESULT::from_win32(112)), "„x.jpg“ se nepodařilo otočit: na disku není dost místa."),
        ] {
            assert_eq!(say(Act::Turn(1), Told { all: 1, failed: vec![(p("x.jpg"), no)], ..Default::default() }), text);
        }
        assert_eq!(say(Act::Turn(1), Told { all: 1, done: 1, lossy: 1, ..Default::default() }), "Tento formát nejde otočit beze ztráty. Vedle originálu je otočená kopie.");
        assert_eq!(say(Act::Turn(1), Told { all: 9, done: 9, lossy: 3, linked: vec![p("x.png")], ..Default::default() }), "3 obrázky nejde otočit beze ztráty. „x.png“ má na disku víc názvů. Vedle originálů jsou otočené kopie.");
        assert_eq!(say(Act::Resize(9), Told { all: 5, done: 2, small: 3, ..Default::default() }), "3 obrázky jsou menší, zůstaly beze změny.");
        assert_eq!(say(Act::Resize(9), Told { all: 5, small: 5, ..Default::default() }), "5 obrázků je menších, zůstalo beze změny.");
        let t = Told { all: 2, done: 2, white: true, first: true, ..Default::default() };
        assert_eq!(words(jpg, &t, Some("Dovolená")), "Průhledné části jsou v JPG bílé. U animací a vícestránkových obrázků se uložil jen první obrázek. Uloženo do složky „Dovolená“.");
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
