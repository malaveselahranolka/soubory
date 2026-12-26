//! The shelf against a small model of a disk: random moves, copies, deletions, renames, new folders,
//! undo and redo, with other programs in between. The model does to its files what `ops` and `undo` do
//! and reports it as they do; the list is the real `Shelf`. Two rules are asked after every step: a file
//! on the shelf has its row where it is, and an undo or redo that gives the disk back as it was gives the
//! rows back as they were.
use super::*;
use std::collections::BTreeMap;

const BIN: &str = r"C:\$Recycle.Bin\S-1";
const DIRS: [&str; 3] = [r"C:\a", r"C:\t", r"D:\u"];

/// What lies where: files by their number, a folder is 0. The three above are always there.
type Files = BTreeMap<PathBuf, u32>;

fn below<'a>(d: &'a Files, p: &'a Path) -> impl Iterator<Item = &'a PathBuf> {
    d.keys().filter(move |k| k.starts_with(p))
}

/// All that is not in the bin.
fn seen(d: &Files) -> Files {
    d.iter().filter(|(p, _)| !binned(p)).map(|(p, n)| (p.clone(), *n)).collect()
}

/// `seen`, of what is still anywhere.
fn left(then: &Files, now: &Files) -> Files {
    then.iter().filter(|(_, n)| **n == 0 || now.values().any(|x| x == *n)).map(|(p, n)| (p.clone(), *n)).collect()
}

#[derive(Clone, Debug)]
struct Step {
    id: u64,
    facts: Vec<Fact>,
    /// The disk and the rows before it and after it. None: see `not_as_it_was`.
    was: [Option<(Files, Vec<PathBuf>)>; 2],
    tried: bool,
}

#[derive(Default)]
struct World {
    disk: Files,
    /// Where the things in the bin came from.
    homes: BTreeMap<PathBuf, PathBuf>,
    shelf: Shelf,
    steps: [Vec<Step>; 2],
    /// Files that were put on the shelf, and which of them an operation took off it (by its number), now
    /// or until its undo.
    own: HashSet<u32>,
    off: [HashSet<(u64, u32)>; 2],
    next: u32,
    log: Vec<String>,
}

impl World {
    fn new_id(&mut self) -> u32 {
        self.next += 1;
        self.next
    }

    /// Everything at `a` to `b`, where nothing is.
    fn carry(&mut self, a: &Path, b: &Path) {
        for k in below(&self.disk, a).cloned().collect::<Vec<_>>() {
            let n = self.disk.remove(&k).unwrap();
            self.disk.insert(at(b, k.strip_prefix(a).unwrap()), n);
        }
    }

    /// Everything at `p` is gone for good.
    fn no_more(&mut self, p: &Path) {
        for k in below(&self.disk, p).cloned().collect::<Vec<_>>() {
            let n = self.disk.remove(&k).unwrap();
            self.own.remove(&n);
        }
    }

    /// Whether a file has the name of a folder that `p` would be in.
    fn blocked(&self, p: &Path) -> bool {
        p.ancestors().skip(1).any(|d| self.disk.get(d).is_some_and(|n| *n != 0))
    }

    fn free(&self, p: &Path) -> PathBuf {
        let mut to = p.to_path_buf();
        while self.disk.contains_key(&to) {
            to = PathBuf::from(format!("{} (2)", to.display()));
        }
        to
    }

    fn into_bin(&mut self, p: &Path) -> Fact {
        let bin = PathBuf::from(format!(r"{BIN}\$R{}", self.new_id()));
        self.carry(p, &bin);
        self.homes.insert(bin.clone(), p.into());
        Fact::Recycled(p.into(), bin)
    }

