//! What takes up space in a folder: its direct children with everything below them, and the
//! biggest files anywhere below. Counts logical sizes, a file with several names only once.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use fm_fs::attrs::{COMPRESSED, DIRECTORY, SPARSE_FILE, is_cloud_placeholder};

use crate::arena::{EntryId, Index, NONE};
use crate::query::CancelToken;
use crate::win::walker::{is_skipped_name, skip_context};

/// Entries between two looks at the cancel token.
const CANCEL_EVERY: usize = 4096;

/// How [`Index::usage`] counts.
#[derive(Debug, Clone, Copy, Default)]
pub struct Counting<'a> {
    /// How many of the biggest files to return.
    pub top: usize,
    /// The index went into the skipped folders too, so none is reported as such.
    pub all: bool,
    /// File ids are unique on the volume (NTFS): equal ones are names of one file.
    pub links: bool,
    /// Ids of files counted under a name outside this index.
    pub elsewhere: Option<&'a HashSet<u64>>,
    /// The folders that refused access.
    pub denied: &'a [EntryId],
}

/// One direct child of the asked folder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Row {
    /// Display name.
    pub name: String,
    /// It is a folder.
    pub is_dir: bool,
    /// Win32 `FILE_ATTRIBUTE_*` bitmask.
    pub attrs: u32,
    /// Last modification time in Windows `FILETIME` ticks.
    pub mtime: i64,
    /// The files below it (or itself).
    pub sum: Sum,
}

/// What files add up to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sum {
    /// Logical size of what is on the disk.
    pub bytes: u64,
    /// Files, the ones that are only online included.
    pub files: u64,
    /// Size of the files that are only online (not in `bytes`).
    pub online: u64,
    /// Size of further names of files that count under another name (not in `bytes`).
    pub linked: u64,
    /// The part of `bytes` in compressed or sparse files, which take up less than that.
    pub packed: u64,
}

impl Sum {
    /// What one file with these attributes and this size counts for.
    #[must_use]
    pub fn of(attrs: u32, size: u64) -> Sum {
        if is_cloud_placeholder(attrs) {
            return Sum { files: 1, online: size, ..Default::default() };
        }
        let packed = if (attrs & (COMPRESSED | SPARSE_FILE)) != 0 { size } else { 0 };
        Sum { files: 1, bytes: size, packed, ..Default::default() }
    }

    /// Adds what another folder or file holds.
    pub fn add(&mut self, o: &Sum) {
        self.bytes += o.bytes;
        self.files += o.files;
        self.online += o.online;
        self.linked += o.linked;
        self.packed += o.packed;
    }

    /// Takes out a file that counts under another name.
    pub fn leave(&mut self, file: &Sum) {
        self.bytes -= file.bytes;
        self.files -= file.files;
        self.online -= file.online;
        self.packed -= file.packed;
        self.linked += file.bytes + file.online;
    }

    /// The file or folder holds nothing that is known of.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.files == 0 && self.linked == 0
    }
}

/// One of the biggest files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Big {
    /// Full display path.
    pub path: String,
    /// Logical size.
    pub bytes: u64,
    /// Last modification time in Windows `FILETIME` ticks.
    pub mtime: i64,
    /// Win32 `FILE_ATTRIBUTE_*` bitmask.
    pub attrs: u32,
}

/// The answer of [`Index::usage`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Usage {
    /// The direct children, in no order.
    pub rows: Vec<Row>,
    /// The biggest files, the biggest first.
    pub big: Vec<Big>,
    /// Folders the index lists but never entered: row number and path.
    pub skipped: Vec<(usize, String)>,
    /// Folders that refused access: row number and path.
    pub denied: Vec<(usize, String)>,
    /// Whether `denied` is complete. After a start from a snapshot it is not, until the first walk
    /// ends; a folder without files may then be one that refused access.
    pub denied_known: bool,
}

impl Usage {
    /// Everything together.
    #[must_use]
    pub fn total(&self) -> Sum {
        let mut t = Sum::default();
        self.rows.iter().for_each(|r| t.add(&r.sum));
        t
    }
}

/// A question about a folder that is answered piece by piece, so that whoever shares the index lets
/// it change in between.
pub(crate) struct Asking {
    /// The index whose ids these are; compacting renumbers them.
    index: u64,
    dir: EntryId,
    children: Vec<EntryId>,
    /// How many of `children` are done.
    done: usize,
    /// What the next one holds so far, and its folders still to look into.
    begun: Option<(Sum, Vec<EntryId>)>,
    /// The answer so far.
    pub(crate) out: Usage,
}

impl Asking {
    /// It can go on: the folder was not replaced meanwhile, nor everything renumbered.
    pub(crate) fn still(&self, index: &Index, dir: EntryId) -> bool {
        self.index == index.instance_id && self.dir == dir
    }
}

