//! Turns pressed in Quick Look that are not in their files yet. They are added up and written at once
//! (`quicklook::write`), and they are kept by file, apart from what is on show: a picture may be left
//! while its turn is still being written, and seen again before that is done.
use std::cell::RefCell;
use std::path::{Path, PathBuf};

/// In quarters to the right, 0 to 3.
struct Turn {
    path: PathBuf,
    pressed: u8,
    /// Being written now; 0: nothing is.
    writing: u8,
}

thread_local! {
    static TURNS: RefCell<Vec<Turn>> = const { RefCell::new(Vec::new()) };
}

fn of<R>(path: &Path, f: impl FnOnce(&mut Turn) -> R) -> Option<R> {
    TURNS.with(|t| t.borrow_mut().iter_mut().find(|t| t.path == path).map(f))
}

fn tidy() {
    TURNS.with(|t| t.borrow_mut().retain(|t| t.pressed > 0 || t.writing > 0));
}

pub fn press(path: &Path, quarters: u8) {
    if of(path, |t| t.pressed = (t.pressed + quarters) % 4).is_none() {
        TURNS.with(|t| t.borrow_mut().push(Turn { path: path.to_path_buf(), pressed: quarters % 4, writing: 0 }));
    }
    tidy();
}

/// How the picture stands in Quick Look, seen from its file as it was read.
pub fn wanted(path: &Path) -> u8 {
    of(path, |t| (t.pressed + t.writing) % 4).unwrap_or(0)
}

pub fn writing(path: &Path) -> bool {
    of(path, |t| t.writing > 0).unwrap_or(false)
}

/// Pressed or being written.
pub fn busy(path: &Path) -> bool {
    of(path, |_| ()).is_some()
}

/// Takes back what is not being written yet. False: there was nothing.
pub fn forget(path: &Path) -> bool {
    let any = of(path, |t| std::mem::take(&mut t.pressed) > 0).unwrap_or(false);
    tidy();
    any
}

/// What is to be written now. The rest of a file that is being written has to wait: it may turn into a
/// copy, and the rest belongs to that one then.
pub fn begin() -> Vec<(PathBuf, u8)> {
    TURNS.with(|t| {
        let mut t = t.borrow_mut();
        let now = t.iter_mut().filter(|t| t.writing == 0);
        now.map(|t| {
            t.writing = std::mem::take(&mut t.pressed);
            (t.path.clone(), t.writing)
        })
        .collect()
    })
}

/// Its writing is over. What was pressed meanwhile goes for the copy, when that is what came of it,
/// and is forgotten with a turn that failed. True: there is such a rest.
pub fn over(path: &Path, done: bool, copy: Option<&Path>) -> bool {
    let rest = of(path, |t| {
        t.writing = 0;
        if !done {
            t.pressed = 0;
        }
        if let Some(p) = copy {
            t.path = p.to_path_buf();
        }
        t.pressed > 0
    });
    tidy();
    rest.unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presses_are_added_up_and_written_once() {
        let (a, b, copy) = (Path::new(r"C:\a.jpg"), Path::new(r"C:\b.webp"), Path::new(r"C:\b – otočené.jpg"));
        for _ in 0..5 {
            press(a, 1);
        }
        assert_eq!((wanted(a), begin(), begin()), (1, vec![(a.into(), 1)], vec![]));
        // It still looks turned, and more is added to it.
        press(a, 3);
        press(a, 3);
        assert_eq!((wanted(a), begin(), over(a, true, None), wanted(a)), (3, vec![], true, 2));
        assert_eq!((forget(a), forget(a), busy(a)), (true, false, false));
        // Four are none.
        (0..4).for_each(|_| press(a, 1));
        assert_eq!((busy(a), begin()), (false, vec![]));
        // The rest is for the copy.
        press(b, 1);
        begin();
        press(b, 1);
        assert_eq!((over(b, true, Some(copy)), busy(b), begin()), (true, false, vec![(copy.into(), 1)]));
        // A turn that fails takes the rest with it.
        press(copy, 1);
        assert_eq!((over(copy, false, None), busy(copy)), (false, false));
    }
}
