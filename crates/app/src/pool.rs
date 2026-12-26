//! A few background STA threads for shell work that a foreign provider can hang (thumbnails,
//! icons). A job over its time limit is given up and its thread replaced, so the rest goes on.
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};

/// Threads given up at once. Past it nothing is replaced until one of them comes back: a drive
/// where everything hangs must not collect threads without end.
const MAX_LOST: usize = 6;

/// How long one file's provider may take.
pub const LIMIT: Duration = Duration::from_secs(10);

struct State<J> {
    waiting: Vec<J>,
    /// Under way: the run's number, its job, since when.
    running: Vec<(usize, J, Instant)>,
    next: usize,
    /// Threads serving the queue, and those given up in a job that has not returned.
    live: usize,
    lost: usize,
}

struct Shared<J, R> {
    state: Mutex<State<J>>,
    cv: Condvar,
    threads: usize,
    root: fn(&J) -> &Path,
    work: Box<dyn Fn(&J) -> R + Send + Sync>,
    /// Called on the worker with each result (it posts it to the UI thread).
    done: Box<dyn Fn(J, R) + Send + Sync>,
}

pub struct Pool<J, R>(Arc<Shared<J, R>>);

impl<J: Clone + Send + 'static, R: 'static> Pool<J, R> {
    /// `root`: the path a job reads; one drive's jobs do not take every thread while others wait.
    pub fn new(threads: usize, root: fn(&J) -> &Path, work: impl Fn(&J) -> R + Send + Sync + 'static, done: impl Fn(J, R) + Send + Sync + 'static) -> Pool<J, R> {
        let state = Mutex::new(State { waiting: Vec::new(), running: Vec::new(), next: 0, live: 0, lost: 0 });
        Pool(Arc::new(Shared { state, cv: Condvar::new(), threads, root, work: Box::new(work), done: Box::new(done) }))
    }

    /// Queues `job`; the newest runs first (what is on screen now). Returns the oldest waiting
    /// job when more than `max` wait: it is dropped.
    pub fn push(&self, job: J, max: usize) -> Option<J> {
        let mut s = self.0.state.lock().unwrap();
        s.waiting.push(job);
        let dropped = (s.waiting.len() > max).then(|| s.waiting.remove(0));
        staff(&self.0, &mut s);
        drop(s);
        self.0.cv.notify_one();
        dropped
    }

    /// Queues `job` in place of waiting ones that `old` matches.
    pub fn replace(&self, job: J, old: impl Fn(&J) -> bool) {
        self.withdraw(old);
        self.push(job, usize::MAX);
    }

    /// Takes back the waiting jobs that `old` matches.
    pub fn withdraw(&self, old: impl Fn(&J) -> bool) -> Vec<J> {
        self.0.state.lock().unwrap().waiting.extract_if(.., |j| old(j)).collect()
    }

    /// Jobs running longer than `limit`, given up: their results will never be delivered.
    pub fn give_up(&self, limit: Duration) -> Vec<J> {
        let mut s = self.0.state.lock().unwrap();
        let mut out = Vec::new();
        let mut i = 0;
        while i < s.running.len() {
            if s.running[i].2.elapsed() >= limit && s.lost < MAX_LOST {
                out.push(s.running.remove(i).1);
                s.live -= 1;
                s.lost += 1;
            } else {
                i += 1;
            }
        }
        staff(&self.0, &mut s);
        out
    }

    pub fn idle(&self) -> bool {
        let s = self.0.state.lock().unwrap();
        s.waiting.is_empty() && s.running.is_empty()
    }

}

/// As many threads as there is work for. When all are taken, a drive nothing runs on gets one more
/// for its jobs: the others may all hang on a dead one.
fn staff<J: Clone + Send + 'static, R: 'static>(sh: &Arc<Shared<J, R>>, s: &mut State<J>) {
    while s.live < sh.threads && s.live < s.waiting.len() + s.running.len() || s.live <= s.running.len() && free(s, sh.root).is_some() {
        s.live += 1;
        let sh = sh.clone();
        std::thread::spawn(move || serve(&sh));
    }
}

