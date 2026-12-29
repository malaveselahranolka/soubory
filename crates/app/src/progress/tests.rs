use super::*;
use crate::shell::ops::{self, Fact, Report};

/// A folder of the test's own in %TEMP%.
struct Dir(PathBuf);
impl Dir {
    fn new(tag: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("fm-progress-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(crate::shell::long_form(&d))
    }
    fn p(&self, s: &str) -> PathBuf {
        self.0.join(s.replace('/', r"\"))
    }
    /// A file of `n` bytes that are not all the same.
    fn w(&self, s: &str, n: usize) -> PathBuf {
        let p = self.p(s);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, (0..n).map(|i| (i / 4093 + i) as u8).collect::<Vec<_>>()).unwrap();
        p
    }
    fn put(&self, names: &[&str], dir: &str) -> Vec<Item> {
        std::fs::create_dir_all(self.p(dir)).unwrap();
        names.iter().map(|n| Item::into(self.p(n), &self.p(dir))).collect()
    }
    fn same(&self, a: &str, b: &str) -> bool {
        std::fs::read(self.p(a)).unwrap() == std::fs::read(self.p(b)).unwrap()
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An operation with `hook` called at each report of the engine.
fn start(kind: Kind, items: Vec<Item>, hook: impl FnMut(&Op) + Send + 'static) -> (Arc<Op>, std::thread::JoinHandle<Report>) {
    hook_next(hook);
    let op = begin(HWND::default(), "zkouška".into(), None, Plan::default());
    let its = op.clone();
    let t = std::thread::spawn(move || {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        // A deletion through `run` would ask, silent or not.
        work(&its, |h| if kind == Kind::Delete { ops::silent(kind, &items, 0) } else { ops::run(h, kind, items) })
    });
    (op, t)
}

/// The engine deletes a file it replaces first, and what it has written of the new one when it is
/// cancelled: neither is there. The note names it, whatever else was finished.
#[test]
fn a_cancel_names_the_file_that_was_being_replaced() {
    // The file on its own, and one of a folder that is merged; before it a small one that gets done.
    for (src, torn) in [("src/b.bin", "dst/b.bin"), ("src/X", "dst/X/b.bin")] {
        let d = Dir::new(&format!("replace{}", src.len()));
        for f in ["src/b.bin", "src/X/b.bin"] {
            d.w(f, 64 * MB);
        }
        d.w("src/a.bin", 10);
        let items = d.put(&["src/a.bin", src], "dst");
        for f in ["dst/a.bin", "dst/b.bin", "dst/X/b.bin", "dst/X/a.bin"] {
            d.w(f, 100);
        }
        let (op, t) = start(Kind::Copy, items, |o| {
            let mut s = o.lock();
            s.cancel |= s.bytes.0 > 2 * MB as u64;
        });
        let r = t.join().unwrap();
        end(&op);
        assert!(r.cancelled && r.torn == [d.p(torn)] && !d.p(torn).exists(), "{r:?}");
        assert_eq!(std::fs::metadata(d.p(&torn.replacen("dst", "src", 1))).unwrap().len(), 64 * MB as u64, "the source is as it was");
        assert_eq!(last_word(&op, &r).as_deref(), Some("Zrušeno. „b.bin“ v cíli chybí, nestihl se nahradit."));
    }
    // Nothing was in the way: there is nothing to miss.
    let d = Dir::new("replace-new");
    d.w("src/b.bin", 64 * MB);
    let (op, t) = start(Kind::Copy, d.put(&["src/b.bin"], "dst"), |o| {
        let mut s = o.lock();
        s.cancel |= s.bytes.0 > 2 * MB as u64;
    });
    let r = t.join().unwrap();
    end(&op);
    assert!(r.cancelled && r.torn.is_empty() && !d.p("dst/b.bin").exists(), "{r:?}");
    assert_eq!(last_word(&op, &r).as_deref(), Some("Zrušeno: zkouška."));
}

/// Another program has the old file open and lets nobody delete it: the engine writes over it, and
/// what it has written by then stays. The file is there, but it is neither of the two.
#[test]
fn a_cancel_names_the_file_that_is_written_over_in_part() {
    use std::os::windows::fs::OpenOptionsExt;
    let d = Dir::new("replace-half");
    d.w("src/b.bin", 64 * MB);
    std::fs::File::options().write(true).open(d.p("src/b.bin")).unwrap().set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1 << 30)).unwrap();
    let items = d.put(&["src/b.bin"], "dst");
    d.w("dst/b.bin", 100);
    // As fopen does.
    let held = std::fs::OpenOptions::new().read(true).share_mode(3).open(d.p("dst/b.bin")).unwrap();
    let (op, t) = start(Kind::Copy, items, |o| {
        let mut s = o.lock();
        s.cancel |= s.bytes.0 > 2 * MB as u64;
    });
    let r = t.join().unwrap();
    end(&op);
    drop(held);
    assert!(r.cancelled && r.torn.is_empty() && std::fs::read(d.p("dst/b.bin")).unwrap() != std::fs::read(d.p("src/b.bin")).unwrap(), "{r:?}");
    assert_eq!(last_word(&op, &r).as_deref(), Some("Zrušeno. „b.bin“ v cíli je přepsaný jen zčásti."));
}

/// The user cancels the next operation started on this thread at the first report (done and total
/// items) for which `cancel` says so.
pub fn cancel_next(cancel: impl Fn(u64, u64) -> bool + Send + 'static) {
    hook_next(move |o| {
        let mut s = o.lock();
        s.cancel |= s.phase == Phase::Running && cancel(s.items.0, s.items.1);
    });
}

/// The user cancels the operation of this thread now.
pub fn cancel_mine() {
    mine().unwrap().change(|s| s.cancel = true);
}

/// What the panel says of it now.
pub fn said(op: &Op) -> String {
    op.lock().detail()
}

/// `f` as the work of an operation, for the tests of what lies below: whether the engine reported to
/// fm, and the result. `cancel` as in [`cancel_next`].
pub fn as_operation(cancel: impl Fn(u64, u64) -> bool + Send + 'static, f: impl FnOnce(HWND) -> Report + Send + 'static) -> (bool, Report) {
    cancel_next(cancel);
    let op = begin(HWND::default(), "zkouška".into(), None, Plan::default());
    let its = op.clone();
    let r = std::thread::spawn(move || {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        work(&its, f)
    });
    let r = r.join().unwrap();
    end(&op);
    (op.lock().seen, r)
}

thread_local!(static ASK: RefCell<Option<(usize, Box<dyn FnOnce()>)>> = const { RefCell::new(None) });

/// `f` just before the `n`th time this thread's work asks whether to stop.
pub fn at_ask(n: usize, f: impl FnOnce() + 'static) {
    ASK.set(Some((n, Box::new(f))));
}

/// The user cancels then.
pub fn cancel_at(n: usize) {
    at_ask(n, || mine().unwrap().lock().cancel = true);
}

/// The user pauses it then and goes on after `f`.
pub fn pause_at(n: usize, f: impl FnOnce() + Send + 'static) {
    at_ask(n, || {
        let op = mine().unwrap();
        op.lock().paused = true;
        std::thread::spawn(move || {
            f();
            op.change(|s| s.paused = false);
        });
    });
}

pub(super) fn asked() {
    match ASK.take() {
        Some((1, f)) => f(),
        Some((n, f)) => ASK.set(Some((n - 1, f))),
        None => {}
    }
}

/// Until `f`, however slow the machine is.
fn until(op: &Op, f: impl Fn(&State) -> bool) {
    let start = Instant::now();
    while !f(&op.lock()) {
        assert!(start.elapsed() < Duration::from_secs(300), "{:?}", op.lock().now());
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The engine waits for an answer: its clock stands.
fn stands(s: &State) -> bool {
    s.paused && s.clock.since.is_none() && s.heard.is_some_and(|h| h.elapsed() < Duration::from_secs(10))
}

const MB: usize = 1 << 20;

#[test]
fn a_copy_reports_all_of_it() {
    let d = Dir::new("total");
    d.w("src/a.bin", 3 * MB);
    d.w("src/X/b.bin", 2 * MB);
    d.w("src/X/Y/c.bin", 7);
    let (op, t) = start(Kind::Copy, d.put(&["src/a.bin", "src/X"], "dst"), |_| {});
    let r = t.join().unwrap();
    assert_eq!(r.facts.len(), 2, "{r:?}");
    let s = op.lock();
    assert!(s.seen && s.over && s.phase == Phase::Running);
    assert_eq!(s.bytes, (5 * MB as u64 + 7, 5 * MB as u64 + 7));
    assert!(s.points.1 > 0 && s.points.0 == s.points.1, "{:?}", s.points);
    assert!(s.items.1 >= 3 && s.items.0 == s.items.1, "{:?}", s.items);
    drop(s);
    assert!(running());
    end(&op);
    assert!(!running());
}

#[test]
fn a_pause_inside_a_file_stands_still_and_goes_on() {
    let d = Dir::new("pause");
    d.w("src/a.bin", 64 * MB);
    let mut once = true;
    let (op, t) = start(Kind::Copy, d.put(&["src/a.bin"], "dst"), move |o| {
        let mut s = o.lock();
        if s.bytes.0 > 0 && std::mem::take(&mut once) {
            s.paused = true;
        }
    });
    until(&op, stands);
    let at = op.lock().bytes;
    assert!(at.0 > 0 && at.0 < at.1, "{at:?}");
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(op.lock().bytes, at);
    assert_eq!(op.lock().now(), Now::Paused);
    op.change(|s| s.paused = false);
    let r = t.join().unwrap();
    assert!(!r.cancelled && r.failed.is_empty() && r.facts.len() == 1, "{r:?}");
    assert!(d.same("src/a.bin", "dst/a.bin"));
}

#[test]
fn a_pause_while_it_counts_and_during_a_deletion() {
    let d = Dir::new("count");
    for i in 0..60 {
        d.w(&format!("src/X/{}/{i}.txt", i % 7), 10);
    }
    let mut once = true;
    let (op, t) = start(Kind::Copy, d.put(&["src/X"], "dst"), move |o| {
        let mut s = o.lock();
        if s.phase == Phase::Counting && std::mem::take(&mut once) {
            s.paused = true;
        }
    });
    until(&op, stands);
    assert_eq!(op.lock().phase, Phase::Counting);
    assert!(!d.p("dst/X").exists());
    op.change(|s| s.paused = false);
    let r = t.join().unwrap();
    assert!(!r.cancelled && r.failed.is_empty(), "{r:?}");
    assert!((0..60).all(|i| d.same(&format!("src/X/{}/{i}.txt", i % 7), &format!("dst/X/{}/{i}.txt", i % 7))));

    let mut once = true;
    let (op, t) = start(Kind::Delete, vec![Item::new(d.p("dst/X"))], move |o| {
        let mut s = o.lock();
        if s.phase == Phase::Running && s.items.0 > 0 && std::mem::take(&mut once) {
            s.paused = true;
        }
    });
    until(&op, |s| stands(s) || s.over);
    assert!(!op.lock().over && d.p("dst/X").exists());
    op.change(|s| s.paused = false);
    let r = t.join().unwrap();
    assert!(!r.cancelled && r.failed.is_empty(), "{r:?}");
    assert_eq!(r.nuked, [d.p("dst/X")]);
}

#[test]
fn a_cancel_leaves_no_half_of_a_file() {
    let d = Dir::new("cancel");
    d.w("src/a.bin", MB);
    d.w("src/b.bin", 64 * MB);
    d.w("src/c.bin", MB);
    let (_, t) = start(Kind::Copy, d.put(&["src/a.bin", "src/b.bin", "src/c.bin"], "dst"), |o| {
        let mut s = o.lock();
        s.cancel |= s.bytes.0 > 2 * MB as u64;
    });
    let r = t.join().unwrap();
    assert!(r.cancelled, "{r:?}");
    assert_eq!(r.facts, [Fact::Created(d.p("dst/a.bin"))]);
    assert_eq!(std::fs::read_dir(d.p("dst")).unwrap().count(), 1);
    assert!(["a", "b", "c"].iter().all(|n| d.p(&format!("src/{n}.bin")).exists()));
}

#[test]
fn a_cancel_ends_a_paused_operation() {
    let d = Dir::new("both");
    d.w("src/a.bin", 64 * MB);
    let (op, t) = start(Kind::Move, d.put(&["src/a.bin"], "dst"), |_| {});
    // Within a disk a move is over at once; paused before the engine starts, it stands.
    t.join().unwrap();
    end(&op);
    let mut once = true;
    let (op, t) = start(Kind::Copy, d.put(&["dst/a.bin"], "dst2"), move |o| {
        let mut s = o.lock();
        if s.bytes.0 > 0 && std::mem::take(&mut once) {
            s.paused = true;
        }
    });
    until(&op, stands);
    op.change(|s| s.cancel = true);
    let r = t.join().unwrap();
    assert!(r.cancelled && r.facts.is_empty(), "{r:?}");
    assert_eq!(std::fs::read_dir(d.p("dst2")).unwrap().count(), 0);
}

#[test]
fn speed_and_time_follow_the_last_seconds() {
    let sec = Duration::from_secs_f64;
    let mut c = Clock::default();
    c.mark(sec(0.0), 0, 0);
    assert!(c.speed().is_none() && c.left(100).is_none());
    // 10 MB/s for 20 s, then 2 MB/s for 10 s.
    for i in 1..=200 {
        c.mark(sec(i as f64 * 0.1), i * 1_000_000, i * 10);
    }
    assert!((9_500_000..=10_500_000).contains(&c.speed().unwrap()), "{:?}", c.speed());
    assert_eq!(c.left(4000).unwrap().as_secs_f64().round(), 20.0);
    for i in 1..=100 {
        c.mark(sec(20.0 + i as f64 * 0.1), 200_000_000 + i * 200_000, 2000 + i * 2);
    }
    assert!((1_900_000..=2_100_000).contains(&c.speed().unwrap()), "{:?}", c.speed());
    assert!(c.marks.len() < 160, "{}", c.marks.len());
    // A second pass counts from nothing.
    c.mark(sec(30.1), 5, 1);
    assert!(c.speed().is_none() && c.left(100).is_none());

    // Few and large items: each takes longer than what is looked back at.
    let mut c = Clock::default();
    (0..4).for_each(|i| c.mark(sec(i as f64 * 60.0), 0, i));
    assert_eq!(c.left(40).unwrap().as_secs(), 37 * 60);
    // Nothing moves: no time to tell.
    let mut c = Clock::default();
    (0..50).for_each(|i| c.mark(sec(i as f64), 7, 7));
    assert!(c.left(100).is_none());
    assert_eq!(c.speed(), Some(0));
}

#[test]
fn waiting_does_not_count_as_work() {
    let mut c = Clock::default();
    c.go();
    std::thread::sleep(Duration::from_millis(30));
    c.stop();
    let w = c.worked();
    assert!(w >= Duration::from_millis(30));
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(c.worked(), w);
}

#[test]
fn only_the_try_with_an_administrators_rights_is_windows_own() {
    let d = Dir::new("rights");
    let seen = |rights: bool| {
        d.w("src/a.txt", 5);
        let op = begin(HWND::default(), "zkouška".into(), None, Plan::default());
        let (its, item) = (op.clone(), Item::new(d.p("src/a.txt")));
        std::thread::spawn(move || {
            let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
            work(&its, |h| {
                let go = |_| ops::silent(Kind::Delete, &[item], 0);
                if rights { by_windows(h, go) } else { go(h) }
            })
        })
        .join()
        .unwrap();
        assert!(!d.p("src/a.txt").exists());
        let s = op.lock();
        s.seen
    };
    assert!(seen(false));
    assert!(!seen(true));
}

// ---- words ------------------------------------------------------------------------------------------

fn plain(s: &str) -> String {
    let c: Vec<char> = s.replace(['\u{a0}', '\u{202f}'], " ").chars().collect();
    let digit = |k: Option<usize>| k.and_then(|k| c.get(k)).is_some_and(char::is_ascii_digit);
    // Windows writes numbers as the user's region does.
    c.iter().enumerate().map(|(i, &x)| if x == '.' && digit(i.checked_sub(1)) && digit(Some(i + 1)) { ',' } else { x }).collect()
}

fn at(kind: Kind, phase: Phase) -> State {
    let plan = Plan { kind: Some(kind), ..Default::default() };
    State { plan, phase, seen: true, bytes: (1288490189, 3650722202), items: (240, 5000), points: (42, 100), ..Default::default() }
}

#[test]
fn numbers_and_times_in_words() {
    let texts: Vec<String> = [1, 2, 4, 5, 22, 1240].map(|n| plain(&words::count(n))).into();
    assert_eq!(texts, ["1 položka", "2 položky", "4 položky", "5 položek", "22 položek", "1 240 položek"]);
    assert_eq!([(0, 1), (1, 2), (240, 5000)].map(|(a, b)| plain(&words::part_of(a, b))), ["0 z 1 položky", "1 z 2 položek", "240 z 5 000 položek"]);
    let sizes = [900, 5 << 10, 85 << 20, 2 << 20, 13314398618, 2 << 40].map(|n| plain(&words::size(n)));
    assert_eq!(sizes[1..], ["5,0 kB", "85 MB", "2,0 MB", "12,4 GB", "2,0 TB"]);
    // The same comma or point as in the list beside it.
    assert_eq!(words::size(13314398618).contains('.'), crate::fsys::format_size(13314398618).contains('.'));
    let left = |s: f64| plain(&words::left(Duration::from_secs_f64(s)));
    for (s, text) in [(0.0, "zbývá několik sekund"), (9.9, "zbývá několik sekund"), (10.0, "zbývá asi 10 s"), (38.0, "zbývá asi 40 s"), (54.9, "zbývá asi 50 s"), (55.0, "zbývá asi 1 min"), (130.0, "zbývá asi 2 min"), (3569.0, "zbývá asi 59 min"), (3570.0, "zbývá asi 1 h"), (4800.0, "zbývá asi 1 h 20 min"), (7300.0, "zbývá asi 2 h")] {
        assert_eq!(left(s), text, "{s}");
    }
}

#[test]
fn what_an_operation_does_in_words() {
    let detail = |s: &State| plain(&s.detail());
    let mut s = at(Kind::Copy, Phase::Running);
    assert_eq!(detail(&s), "1,2 GB z 3,4 GB");
    s.clock.mark(Duration::ZERO, 0, 0);
    s.clock.mark(Duration::from_secs(10), 850 << 20, 42);
    s.points = (42, 546);
    assert_eq!(detail(&s), "1,2 GB z 3,4 GB, 85 MB/s, zbývá asi 2 min");
    s.paused = true;
    assert_eq!(detail(&s), "Pozastaveno, 1,2 GB z 3,4 GB");
    s.waits = Some(("kopírování „film.mkv“".into(), 13314398618));
    assert_eq!(detail(&s), "Čeká, až doběhne kopírování „film.mkv“ (12,4 GB)");
    s.asking = true;
    assert_eq!(detail(&s), "Čeká na vaši odpověď");
    s.cancel = true;
    assert_eq!(detail(&s), "Ruší se…");
    let s = State { rights: true, ..at(Kind::Copy, Phase::Running) };
    assert_eq!(detail(&s), "Pokračuje v okně systému Windows");
    // A deletion is measured in items only.
    let mut s = at(Kind::Delete, Phase::Running);
    s.clock = Clock { marks: [(Duration::ZERO, 0, 0), (Duration::from_secs(10), 1 << 30, 40)].into(), ..Default::default() };
    assert_eq!(detail(&s), "240 z 5 000 položek");
    assert_eq!(detail(&State { items: (0, 1240), bytes: (0, 3328599654), ..at(Kind::Copy, Phase::Counting) }), "Připravuje se, zatím 1 240 položek (3,1 GB)");
    assert_eq!(detail(&State { items: (0, 3), ..at(Kind::Recycle, Phase::Counting) }), "Připravuje se, zatím 3 položky");
    assert_eq!(detail(&State::default()), "Připravuje se");
}

#[test]
fn a_disk_that_says_nothing_is_named() {
    let Some(long_ago) = Instant::now().checked_sub(Duration::from_secs(11)) else { return };
    let mut s = State { heard: Some(long_ago), ..at(Kind::Copy, Phase::Running) };
    assert_eq!(s.detail(), "Disk zatím neodpovídá");
    s.asking = true;
    assert_ne!(s.detail(), "Disk zatím neodpovídá", "it waits for the user");
    let mut s = State { heard: Some(long_ago), server: true, ..at(Kind::Move, Phase::Running) };
    assert_eq!(s.detail(), "Server zatím neodpovídá");
    s.cancel = true;
    assert_eq!(s.detail(), "Ruší se, čeká se na server");
}

/// Whoever has not opened the panel must know it, too: the strip stood at its per cent without a word.
#[test]
fn the_strip_says_that_nothing_moves() {
    let of = |v: &[&str], server: bool| {
        all().iter().for_each(|o| {
            end(o);
        });
        v.iter().for_each(|s| fake(s));
        all().iter().for_each(|o| o.lock().server = server);
        SHOWN.with(|s| s.replace(look()));
        strip().map(|s| (plain(&s.text), s.short)).unwrap()
    };
    let words = |v: &[&str], server| of(v, server).0;
    assert_eq!(of(&["still:30"], true), ("30 %, čeká se na server".into(), "Stojí".into()));
    assert_eq!(words(&["still:30"], false), "30 %, čeká se na disk");
    assert_eq!(words(&["still:0"], false), "0 %, čeká se na disk");
    // All that are at work stand; one that goes on is no reason for a word.
    assert_eq!(words(&["still:20", "still:30", "wait"], true), "30 %, čeká se na server");
    assert_eq!(words(&["still:20", "still cancel"], true), "31 %, čeká se na server");
    assert_eq!(words(&["still:30", "run:42"], true), "36 %, 2 operace");
    assert_eq!(words(&["still:30", "prepare"], true), "15 %, 2 operace");
    assert_eq!(words(&["still:30", "cancel"], true), "36 %, 2 operace");
    assert_eq!(words(&["still:30", "windows"], true), "36 %, 2 operace");
    assert_eq!(words(&["still:30", "ask"], true), "Čeká na odpověď");
    assert_eq!(words(&["still cancel"], true), "Ruší se, čeká se na server");
}

/// The engine is silent also while fm works around it, while a question is open and in Windows' windows.
#[test]
fn only_a_disk_is_blamed_for_a_silence() {
    let Some(long_ago) = Instant::now().checked_sub(Duration::from_secs(60)) else { return };
    let op = earlier(Kind::Copy, "a.txt".into());
    let silent = |f: fn(&mut State)| {
        *op.lock() = State { heard: Some(long_ago), ..at(Kind::Copy, Phase::Running) };
        f(&mut op.lock());
    };
    let stands = || op.lock().stands();
    work(&op, |_| {
        silent(|_| ());
        assert_eq!(stands(), Some("disk"));
        drop(asking());
        assert_eq!(stands(), None, "a question was answered");
        by_windows(HWND::default(), |_| silent(|_| ()));
        assert_eq!(stands(), None, "after the try with an administrator's rights");
        silent(|s| s.paused = true);
        act(op.id, Do::Resume);
        assert_eq!(stands(), None, "it was paused");
        silent(|_| ());
        aside();
        assert_eq!(stands(), None, "another program is waited for");
        // Before the engine there is something to wait for, too.
        silent(|s| s.phase = Phase::None);
        assert_eq!(op.lock().detail(), "Disk zatím neodpovídá");
        alive();
        assert!(op.lock().detail().starts_with("Připravuje se"));
        silent(|s| s.heard = None);
        ready(Kind::Copy, &[Item { dir: Some(r"\\server\data".into()), ..Item::new(r"C:\a.txt") }]);
        assert!(op.lock().server && op.lock().heard.is_some());
        // Its own work takes as long as it takes.
        silent(|s| (s.own, s.heard) = (Some(Default::default()), None));
        alive();
        assert!(op.lock().heard.is_none());
        by_windows(HWND::default(), |_| silent(|s| s.own = Some(Default::default())));
        assert!(op.lock().heard.is_none(), "the engine had a part in it");
        let far = |p: &str| far([r"C:\b.txt".into(), p.into()].iter());
        assert!(far(r"\\server\data\a.txt") && far(r"\\?\UNC\server\data\a.txt") && !far(r"\\?\C:\a.txt"));
        // Copied into two folders of a server.
        silent(|_| ());
        ready(Kind::Copy, &[r"C:\d", r"\\server\data", r"\\server\data\d"].map(|d| Item { dir: Some(d.into()), ..Item::new(r"C:\a.txt") }));
        assert!(op.lock().server);
    });
    // Another program is waited for, whatever the user does meanwhile.
    for what in [Do::Resume, Do::Cancel] {
        silent(|s| s.heard = None);
        act(op.id, what);
        assert!(op.lock().heard.is_none());
    }
    // What a disk was silent for tells nothing of the time the rest will take. A pause does not count at all.
    let marks = |s: &mut State| (0..=10).for_each(|i| s.clock.mark(Duration::from_secs(i), i * 1_000_000, i * 10));
    silent(|_| ());
    marks(&mut op.lock());
    op.lock().hears();
    assert!(op.lock().clock.marks.is_empty());
    silent(|s| s.paused = true);
    marks(&mut op.lock());
    act(op.id, Do::Resume);
    assert_eq!(op.lock().clock.left(4000).unwrap().as_secs(), 390);
    // Cancelled out of a question, and in the middle of the silence.
    silent(|s| s.asking = true);
    act(op.id, Do::Cancel);
    assert_eq!(op.lock().detail(), "Ruší se…");
    silent(|_| ());
    act(op.id, Do::Cancel);
    assert_eq!(op.lock().detail(), "Ruší se, čeká se na disk");
    end(&op);
}

#[test]
fn the_strip_says_what_matters_most() {
    let of = |v: &[&str]| {
        all().iter().for_each(|o| {
            end(o);
        });
        v.iter().for_each(|s| fake(s));
        SHOWN.with(|s| s.replace(look()));
        strip().map(|s| plain(&s.text)).unwrap_or_default()
    };
    assert_eq!(of(&["run:42"]), "42 %, zbývá asi 2 min");
    assert_eq!(of(&["run:42", "run:42"]), "42 %, 2 operace");
    assert_eq!(of(&["run:30", "run:60", "run:36"]), "42 %, 3 operace");
    assert_eq!(of(&["run:42"; 5]), "42 %, 5 operací");
    assert_eq!(of(&["prepare"]), "Připravuje se");
    assert_eq!(of(&["pause", "wait"]), "Pozastaveno");
    assert_eq!(of(&["wait"]), "Čeká ve frontě");
    assert_eq!(of(&["wait", "pause", "run:42"]), "42 %, 3 operace");
    assert_eq!(of(&["run:42", "ask"]), "Čeká na odpověď");
    assert_eq!(of(&["windows"]), "V okně systému Windows");
    assert_eq!(of(&[]), "");
}

#[test]
fn the_note_at_the_end() {
    let note = |kind, done, nuked| words::cancelled_note("kopírování 312 položek", kind, done, nuked);
    assert_eq!(note(Some(Kind::Copy), true, false), "Zrušeno: kopírování 312 položek. Hotové položky zůstaly, vrátíte je Ctrl+Z.");
    assert_eq!(note(Some(Kind::Copy), false, false), "Zrušeno: kopírování 312 položek.");
    assert_eq!(note(Some(Kind::Delete), false, true), "Zrušeno. Co už bylo odstraněno, vrátit nejde.");
    let torn = |n: usize, name: &str, done| words::torn_note(&vec![Path::new("C:/dst").join(name); n], true, done);
    assert_eq!(torn(1, "a.bin", true), "Zrušeno. „a.bin“ v cíli chybí, nestihl se nahradit. Hotové položky zůstaly, vrátíte je Ctrl+Z.");
    assert_eq!(torn(3, "a.bin", false), "Zrušeno. V cíli chybí 3 soubory, nestihly se nahradit.");
    assert_eq!(torn(5, "a.bin", false), "Zrušeno. V cíli chybí 5 souborů, nestihlo se nahradit.");
    assert_eq!(words::torn_note(&vec!["C:/dst/a.bin".into(); 2], false, true), "V cíli chybí 2 soubory, nepodařilo se je nahradit.");
    // It never gives way to the sentence about what was finished.
    let long = "a".repeat(120);
    assert_eq!(torn(1, &long, true), format!("Zrušeno. „{long}“ v cíli chybí, nestihl se nahradit."));
    let op = begin(HWND::default(), "kopírování 2 položek".into(), None, Plan::default());
    let good = Report { facts: vec![Fact::Created("C:/a".into())], ..Default::default() };
    assert_eq!(last_word(&op, &good), None, "a moment's work needs no word");
    op.lock().clock.worked = Duration::from_secs(11);
    assert_eq!(last_word(&op, &good).as_deref(), Some("Hotovo: kopírování 2 položek"));
    assert_eq!(last_word(&op, &Report { cancelled: true, ..Default::default() }), None, "cancelled in Windows' question");
}

// ---- the strip --------------------------------------------------------------------------------------

#[test]
fn the_strip_has_its_place_in_any_bar_and_none_while_nothing_runs() {
    use crate::{app::*, geom::Rect, gfx::Font};
    // Text is measured with the real fonts.
    let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
    let mut app = App::new(Loc::Computer);
    app.offscreen = true;
    (app.w, app.h) = (1100.0, 700.0);
    app.relayout();
    let mut check = |on: bool| {
        for (w, view) in (260..=1700).step_by(7).flat_map(|w| [(w as f32, View::List), (w as f32, View::Icons)]) {
            app.tab_mut().view = view;
            app.lay.status = Rect::new(208.0, 670.0, w, 30.0);
            app.lay.card = Rect::new(208.0, 48.0, w, 652.0);
            let b = crate::paint::bar_slots(&app);
            assert_eq!(b.strip.w > 0.0, on, "{w} {view:?}");
            let path = Rect::new(220.0, 670.0, (b.path_end - 220.0).max(0.0), 30.0);
            let there: Vec<Rect> = [path, b.strip, b.count, b.slider, b.close].into_iter().filter(|r| r.w > 0.0).collect();
            assert!(there.windows(2).all(|p| p[0].r() <= p[1].x + 0.01) && there.iter().all(|r| r.r() <= 208.0 + w + 0.01), "{w} {view:?} {b:?}");
            // A pane that does not end in the corner of the window has no strip.
            app.lay.card.w += 300.0;
            assert_eq!(crate::paint::bar_slots(&app).strip.w, 0.0);
        }
    };
    check(false);
    fake("run:42");
    check(true);
    // Everything it may say fits.
    let g = app.gfx().unwrap();
    for (w, short) in [(400.0, true), (900.0, false)] {
        let (_, room) = view::strip_parts(&app, Rect::new(0.0, 0.0, w, 30.0));
        for s in ["run:0", "run:100", "prepare", "pause", "wait", "ask", "windows", "cancel", "still:100", "still cancel"] {
            all().iter().for_each(|o| {
                end(o);
            });
            fake(s);
            all()[0].lock().server = true;
            SHOWN.with(|x| x.replace(look()));
            let s = strip().unwrap();
            let text = if short { s.short } else { s.text };
            assert!(g.measure(&text, Font::Caption) <= room, "{text}");
        }
        assert!(g.measure(if short { "100 %" } else { "100 %, zbývá několik sekund" }, Font::Caption) <= room);
    }
}

// ---- the panel --------------------------------------------------------------------------------------

/// A window of its own size that shows `ops`.
fn window_with(w: f32, h: f32, ops: &[&str]) -> crate::app::App {
    // Text is measured with the real fonts.
    let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
    let mut app = crate::app::App::new(crate::app::Loc::Computer);
    app.offscreen = true;
    (app.w, app.h) = (w, h);
    app.tab_mut().view = crate::app::View::List;
    app.relayout();
    ops.iter().for_each(|s| fake(s));
    app
}

fn click(app: &mut crate::app::App, h: crate::app::Hit) {
    let r = crate::focus::rect(app, h).unwrap();
    assert_eq!(app.hit(r.cx(), r.cy()), h);
    app.mouse_down(r.cx(), r.cy(), false, false);
    app.mouse_up(r.cx(), r.cy(), false, false);
}

#[test]
fn a_click_on_the_strip_opens_the_panel_above_it() {
    use crate::app::Hit;
    for (w, h, wide) in [(1100.0, 700.0, 380.0), (420.0, 500.0, 380.0), (420.0, 500.0, 284.0)] {
        all().iter().for_each(|o| {
            end(o);
        });
        let mut app = window_with(w, h, &["run:42", "pause"]);
        if wide < 380.0 {
            // A card that has only a part of the window.
            app.lay.card = crate::geom::Rect::new(120.0, app.lay.card.y, 300.0, app.lay.card.h);
        }
        click(&mut app, Hit::Progress);
        let (p, strip) = (view::panel_rect(&app).unwrap(), view::strip_rect(&app).unwrap());
        assert!((p.w - wide).abs() < 1.5 && p.b() <= strip.y && p.r() <= app.lay.card.r() - 8.0 + 0.01 && p.x >= app.lay.card.x, "{p:?} {strip:?}");
        // It lets nothing through to the list, and every button is where it looks.
        assert_eq!(app.hit(p.x + 3.0, p.y + 3.0), Hit::ProgressCard);
        let rows = view::shown_rows(&app);
        assert_eq!(rows.len(), 2);
        for h in view::controls(&app) {
            let r = crate::focus::rect(&app, h).unwrap();
            assert!(r.x > p.x && r.r() < p.r() && app.hit(r.cx(), r.cy()) == h, "{h:?}");
        }
        assert_eq!(rows[0].1.buttons, [Do::Pause, Do::Cancel]);
        click(&mut app, Hit::ProgressBtn(rows[0].1.id, Do::Pause));
        assert_eq!(view::shown_rows(&app)[0].1.buttons, [Do::Resume, Do::Cancel]);
        assert!(all()[0].lock().paused);
        click(&mut app, Hit::ProgressBtn(rows[1].1.id, Do::Cancel));
        assert!(all()[1].lock().cancel && view::shown_rows(&app)[1].1.buttons.is_empty());
        click(&mut app, Hit::Progress);
        assert!(!app.progress_open && view::panel_rect(&app).is_none());
    }
}

/// In a view without headers nothing else says that a filter hides files.
#[test]
fn a_filter_keeps_its_button_beside_the_strip() {
    let mut app = window_with(1100.0, 700.0, &["run:42"]);
    let t = app.tab_mut();
    (t.loc, t.view) = (crate::app::Loc::Folder(r"Q:\a".into()), crate::app::View::Icons);
    t.entries = ["a.txt", "b.log"].map(crate::app::tests::test_entry).to_vec();
    t.sel = crate::sel::Selection::new(2);
    crate::sieve::set(&mut app, crate::fsys::SortKey::Ext, vec!["log".into()]);
    let mut narrow = 0;
    for w in (700..=1100).step_by(10) {
        app.w = w as f32;
        app.relayout();
        let r = crate::sieve::pill(&app).unwrap_or_else(|| panic!("no button at {w}"));
        assert!(r.w >= crate::sieve::PILL && app.hit(r.cx(), r.cy()) == crate::app::Hit::SieveOff, "{w} {r:?}");
        narrow += (r.w == crate::sieve::PILL) as usize;
    }
    assert!(narrow > 0, "narrow enough for the mark alone");
}

#[test]
fn the_panel_holds_five_and_says_how_many_more() {
    let mut app = window_with(1100.0, 900.0, &["run:42"; 7]);
    fake("ask");
    view::toggle(&mut app);
    let rows = view::shown_rows(&app);
    assert_eq!((rows.len(), rows[0].1.now), (5, Now::Asking), "the one that needs the user comes first");
    assert_eq!(view::more(&app), 3);
    // A low window has room for fewer, but the panel never reaches over the toolbar.
    (app.w, app.h) = (700.0, 340.0);
    app.relayout();
    let p = view::panel_rect(&app).unwrap();
    assert!(p.y >= app.lay.toolbar.b() && view::shown_rows(&app).len() + view::more(&app) == 8, "{p:?}");
}

#[test]
fn the_panel_by_keyboard() {
    use crate::app::{Focus, Hit};
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let mut app = window_with(1100.0, 700.0, &["run:42", "wait"]);
    app.kb = true;
    // Tab: the path, then the strip.
    let mut order = Vec::new();
    for _ in 0..6 {
        app.key(VK_TAB, false, false, false);
        order.push(app.focus);
        if app.focus == Focus::Bar(Hit::Progress) {
            break;
        }
    }
    assert!(matches!(order[..], [.., Focus::Bar(Hit::Crumb(_) | Hit::PathBar), Focus::Bar(Hit::Progress)]), "{order:?}");
    app.key(VK_RETURN, false, false, false);
    let all_buttons = view::controls(&app);
    assert_eq!(app.focus, Focus::Bar(all_buttons[0]));
    for (vk, k) in [(VK_RIGHT, 1), (VK_RIGHT, 2), (VK_LEFT, 1), (VK_DOWN, 2), (VK_UP, 1), (VK_LEFT, 0)] {
        app.key(vk, false, false, false);
        assert_eq!(app.focus, Focus::Bar(all_buttons[k]), "{vk:?}");
    }
    // The button in focus turns into another one: focus stays with it.
    app.key(VK_SPACE, false, false, false);
    let Hit::ProgressBtn(id, Do::Pause) = all_buttons[0] else { panic!("{all_buttons:?}") };
    assert_eq!(app.focus, Focus::Bar(Hit::ProgressBtn(id, Do::Resume)));
    // Esc closes it first and goes back to the list.
    assert!(app.key(VK_ESCAPE, false, false, false));
    assert_eq!((app.progress_open, app.focus), (false, Focus::Content));
    // It closes by itself once nothing runs.
    view::toggle(&mut app);
    all().iter().for_each(|o| {
        end(o);
    });
    SHOWN.with(|s| s.replace(look()));
    view::changed(&mut app);
    assert_eq!((app.progress_open, app.focus), (false, Focus::Content));
}

#[test]
fn suggestions_and_notes_make_room_for_the_panel() {
    let mut app = window_with(700.0, 600.0, &["run:42"]);
    app.note("Hotovo: kopírování 312 položek, a k tomu ještě delší věta, aby poznámka byla široká");
    let below = crate::paint::note_rect(&app).unwrap();
    view::toggle(&mut app);
    let (note, p) = (crate::paint::note_rect(&app).unwrap(), view::panel_rect(&app).unwrap());
    assert!(below.b() > p.y && note.b() <= p.y && note.x == below.x, "{below:?} {note:?} {p:?}");
    // Where the window has been is among the recent addresses.
    app.go(crate::app::Loc::Folder(std::env::temp_dir()));
    app.go(crate::app::Loc::Computer);
    crate::suggest::recent(&mut app, crate::history::Kind::Address);
    assert!(app.suggest.is_some() && !app.progress_open);
    view::toggle(&mut app);
    assert!(app.suggest.is_none() && app.progress_open);
}

// ---- who waits for whom -----------------------------------------------------------------------------

fn load(big: bool, drives: &[&str], stands: bool) -> Load {
    Load { big, drives: drives.iter().map(|d| d.to_string()).collect(), stands }
}

#[test]
fn a_big_copy_waits_for_an_earlier_big_one_on_the_same_drive() {
    let me = load(true, &["C:\\", "D:\\"], false);
    assert_eq!(first_of(&me, &[]), None);
    assert_eq!(first_of(&me, &[load(false, &["C:\\"], false), load(true, &["D:\\", "E:\\"], false), load(true, &["C:\\"], false)]), Some(1));
    assert_eq!(first_of(&me, &[load(true, &["E:\\", "F:\\"], false)]), None, "another drive");
    assert_eq!(first_of(&me, &[load(true, &["C:\\"], true)]), None, "it is paused or asks");
    assert_eq!(first_of(&load(false, &["C:\\"], false), &[load(true, &["C:\\"], false)]), None, "a small one goes at once");
}

#[test]
fn what_makes_a_big_one() {
    let plan = |kind, from: &str, to: Option<&str>| Plan { kind: Some(kind), sources: vec![from.into()], target: to.map(Into::into), ..Default::default() };
    let big = |plan: Plan, bytes: u64, items: u64| State { plan, bytes: (0, bytes), items: (0, items), ..Default::default() }.load().big;
    assert!(big(plan(Kind::Copy, r"C:\a", Some(r"C:\b")), BIG.0, 1));
    assert!(big(plan(Kind::Copy, r"C:\a", Some(r"D:\b")), 0, BIG.1));
    assert!(!big(plan(Kind::Copy, r"C:\a", Some(r"D:\b")), BIG.0 - 1, BIG.1 - 1));
    assert!(big(plan(Kind::Move, r"C:\a", Some(r"D:\b")), BIG.0, 1));
    assert!(!big(plan(Kind::Move, r"C:\a", Some(r"c:\b")), BIG.0, BIG.1), "within a drive nothing is copied");
    assert!(!big(plan(Kind::Recycle, r"C:\a", None), BIG.0, BIG.1));
}

#[test]
fn what_an_unfinished_copy_still_reads_is_left_alone() {
    let plan = |kind, from: &[&str]| Plan { kind: Some(kind), sources: from.iter().map(Into::into).collect(), ..Default::default() };
    let copy = plan(Kind::Copy, &[r"C:\foto\Léto", r"C:\film.mkv"]);
    for kind in [Kind::Delete, Kind::Recycle, Kind::Move] {
        assert!(takes_from(&plan(kind, &[r"c:\FILM.mkv"]), &copy));
        assert!(takes_from(&plan(kind, &[r"C:\foto"]), &copy), "a folder around it");
        assert!(takes_from(&plan(kind, &[r"C:\jiné", r"C:\foto\Léto\a\b.jpg"]), &copy), "a part of it");
        assert!(!takes_from(&plan(kind, &[r"C:\foto\Léto 2", r"C:\film"]), &copy));
        // A move to another drive reads too, a deletion does not.
        assert!(takes_from(&plan(kind, &[r"C:\film.mkv"]), &plan(Kind::Move, &[r"C:\film.mkv"])));
        assert!(!takes_from(&plan(kind, &[r"C:\film.mkv"]), &plan(Kind::Delete, &[r"C:\film.mkv"])));
    }
    assert!(!takes_from(&plan(Kind::Copy, &[r"C:\film.mkv"]), &copy));
    // Windows packs these into a ZIP; of what has no kind and says nothing nobody waits.
    let packing = Plan { kind: None, ..copy };
    assert!(takes_from(&plan(Kind::Delete, &[r"C:\foto"]), &packing) && !takes_from(&plan(Kind::Delete, &[r"C:\jiné"]), &packing));
    assert!(!takes_from(&plan(Kind::Delete, &[r"C:\foto"]), &Plan::default()));
}

#[test]
fn no_three_operations_ever_wait_for_each_other() {
    let all: Vec<(Kind, &str, &str, bool)> = [Kind::Copy, Kind::Move, Kind::Delete]
        .into_iter()
        .flat_map(|k| [(r"C:\a", r"D:\"), (r"D:\a", r"C:\a"), (r"C:\", r"E:\")].into_iter().flat_map(move |(a, b)| [(k, a, b, true), (k, a, b, false)]))
        .collect();
    let n = all.len();
    for i in 0..n * n * n {
        let ops: Vec<State> = [&all[i / n / n], &all[i / n % n], &all[i % n]].map(|(kind, from, to, big)| State { plan: Plan { kind: Some(*kind), sources: vec![from.into()], target: Some(to.into()), ..Default::default() }, bytes: (0, if *big { BIG.0 } else { 1 }), ..Default::default() }).into();
        let mut over = [false; 3];
        while over != [true; 3] {
            // The first one that waits for nobody ends.
            let free = (0..3).find(|&i| {
                let earlier: Vec<&State> = (0..i).filter(|&k| !over[k]).map(|k| &ops[k]).collect();
                !over[i] && first_of(&ops[i].load(), &earlier.iter().map(|s| s.load()).collect::<Vec<_>>()).is_none() && !earlier.iter().any(|s| takes_from(&ops[i].plan, &s.plan))
            });
            over[free.expect("nobody can go on")] = true;
        }
    }
}

#[test]
fn a_big_copy_stands_in_the_queue_until_the_first_one_ends() {
    let d = Dir::new("queue");
    d.w("src/a.bin", 16 * MB);
    d.w("src/b.bin", 9 * MB);
    d.w("src/c.bin", MB);
    let (go, stop) = std::sync::mpsc::channel::<()>();
    // The first one stands inside a report of the engine: it runs, it is not paused.
    let (one, t1) = start(Kind::Copy, d.put(&["src/a.bin"], "dst"), move |o| {
        if o.lock().bytes.0 > 0 {
            let _ = stop.recv();
        }
    });
    until(&one, |s| s.phase == Phase::Running && s.bytes.0 > 0);
    let (two, t2) = start(Kind::Copy, d.put(&["src/b.bin"], "dst2"), |_| {});
    until(&two, |s| s.waits.is_some());
    // A small one does not wait.
    let (_, t3) = start(Kind::Copy, d.put(&["src/c.bin"], "dst3"), |_| {});
    assert_eq!(t3.join().unwrap().facts.len(), 1);
    std::thread::sleep(Duration::from_millis(600));
    {
        let s = two.lock();
        assert_eq!((s.now(), s.waits.clone()), (Now::Waiting, Some(("zkouška".to_string(), 16 * MB as u64))));
    }
    assert_eq!(std::fs::read_dir(d.p("dst2")).unwrap().count(), 0, "nothing is written while it waits");
    drop(go);
    assert_eq!(t1.join().unwrap().facts.len(), 1);
    assert_eq!(t2.join().unwrap().facts.len(), 1);
    assert!(d.same("src/a.bin", "dst/a.bin") && d.same("src/b.bin", "dst2/b.bin"));
}

/// What someone else put where a cancelled copy never got to is not the copy's: Ctrl+Z would throw it
/// away.
#[test]
fn a_cancelled_copy_does_not_take_a_strangers_file_for_its_own() {
    let d = Dir::new("stranger");
    d.w("src/a.bin", 16 * MB);
    d.w("src/b.bin", 9 * MB);
    d.w("src/c.txt", 10);
    let stranger = |s: &str| std::fs::write(d.p(s), "cizí").unwrap();
    let theirs = |s: &str| std::fs::read(d.p(s)).unwrap() == "cizí".as_bytes();
    // Cancelled in the queue.
    let (go, stop) = std::sync::mpsc::channel::<()>();
    let (one, t1) = start(Kind::Copy, d.put(&["src/a.bin"], "dst"), move |o| {
        if o.lock().bytes.0 > 0 {
            let _ = stop.recv();
        }
    });
    until(&one, |s| s.phase == Phase::Running && s.bytes.0 > 0);
    let (two, t2) = start(Kind::Copy, d.put(&["src/b.bin", "src/c.txt"], "dst2"), |_| {});
    until(&two, |s| s.waits.is_some());
    stranger("dst2/c.txt");
    two.change(|s| s.cancel = true);
    let r = t2.join().unwrap();
    assert!(r.cancelled && r.facts.is_empty() && r.made.is_empty(), "{r:?}");
    assert!(theirs("dst2/c.txt") && !d.p("dst2/b.bin").exists());
    drop(go);
    assert_eq!(t1.join().unwrap().facts.len(), 1);
    // Paused inside the first file and cancelled there: that one is not done, the other not begun.
    let mut once = true;
    let (op, t) = start(Kind::Copy, d.put(&["src/a.bin", "src/c.txt"], "dst3"), move |o| {
        let mut s = o.lock();
        if s.bytes.0 > 0 && std::mem::take(&mut once) {
            s.paused = true;
        }
    });
    until(&op, stands);
    stranger("dst3/c.txt");
    op.change(|s| s.cancel = true);
    let r = t.join().unwrap();
    assert!(r.cancelled && r.facts.is_empty() && r.made.is_empty(), "{r:?}");
    assert!(theirs("dst3/c.txt") && !d.p("dst3/a.bin").exists());
}

/// Files are asked for before the engine starts: on a disk that does not answer that is all that ever
/// happens, and it must be seen and cancelled too.
#[test]
fn what_waits_for_a_disk_before_the_engine_starts_is_seen() {
    let old = |secs| State { born: Instant::now().checked_sub(Duration::from_secs(secs)), plan: Plan { kind: Some(Kind::Copy), ..Default::default() }, ..Default::default() };
    assert!(old(4).shows() && !old(1).shows());
    assert!(!State { over: true, ..old(4) }.shows());
    // Windows shows these by itself: with its rights, and what is no copy, move or deletion (an archive).
    assert!(!State { rights: true, ..old(4) }.shows() && !State { plan: Plan::default(), ..old(4) }.shows());
    let op = earlier(Kind::Copy, "a.txt".into());
    let row = words::row(&op, &old(4));
    assert_eq!((&*row.detail, row.buttons), ("Připravuje se", vec![Do::Pause, Do::Cancel]));
}

/// An earlier operation of which only the plan is real.
fn earlier(kind: Kind, src: PathBuf) -> Arc<Op> {
    begin(HWND::default(), "kopírování „a.bin“".into(), None, Plan { kind: Some(kind), sources: vec![src], ..Default::default() })
}

#[test]
fn a_move_waits_for_a_paused_copy_of_the_same_file() {
    let d = Dir::new("safe");
    d.w("src/a.bin", 16 * MB);
    let mut once = true;
    let (one, t1) = start(Kind::Copy, d.put(&["src/a.bin"], "dst"), move |o| {
        let mut s = o.lock();
        if s.bytes.0 > 0 && std::mem::take(&mut once) {
            s.paused = true;
        }
    });
    until(&one, stands);
    let (two, t2) = start(Kind::Move, d.put(&["src/a.bin"], "away"), |_| {});
    until(&two, |s| s.waits.is_some());
    std::thread::sleep(Duration::from_millis(600));
    assert!(d.p("src/a.bin").exists() && !two.lock().seen);
    one.change(|s| s.paused = false);
    assert_eq!(t1.join().unwrap().facts.len(), 1);
    assert_eq!(t2.join().unwrap().facts.len(), 1);
    assert!(d.same("away/a.bin", "dst/a.bin") && !d.p("src/a.bin").exists());
}

#[test]
fn start_now_and_cancel_end_the_waiting() {
    let d = Dir::new("now");
    let a = d.w("src/a.bin", 10);
    let first = earlier(Kind::Copy, a.clone());
    let (two, t) = start(Kind::Move, d.put(&["src/a.bin"], "away"), |_| {});
    until(&two, |s| s.waits.is_some());
    two.change(|s| s.cancel = true);
    let r = t.join().unwrap();
    assert!(r.cancelled && r.facts.is_empty() && a.exists(), "{r:?}");
    let (three, t) = start(Kind::Move, d.put(&["src/a.bin"], "away"), |_| {});
    until(&three, |s| s.waits.is_some());
    act(three.id, Do::Start);
    assert_eq!(t.join().unwrap().facts.len(), 1);
    assert!(!a.exists() && !first.lock().over);
    // A program that stands still inside its drop does not wait.
    d.w("src/a.bin", 10);
    let items = d.put(&["src/a.bin"], "drop");
    let mut held_one = None;
    held(true, || held_one = Some(start(Kind::Move, items, |_| {})));
    let (op, t) = held_one.unwrap();
    assert_eq!(t.join().unwrap().facts.len(), 1);
    assert!(op.lock().held);
}

// ---- work of fm's own -----------------------------------------------------------------------------

/// Twelve pictures that three threads share, held at the fourth one until `go`.
#[test]
fn work_without_the_engine_is_an_operation_like_any_other() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};
    let d = Dir::new("own");
    let pictures: Vec<PathBuf> = (0..12).map(|n| d.w(&format!("src/{n}.png"), 10)).collect();
    // A big copy on the same drive runs already: this one does not wait for it.
    let big = earlier(Kind::Copy, d.p("other"));
    big.change(|s| (s.phase, s.bytes, s.started) = (Phase::Running, (1, BIG.0), true));
    let op = begin(HWND::default(), "převedení 12 obrázků".into(), None, Plan { sources: pictures.clone(), ..Default::default() });
    let (its, go) = (op.clone(), Arc::new(AtomicBool::new(false)));
    let gate = go.clone();
    let t = std::thread::spawn(move || {
        work(&its, |_| {
            own("Převádí se 12 obrázků");
            let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
            std::thread::scope(|s| {
                for _ in 0..3 {
                    s.spawn(helper(|| {
                        while let n @ ..12 = next.fetch_add(1, SeqCst) {
                            step(done.load(SeqCst), 12, &format!("{n}.png"));
                            while n >= 3 && !gate.load(SeqCst) {
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            if stopped() {
                                return;
                            }
                            step(done.fetch_add(1, SeqCst) + 1, 12, &format!("{n}.png"));
                        }
                    }));
                }
            });
            done.into_inner()
        })
    });
    until(&op, |s| s.items.0 == 3);
    assert!(op.queued().is_none());
    let row = || words::row(&op, &op.lock());
    let r = row();
    assert_eq!((r.title.as_str(), r.now, r.buttons), ("Převádí se 12 obrázků", Now::Running, vec![Do::Pause, Do::Cancel]));
    assert!(plain(&r.detail).starts_with("3 z 12, ") && r.detail.ends_with(".png") && r.part == Some(0.25), "{:?}", r.detail);
    // A picture that takes long is no disk that does not answer.
    assert!(!row().detail.contains("neodpovídá") && op.lock().heard.is_none());
    // What would take away a file that it still has to read waits for it.
    let (away, moved) = start(Kind::Move, d.put(&["src/11.png"], "away"), |_| {});
    until(&away, |s| s.waits.is_some());
    // Paused it stands, with its clock, in every thread.
    op.change(|s| s.paused = true);
    go.store(true, SeqCst);
    until(&op, |s| s.clock.since.is_none());
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(plain(&row().detail), "Pozastaveno, 3 z 12");
    assert!(pictures[11].exists());
    // The last window closes: nobody could resume it, so it goes on, and not "in a window of Windows".
    window_closing(HWND::default());
    assert_ne!(op.lock().now(), Now::Windows);
    assert_eq!(t.join().unwrap(), 12);
    let s = op.lock();
    assert!(s.items == (12, 12) && s.over && !s.paused);
    drop(s);
    assert_eq!(moved.join().unwrap().facts.len(), 1);
}

#[test]
fn work_without_the_engine_ends_at_a_cancel_and_says_how_far_it_came() {
    let of = |n: usize| {
        let op = begin(HWND::default(), "převedení 40 obrázků".into(), None, Plan::default());
        let its = op.clone();
        std::thread::spawn(move || work(&its, |_| {
            own("Převádí se 40 obrázků");
            for i in 0..n {
                step(i, 40, "a.png");
            }
            its.change(|s| s.cancel = true);
            assert!(stopped());
        })).join().unwrap();
        last_word(&op, &Report { cancelled: true, ..Default::default() }).unwrap()
    };
    assert_eq!(of(13), "Zastaveno. Hotovo 12 z 40.");
    assert_eq!(of(0), "Zastaveno.");
    // Outside an operation there is nothing to stop.
    assert!(!stopped());
}

/// Something in it that needs the engine (a file put in place with an administrator's rights) does
/// not make it forget what it reads.
#[test]
fn a_part_done_by_the_engine_keeps_the_list_of_files() {
    let d = Dir::new("part");
    let (src, tmp) = (d.w("src/a.png", 10), d.w("tmp/a.jpg", 10));
    let items = d.put(&["tmp/a.jpg"], "src");
    let op = begin(HWND::default(), "převedení 1 obrázku".into(), None, Plan { sources: vec![src.clone()], ..Default::default() });
    let its = op.clone();
    let r = std::thread::spawn(move || {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        work(&its, |h| {
            own("Převádí se 1 obrázek");
            step(0, 1, "a.png");
            ops::run(h, Kind::Move, items)
        })
    }).join().unwrap();
    assert!(r.facts.len() == 1 && !tmp.exists() && d.p("src/a.jpg").exists(), "{r:?}");
    assert_eq!(op.lock().plan.sources, [src]);
    assert_eq!(words::row(&op, &op.lock()).title, "Převádí se 1 obrázek");
}

// ---- shutting down, ejecting, undo -------------------------------------------------------------------

#[test]
fn what_others_are_told_while_something_runs() {
    let clear = || {
        all().iter().for_each(|o| {
            end(o);
        })
    };
    let words = |v: &[&str]| {
        clear();
        v.iter().for_each(|s| fake(s));
        (holds_shutdown().map(|s| plain(&s)).unwrap_or_default(), no_undo().unwrap_or_default())
    };
    assert_eq!(words(&[]), Default::default());
    assert_eq!(words(&["run:42"]), ("Probíhá kopírování 312 položek, dokončí se asi za 2 min.".into(), "Nejdřív počkejte, až doběhne kopírování 312 položek.".into()));
    assert_eq!(words(&["prepare"]).0, "Probíhá kopírování 312 položek.");
    assert_eq!(words(&["pause"]), ("Pozastaveno: kopírování 312 položek.".into(), "Nejdřív dokončete nebo zrušte pozastavené kopírování 312 položek.".into()));
    // One that works says more than one that stands.
    assert!(words(&["pause", "run:42"]).0.starts_with("Probíhá přesun „film.mkv“"));
    clear();
    let op = begin(HWND::default(), "přesun „a“".into(), None, Plan { kind: Some(Kind::Move), sources: vec![r"E:\a".into()], target: Some(r"F:\b".into()), ..Default::default() });
    for drive in [r"E:\", r"f:\"] {
        assert_eq!(uses(Path::new(drive)).as_deref(), Some("Na této jednotce ještě probíhá přesun. Nejdřív ho dokončete, nebo zrušte."));
    }
    assert_eq!(uses(Path::new(r"C:\")), None);
    end(&op);
    // Also what lies behind a link to it.
    let (_d, link) = crate::links::tests::elsewhere("uses");
    let op = begin(HWND::default(), "kopírování „a“".into(), None, Plan { kind: Some(Kind::Copy), sources: vec![r"E:\a".into()], target: Some(link.join("b")), ..Default::default() });
    assert!(uses(Path::new(r"N:\")).is_some() && uses(Path::new(r"M:\")).is_none());
    end(&op);
    assert_eq!(uses(Path::new(r"E:\")), None);
}

#[test]
fn a_forced_end_leaves_no_half_of_a_file() {
    let d = Dir::new("forced");
    d.w("src/a.bin", 200 * MB);
    let mut once = true;
    let (op, t) = start(Kind::Copy, d.put(&["src/a.bin"], "dst"), move |o| {
        let mut s = o.lock();
        if s.bytes.0 > 0 && std::mem::take(&mut once) {
            s.paused = true;
        }
    });
    until(&op, stands);
    let since = cancel_all();
    wait_for_end(since);
    let took = since.elapsed();
    let r = t.join().unwrap();
    assert!(r.cancelled && !d.p("dst/a.bin").exists(), "{took:?} {r:?}");
    // Nothing to wait for: no waiting.
    let now = Instant::now();
    wait_for_end(now);
    assert!(now.elapsed() < Duration::from_secs(2));
}

// ---- in words for screen readers ---------------------------------------------------------------------

#[test]
fn each_change_is_said_once() {
    let row = |s: &str| {
        all().iter().for_each(|o| {
            end(o);
        });
        fake(s);
        rows().remove(0)
    };
    let said = |old: Option<&str>, new: &str| {
        let (old, new) = (old.map(row), row(new));
        words::said(old.as_ref(), &new).unwrap_or_default()
    };
    assert_eq!(said(None, "prepare"), "Kopírování 312 položek: spuštěno");
    assert_eq!(said(Some("prepare"), "run:1"), "");
    assert_eq!(said(Some("run:1"), "run:80"), "", "the bar's own value tells that");
    assert_eq!(said(Some("run:42"), "pause"), "Kopírování 312 položek: pozastaveno");
    assert_eq!(said(Some("pause"), "run:42"), "Kopírování 312 položek: pokračuje");
    assert_eq!(said(Some("run:42"), "ask"), "Kopírování 312 položek: čeká na odpověď");
    assert_eq!(said(None, "wait"), "Kopírování 312 položek: čeká ve frontě");
    assert_eq!(said(Some("run:42"), "cancel"), "", "a note follows");
    assert_eq!(said(Some("run:42"), "still:42"), "Kopírování 312 položek: čeká se na disk");
    assert_eq!(said(Some("still:42"), "still:42"), "");
    assert_eq!(said(Some("still:42"), "run:43"), "Kopírování 312 položek: pokračuje");
    assert_eq!(said(Some("still:42"), "still cancel"), "Kopírování 312 položek: ruší se, čeká se na disk");
    assert_eq!(said(Some("still cancel"), "still cancel"), "");
    // The end: only of what the strip showed, and not of a failure, which has its own message.
    fake("run:99");
    let (shown, hidden) = (all().pop().unwrap(), begin(HWND::default(), "přesun".into(), None, Plan::default()));
    assert_eq!(end_in_words(&shown, &Report::default()).as_deref(), Some("Hotovo: přesun „film.mkv“"));
    assert_eq!(end_in_words(&hidden, &Report::default()), None);
}

/// Only what an operation is putting there: not what it reads, nor before its turn, nor while it asks.
#[test]
fn only_what_is_being_written_is_said_to_be() {
    let plan = Plan { kind: Some(Kind::Copy), sources: vec![r"C:\do\a.pdf".into(), r"C:\do\Dok\Dok".into()], target: Some(r"C:\do".into()), ..Default::default() };
    let op = begin(HWND::default(), "kopírování 2 položek".into(), None, plan);
    let copies = |f: fn(&mut State)| {
        op.change(f);
        writes(Path::new(r"C:\do\Dok\b.pdf")).is_some()
    };
    let seen = [copies(|_| ()), copies(|s| s.phase = Phase::Counting), copies(|s| s.phase = Phase::Running), copies(|s| s.paused = true), copies(|s| s.asking = true), copies(|s| (s.asking, s.waits) = (false, Some(Default::default())))];
    op.change(|s| s.waits = None);
    let read = [r"c:\DO\A.pdf", r"C:\do\Dok\Dok\b.pdf"].map(|p| writes(Path::new(p)));
    end(&op);
    assert_eq!((seen, read), ([false, false, true, true, false, false], [None, None]));
}
