//! What the app knows about items beside their directory entry: when a recent file was opened, a
//! drive's free space. Kept here by path, so an [`crate::fsys::Entry`] stays what a listing gives.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

#[derive(Default)]
struct Facts {
    opened: HashMap<PathBuf, u64>,
    /// Drive root: (capacity, free).
    drives: HashMap<PathBuf, (u64, u64)>,
}

static FACTS: LazyLock<Mutex<Facts>> = LazyLock::new(Default::default);

fn with<R>(f: impl FnOnce(&mut Facts) -> R) -> R {
    f(&mut FACTS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// A recent file's last opening (FILETIME), 0 when unknown.
pub fn opened(p: &Path) -> u64 {
    with(|f| f.opened.get(p).copied().unwrap_or(0))
}

pub fn set_opened(p: &Path, t: u64) {
    with(|f| f.opened.insert(p.to_path_buf(), t));
}

/// A drive's free space, once read.
pub fn free(root: &Path) -> Option<u64> {
    with(|f| f.drives.get(root).map(|d| d.1))
}

pub fn drive(root: &Path) -> Option<(u64, u64)> {
    with(|f| f.drives.get(root).copied())
}

/// `None` (no medium, the server does not answer) forgets it.
pub fn set_drive(root: &Path, space: Option<(u64, u64)>) {
    with(|f| match space.filter(|s| s.0 > 0) {
        Some(s) => {
            f.drives.insert(root.to_path_buf(), s);
        }
        None => {
            f.drives.remove(root);
        }
    });
}