/// Debug builds: `FM_FAKE_STUCK=<part of a file name>` makes shell work on such files hang for a
/// minute, like a broken thumbnail provider or preview handler.
pub fn maybe_fake_stuck(p: &Path) {
    if fakes_stuck(p) {
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// The same for whoever hands the work on.
pub fn fakes_stuck(p: &Path) -> bool {
    cfg!(debug_assertions) && std::env::var("FM_FAKE_STUCK").is_ok_and(|v| !v.is_empty() && p.to_string_lossy().contains(&v))
}

fn serve<J: Clone + Send + 'static, R: 'static>(sh: &Arc<Shared<J, R>>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    }
    loop {
        let (id, job) = {
            let mut s = sh.state.lock().unwrap();
            if s.live > sh.threads && free(&s, sh.root).is_none() {
                s.live -= 1;
                return;
            }
            while s.waiting.is_empty() {
                s = sh.cv.wait(s).unwrap();
            }
            let i = free(&s, sh.root).unwrap_or(s.waiting.len() - 1);
            let job = s.waiting.remove(i);
            s.next += 1;
            let id = s.next;
            s.running.push((id, job.clone(), Instant::now()));
            staff(sh, &mut s);
            (id, job)
        };
        // A panic in one file's provider must not take a thread out of service.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (sh.work)(&job)));
        let mut s = sh.state.lock().unwrap();
        match s.running.iter().position(|x| x.0 == id) {
            Some(i) => {
                s.running.remove(i);
                drop(s);
                if let Ok(r) = r {
                    (sh.done)(job, r);
                }
            }
            // Given up meanwhile. Back in service unless its replacement is.
            None => {
                s.lost -= 1;
                if s.live >= sh.threads {
                    return;
                }
                s.live += 1;
            }
        }
    }
}

/// The newest waiting job on a drive nothing runs on.
fn free<J>(s: &State<J>, root: fn(&J) -> &Path) -> Option<usize> {
    let drive = |j: &J| crate::links::key(root(j));
    let busy: Vec<_> = s.running.iter().map(|r| drive(&r.1)).collect();
    s.waiting.iter().rposition(|j| !busy.contains(&drive(j)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::mpsc;

    const SOON: Duration = Duration::from_secs(5);

    /// A pool whose jobs on X: (not ok.png) hang until the returned gate opens.
    fn hanging(threads: usize) -> (Pool<PathBuf, ()>, mpsc::Receiver<PathBuf>, Arc<(Mutex<bool>, Condvar)>) {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (tx, rx) = mpsc::channel();
        let (g, tx) = (gate.clone(), Mutex::new(tx));
        let work = move |j: &PathBuf| {
            if j.starts_with("X:") && !j.ends_with("ok.png") {
                let open = g.0.lock().unwrap();
                drop(g.1.wait_while(open, |o| !*o).unwrap());
            }
        };
        let done = move |j, _| tx.lock().unwrap().send(j).unwrap();
        (Pool::new(threads, |j: &PathBuf| j.as_path(), work, done), rx, gate)
    }

    fn until(mut f: impl FnMut() -> bool) {
        let start = Instant::now();
        while !f() {
            assert!(start.elapsed() < SOON, "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn stuck_jobs_are_given_up_and_the_rest_goes_on() {
        let (p, rx, gate) = hanging(2);
        p.push("X:\\a.mp4".into(), 9);
        p.push("X:\\b.mp4".into(), 9);
        until(|| p.0.state.lock().unwrap().running.len() == 2);
        p.push("X:\\ok.png".into(), 9);
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err(), "both threads hang");
        assert!(p.give_up(Duration::from_secs(60)).is_empty(), "within the limit");
        let mut lost = p.give_up(Duration::ZERO);
        lost.sort();
        assert_eq!(lost, [PathBuf::from("X:\\a.mp4"), PathBuf::from("X:\\b.mp4")]);
        assert_eq!(rx.recv_timeout(SOON).unwrap(), PathBuf::from("X:\\ok.png"));
        // They come back: no result for them, and no more than the pool's threads stay.
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        until(|| p.0.state.lock().unwrap().lost == 0);
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err(), "a given up job delivers nothing");
        assert!(p.0.state.lock().unwrap().live <= 2 && p.idle());
    }

    #[test]
    fn a_drive_where_everything_hangs_collects_no_threads() {
        let (p, rx, gate) = hanging(2);
        for i in 0..20 {
            p.push(format!("X:\\{i}.mp4").into(), 99);
        }
        for _ in 0..20 {
            until(|| {
                let s = p.0.state.lock().unwrap();
                s.running.len() == s.live
            });
            p.give_up(Duration::ZERO);
        }
        let s = p.0.state.lock().unwrap();
        assert!(s.lost == MAX_LOST && s.live <= 2, "{} lost, {} live", s.lost, s.live);
        drop(s);
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        until(|| p.idle());
        assert_eq!(rx.try_iter().count(), 20 - MAX_LOST, "the rest is served once they return");
    }

    #[test]
    fn one_slow_drive_leaves_a_thread_for_the_others() {
        let (p, rx, gate) = hanging(2);
        p.push("X:\\1".into(), 9);
        until(|| p.0.state.lock().unwrap().running.len() == 1);
        {
            // Queued at once: the newest is on X: again, which already has a thread.
            let mut s = p.0.state.lock().unwrap();
            s.waiting.push("C:\\ok".into());
            s.waiting.push("X:\\2".into());
            staff(&p.0, &mut s);
        }
        p.0.cv.notify_one();
        assert_eq!(rx.recv_timeout(SOON).unwrap(), PathBuf::from("C:\\ok"));
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        until(|| p.idle());
    }

    #[test]
    fn a_dead_drive_on_every_thread_does_not_stop_the_others() {
        let (p, rx, gate) = hanging(2);
        p.push("X:\\1".into(), 9);
        p.push("X:\\2".into(), 9);
        until(|| p.0.state.lock().unwrap().running.len() == 2);
        // More of the same drive gets no thread of its own.
        p.push("X:\\3".into(), 9);
        assert_eq!(p.0.state.lock().unwrap().live, 2);
        for i in 0..3 {
            p.push(format!("C:\\{i}").into(), 9);
            p.push(format!("D:\\{i}").into(), 9);
        }
        for _ in 0..6 {
            rx.recv_timeout(SOON).unwrap();
        }
        // The threads for them went with their work.
        until(|| p.0.state.lock().unwrap().live == 2);
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        until(|| p.idle());
        assert_eq!(rx.try_iter().count(), 3);
    }

    #[test]
    fn a_panic_keeps_the_thread_and_a_full_queue_drops_the_oldest() {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let p = Pool::new(1, |j: &PathBuf| j.as_path(), |j: &PathBuf| assert!(!j.ends_with("bad")), move |j, _| tx.lock().unwrap().send(j).unwrap());
        p.push("C:\\bad".into(), 9);
        p.push("C:\\good".into(), 9);
        assert_eq!(rx.recv_timeout(SOON).unwrap(), PathBuf::from("C:\\good"));
        until(|| p.idle());
        let (p, _rx, gate) = hanging(1);
        p.push("X:\\0".into(), 2);
        until(|| p.0.state.lock().unwrap().running.len() == 1);
        assert!(p.push("X:\\1".into(), 2).is_none() && p.push("X:\\2".into(), 2).is_none());
        assert_eq!(p.push("X:\\3".into(), 2), Some("X:\\1".into()));
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
    }
}