impl Index {
    /// What takes up space in the folder `dir`. `None` if cancelled or `dir` is no live folder.
    ///
    /// A file with several names belongs to the live one with the lowest id, on the whole volume,
    /// so a folder has the same size as a row and after walking into it. It gets the largest size
    /// among the names, because NTFS keeps an old one in those the file was not written through.
    #[must_use]
    pub fn usage(&self, dir: EntryId, how: Counting<'_>, cancel: &CancelToken) -> Option<Usage> {
        let mut a = self.asking(dir)?;
        self.usage_of(&mut a, usize::MAX, how, cancel)?;
        Some(a.out)
    }

    /// The question about the live folder `dir`, for [`Index::usage_of`].
    pub(crate) fn asking(&self, dir: EntryId) -> Option<Asking> {
        let children = self.usage_children(dir)?;
        Some(Asking { index: self.instance_id, dir, children, done: 0, begun: None, out: Usage::default() })
    }

    /// The direct children of the live folder `dir`.
    pub(crate) fn usage_children(&self, dir: EntryId) -> Option<Vec<EntryId>> {
        if !self.is_alive(dir) || !self.is_dir(dir) {
            return None;
        }
        let some = |c: EntryId| (c != NONE).then_some(c);
        let first = some(self.first_child[dir as usize]);
        Some(std::iter::successors(first, |&c| some(self.next_sibling[c as usize])).collect())
    }

    /// Counts about `enough` more entries (what lies directly in one folder is not divided) and says
    /// whether they were the last; `None` if cancelled. What is no longer in the folder is left out.
    pub(crate) fn usage_of(&self, a: &mut Asking, enough: usize, how: Counting<'_>, cancel: &CancelToken) -> Option<bool> {
        if cancel.is_cancelled() {
            return None;
        }
        let Asking { dir, children, done, begun, out, .. } = a;
        let dir = *dir;
        let mut row_of = HashMap::new();
        let mut big = Biggest { top: how.top, heap: BinaryHeap::with_capacity(how.top + 1) };
        let mut seen = 0usize;
        'pieces: while seen < enough && let Some(&child) = children.get(*done) {
            let k = out.rows.len();
            let was = begun.take();
            if !self.is_alive(child) || self.parent[child as usize] != dir {
                if was.is_some() {
                    out.skipped.retain(|x| x.0 != k);
                    out.big.retain(|b| self.lookup(&b.path).is_some());
                }
                *done += 1;
                continue;
            }
            // The child alone, then folder after folder below it.
            let mut alone = was.is_none();
            let mut c = if alone { child } else { NONE };
            let (mut sum, mut stack) = was.unwrap_or_default();
            stack.retain(|&f| self.is_alive(f) && self.child_above(f, dir) == Some(child));
            loop {
                while c != NONE {
                    let i = c as usize;
                    seen += 1;
                    if seen.is_multiple_of(CANCEL_EVERY) && cancel.is_cancelled() {
                        return None;
                    }
                    if (self.attrs[i] & DIRECTORY) == 0 {
                        let s = self.counted(c, &how);
                        sum.add(&s);
                        if big.takes(s.bytes) {
                            big.push(s.bytes, c);
                        }
                    } else if self.first_child[i] != NONE {
                        stack.push(c);
                    } else if !how.all && self.never_entered(c) {
                        out.skipped.push((k, self.path(c)));
                    }
                    if std::mem::take(&mut alone) {
                        break;
                    }
                    c = self.next_sibling[i];
                }
                if seen >= enough && !stack.is_empty() {
                    *begun = Some((sum, stack));
                    break 'pieces;
                }
                match stack.pop() {
                    Some(f) => c = self.first_child[f as usize],
                    None => break,
                }
            }
            *done += 1;
            row_of.insert(child, k);
            out.rows.push(Row {
                name: self.display_str_unchecked(child).to_owned(),
                is_dir: (self.attrs[child as usize] & DIRECTORY) != 0,
                attrs: self.attrs[child as usize],
                mtime: self.mtime[child as usize],
                sum,
            });
        }
        for &id in how.denied {
            if let Some(&k) = self.child_above(id, dir).and_then(|c| row_of.get(&c)) {
                out.denied.push((k, self.path(id)));
            }
        }
        out.big.extend(big.heap.into_iter().map(|Reverse((bytes, id))| Big {
            path: self.path(id),
            bytes,
            mtime: self.mtime[id as usize],
            attrs: self.attrs[id as usize],
        }));
        sort_big(&mut out.big, how.top);
        Some(*done == children.len())
    }

    /// What the file `id` counts for under this name.
    fn counted(&self, id: EntryId, how: &Counting<'_>) -> Sum {
        let i = id as usize;
        let (mut size, fid) = (self.size[i], self.file_id[i]);
        if fid != 0 {
            let mut here = how.elsewhere.is_none_or(|e| !e.contains(&fid));
            if how.links && let Some(names) = self.fid_dups.get(&fid) {
                // The ids of deleted files stay known for a while, and folders are among them too.
                for &n in names.iter().filter(|&&n| self.is_alive(n) && !self.is_dir(n)) {
                    size = size.max(self.size[n as usize]);
                    here &= n >= id;
                }
            }
            if !here {
                return Sum { linked: size, ..Default::default() };
            }
        }
        Sum::of(self.attrs[i], size)
    }

    /// The childless folder `id` is one a walk lists but never enters.
    fn never_entered(&self, id: EntryId) -> bool {
        // By its own name first: its path is put together only for the few that may be one.
        is_skipped_name(self.display_str_unchecked(id), true) && {
            let mut root = id;
            while self.parent[root as usize] != NONE {
                root = self.parent[root as usize];
            }
            let (path, root) = (self.path(id), self.path(root));
            skip_context(path[root.len()..].trim_start_matches('\\')).0
        }
    }

    /// The direct child of `dir` that `id` is or lies in; `None` when it is not below `dir`.
    fn child_above(&self, mut id: EntryId, dir: EntryId) -> Option<EntryId> {
        loop {
            match self.parent[id as usize] {
                NONE => return None,
                p if p == dir => return Some(id),
                p => id = p,
            }
        }
    }
}