    /// The engine: a file replaces another one, a folder joins one of its name.
    fn put(&mut self, copy: bool, a: &Path, b: &Path, facts: &mut Vec<Fact>, gone: &mut Vec<PathBuf>) {
        let (Some(&x), y) = (self.disk.get(a), self.disk.get(b).copied()) else { return };
        if b.starts_with(a) || y.is_some_and(|y| (x == 0) != (y == 0)) {
            return;
        }
        if x == 0 && y.is_some() {
            for k in below(&self.disk, a).filter(|k| k.parent() == Some(a)).cloned().collect::<Vec<_>>() {
                self.put(copy, &k, &b.join(k.file_name().unwrap()), facts, gone);
            }
            if !copy && below(&self.disk, a).count() == 1 {
                self.disk.remove(a);
                gone.push(a.into());
            }
        } else if copy {
            for k in below(&self.disk, a).cloned().collect::<Vec<_>>() {
                let n = if self.disk[&k] == 0 { 0 } else { self.new_id() };
                self.disk.insert(at(b, k.strip_prefix(a).unwrap()), n);
            }
            facts.extend(y.is_none().then(|| Fact::Created(b.into())));
        } else {
            self.disk.remove(b);
            self.carry(a, b);
            facts.push(Fact::Moved(a.into(), b.into()));
        }
    }

    /// As `undo::goes_to_bin`.
    fn goes_to_bin(&self, was: &Path) -> bool {
        let item = was.ancestors().find(|p| p.parent() == Some(Path::new(BIN)));
        item.is_some_and(|i| i == was || !self.disk.contains_key(i))
    }

    /// As `undo::reverse`. What was done, what still holds, and whether something was not there any more.
    fn reverse(&mut self, facts: &[Fact]) -> (Vec<Fact>, Vec<Fact>, bool) {
        let (mut out, mut kept, mut gone) = (Vec::new(), Vec::new(), false);
        for f in facts.iter().rev() {
            match f {
                Fact::NewDir(p) => match below(&self.disk, p).count() {
                    0 => gone = true,
                    1 => {
                        self.disk.remove(p);
                        out.push(Fact::DirGone(p.clone()));
                    }
                    _ => kept.push(f.clone()),
                },
                Fact::DirGone(p) if self.goes_to_bin(p) => {}
                Fact::DirGone(p) => self.make(p, &mut out),
                Fact::Moved(_, p) | Fact::Created(p) | Fact::Recycled(_, p) | Fact::Turned { path: p, .. } if !self.disk.contains_key(p) => gone = true,
                Fact::Turned { .. } => out.push(f.clone()),
                Fact::Created(p) => out.push(self.into_bin(p)),
                Fact::Moved(a, b) if self.goes_to_bin(a) => out.push(self.into_bin(b)),
                Fact::Moved(a, b) if a.parent() == b.parent() && self.disk.contains_key(a) => kept.push(f.clone()),
                Fact::Moved(a, _) | Fact::Recycled(a, _) if self.blocked(a) => kept.push(f.clone()),
                Fact::Moved(a, b) | Fact::Recycled(a, b) => {
                    self.make(a.parent().unwrap(), &mut out);
                    let to = self.free(a);
                    self.carry(b, &to);
                    out.push(Fact::Moved(b.clone(), to));
                }
            }
        }
        kept.reverse();
        (out, kept, gone)
    }

    fn make(&mut self, p: &Path, out: &mut Vec<Fact>) {
        if self.blocked(p) {
            return;
        }
        let missing: Vec<&Path> = p.ancestors().take_while(|d| !self.disk.contains_key(*d) && !DIRS.contains(&d.to_str().unwrap())).collect();
        for d in missing.into_iter().rev() {
            self.disk.insert(d.into(), 0);
            out.push(Fact::NewDir(d.into()));
        }
    }

    /// What the shelf is told, in the order of `undo::finish`.
    fn tell(&mut self, id: u64, facts: &[Fact], sent: Option<&[PathBuf]>, back: Option<bool>) {
        self.shelf.leaving = keys(sent.unwrap_or_default());
        self.shelf.follow(id, back, facts, &[], &[]);
    }

    fn rows(&self) -> Vec<PathBuf> {
        self.shelf.rows.clone()
    }

    fn now(&self) -> Option<(Files, Vec<PathBuf>)> {
        Some((seen(&self.disk), self.rows()))
    }

