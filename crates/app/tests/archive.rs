//! The reader of archives (src/listing.rs) as a process: what it may do, and that it ends. What it
//! reads is tested there.
#![cfg(all(windows, debug_assertions))]
#[path = "../src/helper.rs"]
mod helper;

use helper::Child;
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::Security::*;
use windows::Win32::System::Threading::*;

/// For what must come: this machine may be busy with other work for minutes.
const LONG: Duration = Duration::from_secs(300);

fn child() -> (Child, OwnedHandle) {
    let mut c = Child::start("--list-archive", Some(1 << 30), 33 << 20).unwrap();
    let (_, id) = c.ask("id", LONG, || true).unwrap();
    let id = String::from_utf8(id).unwrap().parse().unwrap();
    let p = unsafe { OwnedHandle::from_raw_handle(OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, id).unwrap().0) };
    (c, p)
}

fn ends(p: &OwnedHandle) -> bool {
    unsafe { WaitForSingleObject(HANDLE(p.as_raw_handle()), LONG.as_millis() as u32) == WAIT_OBJECT_0 }
}

fn lend(c: &Child, p: &Path) -> helper::Lent {
    let m = std::fs::metadata(p).unwrap();
    c.lend(p, m.file_size(), m.last_write_time()).unwrap()
}

/// The integrity level: the last number of the label's SID.
fn level(p: &OwnedHandle) -> u32 {
    unsafe {
        let mut t = HANDLE::default();
        OpenProcessToken(HANDLE(p.as_raw_handle()), TOKEN_QUERY, &mut t).unwrap();
        let t = OwnedHandle::from_raw_handle(t.0);
        let (mut b, mut n) = ([0u64; 16], 0);
        GetTokenInformation(HANDLE(t.as_raw_handle()), TokenIntegrityLevel, Some(b.as_mut_ptr().cast()), size_of_val(&b) as u32, &mut n).unwrap();
        *GetSidSubAuthority((*b.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid, 0)
    }
}

/// One test: the environment is that of all children.
#[test]
fn it_may_write_nowhere_and_gives_the_archive_back() {
    let d = std::env::temp_dir().join(format!("fm-archive-{}", std::process::id()));
    let (dir, moved) = (d.join("složka"), d.join("jinam"));
    std::fs::create_dir_all(&dir).unwrap();
    let zip = dir.join("a.zip");
    // An empty archive, and a damaged one after it in the same process.
    std::fs::write(&zip, [&b"PK\x05\x06"[..], &[0; 18]].concat()).unwrap();
    let (mut c, p) = child();
    assert_eq!(level(&p), 0x1000);
    let mut list = |b: Option<&[u8]>| {
        if let Some(b) = b {
            std::fs::write(&zip, b).unwrap();
        }
        let lent = lend(&c, &zip);
        c.ask(&format!("{} 0 100000", lent.handle()), LONG, || true).unwrap()
    };
    assert_eq!((list(None), list(Some(b"x"))), ((0, vec![0]), (2, vec![])));
    // The answer is there, so the file is free: also its folder.
    std::fs::rename(&dir, &moved).unwrap();
    std::fs::rename(&moved, &dir).unwrap();
    drop(c);
    assert!(ends(&p));

    // While it reads, or hangs.
    let (mut c, p) = child();
    // Read by the children started from here on.
    unsafe { std::env::set_var("FM_FAKE_STUCK", "--list-archive") };
    let (mut stuck, q) = child();
    unsafe { std::env::remove_var("FM_FAKE_STUCK") };
    for c in [&mut c, &mut stuck] {
        let lent = lend(c, &zip);
        c.say(&format!("{} 0 100000", lent.handle())).unwrap();
        lent.take_back();
        std::fs::rename(&dir, &moved).unwrap();
        std::fs::rename(&moved, &dir).unwrap();
    }
    assert!(ends(&p) && ends(&q));
    // Nobody wants the list any more.
    unsafe { std::env::set_var("FM_FAKE_STUCK", "--list-archive") };
    let (mut stuck, q) = child();
    unsafe { std::env::remove_var("FM_FAKE_STUCK") };
    let lent = lend(&stuck, &zip);
    assert!(stuck.ask(&format!("{} 0 100000", lent.handle()), LONG, || false).is_err());
    std::fs::remove_dir_all(&d).unwrap();
    assert!(ends(&q));
}