/// The biggest files so far, the smallest of them on top of the heap.
struct Biggest {
    top: usize,
    heap: BinaryHeap<Reverse<(u64, EntryId)>>,
}

impl Biggest {
    fn takes(&self, bytes: u64) -> bool {
        let least = if self.heap.len() < self.top { Some(0) } else { self.heap.peek().map(|m| m.0.0) };
        least.is_some_and(|l| bytes > l)
    }

    fn push(&mut self, bytes: u64, id: EntryId) {
        self.heap.push(Reverse((bytes, id)));
        if self.heap.len() > self.top {
            self.heap.pop();
        }
    }
}

/// Puts the `top` biggest first; equal ones by path, so that they do not change places.
pub fn sort_big(big: &mut Vec<Big>, top: usize) {
    big.sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    big.truncate(top);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arena::Meta;

    /// All pieces, with `between` after each but the last, and how many there were.
    fn pieces(idx: &mut Index, enough: usize, how: Counting<'_>, mut between: impl FnMut(&mut Index, &Asking, usize)) -> (Usage, usize) {
        let (mut a, mut n) = (idx.asking(0).unwrap(), 0);
        while !idx.usage_of(&mut a, enough, how, &CancelToken::new()).unwrap() {
            n += 1;
            between(idx, &a, n);
            if !a.still(idx, 0) {
                a = idx.asking(0).unwrap();
            }
        }
        (a.out, n + 1)
    }

    #[test]
    fn piece_by_piece_is_the_same_and_leaves_out_what_went_away() {
        let mut idx = crate::r#gen::generate(20_000, 11);
        let how = Counting { top: 50, links: true, ..Default::default() };
        let cancel = CancelToken::new();
        let whole = idx.usage(0, how, &cancel).unwrap();
        let dirs = idx.iter_ids().filter(|&i| idx.is_dir(i));
        let widest = dirs.map(|d| idx.usage_children(d).unwrap().len()).max().unwrap();
        for enough in [1, 100, 3000] {
            let (out, n) = pieces(&mut idx, enough, how, |_, _, _| {});
            assert_eq!(out, whole);
            // A big child does not hold the index for longer than a small one.
            assert!(n >= idx.len() / (enough + widest), "{n} pieces of {enough}, widest folder {widest}");
        }
        // The child being counted goes.
        let mut gone = false;
        let (out, _) = pieces(&mut idx, 100, how, |idx, a, _| {
            if !gone && a.begun.as_ref().is_some_and(|b| b.0.files > 50) {
                idx.remove(a.children[a.done]);
                gone = true;
            }
        });
        assert!(gone && out.rows.len() == whole.rows.len() - 1);
        assert_eq!(out, idx.usage(0, how, &cancel).unwrap());
        // A compaction gives everything another number.
        for at in [1, 2, 7] {
            let (out, _) = pieces(&mut idx, 100, how, |idx, _, n| {
                if n == at {
                    let last = idx.usage_children(0).unwrap().pop().unwrap();
                    idx.remove(last);
                    idx.compact();
                }
            });
            assert_eq!(out, idx.usage(0, how, &cancel).unwrap(), "compacted after piece {at}");
        }
    }

    /// A folder waiting for its turn is gone or somewhere else when it comes.
    #[test]
    fn folders_that_leave_while_their_child_is_counted_are_left_out() {
        let dir = Meta { attrs: DIRECTORY, size: 0, mtime: 1, file_id: 0 };
        let file = |size| Meta { attrs: 0, size, mtime: 1, file_id: 0 };
        let mut idx = Index::new();
        let c = idx.add_root("C:\\");
        let a = idx.insert(c, "a", dir);
        let b = idx.insert(c, "b", dir);
        idx.insert(b, "x", file(1));
        let subs: Vec<_> = (0..10).map(|i| idx.insert(a, &format!("d{i}"), dir)).collect();
        subs.iter().for_each(|&s| _ = idx.insert(s, "f", file(100)));
        let how = Counting { top: 5, ..Default::default() };
        let (out, _) = pieces(&mut idx, 1, how, |idx, _, n| {
            // `b` is done, `a` was looked into and its ten folders wait.
            if n == 4 {
                idx.remove(subs[9]);
                idx.move_to(subs[8], b, "d8");
            }
        });
        assert_eq!((out.total().bytes, out.rows.len()), (801, 2));
    }
}