    /// A new operation; `sent`: what of the shelf it moves off it.
    fn does(&mut self, what: String, sent: Option<Vec<PathBuf>>, f: impl FnOnce(&mut World, &mut Vec<Fact>, &mut Vec<PathBuf>)) {
        let (before, was, mut facts, mut gone) = (self.now(), self.disk.clone(), Vec::new(), Vec::new());
        f(self, &mut facts, &mut gone);
        gone.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        facts.extend(gone.into_iter().map(Fact::DirGone));
        self.log.push(format!("{what}: {facts:?}"));
        let id = self.log.len() as u64;
        if let Some(sent) = &sent {
            for (p, n) in was.iter().filter(|(p, n)| **n != 0 && self.disk.get(*p) != Some(n)) {
                if sent.contains(p) && self.disk.values().any(|x| x == n) {
                    self.off[0].insert((id, *n));
                }
            }
        }
        self.tell(id, &facts, sent.as_deref(), None);
        // A row stays without its file only when a folder was merged by another command.
        for p in self.rows().iter().filter(|p| !self.disk.contains_key(*p) && (sent.is_some() || was.get(*p) != Some(&0))) {
            assert!(!was.contains_key(p), "{} went without its row\n{}", p.display(), self.log.join("\n"));
        }
        if !facts.is_empty() {
            self.steps[1].clear();
            let was = [before, self.now()];
            self.steps[0].push(Step { id, facts, was, tried: false });
        }
    }

    /// Ctrl+Z (0) or Ctrl+Y (1), as `undo::step` and `undo::settle_back`.
    fn back(&mut self, way: usize) {
        let Some(mut s) = self.steps[way].pop() else { return };
        let (facts, kept, gone) = self.reverse(&s.facts);
        self.log.push(format!("{} {}: {facts:?}, left {kept:?}", ["undo", "redo"][way], s.id));
        // What the operation took off the shelf comes back with it.
        let moved: Vec<u32> = facts.iter().filter_map(|f| if let Fact::Moved(_, b) | Fact::Recycled(_, b) = f { Some(b) } else { None }).flat_map(|b| below(&self.disk, b)).map(|p| self.disk[p]).collect();
        for x in moved.into_iter().map(|n| (s.id, n)) {
            if self.off[way].remove(&x) {
                self.off[1 - way].insert(x);
            }
        }
        self.tell(s.id, &facts, None, Some(way == 0));
        let whole = kept.is_empty() && !gone && !facts.is_empty();
        if let Some((disk, rows)) = s.was[way].as_ref().filter(|w| whole && left(&w.0, &self.disk) == seen(&self.disk)) {
            assert_eq!(&self.rows(), rows, "the disk is as it was, {disk:?}\n{}", self.log.join("\n"));
        }
        if !whole {
            s.was = [None, None];
            self.not_as_it_was();
        }
        if !kept.is_empty() && !(s.tried && facts.is_empty()) {
            self.steps[way].push(Step { facts: kept, tried: facts.is_empty(), ..s.clone() });
        }
        if !facts.is_empty() {
            match self.steps[1 - way].last_mut().filter(|l| l.id == s.id) {
                Some(l) => l.facts.extend(facts),
                None => self.steps[1 - way].push(Step { facts, tried: false, ..s }),
            }
        }
    }

    /// The list was changed by hand, a step could not be taken back whole, or something came back or went
    /// for good without one: what the rows were says nothing more.
    fn not_as_it_was(&mut self) {
        self.steps.iter_mut().flatten().for_each(|s| s.was = [None, None]);
    }

    fn check(&self) {
        let rows = self.rows();
        let log = || self.log.join("\n");
        assert_eq!(keys(&rows).len(), rows.len(), "{rows:?}\n{}", log());
        assert!(rows.iter().all(|p| !binned(p)), "{rows:?}\n{}", log());
        for (p, n) in self.disk.iter().filter(|(p, n)| self.own.contains(n) && !binned(p) && !self.off[0].iter().any(|x| x.1 == **n)) {
            assert!(rows.contains(p), "{} (file {n}) has no row: {rows:?}\n{}", p.display(), log());
        }
    }
}

