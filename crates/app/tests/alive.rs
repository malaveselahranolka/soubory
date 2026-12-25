//! When the process ends with its last window gone (src/win/launch.rs): a real fm in which threads
//! hold the process as those of Windows do. Its window shows for a moment, hence ignored:
//! `cargo test -p fm-app --test alive -- --ignored`.
#![cfg(all(windows, debug_assertions))]
use std::{
    path::{Path, PathBuf},
    process::{Child, Command},
    time::{Duration, Instant},
};

/// For what must come: this machine may be busy with other work for minutes.
const LONG: Duration = Duration::from_secs(300);

struct Fm(Child, PathBuf, Instant);

impl Fm {
    /// An fm that has done these steps and has no window any more, or none but `log`.
    fn after(name: &str, steps: &str) -> Fm {
        Fm::with(name, steps, |_, _| ())
    }
    /// `more`: files for its folder `in`, variables of its own.
    fn with(name: &str, steps: &str, more: impl FnOnce(&Path, &mut Command)) -> Fm {
        let dir = std::env::temp_dir().join(format!("fm-alive-{name}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("in")).unwrap();
        let t = Instant::now();
        let mut c = Command::new(env!("CARGO_BIN_EXE_fm"));
        c.arg(dir.join("in")).args(["--new-instance", "--dev-keys", steps, "--dev-out"]).arg(dir.join("log")).env("FM_FAKE_OPEN", "1");
        more(&dir, &mut c);
        let fm = c.spawn().unwrap();
        let f = Fm(fm, dir, t);
        while !f.1.join("log").exists() {
            assert!(f.2.elapsed() < LONG, "the steps ended");
            std::thread::sleep(Duration::from_millis(50));
        }
        f
    }
    fn log(&self) -> String {
        std::fs::read_to_string(self.1.join("log")).unwrap()
    }
    fn ends(&mut self) -> bool {
        self.within(LONG)
    }
    fn within(&mut self, d: Duration) -> bool {
        let t = Instant::now();
        while t.elapsed() < d {
            if self.0.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }
}

impl Drop for Fm {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

/// What must hold fm: longer than the time an opened file has left (5 s after `hold:old`).
const STAYS: Duration = Duration::from_secs(12);

#[test]
#[ignore]
fn an_opened_file_does_not_keep_fm_for_ever() {
    assert!(Fm::after("open", "hold:open,hold:old,close").ends());
    assert!(Fm::after("quit", "hold:open,hold:old,quit,wait:600000").ends());
    // Windows' own call hangs: waited for until fm is told to end.
    assert!(!Fm::after("call", "hold:call,hold:old,close").within(STAYS));
    assert!(Fm::after("callquit", "hold:call,hold:old,quit,wait:600000").ends());
}

/// Several files of one type go through their menu, where the extension of another program may crash.
#[test]
#[ignore]
fn a_crash_while_files_are_opened_does_not_keep_fm() {
    let mut fm = Fm::with("crash", "wait:3000,selall,enter,wait:3000,close", |dir, c| {
        ["1", "2"].iter().for_each(|n| std::fs::write(dir.join("in").join(n).with_extension("fmalive"), "x").unwrap());
        std::fs::copy(r"C:\Windows\System32\mscms.dll", dir.join("extension.dll")).unwrap();
        c.env("LOCALAPPDATA", dir.join("lad")).env("FM_FAKE_CRASH_COMMAND", dir.join("extension.dll"));
    });
    let log = std::fs::read_to_string(fm.1.join(r"lad\fm\fm.log")).unwrap_or_default();
    assert!(log.contains("shell extension crashed"), "{log}");
    assert!(fm.ends());
}

#[test]
#[ignore]
fn work_of_windows_keeps_fm() {
    for (name, steps) in [
        ("work", "hold:work:600000,quit,wait:600000"),
        ("workopen", "hold:open,hold:work:600000,hold:old,quit,wait:600000"),
        ("both", "hold:open,hold:both,hold:old,quit,wait:600000"),
        ("window", "hold:window,hold:old,quit,wait:600000"),
    ] {
        assert!(!Fm::after(name, steps).within(STAYS), "{name}");
    }
    // And no longer than it lasts, whatever a file opened before holds.
    let mut fm = Fm::after("done", "hold:open,hold:old,hold:work:15000,quit,wait:600000");
    assert!(fm.ends() && fm.2.elapsed() >= Duration::from_secs(15));
}

#[test]
#[ignore]
fn an_installer_is_told_no_while_windows_works() {
    let yes = |steps: &str| Fm::after("closeapp", steps).log().contains("closeapp ano");
    assert!(yes("closeapp?,close"));
    assert!(yes("hold:open,hold:old,wait:6000,closeapp?,close"));
    assert!(!yes("hold:open,closeapp?,close") && !yes("hold:work:600000,closeapp?,close") && !yes("hold:open,hold:work:600000,hold:old,wait:6000,closeapp?,close"));
}
