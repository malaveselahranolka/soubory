//! The reader of documents (src/docread/host.rs) as a process: what it may do, and that it ends.
//! What it reads is tested there.
#![cfg(all(windows, debug_assertions))]
#[path = "../src/helper.rs"]
mod helper;

use helper::Child;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::Security::*;
use windows::Win32::System::Threading::*;

/// For what must come: this machine may be busy with other work for minutes.
const LONG: Duration = Duration::from_secs(300);

fn child() -> (Child, OwnedHandle) {
    let mut c = Child::start("--read-text", Some(1 << 30), 16 << 20).unwrap();
    let (_, id) = c.ask("id", LONG, || true).unwrap();
    let id = String::from_utf8(id).unwrap().parse().unwrap();
    let p = unsafe { OwnedHandle::from_raw_handle(OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, id).unwrap().0) };
    (c, p)
}

fn ends(p: &OwnedHandle) -> bool {
    unsafe { WaitForSingleObject(HANDLE(p.as_raw_handle()), LONG.as_millis() as u32) == WAIT_OBJECT_0 }
}

fn lend(c: &Child, p: &Path) -> helper::Lent {
    c.lend_open(helper::open(p, None).unwrap()).unwrap()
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

#[test]
fn it_may_write_nowhere_and_gives_the_document_back() {
    let d = std::env::temp_dir().join(format!("fm-documents-{}", std::process::id()));
    let (dir, moved) = (d.join("složka"), d.join("jinam"));
    std::fs::create_dir_all(&dir).unwrap();
    let rtf = dir.join("smlouva.rtf");
    std::fs::write(&rtf, br"{\rtf1\ansi\ansicpg1250\deff0{\fonttbl{\f0\fnil Arial;}}\pard\f0 V\'e1\'9een\'e1 smlouva\par}").unwrap();
    // Its folder too can be renamed.
    let free = || {
        std::fs::rename(&dir, &moved).unwrap();
        std::fs::rename(&moved, &dir).unwrap();
    };
    let (mut c, p) = child();
    assert_eq!(level(&p), 0x1000);
    // The same process for a search and for a preview, and for a file that says nothing.
    for (ask, kind, says) in [("text 1000", 1, "Vážená smlouva"), ("doc 100000", 1, "Vážená smlouva"), ("text 1000 fm-no-such", 3, "")] {
        let (what, rest) = ask.split_once(' ').unwrap();
        let lent = lend(&c, if kind == 1 { &rtf } else { Path::new(env!("CARGO_MANIFEST_PATH")) });
        let (is, b) = c.ask(&format!("{what} {} {rest}{}", lent.handle(), if kind == 1 { " rtf" } else { "" }), LONG, || true).unwrap();
        assert!(is == kind && String::from_utf8_lossy(&b).contains(says), "{ask}: {is} {b:?}");
        drop(lent);
        free();
    }
    drop(c);
    assert!(ends(&p));
    // While it reads, or hangs.
    for ext in ["rtf", "fm-hang"] {
        let (mut c, p) = child();
        let lent = lend(&c, &rtf);
        c.say(&format!("doc {} 100000 {ext}", lent.handle())).unwrap();
        lent.take_back();
        free();
        assert!(ends(&p));
    }
    // Nobody wants it any more.
    let (mut c, p) = child();
    let lent = lend(&c, &rtf);
    assert!(c.ask(&format!("text {} 1000 fm-hang", lent.handle()), LONG, || false).is_err());
    std::fs::remove_dir_all(&d).unwrap();
    assert!(ends(&p));
}