struct Dice(u64);
impl Dice {
    fn roll(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % n
    }
}

fn run(seed: u64, steps: usize) {
    let mut w = World::default();
    let mut dice = Dice(seed);
    for p in [r"C:\a\1", r"C:\a\2", r"C:\t\1", r"C:\a\S\1", r"C:\t\S\2"].iter().filter(|_| dice.roll(4) > 0) {
        w.make(Path::new(p).parent().unwrap(), &mut Vec::new());
        let n = w.new_id();
        w.disk.insert(p.into(), n);
    }
    let places: Vec<PathBuf> = DIRS.iter().flat_map(|d| ["1", "2", "S", r"S\1", r"S\2"].map(|n| Path::new(d).join(n))).collect();
    for i in 0..steps + 2 {
        let there: Vec<PathBuf> = w.disk.keys().filter(|p| !binned(p)).cloned().collect();
        if there.is_empty() {
            return;
        }
        let some = there[dice.roll(there.len())].clone();
        let place = places[dice.roll(places.len())].clone();
        let dir = Path::new(DIRS[dice.roll(3)]).to_path_buf();
        // Something is on the shelf before anything happens.
        let what = if i < 2 { 12 } else { dice.roll(17) };
        match what {
            0..=2 => {
                let mut its = vec![some, there[dice.roll(there.len())].clone()];
                its.truncate(1 + dice.roll(2));
                w.does(format!("move {its:?} to {}", dir.display()), None, |w, facts, gone| its.iter().for_each(|p| w.put(false, p, &dir.join(p.file_name().unwrap()), facts, gone)));
            }
            3 => w.does(format!("copy {} to {}", some.display(), place.display()), None, |w, facts, gone| {
                if !w.blocked(&place) && place.parent().is_some_and(|d| w.disk.contains_key(d) || DIRS.iter().any(|x| Path::new(x) == d)) {
                    w.put(true, &some, &place, facts, gone);
                }
            }),
            4 => w.does(format!("rename {}", some.display()), None, |w, facts, gone| {
                let to = some.with_file_name(["1", "2", "S"][dice.roll(3)]);
                if !w.disk.contains_key(&to) {
                    w.put(false, &some, &to, facts, gone);
                }
            }),
            5 if dice.roll(6) == 0 => {
                w.log.push(format!("delete for good {}", some.display()));
                w.no_more(&some);
                w.shelf.follow(w.log.len() as u64, None, &[], &[], &[some.clone()]);
                assert!(!w.rows().iter().any(|p| p.starts_with(&some)), "{:?}\n{}", w.rows(), w.log.join("\n"));
                w.not_as_it_was();
            }
            5 => w.does(format!("delete {}", some.display()), None, |w, facts, _| facts.push(w.into_bin(&some))),
            6 if !w.disk.contains_key(&place) => w.does(format!("new folder {}", place.display()), None, |w, facts, _| w.make(&place, facts)),
            7 => {
                // „Přesunout sem“: of two of one name the second one gets another.
                let rows = w.rows();
                let its: Vec<PathBuf> = rows.iter().filter(|p| w.disk.contains_key(*p) && p.parent() != Some(&dir) && !p.ancestors().skip(1).any(|d| rows.contains(&d.to_path_buf()))).cloned().collect();
                w.does(format!("from the shelf to {}", dir.display()), Some(rows), |w, facts, gone| {
                    let mut taken = HashSet::new();
                    for p in &its {
                        let to = dir.join(p.file_name().unwrap());
                        let to = if taken.insert(to.clone()) { to } else { w.free(&to) };
                        w.put(false, p, &to, facts, gone);
                    }
                });
            }
            8 => {
                // Another program takes something away, or makes a file.
                match w.disk.contains_key(&place) {
                    true => w.no_more(&place),
                    false if place.file_name().is_some_and(|n| n != "S") && !w.blocked(&place) => {
                        w.make(place.parent().unwrap(), &mut Vec::new());
                        let n = w.new_id();
                        w.disk.insert(place.clone(), n);
                    }
                    false => {}
                }
                w.log.push(format!("another program: {}", place.display()));
            }
            6 => {
                // „Obnovit“ in the bin.
                let bin = w.homes.iter().find(|(bin, to)| w.disk.contains_key(*bin) && !w.disk.contains_key(*to) && !w.blocked(to));
                if let Some((bin, to)) = bin.map(|(a, b)| (a.clone(), b.clone())) {
                    w.make(to.parent().unwrap(), &mut Vec::new());
                    w.carry(&bin, &to);
                    w.log.push(format!("restored: {} from {}", to.display(), bin.display()));
                    w.shelf.follow(0, None, &[], &[(bin, to)], &[]);
                    w.not_as_it_was();
                }
            }
            12 | 13 => {
                w.shelf.put(&[some.clone()]);
                let new: Vec<u32> = Some(w.disk[&some]).into_iter().filter(|n| *n != 0).collect();
                w.off.iter_mut().for_each(|o| o.retain(|x| !new.contains(&x.1)));
                w.own.extend(new);
                w.log.push(format!("on the shelf: {}", some.display()));
                w.not_as_it_was();
            }
            14 if dice.roll(3) == 0 => {
                let rows = w.rows();
                if let Some(p) = rows.get(dice.roll(rows.len().max(1))) {
                    w.shelf.take(&[p.clone()]);
                    let n = w.disk.get(p).copied();
                    w.own.retain(|x| Some(*x) != n);
                    w.log.push(format!("off the shelf: {}", p.display()));
                    w.not_as_it_was();
                }
            }
            16 => {
                if w.disk[&some] != 0 {
                    let now = std::time::SystemTime::UNIX_EPOCH;
                    w.does(format!("turn {}", some.display()), None, |_, facts, _| facts.push(Fact::Turned { path: some, quarters: 1, stamp: (1, now), before: now }));
                }
            }
            9 | 10 | 15 => w.back(0),
            _ => w.back(1),
        }
        w.check();
    }
}

