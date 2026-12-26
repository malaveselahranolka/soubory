//! Turns pressed in Quick Look that are not in their files yet. They are added up and written at once
//! (`quicklook::write`), and they are kept by file, apart from what is on show: a picture may be left
//! while its turn is still being written, and seen again before that is done.
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use windows::Win32::Graphics::Imaging::WICRect;

/// What the user has asked for while the picture was being turned in its file. It comes after that,
/// wherever they are by then.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Then {
    /// This part of it into a new file.
    Save(WICRect),
    /// The turn is taken back.
    Undo,
}

/// In quarters to the right, 0 to 3.
struct Turn {
    path: PathBuf,
    pressed: u8,
    /// Being written now; 0: nothing is.
    writing: u8,
    /// That one is to be taken back once it is in the file, and before what was pressed since.
    undo: bool,
    /// To be saved when no turn is left.
    save: Option<WICRect>,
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
        TURNS.with(|t| t.borrow_mut().push(Turn { path: path.to_path_buf(), pressed: quarters % 4, writing: 0, undo: false, save: None }));
    }
    tidy();
}

/// How the picture stands in Quick Look, seen from its file as it was read.
pub fn wanted(path: &Path) -> u8 {
    of(path, |t| (t.pressed + if t.undo { 0 } else { t.writing }) % 4).unwrap_or(0)
}

pub fn writing(path: &Path) -> bool {
    of(path, |t| t.writing > 0).unwrap_or(false)
}

/// Pressed or being written.
pub fn busy(path: &Path) -> bool {
    of(path, |_| ()).is_some()
}

/// The crop is saved after the turn. False: there is none, it can be done now.
pub fn save(path: &Path, part: WICRect) -> bool {
    of(path, |t| t.save = Some(part)).is_some()
}

/// A crop waits to be saved.
pub fn saves(path: &Path) -> bool {
    of(path, |t| t.save.is_some()).unwrap_or(false)
}

/// It is not wanted any more. False: none was waiting.
pub fn unsave(path: &Path) -> bool {
    of(path, |t| t.save.take().is_some()).unwrap_or(false)
}

/// Undo (`back`) of the turn that is being written, or not after all. False: it is for something else.
pub fn undo(path: &Path, back: bool) -> bool {
    of(path, |t| t.writing > 0 && t.pressed == 0 && std::mem::replace(&mut t.undo, back) != back).unwrap_or(false)
}

/// An undo waits.
pub fn undoes(path: &Path) -> bool {
    of(path, |t| t.undo).unwrap_or(false)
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

/// Its writing is over. What was pressed meanwhile goes for the copy, when that is what came of it and
/// it stays, and is forgotten with a turn that failed, as is what was to come after it. True: there is
/// such a rest. An undo comes before it, a crop when there is none.
pub fn over(path: &Path, done: bool, copy: Option<&Path>) -> (bool, Option<Then>) {
    let left = of(path, |t| {
        t.writing = 0;
        if !done {
            (t.pressed, t.undo, t.save) = (0, false, None);
        }
        let undo = std::mem::take(&mut t.undo);
        if let Some(p) = copy.filter(|_| !undo) {
            t.path = p.to_path_buf();
        }
        let rest = t.pressed > 0;
        (rest, if undo { Some(Then::Undo) } else { t.save.take_if(|_| !rest).map(Then::Save) })
    });
    tidy();
    left.unwrap_or_default()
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
        assert_eq!((wanted(a), begin(), over(a, true, None), wanted(a)), (3, vec![], (true, None), 2));
        assert_eq!((forget(a), forget(a), busy(a)), (true, false, false));
        // Four are none.
        (0..4).for_each(|_| press(a, 1));
        assert_eq!((busy(a), begin()), (false, vec![]));
        // The rest is for the copy.
        press(b, 1);
        begin();
        press(b, 1);
        assert_eq!((over(b, true, Some(copy)), busy(b), begin()), ((true, None), false, vec![(copy.into(), 1)]));
        // A turn that fails takes the rest with it.
        press(copy, 1);
        assert_eq!((over(copy, false, None), busy(copy)), ((false, None), false));
    }

    #[test]
    fn what_waits_comes_after_the_last_turn() {
        let (a, copy) = (Path::new(r"C:\c.webp"), Path::new(r"C:\c – otočené.jpg"));
        let part = WICRect { X: 0, Y: 0, Width: 20, Height: 30 };
        assert!(!save(a, part) && !saves(a), "nothing is being turned");
        press(a, 1);
        begin();
        press(a, 1);
        assert!(save(a, part) && saves(a));
        // The frame was drawn on the picture with both turns.
        assert_eq!((over(a, true, Some(copy)), saves(copy)), ((true, None), true));
        begin();
        assert_eq!((over(copy, true, None), busy(copy)), ((false, Some(Then::Save(part))), false));
        // It goes with a turn that fails, and when it is taken back.
        press(a, 1);
        save(a, part);
        assert_eq!((over(a, false, None), busy(a)), ((false, None), false));
        press(a, 1);
        save(a, part);
        assert_eq!((unsave(a), unsave(a), busy(a)), (true, false, true));
        assert!(!undo(a, true) && forget(a), "not in the file yet");
    }

    #[test]
    fn an_undo_is_for_the_turn_that_is_written() {
        let (a, copy) = (Path::new(r"C:\d.webp"), Path::new(r"C:\d – otočené.jpg"));
        press(a, 1);
        begin();
        assert_eq!((undo(a, false), undo(a, true), undo(a, true), undoes(a), wanted(a)), (false, true, false, true, 0));
        assert_eq!((undo(a, false), undoes(a), wanted(a)), (true, false, 1));
        // What is pressed after it is for the original, and nothing takes its place.
        undo(a, true);
        press(a, 3);
        assert_eq!((undo(a, false), wanted(a)), (false, 3));
        assert_eq!((over(a, true, Some(copy)), undoes(a), begin()), ((true, Some(Then::Undo)), false, vec![(a.into(), 3)]));
        // A turn that fails has nothing to be taken back.
        undo(a, true);
        assert_eq!((over(a, false, None), busy(a)), ((false, None), false));
    }
}
