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
    assert!(running().is_some());
    end(&op);
    assert!(running().is_none());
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