/// These files, and what of them is on the shelf.
fn world(files: &[&str], on: &[&str]) -> World {
    let mut w = World::default();
    for f in files {
        let n = w.new_id();
        w.disk.insert(f.into(), n);
    }
    w.shelf.put(&on.iter().map(PathBuf::from).collect::<Vec<_>>());
    w
}

impl World {
    fn moves(&mut self, a: &str, b: &str) {
        self.does(format!("move {a}"), None, |w, facts, gone| w.put(false, Path::new(a), Path::new(b), facts, gone));
    }

    /// The rows, and whether there is a file at each.
    fn shows(&self) -> Vec<(String, bool)> {
        self.rows().iter().map(|p| (p.display().to_string(), self.disk.contains_key(p))).collect()
    }
}

/// One of the shelf replaces another one and goes on. Undo and redo of that keep its row.
#[test]
fn the_row_of_a_file_that_replaced_another_one_stays_with_it() {
    let mut w = world(&[r"C:\t\1", r"C:\a\1"], &[r"C:\t\1", r"C:\a\1"]);
    w.moves(r"C:\a\1", r"C:\t\1");
    w.moves(r"C:\t\1", r"D:\u\1");
    for _ in 0..2 {
        assert_eq!(w.shows(), [(r"D:\u\1".to_string(), true)]);
        w.back(0);
        assert_eq!(w.shows(), [(r"C:\t\1".to_string(), true)]);
        w.back(1);
    }
}

/// It went away from where it replaced the item and came back by a new move: that move's undo takes the
/// row along like any other.
#[test]
fn a_file_that_comes_back_to_where_it_replaced_an_item_has_its_row_after_undo() {
    let mut w = world(&[r"C:\t\1", r"C:\a\1"], &[r"C:\t\1"]);
    w.moves(r"C:\a\1", r"C:\t\1");
    w.moves(r"C:\t\1", r"D:\u\1");
    w.moves(r"D:\u\1", r"C:\t\1");
    w.back(0);
    assert_eq!(w.shows(), [(r"D:\u\1".to_string(), true)]);
    w.back(0);
    assert_eq!(w.shows(), [(r"C:\t\1".to_string(), true)]);
    // That was the other file; the item's own one is gone.
    w.back(0);
    assert_eq!(w.shows(), [(r"C:\t\1".to_string(), false)]);
}

/// Moved from the shelf: the file of a folder replaces one of the shelf, and goes on in its stead.
#[test]
fn a_move_from_the_shelf_that_takes_another_file_on_is_done_again_whole() {
    let mut w = world(&[r"C:\t\S\2", r"D:\u\S\2"], &[r"D:\u\S", r"C:\t\S\2"]);
    w.disk.extend([(r"C:\t\S".into(), 0), (r"D:\u\S".into(), 0)]);
    let rows = w.rows();
    w.does("from the shelf".into(), Some(rows), |w, facts, gone| {
        w.put(false, Path::new(r"D:\u\S"), Path::new(r"C:\t\S"), facts, gone);
        w.put(false, Path::new(r"C:\t\S\2"), Path::new(r"C:\t\2"), facts, gone);
    });
    for _ in 0..2 {
        assert!(w.shows().is_empty(), "{:?}", w.shows());
        w.back(0);
        assert_eq!(w.shows(), [(r"D:\u\S".to_string(), true), (r"C:\t\S\2".to_string(), false)]);
        w.back(1);
    }
}

/// A folder fm had made, put on the shelf since: it is the item that undo takes away.
#[test]
fn a_folder_that_undo_takes_away_leaves_the_shelf_until_it_is_made_again() {
    let mut w = world(&[], &[]);
    w.does("new".into(), None, |w, facts, _| w.make(Path::new(r"C:\t\S"), facts));
    w.shelf.put(&[r"C:\t\S".into()]);
    w.not_as_it_was();
    for _ in 0..2 {
        assert_eq!(w.shows(), [(r"C:\t\S".to_string(), true)]);
        w.back(0);
        assert!(w.shows().is_empty(), "{:?}", w.shows());
        w.back(1);
    }
}

/// A copy, or a new folder, where the file of an item is no more: what undo takes away is not the item's.
#[test]
fn undo_of_what_was_made_at_an_empty_place_leaves_its_row() {
    for folder in [false, true] {
        let mut w = world(&[r"C:\a\1"], &[r"C:\t\1"]);
        w.does("new".into(), None, |w, facts, gone| match folder {
            true => w.make(Path::new(r"C:\t\1"), facts),
            false => w.put(true, Path::new(r"C:\a\1"), Path::new(r"C:\t\1"), facts, gone),
        });
        for _ in 0..2 {
            assert_eq!(w.shows(), [(r"C:\t\1".to_string(), true)]);
            w.back(0);
            assert_eq!(w.shows(), [(r"C:\t\1".to_string(), false)], "{folder}");
            w.back(1);
        }
    }
}

/// A turned picture is the same file where it was. Its row stays, whatever came before and after.
#[test]
fn a_picture_that_is_turned_and_turned_back_keeps_its_row() {
    let mut w = world(&[r"C:\a\1"], &[r"C:\a\1"]);
    w.moves(r"C:\a\1", r"C:\t\1");
    let now = std::time::SystemTime::UNIX_EPOCH;
    w.does("turn".into(), None, |_, facts, _| facts.push(Fact::Turned { path: r"C:\t\1".into(), quarters: 1, stamp: (1, now), before: now }));
    let at = |p: &str| [(p.to_string(), true)];
    for _ in 0..2 {
        assert_eq!(w.shows(), at(r"C:\t\1"));
        w.back(0);
        assert_eq!(w.shows(), at(r"C:\t\1"));
        w.back(0);
        assert_eq!(w.shows(), at(r"C:\a\1"));
        w.back(1);
        w.back(1);
    }
}

#[test]
fn the_same_disk_gives_the_same_shelf() {
    for seed in 0..4000 {
        run(seed, 6 + seed as usize % 24);
    }
}
