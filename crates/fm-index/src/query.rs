//! Query parsing, parallel `memchr::memmem` search, incremental refinement, and cancellation.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use fm_fs::attrs::DIRECTORY;
use fm_fs::fold;
use memchr::memmem::Finder;
use rayon::prelude::*;

use crate::arena::{
    EXT_OVERFLOW, EntryId, FLAG_ALIVE, FLAG_EFFECTIVE_HIDDEN, Index, NONE, eq_case_insensitive,
    extract_ext, is_own_hidden,
};
use crate::filter::{self, Calendar, Key};
use crate::rank::{
    RankEntry, make_filter_only_rank, rank_top_limit, rank_top_limit_entries, score_entry,
};

const SCAN_CHUNK_SIZE: usize = 4096;

/// Restricts results to directories (`folder:`) or regular files (`file:`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// Only directories (`FILE_ATTRIBUTE_DIRECTORY`).
    Dir,
    /// Only non-directory files.
    File,
}

/// Parsed search query produced by [`parse_query`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    pub(crate) name_terms: Vec<String>,
    pub(crate) path_terms: Vec<String>,
    pub(crate) ext_groups: Vec<Vec<String>>,
    pub(crate) kind: Option<EntryKind>,
    /// Whole-name wildcard patterns; the longest literal piece of each is a name term too.
    pub(crate) patterns: Vec<String>,
    /// File times `[from, to)`.
    pub(crate) time: Option<(i64, i64)>,
    /// Bytes `[from, to)`, files only.
    pub(crate) size: Option<(u64, u64)>,
    /// `obsah:` words as typed. The index knows no contents: the caller reads the files.
    pub(crate) content: Vec<String>,
    pub(crate) impossible: bool,
    /// None of these may fit (`-word`, `NOT word`).
    pub(crate) not: Vec<Query>,
    /// Of each group one has to fit (`a OR b`).
    pub(crate) any: Vec<Vec<Query>>,
    /// What looks like a filter and is none.
    pub(crate) problem: Option<String>,
}

impl Query {
    /// Returns `true` if the query contains no search terms or filters.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.impossible
            && self.name_terms.is_empty()
            && self.path_terms.is_empty()
            && self.ext_groups.is_empty()
            && self.kind.is_none()
            && self.patterns.is_empty()
            && self.time.is_none()
            && self.size.is_none()
            && self.not.is_empty()
            && self.any.is_empty()
    }

    /// What the files must contain (`obsah:`), as typed.
    #[must_use]
    pub fn content(&self) -> &[String] {
        &self.content
    }

    /// A part of the text that looks like a filter fm does not know (`artist:x`), or has a value it
    /// does not (`datum:brzy`): the reason to give when nothing is found.
    #[must_use]
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// `true` if an item found outside the index fits: a folder walk asks this for everything
    /// it lists. `path` is asked for only when the query has `path:`.
    #[must_use]
    pub fn matches(&self, name: &str, path: impl Fn() -> String, attrs: u32, size: u64, mtime: i64) -> bool {
        self.fits(&fold(name), &mut || fold(&path()), attrs, size, mtime)
    }

    /// `path` gives the folded path.
    fn fits(&self, folded: &str, path: &mut dyn FnMut() -> String, attrs: u32, size: u64, mtime: i64) -> bool {
        if self.impossible || !self.passes(attrs, size, mtime) {
            return false;
        }
        let ext = extract_ext(folded).filter(|_| attrs & DIRECTORY == 0);
        if !self.ext_groups.iter().all(|g| ext.is_some_and(|e| g.iter().any(|x| x == e)))
            || !self.name_terms.iter().all(|t| folded.contains(t.as_str()))
            || !self.fits_patterns(folded)
            || !self.fits_words(folded, path, attrs, size, mtime)
        {
            return false;
        }
        if self.path_terms.is_empty() {
            return true;
        }
        let path = path();
        self.path_terms.iter().all(|t| path.contains(t.as_str()))
    }

    /// The conditions with NOT and OR.
    fn fits_words(&self, folded: &str, path: &mut dyn FnMut() -> String, attrs: u32, size: u64, mtime: i64) -> bool {
        !self.not.iter().any(|q| q.fits(folded, path, attrs, size, mtime)) && self.any.iter().all(|g| g.iter().any(|q| q.fits(folded, path, attrs, size, mtime)))
    }

    #[inline]
    fn passes(&self, attrs: u32, size: u64, mtime: i64) -> bool {
        let is_dir = (attrs & DIRECTORY) != 0;
        self.kind.is_none_or(|k| (k == EntryKind::Dir) == is_dir)
            && self.time.is_none_or(|(a, b)| (a..b).contains(&mtime))
            && self.size.is_none_or(|(a, b)| !is_dir && (a..b).contains(&size))
    }

    #[inline]
    fn fits_patterns(&self, folded: &str) -> bool {
        self.patterns.iter().all(|p| filter::wildcard(p, folded))
    }

    /// Returns `true` if every entry matching `self` is guaranteed to also match `prev`.
    pub(crate) fn is_refinement_of(&self, prev: &Query) -> bool {
        if self.is_empty() || prev.is_empty() || self.impossible || prev.impossible {
            return false;
        }
        if let Some(prev_kind) = prev.kind
            && self.kind != Some(prev_kind)
        {
            return false;
        }
        let within = |a: Option<(i64, i64)>, b: Option<(i64, i64)>| b.is_none_or(|b| a.is_some_and(|a| a.0 >= b.0 && a.1 <= b.1));
        let sizes = prev.size.is_none_or(|b| self.size.is_some_and(|a| a.0 >= b.0 && a.1 <= b.1));
        if !within(self.time, prev.time) || !sizes || !prev.patterns.iter().all(|p| self.patterns.contains(p)) {
            return false;
        }
        if !prev.not.iter().all(|q| self.not.contains(q)) || !prev.any.iter().all(|g| self.any.contains(g)) {
            return false;
        }
        for p_term in &prev.name_terms {
            if !self.name_terms.iter().any(|s_term| s_term.contains(p_term)) {
                return false;
            }
        }
        for p_path in &prev.path_terms {
            if !self.path_terms.iter().any(|s_path| s_path.contains(p_path)) {
                return false;
            }
        }
        for p_exts in &prev.ext_groups {
            let narrowed = self
                .ext_groups
                .iter()
                .any(|s_exts| s_exts.iter().all(|ext| p_exts.iter().any(|pe| pe == ext)));
            if !narrowed {
                return false;
            }
        }
        true
    }
}

/// Options controlling query execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchOptions {
    /// Whether hidden/system entries and entries under hidden ancestors are included.
    pub include_hidden: bool,
    /// Maximum number of ranked `EntryId`s retained in [`Results::ids`].
    pub limit: usize,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            include_hidden: false,
            limit: 1000,
        }
    }
}

/// Ranked results returned by [`Index::search`] and [`Index::refine`].
#[derive(Debug, Clone)]
pub struct Results {
    /// Top-ranked entry IDs up to `SearchOptions::limit`.
    pub ids: Vec<EntryId>,
    /// Exact total number of matching entries before `limit` truncation.
    pub total_matches: usize,
    pub(crate) instance_id: u64,
    pub(crate) generation: u64,
    pub(crate) query: Query,
    pub(crate) include_hidden: bool,
    pub(crate) all_matches: Vec<EntryId>,
}

impl Results {
    fn empty(instance_id: u64, generation: u64, query: Query, include_hidden: bool) -> Self {
        Self {
            ids: Vec::new(),
            total_matches: 0,
            instance_id,
            generation,
            query,
            include_hidden,
            all_matches: Vec::new(),
        }
    }
}

/// Cheaply cloneable cancellation token backed by an atomic generation counter.
///
/// Calling [`CancelToken::next`] issues a new token for a newer query and automatically
/// cancels all previously issued tokens sharing the same counter. Calling [`CancelToken::cancel`]
/// cancels this token (and earlier generations) directly.
#[derive(Debug, Clone)]
pub struct CancelToken {
    current: Arc<AtomicU64>,
    my_gen: u64,
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    /// Creates a new uncancelled token with its own generation counter.
    #[must_use]
    pub fn new() -> Self {
        Self {
            current: Arc::new(AtomicU64::new(0)),
            my_gen: 0,
        }
    }

    /// Advances the shared generation counter and returns a fresh token for a newer query,
    /// cancelling all tokens from earlier generations.
    #[must_use]
    pub fn next(&self) -> Self {
        let next_gen = self.current.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        Self {
            current: Arc::clone(&self.current),
            my_gen: next_gen,
        }
    }

    /// Cancels this token (and any clones with the same or earlier generation).
    pub fn cancel(&self) {
        let target = self.my_gen.wrapping_add(1);
        let _ = self
            .current
            .try_update(Ordering::Release, Ordering::Relaxed, |cur| {
                if cur <= self.my_gen {
                    Some(target)
                } else {
                    None
                }
            });
    }

    /// Returns `true` if this token has been cancelled or superseded by a newer generation.
    #[inline]
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.current.load(Ordering::Relaxed) != self.my_gen
    }
}

/// Parses a search string into a [`Query`]. Never fails; unknown prefixes are plain terms and the
/// query's [`Query::problem`].
/// Dates are read by the user's clock and time zone.
#[must_use]
pub fn parse_query(s: &str) -> Query {
    #[cfg(windows)]
    let cal = Calendar::local();
    #[cfg(not(windows))]
    let cal = Calendar::utc(1970, 1, 1);
    parse_query_at(s, &cal)
}

/// [`parse_query`] with a given calendar.
#[must_use]
pub fn parse_query_at(s: &str, cal: &Calendar) -> Query {
    let mut q = Query::default();
    // Words joined by OR are one condition, the others all have to fit: "a b OR c" is a, and b or c.
    let mut groups: Vec<Vec<Query>> = Vec::new();
    let (mut not, mut or) = (false, false);
    let tokens = tokenize(s);
    let several = tokens.len() > 1;
    for (raw, quoted) in tokens {
        match raw.as_str() {
            // In capitals, as Explorer has them; after them the next word is still being typed.
            "AND" | "OR" | "NOT" if !quoted && several => {
                (not, or) = (raw == "NOT", raw == "OR" || or && raw == "NOT");
                continue;
            }
            _ => {}
        }
        let bare = raw.strip_prefix('-').filter(|r| !quoted && !r.is_empty());
        let mut one = Query::default();
        one.take(bare.unwrap_or(&raw), quoted, cal);
        let negated = std::mem::take(&mut not) != bare.is_some();
        let join = std::mem::take(&mut or);
        // Still being typed ("-druh:"): nothing to leave out yet.
        if negated && !(one.is_empty() && one.content.is_empty()) {
            one = Query { not: vec![one], ..Query::default() };
        }
        match groups.last_mut() {
            Some(g) if join => g.push(one),
            _ => groups.push(vec![one]),
        }
    }
    for mut g in groups {
        g.retain(|x| !x.is_empty() || !x.content.is_empty());
        if g.len() == 1 {
            q.add(g.remove(0));
        } else if !g.is_empty() {
            q.any.push(g);
        }
    }
    // Under NOT and OR it would silently count for nothing. Contents are looked for apart.
    if let Some(p) = q.not.iter().chain(q.any.iter().flatten()).find_map(Query::unclear) {
        (q.impossible, q.problem) = (true, Some(p));
    }
    q
}

impl Query {
    fn unclear(&self) -> Option<String> {
        let own = self.problem.clone().or_else(|| self.content.first().map(|c| format!("obsah:{c}")));
        own.or_else(|| self.not.iter().find_map(Query::unclear))
    }

    /// Both have to fit.
    fn add(&mut self, o: Query) {
        self.name_terms.extend(o.name_terms);
        self.path_terms.extend(o.path_terms);
        self.ext_groups.extend(o.ext_groups);
        self.patterns.extend(o.patterns);
        self.content.extend(o.content);
        self.not.extend(o.not);
        self.any.extend(o.any);
        self.problem = self.problem.take().or(o.problem);
        self.impossible |= o.impossible || self.kind.is_some_and(|k| o.kind.is_some_and(|x| x != k));
        self.kind = self.kind.or(o.kind);
        self.time = self.time.map_or(o.time, |(a, b)| Some(o.time.map_or((a, b), |(c, d)| (a.max(c), b.min(d)))));
        self.size = self.size.map_or(o.size, |(a, b)| Some(o.size.map_or((a, b), |(c, d)| (a.max(c), b.min(d)))));
    }

    /// One word of the text.
    fn take(&mut self, raw: &str, quoted: bool, cal: &Calendar) {
        let term = |v: &mut Vec<String>, s: &str| v.extend(Some(fold(s)).filter(|f| !f.is_empty()));
        if quoted {
            return term(&mut self.name_terms, raw);
        }
        let mut raw = raw;
        if let Some((prefix, rest)) = raw.split_once(':') {
            // A filter still being typed ("druh:") filters nothing yet; one with a value that
            // means nothing finds nothing, as a plain word that is in no name.
            let value = fold(rest.trim());
            let key = filter::key(prefix);
            match key {
                Some(Key::Name | Key::Kind | Key::Date | Key::Size | Key::Content) if value.is_empty() => return,
                Some(Key::Name) => raw = rest,
                Some(Key::Kind) => {
                    let (mut exts, mut dir, mut known) = (Vec::new(), false, true);
                    for v in value.split(';').map(str::trim).filter(|v| !v.is_empty()) {
                        if v.len() >= 3 && ("slozka".starts_with(v) || "folder".starts_with(v)) || v == "slozky" {
                            dir = true;
                        } else if let Some(k) = filter::kind_exts(v) {
                            exts.extend(k.iter().map(|e| (*e).to_owned()));
                        } else if let Some(x) = v.strip_prefix('.').or(Some(v).filter(|v| v.len() <= 5 && v.bytes().all(|b| b.is_ascii_alphanumeric()))) {
                            // "typ:jpg", "type:.jpg"
                            exts.push(x.to_owned());
                        } else {
                            known = false;
                        }
                    }
                    if known {
                        if dir && !exts.is_empty() {
                            self.impossible = true;
                        } else if dir {
                            self.kind = Some(EntryKind::Dir);
                        } else {
                            self.ext_groups.push(exts);
                        }
                        return;
                    }
                }
                Some(Key::Date) => {
                    self.time = filter::date_range(&value, cal);
                    if self.time.is_some() {
                        return;
                    }
                }
                Some(Key::Size) => {
                    self.size = filter::size_range(&value);
                    if self.size.is_some() {
                        return;
                    }
                }
                Some(Key::Content) => return self.content.push(rest.trim().to_owned()),
                Some(Key::Ext) => {
                    let exts: Vec<String> = rest.split(';').map(|p| fold(p.trim_start_matches('.'))).filter(|e| !e.is_empty()).collect();
                    if exts.is_empty() {
                        return term(&mut self.name_terms, raw);
                    }
                    return self.ext_groups.push(exts);
                }
                Some(Key::Path) if rest.is_empty() => return term(&mut self.name_terms, raw),
                Some(Key::Path) => return term(&mut self.path_terms, &rest.replace('/', "\\")),
                Some(k @ (Key::Folder | Key::File)) => {
                    self.kind = Some(if k == Key::Folder { EntryKind::Dir } else { EntryKind::File });
                    return term(&mut self.name_terms, rest);
                }
                None => {}
            }
            // No filter, or not with this value. Names have no colon, but "C:\" and "12:30" are
            // not meant as filters.
            if key != Some(Key::Name) && prefix.chars().count() > 1 && prefix.chars().all(|c| c.is_alphabetic() || " ._".contains(c)) {
                self.problem = Some(raw.to_owned());
            }
        }

        let folded = fold(raw);
        if folded.contains(['*', '?']) {
            match folded.strip_prefix("*.") {
                // Every file with that extension; "*.*" is everything, as ever.
                Some(ext) if !ext.is_empty() && !ext.contains(['*', '?', '.']) => self.ext_groups.push(vec![ext.to_owned()]),
                Some("*") => self.patterns.push("*".to_owned()),
                _ => {
                    // The longest literal piece finds the candidates fast; the pattern decides.
                    let piece = folded.split(['*', '?']).max_by_key(|p| p.len()).unwrap_or_default();
                    if !piece.is_empty() {
                        self.name_terms.push(piece.to_owned());
                    }
                    self.patterns.push(folded);
                }
            }
        } else if !folded.is_empty() {
            self.name_terms.push(folded);
        }
    }
}

fn tokenize(s: &str) -> Vec<(String, bool)> {
    let mut tokens: Vec<(String, bool)> = Vec::new();
    let mut chars = s.chars().peekable();

    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        if ch == '"' {
            chars.next();
            let mut buf = String::new();
            for c in chars.by_ref() {
                if c == '"' {
                    break;
                }
                buf.push(c);
            }
            tokens.push((buf, true));
            continue;
        }

        let mut buf = String::new();
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() {
                break;
            }
            if c == '"' && (buf.ends_with(':') || buf == "-") {
                chars.next();
                for qc in chars.by_ref() {
                    if qc == '"' {
                        break;
                    }
                    buf.push(qc);
                }
                break;
            }
            buf.push(c);
            chars.next();
        }
        match tokens.last_mut() {
            // "datum změny:dnes" is one filter.
            Some((last, false)) if filter::one_key(last, &buf) => *last = format!("{last} {buf}"),
            _ => tokens.push((buf, false)),
        }
    }

    tokens
}
struct PreparedExtGroup<'a> {
    ids: Vec<u16>,
    names: &'a [String],
    check_overflow: bool,
}

enum PreparedPathCheck<'a> {
    NoSlash(Box<Finder<'a>>),
    WithSlash(&'a str),
}

struct WorkerAcc {
    entries: Vec<RankEntry>,
    path_buf: String,
}

impl WorkerAcc {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            path_buf: String::with_capacity(256),
        }
    }
}

/// What an [`Order`] compares.
#[derive(Debug, Clone, Copy)]
pub struct SortEntry<'a> {
    /// Name as displayed.
    pub name: &'a str,
    /// A folder.
    pub is_dir: bool,
    /// Bytes (0 for folders).
    pub size: u64,
    /// Last change, as a file time.
    pub mtime: i64,
    /// Place of its kind among the others ([`Order::kind`]).
    pub kind: u32,
}

/// What a kind compares as, from the name of an item of it and whether that is a folder.
pub type KindKey<'a> = dyn Fn(&str, bool) -> Vec<u8> + Sync + 'a;

/// The caller's order of the results: the hits kept are the first `limit` in it.
pub struct Order<'a> {
    /// Compares two of them.
    pub cmp: &'a (dyn Fn(&SortEntry<'_>, &SortEntry<'_>) -> std::cmp::Ordering + Sync),
    /// For an order by kind: asked once for each extension.
    pub kind: Option<&'a KindKey<'a>>,
}

/// Places of `keys` in their order; equal ones share one.
pub(crate) fn ranks(keys: &[Vec<u8>]) -> Vec<u32> {
    let mut v: Vec<&Vec<u8>> = keys.iter().collect();
    v.sort_unstable();
    v.dedup();
    keys.iter().map(|k| v.partition_point(|x| *x < k) as u32).collect()
}

/// Folders in [`Index::kinds`], after the extensions' numbers.
const FOLDER: usize = u16::MAX as usize + 1;

#[derive(Debug, Default)]
pub(crate) struct Scoped {
    pub(crate) hits: Vec<ScopedHit>,
    /// All matches, before the limit.
    pub(crate) total: usize,
    /// The index knows the scope folder.
    pub(crate) covered: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ScopedHit {
    pub(crate) id: EntryId,
    pub(crate) tier: u8,
    pub(crate) name_chars: u16,
}

impl Index {
    /// Searches the index using `q` and `opts`, returning `None` if cancelled via `cancel`.
    #[must_use]
    pub fn search(&self, q: &Query, opts: &SearchOptions, cancel: &CancelToken) -> Option<Results> {
        if cancel.is_cancelled() {
            return None;
        }
        if q.is_empty() || q.impossible {
            return Some(Results::empty(
                self.instance_id,
                self.index_gen,
                q.clone(),
                opts.include_hidden,
            ));
        }

        let mut ranked = self.collect_full_scan_matches(q, opts, None, cancel)?;
        if cancel.is_cancelled() {
            return None;
        }

        let total_matches = ranked.len();
        let all_matches: Vec<EntryId> = ranked.iter().map(|e| e.id).collect();
        let ids = rank_top_limit(self, &mut ranked, opts.limit);
        if cancel.is_cancelled() {
            return None;
        }

        Some(Results {
            ids,
            total_matches,
            instance_id: self.instance_id,
            generation: self.index_gen,
            query: q.clone(),
            include_hidden: opts.include_hidden,
            all_matches,
        })
    }

    pub(crate) fn search_scoped(
        &self,
        q: &Query,
        scope: Option<&str>,
        opts: &SearchOptions,
        order: Option<&Order<'_>>,
        cancel: &CancelToken,
    ) -> Option<Scoped> {
        if cancel.is_cancelled() {
            return None;
        }

        if q.is_empty() || q.impossible || opts.limit == 0 {
            let covered = scope.is_none_or(|s| self.covers(&normalize_scope_path(s)));
            return Some(Scoped { covered, ..Scoped::default() });
        }

        let mut ranked = if let Some(raw_scope) = scope {
            let norm_scope = normalize_scope_path(raw_scope);
            let mut all_roots_under = !self.roots.is_empty();
            let mut seeds: Vec<(EntryId, bool)> = Vec::new();
            for &rid in &self.roots {
                if !self.is_alive(rid) {
                    continue;
                }
                if path_strictly_under(self.display_str_unchecked(rid), &norm_scope) {
                    seeds.push((rid, true));
                } else {
                    all_roots_under = false;
                }
            }
            if all_roots_under && !seeds.is_empty() {
                self.collect_full_scan_matches(q, opts, None, cancel)?
            } else if let Some(scope_id) = self.lookup(&norm_scope) {
                if self.roots.len() == 1 && scope_id == self.roots[0] && seeds.is_empty() {
                    self.collect_full_scan_matches(q, opts, Some(scope_id), cancel)?
                } else {
                    seeds.push((scope_id, false));
                    let sub_ids =
                        self.collect_subtree_candidates(&seeds, opts.include_hidden, cancel)?;
                    self.evaluate_candidate_slice(&sub_ids, false, q, opts, cancel)?
                }
            } else if !seeds.is_empty() {
                let sub_ids =
                    self.collect_subtree_candidates(&seeds, opts.include_hidden, cancel)?;
                self.evaluate_candidate_slice(&sub_ids, false, q, opts, cancel)?
            } else {
                return Some(Scoped::default());
            }
        } else {
            self.collect_full_scan_matches(q, opts, None, cancel)?
        };

        if cancel.is_cancelled() {
            return None;
        }
        let total = ranked.len();
        if let Some(order) = order
            && total > opts.limit
        {
            ranked = self.first_in_order(&ranked, order, opts.limit, cancel)?;
        }
        let top = rank_top_limit_entries(self, &mut ranked, opts.limit);
        if cancel.is_cancelled() {
            return None;
        }
        let hits = top
            .iter()
            .map(|r| ScopedHit {
                id: r.id,
                tier: r.tier,
                name_chars: r.name_chars,
            })
            .collect();
        // A folder whose contents stay out of the index (node_modules) is known by name only.
        let covered = scope.is_none_or(|s| self.covers(&normalize_scope_path(s)));
        Some(Scoped { hits, total, covered })
    }

    /// `true` if what lies under `scope` is in the index: it holds a root, or is a folder of it
    /// that walks enter.
    fn covers(&self, scope: &str) -> bool {
        if self.roots.iter().any(|&r| path_strictly_under(self.display_str_unchecked(r), scope)) {
            return true;
        }
        let Some(id) = self.lookup(scope).filter(|&id| self.is_dir(id)) else {
            return false;
        };
        #[cfg(windows)]
        {
            let mut up = id;
            while self.parent[up as usize] != NONE {
                up = self.parent[up as usize];
            }
            let rel = scope.get(self.display_str_unchecked(up).len()..).unwrap_or_default();
            // A reparse point is listed but not entered.
            self.attrs[id as usize] & 0x400 == 0 && !crate::win::walker::under_skipped_dir(rel.trim_start_matches('\\'))
        }
        #[cfg(not(windows))]
        {
            let _ = id;
            true
        }
    }

    /// The first `limit` of `found` in `order`, themselves in no order. Comparing names the
    /// Explorer way is slow, so every core goes through its own part once, and past the first few
    /// each item is compared only with the worst one kept.
    fn first_in_order(&self, found: &[RankEntry], order: &Order<'_>, limit: usize, cancel: &CancelToken) -> Option<Vec<RankEntry>> {
        let kinds = order.kind.map(|key| self.kinds(found, key));
        let entry = |r: &RankEntry| {
            let i = r.id as usize;
            let is_dir = (self.attrs[i] & DIRECTORY) != 0;
            SortEntry { name: self.display_str_unchecked(r.id), is_dir, size: self.size[i], mtime: self.mtime[i], kind: kinds.as_ref().map_or(0, |k| if is_dir { k[FOLDER] } else { k[self.ext_id[i] as usize] }) }
        };
        let cmp = |a: &RankEntry, b: &RankEntry| (order.cmp)(&entry(a), &entry(b)).then_with(|| a.id.cmp(&b.id));
        let cut = |v: &mut Vec<RankEntry>| {
            if v.len() > limit {
                v.select_nth_unstable_by(limit - 1, cmp);
                v.truncate(limit);
            }
        };
        let part = found.len().div_ceil(rayon::current_num_threads()).max(limit * 2);
        let mut best: Vec<RankEntry> = found
            .par_chunks(part)
            .flat_map_iter(|c| {
                let mut kept: Vec<RankEntry> = Vec::with_capacity(limit * 2);
                let mut worst: Option<RankEntry> = None;
                for (k, r) in c.iter().enumerate() {
                    if k & 0xFFF == 0 && cancel.is_cancelled() {
                        break;
                    }
                    if worst.is_some_and(|w| cmp(r, &w).is_gt()) {
                        continue;
                    }
                    kept.push(*r);
                    if kept.len() == limit * 2 {
                        cut(&mut kept);
                        worst = kept.last().copied();
                    }
                }
                cut(&mut kept);
                kept
            })
            .collect();
        if cancel.is_cancelled() {
            return None;
        }
        cut(&mut best);
        Some(best)
    }

    /// [`SortEntry::kind`] by extension number, and of folders: a million files have a few hundred
    /// extensions. (Past 65 thousand of them the rest count as one kind.)
    fn kinds(&self, found: &[RankEntry], key: &KindKey<'_>) -> Vec<u32> {
        let mut at = vec![u32::MAX; FOLDER + 1];
        let mut keys = Vec::new();
        for r in found {
            let is_dir = (self.attrs[r.id as usize] & DIRECTORY) != 0;
            let slot = &mut at[if is_dir { FOLDER } else { self.ext_id[r.id as usize] as usize }];
            if *slot == u32::MAX {
                *slot = keys.len() as u32;
                keys.push(key(self.display_str_unchecked(r.id), is_dir));
            }
        }
        let ranks = ranks(&keys);
        at.iter_mut().filter(|k| **k != u32::MAX).for_each(|k| *k = ranks[*k as usize]);
        at
    }

    fn collect_full_scan_matches(
        &self,
        q: &Query,
        opts: &SearchOptions,
        exclude_id: Option<EntryId>,
        cancel: &CancelToken,
    ) -> Option<Vec<RankEntry>> {
        let ext_groups = match self.prepare_ext_groups(q) {
            Some(groups) => groups,
            None => return Some(Vec::new()),
        };

        let mut ordered_terms: Vec<&str> = q.name_terms.iter().map(String::as_str).collect();
        ordered_terms.sort_by_key(|a| std::cmp::Reverse(a.len()));
        let finders: Vec<Finder<'_>> = ordered_terms
            .iter()
            .map(|t| Finder::new(t.as_bytes()))
            .collect();
        let term_lens: Vec<usize> = ordered_terms.iter().map(|t| t.len()).collect();

        let path_precomp = if q.name_terms.is_empty() && !q.path_terms.is_empty() {
            Some(self.precompute_path_masks(&q.path_terms, cancel)?)
        } else {
            None
        };
        let lazy_path_checks: Vec<PreparedPathCheck<'_>> =
            if !q.name_terms.is_empty() && !q.path_terms.is_empty() {
                q.path_terms
                    .iter()
                    .map(|p| {
                        if p.contains('\\') {
                            PreparedPathCheck::WithSlash(p.as_str())
                        } else {
                            PreparedPathCheck::NoSlash(Box::new(Finder::new(p.as_bytes())))
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            };

        let total_slots = self.parent.len();
        let num_chunks = total_slots.div_ceil(SCAN_CHUNK_SIZE);

        let collected = (0..num_chunks)
            .into_par_iter()
            .try_fold(WorkerAcc::new, |mut acc, chunk_idx| {
                if cancel.is_cancelled() {
                    return Err(());
                }
                let start = chunk_idx * SCAN_CHUNK_SIZE;
                let end = (start + SCAN_CHUNK_SIZE).min(total_slots);
                for raw_id in start..end {
                    let id = raw_id as EntryId;
                    if exclude_id == Some(id) {
                        continue;
                    }
                    let flags = self.flags[raw_id];
                    if (flags & FLAG_ALIVE) == 0 {
                        continue;
                    }
                    if !opts.include_hidden && (flags & FLAG_EFFECTIVE_HIDDEN) != 0 {
                        continue;
                    }
                    if !q.passes(self.attrs[raw_id], self.size[raw_id], self.mtime[raw_id]) {
                        continue;
                    }
                    if !self.matches_ext_groups(id, &ext_groups) || !self.matches_words(id, q) {
                        continue;
                    }
                    if !q.patterns.is_empty() && finders.is_empty() && !q.fits_patterns(self.folded_str(id)) {
                        continue;
                    }

                    if !finders.is_empty() {
                        let folded = self.folded_bytes(id);
                        let Some(first_pos) = finders[0].find(folded) else {
                            continue;
                        };
                        if !finders[1..].iter().all(|f| f.find(folded).is_some()) {
                            continue;
                        }
                        if !q.patterns.is_empty() && !q.fits_patterns(self.folded_str(id)) {
                            continue;
                        }
                        if !lazy_path_checks.is_empty()
                            && !self.matches_path_checks(id, &lazy_path_checks, &mut acc.path_buf)
                        {
                            continue;
                        }
                        acc.entries
                            .push(score_entry(self, id, &finders, &term_lens, first_pos));
                    } else {
                        if let Some(masks) = &path_precomp
                            && !self.matches_precomputed_path(id, masks)
                        {
                            continue;
                        }
                        acc.entries.push(make_filter_only_rank(self, id));
                    }
                }
                Ok(acc)
            })
            .try_reduce(WorkerAcc::new, |mut a, mut b| {
                if cancel.is_cancelled() {
                    return Err(());
                }
                if a.entries.len() < b.entries.len() {
                    std::mem::swap(&mut a.entries, &mut b.entries);
                }
                a.entries.extend_from_slice(&b.entries);
                Ok(a)
            });

        collected.ok().map(|acc| acc.entries)
    }

    fn collect_subtree_candidates(
        &self,
        seeds: &[(EntryId, bool)],
        include_hidden: bool,
        cancel: &CancelToken,
    ) -> Option<Vec<EntryId>> {
        let mut out = Vec::new();
        let mut stack: Vec<EntryId> = Vec::new();
        for &(seed, include_seed) in seeds {
            if !self.is_alive(seed) {
                continue;
            }
            if include_seed {
                // `seed` is strictly below the requested scope (e.g. a root under `C:\`),
                // so own-hidden filtering applies to `seed` itself too.
                if !include_hidden && is_own_hidden(self.attrs[seed as usize]) {
                    continue;
                }
                out.push(seed);
            }
            let mut child = self.first_child[seed as usize];
            while child != NONE {
                stack.push(child);
                child = self.next_sibling[child as usize];
            }
        }
        let mut steps = 0usize;
        while let Some(node) = stack.pop() {
            steps += 1;
            if (steps & 0xFFF) == 0 && cancel.is_cancelled() {
                return None;
            }
            let ni = node as usize;
            let f = self.flags[ni];
            if (f & FLAG_ALIVE) == 0 {
                continue;
            }
            // Start hidden inheritance strictly BELOW the scope by checking own HIDDEN attrs
            // rather than ancestor-inherited FLAG_EFFECTIVE_HIDDEN from above the scope.
            if !include_hidden && is_own_hidden(self.attrs[ni]) {
                continue;
            }
            out.push(node);
            let mut child = self.first_child[ni];
            while child != NONE {
                stack.push(child);
                child = self.next_sibling[child as usize];
            }
        }
        Some(out)
    }

    fn evaluate_candidate_slice(
        &self,
        candidates: &[EntryId],
        filter_hidden: bool,
        q: &Query,
        _opts: &SearchOptions,
        cancel: &CancelToken,
    ) -> Option<Vec<RankEntry>> {
        let ext_groups = match self.prepare_ext_groups(q) {
            Some(groups) => groups,
            None => return Some(Vec::new()),
        };

        let mut ordered_terms: Vec<&str> = q.name_terms.iter().map(String::as_str).collect();
        ordered_terms.sort_by_key(|a| std::cmp::Reverse(a.len()));
        let finders: Vec<Finder<'_>> = ordered_terms
            .iter()
            .map(|t| Finder::new(t.as_bytes()))
            .collect();
        let term_lens: Vec<usize> = ordered_terms.iter().map(|t| t.len()).collect();
        let lazy_path_checks: Vec<PreparedPathCheck<'_>> = q
            .path_terms
            .iter()
            .map(|p| {
                if p.contains('\\') {
                    PreparedPathCheck::WithSlash(p.as_str())
                } else {
                    PreparedPathCheck::NoSlash(Box::new(Finder::new(p.as_bytes())))
                }
            })
            .collect();

        if candidates.len() <= 2048 {
            let mut acc = WorkerAcc::new();
            for &id in candidates {
                if let Some(entry) = self.eval_refine_candidate(
                    id,
                    filter_hidden,
                    q,
                    &ext_groups,
                    &finders,
                    &term_lens,
                    &lazy_path_checks,
                    &mut acc.path_buf,
                ) {
                    acc.entries.push(entry);
                }
            }
            Some(acc.entries)
        } else {
            let collected = candidates
                .par_chunks(2048)
                .try_fold(WorkerAcc::new, |mut acc, chunk| {
                    if cancel.is_cancelled() {
                        return Err(());
                    }
                    for &id in chunk {
                        if let Some(entry) = self.eval_refine_candidate(
                            id,
                            filter_hidden,
                            q,
                            &ext_groups,
                            &finders,
                            &term_lens,
                            &lazy_path_checks,
                            &mut acc.path_buf,
                        ) {
                            acc.entries.push(entry);
                        }
                    }
                    Ok(acc)
                })
                .try_reduce(WorkerAcc::new, |mut a, mut b| {
                    if cancel.is_cancelled() {
                        return Err(());
                    }
                    if a.entries.len() < b.entries.len() {
                        std::mem::swap(&mut a.entries, &mut b.entries);
                    }
                    a.entries.extend_from_slice(&b.entries);
                    Ok(a)
                });
            collected.ok().map(|acc| acc.entries)
        }
    }

    /// Refines `prev` when `q` narrows `prev`'s query on an unchanged index generation.
    ///
    /// Falls back to a full [`Index::search`] whenever `prev` is stale or `q` is not a
    /// strict refinement of `prev`'s query. Returns `None` if cancelled via `cancel`.
    #[must_use]
    pub fn refine(
        &self,
        prev: &Results,
        q: &Query,
        opts: &SearchOptions,
        cancel: &CancelToken,
    ) -> Option<Results> {
        if cancel.is_cancelled() {
            return None;
        }
        if q.is_empty() || q.impossible {
            return Some(Results::empty(
                self.instance_id,
                self.index_gen,
                q.clone(),
                opts.include_hidden,
            ));
        }

        let can_narrow = prev.instance_id == self.instance_id
            && prev.generation == self.index_gen
            && (prev.include_hidden || !opts.include_hidden)
            && q.is_refinement_of(&prev.query);

        if !can_narrow {
            return self.search(q, opts, cancel);
        }

        let filter_hidden = prev.include_hidden && !opts.include_hidden;
        let mut ranked =
            self.evaluate_candidate_slice(&prev.all_matches, filter_hidden, q, opts, cancel)?;

        if cancel.is_cancelled() {
            return None;
        }

        let total_matches = ranked.len();
        let all_matches: Vec<EntryId> = ranked.iter().map(|e| e.id).collect();
        let ids = rank_top_limit(self, &mut ranked, opts.limit);
        if cancel.is_cancelled() {
            return None;
        }

        Some(Results {
            ids,
            total_matches,
            instance_id: self.instance_id,
            generation: self.index_gen,
            query: q.clone(),
            include_hidden: opts.include_hidden,
            all_matches,
        })
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn eval_refine_candidate(
        &self,
        id: EntryId,
        filter_hidden: bool,
        q: &Query,
        ext_groups: &[PreparedExtGroup<'_>],
        finders: &[Finder<'_>],
        term_lens: &[usize],
        path_checks: &[PreparedPathCheck<'_>],
        path_buf: &mut String,
    ) -> Option<RankEntry> {
        let raw_id = id as usize;
        if filter_hidden && (self.flags[raw_id] & FLAG_EFFECTIVE_HIDDEN) != 0 {
            return None;
        }
        if !q.passes(self.attrs[raw_id], self.size[raw_id], self.mtime[raw_id]) || !self.matches_ext_groups(id, ext_groups) || !self.matches_words(id, q) {
            return None;
        }
        if !q.patterns.is_empty() && !q.fits_patterns(self.folded_str(id)) {
            return None;
        }
        if !finders.is_empty() {
            let folded = self.folded_bytes(id);
            let first_pos = finders[0].find(folded)?;
            if !finders[1..].iter().all(|f| f.find(folded).is_some()) {
                return None;
            }
            if !path_checks.is_empty() && !self.matches_path_checks(id, path_checks, path_buf) {
                return None;
            }
            Some(score_entry(self, id, finders, term_lens, first_pos))
        } else {
            if !path_checks.is_empty() && !self.matches_path_checks(id, path_checks, path_buf) {
                return None;
            }
            Some(make_filter_only_rank(self, id))
        }
    }

    fn prepare_ext_groups<'a>(&self, q: &'a Query) -> Option<Vec<PreparedExtGroup<'a>>> {
        let mut prepared = Vec::with_capacity(q.ext_groups.len());
        for group in &q.ext_groups {
            let mut ids = Vec::with_capacity(group.len());
            for name in group {
                if let Some(eid) = self.find_ext_id(name) {
                    ids.push(eid);
                }
            }
            if ids.is_empty() && !self.ext_overflow {
                return None;
            }
            prepared.push(PreparedExtGroup {
                ids,
                names: group,
                check_overflow: self.ext_overflow,
            });
        }
        Some(prepared)
    }

    #[inline]
    fn matches_ext_groups(&self, id: EntryId, groups: &[PreparedExtGroup<'_>]) -> bool {
        if groups.is_empty() {
            return true;
        }
        let eid = self.ext_id[id as usize];
        for g in groups {
            if eid == EXT_OVERFLOW {
                if !g.check_overflow || (self.attrs[id as usize] & DIRECTORY) != 0 {
                    return false;
                }
                let Some(ext) = extract_ext(self.folded_str(id)) else {
                    return false;
                };
                if !g.names.iter().any(|n| n == ext) {
                    return false;
                }
            } else if !g.ids.contains(&eid) {
                return false;
            }
        }
        true
    }

    /// The query's conditions with NOT and OR.
    #[inline]
    fn matches_words(&self, id: EntryId, q: &Query) -> bool {
        let i = id as usize;
        let mut path = || {
            let mut s = String::new();
            self.assemble_path_into(id, true, &mut s);
            s
        };
        q.not.is_empty() && q.any.is_empty() || q.fits_words(self.folded_str(id), &mut path, self.attrs[i], self.size[i], self.mtime[i])
    }

    #[inline]
    fn matches_path_checks(
        &self,
        id: EntryId,
        checks: &[PreparedPathCheck<'_>],
        scratch: &mut String,
    ) -> bool {
        let mut assembled = false;
        for chk in checks {
            match chk {
                PreparedPathCheck::NoSlash(finder) => {
                    let mut cur = id;
                    let mut matched = false;
                    while cur != NONE {
                        if finder.find(self.folded_bytes(cur)).is_some() {
                            matched = true;
                            break;
                        }
                        cur = self.parent[cur as usize];
                    }
                    if !matched {
                        return false;
                    }
                }
                PreparedPathCheck::WithSlash(term) => {
                    if !assembled {
                        self.assemble_path_into(id, true, scratch);
                        assembled = true;
                    }
                    if !scratch.contains(term) {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn precompute_path_masks<'a>(
        &self,
        path_terms: &'a [String],
        cancel: &CancelToken,
    ) -> Option<Vec<PrecomputedPathTerm<'a>>> {
        let mut masks = Vec::with_capacity(path_terms.len());
        let n = self.parent.len();

        for term in path_terms {
            if cancel.is_cancelled() {
                return None;
            }
            if !term.contains('\\') {
                let finder = Finder::new(term.as_bytes());
                let mut dir_anc_match = vec![0u8; n];
                let mut stack = Vec::new();
                for i in 0..n {
                    if i & 0xFFF == 0 && cancel.is_cancelled() {
                        return None;
                    }
                    if dir_anc_match[i] != 0
                        || (self.flags[i] & FLAG_ALIVE) == 0
                        || ((self.attrs[i] & DIRECTORY) == 0 && self.first_child[i] == NONE)
                    {
                        continue;
                    }
                    let mut cur = i as EntryId;
                    while cur != NONE && dir_anc_match[cur as usize] == 0 {
                        stack.push(cur);
                        cur = self.parent[cur as usize];
                    }
                    let mut inherited = cur != NONE && dir_anc_match[cur as usize] == 2;
                    while let Some(node) = stack.pop() {
                        if !inherited && finder.find(self.folded_bytes(node)).is_some() {
                            inherited = true;
                        }
                        dir_anc_match[node as usize] = if inherited { 2 } else { 1 };
                    }
                }
                masks.push(PrecomputedPathTerm::Component {
                    finder: Box::new(finder),
                    dir_anc_match,
                });
            } else {
                let split_idx = term.rfind('\\').expect("contains backslash");
                let left_with_slash = &term[..=split_idx];
                let left = &term[..split_idx];
                let last_part = &term[split_idx + 1..];
                let mut dir_full_match = vec![false; n];
                let mut dir_ends_left = vec![false; n];

                let mut buf = String::new();
                let mut dfs_stack: Vec<(EntryId, usize, bool)> = Vec::new();
                for &rid in &self.roots {
                    if !self.is_alive(rid) {
                        continue;
                    }
                    buf.clear();
                    dfs_stack.push((rid, 0, false));
                    while let Some((node, prev_len, anc_matched)) = dfs_stack.pop() {
                        if cancel.is_cancelled() {
                            return None;
                        }
                        buf.truncate(prev_len);
                        if !buf.is_empty() && !buf.ends_with('\\') && !buf.ends_with('/') {
                            buf.push('\\');
                        }
                        buf.push_str(self.folded_str(node));

                        let ni = node as usize;
                        let matched = anc_matched || buf.contains(term);
                        dir_full_match[ni] = matched;
                        dir_ends_left[ni] = if buf.ends_with('\\') {
                            buf.ends_with(left_with_slash)
                        } else {
                            left.is_empty() || (!left.ends_with('\\') && buf.ends_with(left))
                        };

                        let saved_len = buf.len();
                        let mut child = self.first_child[ni];
                        while child != NONE {
                            let ci = child as usize;
                            if (self.attrs[ci] & DIRECTORY) != 0 || self.first_child[ci] != NONE {
                                dfs_stack.push((child, saved_len, matched));
                            }
                            child = self.next_sibling[ci];
                        }
                    }
                }

                masks.push(PrecomputedPathTerm::WithSlash {
                    full_term: term.as_str(),
                    last_part,
                    dir_full_match,
                    dir_ends_left,
                });
            }
        }
        Some(masks)
    }

    #[inline]
    fn matches_precomputed_path(&self, id: EntryId, masks: &[PrecomputedPathTerm<'_>]) -> bool {
        let p = self.parent[id as usize];
        for mask in masks {
            match mask {
                PrecomputedPathTerm::Component {
                    finder,
                    dir_anc_match,
                } => {
                    let anc = p != NONE && dir_anc_match[p as usize] == 2;
                    if !anc && finder.find(self.folded_bytes(id)).is_none() {
                        return false;
                    }
                }
                PrecomputedPathTerm::WithSlash {
                    full_term,
                    last_part,
                    dir_full_match,
                    dir_ends_left,
                } => {
                    if p == NONE {
                        if !self.folded_str(id).contains(full_term) {
                            return false;
                        }
                    } else {
                        let pi = p as usize;
                        let ok = dir_full_match[pi]
                            || (dir_ends_left[pi] && self.folded_str(id).starts_with(last_part));
                        if !ok {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }
}

enum PrecomputedPathTerm<'a> {
    Component {
        finder: Box<Finder<'a>>,
        dir_anc_match: Vec<u8>,
    },
    WithSlash {
        full_term: &'a str,
        last_part: &'a str,
        dir_full_match: Vec<bool>,
        dir_ends_left: Vec<bool>,
    },
}

fn normalize_scope_path(raw: &str) -> String {
    let mut s = raw.replace('/', "\\");
    if let Some(rest) = s.strip_prefix("\\\\?\\UNC\\") {
        s = format!("\\\\{rest}");
    } else if let Some(rest) = s.strip_prefix("\\\\?\\") {
        s = rest.to_owned();
    }
    while s.len() > 1 && s.ends_with('\\') {
        let bytes = s.as_bytes();
        if bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            break;
        }
        s.pop();
    }
    s
}

fn path_strictly_under(path: &str, scope_norm: &str) -> bool {
    if scope_norm.is_empty() {
        return false;
    }
    if path.starts_with("\\\\") != scope_norm.starts_with("\\\\") {
        return false;
    }
    if !path.starts_with("\\\\") && path.starts_with('\\') != scope_norm.starts_with('\\') {
        return false;
    }
    let p_segs: Vec<&str> = path.split('\\').filter(|s| !s.is_empty()).collect();
    let s_segs: Vec<&str> = scope_norm.split('\\').filter(|s| !s.is_empty()).collect();
    if s_segs.is_empty() && scope_norm == "\\" {
        return !p_segs.is_empty();
    }
    if p_segs.len() <= s_segs.len() {
        return false;
    }
    p_segs[..s_segs.len()]
        .iter()
        .zip(&s_segs)
        .all(|(p, s)| eq_case_insensitive(p, s))
}

#[cfg(test)]
mod tests {
    use fm_fs::attrs::{ARCHIVE, DIRECTORY, HIDDEN, SYSTEM};

    use super::*;
    use crate::Meta;

    #[test]
    fn hidden_scope_inherits_only_below_scope() {
        let mut idx = Index::new();
        let c = idx.add_root("C:\\");
        let hidden_dir = idx.insert(
            c,
            "HiddenRoot",
            Meta {
                attrs: DIRECTORY | HIDDEN,
                size: 0,
                mtime: 10,
                file_id: 2,
            },
        );
        let vis_file = idx.insert(
            hidden_dir,
            "visible_inside.txt",
            Meta {
                attrs: ARCHIVE,
                size: 100,
                mtime: 20,
                file_id: 3,
            },
        );
        let sub_vis = idx.insert(
            hidden_dir,
            "SubVisible",
            Meta {
                attrs: DIRECTORY | SYSTEM,
                size: 0,
                mtime: 10,
                file_id: 4,
            },
        );
        let deep_vis = idx.insert(
            sub_vis,
            "deep_visible.txt",
            Meta {
                attrs: ARCHIVE,
                size: 50,
                mtime: 20,
                file_id: 5,
            },
        );
        let nested_hidden_dir = idx.insert(
            hidden_dir,
            "SubHidden",
            Meta {
                attrs: DIRECTORY | HIDDEN,
                size: 0,
                mtime: 10,
                file_id: 6,
            },
        );
        idx.insert(
            nested_hidden_dir,
            "child_of_subhidden.txt",
            Meta {
                attrs: ARCHIVE,
                size: 10,
                mtime: 20,
                file_id: 7,
            },
        );
        idx.insert(
            hidden_dir,
            "own_hidden.txt",
            Meta {
                attrs: ARCHIVE | HIDDEN,
                size: 10,
                mtime: 20,
                file_id: 8,
            },
        );

        let tok = CancelToken::new();
        let opts = SearchOptions {
            include_hidden: false,
            limit: 100,
        };

        // Global search without include_hidden still excludes everything under HiddenRoot
        let global = idx.search(&parse_query("visible"), &opts, &tok).unwrap();
        assert_eq!(global.total_matches, 0);

        // Scoped to the hidden folder itself: visible children and visible subdirs ARE found,
        // while own-hidden items and children of nested hidden folders BELOW scope stay hidden.
        let scoped = idx
            .search_scoped(&parse_query("txt"), Some("C:\\HiddenRoot"), &opts, None, &tok)
            .unwrap();
        let scoped_ids: Vec<EntryId> = scoped.hits.iter().map(|h| h.id).collect();
        assert!(scoped_ids.contains(&vis_file));
        assert!(scoped_ids.contains(&deep_vis));
        assert_eq!(scoped_ids.len(), 2);

        // Scoped inside SubVisible (which is itself inside a hidden folder): deep_visible.txt found
        let inner = idx
            .search_scoped(
                &parse_query("deep_visible"),
                Some("C:\\HiddenRoot\\SubVisible"),
                &opts,
                None,
                &tok,
            )
            .unwrap();
        assert_eq!(inner.hits.len(), 1);
        assert_eq!(inner.hits[0].id, deep_vis);
    }
}

#[cfg(test)]
mod filter_tests {
    use super::*;
    use crate::arena::Meta;

    const MB: u64 = 1 << 20;

    fn cal() -> Calendar {
        Calendar::utc(2026, 12, 22)
    }

    /// Name, folder, size, day of December 2026.
    const ITEMS: &[(&str, bool, u64, i32)] = &[
        ("IMG_0001.jpg", false, 3 * MB, 22),
        ("IMG_0002.JPG", false, 5 * MB, 21),
        ("img_notes.txt", false, 100, 15),
        ("report1.docx", false, 40_000, 22),
        ("report12.docx", false, 0, 1),
        ("Faktury", true, 0, 22),
        ("Film.mkv", false, 900 * MB, 14),
        ("tar.gz notes", false, 10, 10),
        ("zaloha.tar.gz", false, 20 * MB, 2),
    ];

    fn index() -> Index {
        let mut ix = Index::new();
        let root = ix.add_root("C:\\");
        for (k, &(name, dir, size, day)) in ITEMS.iter().enumerate() {
            let mtime = (cal().midnight)(2026, 12, day) + 36_000_000_000;
            ix.insert(root, name, Meta { attrs: if dir { DIRECTORY } else { 0 }, size, mtime, file_id: k as u64 + 2 });
        }
        ix
    }

    /// The names found; the index and [`Query::matches`] (a folder walk) must agree.
    fn found(q: &str) -> Vec<&'static str> {
        let q = parse_query_at(q, &cal());
        let ix = index();
        let r = ix.search(&q, &SearchOptions::default(), &CancelToken::new()).unwrap();
        let names: Vec<&str> = r.ids.iter().map(|&i| ix.name(i)).collect();
        let by_index: Vec<&'static str> = ITEMS.iter().map(|i| i.0).filter(|n| names.contains(n)).collect();
        let mut by_walk = Vec::new();
        for &(name, dir, size, day) in ITEMS {
            let mtime = (cal().midnight)(2026, 12, day) + 36_000_000_000;
            if !q.is_empty() && q.matches(name, || format!("C:\\{name}"), if dir { DIRECTORY } else { 0 }, size, mtime) {
                by_walk.push(name);
            }
        }
        assert_eq!(by_index, by_walk, "{q:?}");
        by_index
    }

    #[test]
    fn wildcards_in_names() {
        assert_eq!(found("*.jpg"), ["IMG_0001.jpg", "IMG_0002.JPG"]);
        assert_eq!(found("IMG_*"), ["IMG_0001.jpg", "IMG_0002.JPG", "img_notes.txt"]);
        assert_eq!(found("report?.docx"), ["report1.docx"]);
        assert_eq!(found("*.tar.gz"), ["zaloha.tar.gz"]);
        assert_eq!(found("img_* *.txt"), ["img_notes.txt"]);
        assert_eq!(found("*.*").len(), ITEMS.len());
        assert_eq!(found("\"*.jpg\""), [""; 0]);
    }

    #[test]
    fn filters_by_kind_date_and_size() {
        assert_eq!(found("druh:obrázek"), ["IMG_0001.jpg", "IMG_0002.JPG"]);
        assert_eq!(found("kind:picture;video"), ["IMG_0001.jpg", "IMG_0002.JPG", "Film.mkv"]);
        assert_eq!(found("druh:složka"), ["Faktury"]);
        assert_eq!(found("datum:dnes"), ["IMG_0001.jpg", "report1.docx", "Faktury"]);
        assert_eq!(found("datum:\"minulý týden\""), ["img_notes.txt", "Film.mkv"]);
        assert_eq!(found("datum:1.12.2026..2.12.2026"), ["report12.docx", "zaloha.tar.gz"]);
        assert_eq!(found("velikost:>10MB"), ["Film.mkv", "zaloha.tar.gz"]);
        assert_eq!(found("size:0"), ["report12.docx"]);
        assert_eq!(found("img druh:obr velikost:<4MB"), ["IMG_0001.jpg"]);
        // Two of a kind narrow; a value that means nothing finds nothing.
        assert_eq!(found("datum:dnes datum:včera"), [""; 0]);
        assert_eq!(found("druh:nesmysl"), [""; 0]);
        // The names Explorer has for them.
        assert_eq!(found("name:report"), ["report1.docx", "report12.docx"]);
        assert_eq!(found("název:*.jpg"), found("*.jpg"));
        assert_eq!(found("type:jpg"), found("*.jpg"));
        assert_eq!(found("typ:.docx;mkv"), ["report1.docx", "report12.docx", "Film.mkv"]);
        assert_eq!(found("datum změny:dnes"), found("datum:dnes"));
        assert_eq!(found("img datum změny:\"minulý týden\""), ["img_notes.txt"]);
        assert_eq!(found("datum druh:video"), [""; 0], "a word and a filter");
        assert_eq!(found("size:tiny"), ["img_notes.txt", "tar.gz notes"]);
        assert_eq!(found("velikost:gigantický"), [""; 0]);
        // Still being typed.
        assert_eq!(found("img druh:").len(), 3);
        assert_eq!(found("img name:").len(), 3);
        assert_eq!(parse_query("obsah:\"dvě slova\" *.txt").content(), ["dvě slova"]);
    }

    #[test]
    fn not_and_or() {
        assert_eq!(found("img -notes"), ["IMG_0001.jpg", "IMG_0002.JPG"]);
        assert_eq!(found("img NOT notes"), found("img -notes"));
        assert_eq!(found("-e -i"), ["Faktury", "zaloha.tar.gz"]);
        assert_eq!(found("report -\"rt1.\""), ["report12.docx"]);
        assert_eq!(found("img -druh:obrázek"), ["img_notes.txt"]);
        assert_eq!(found("-datum:12.2026"), [""; 0]);
        assert_eq!(found("img -datum změny:dnes"), ["IMG_0002.JPG", "img_notes.txt"]);
        assert_eq!(found("report1 OR film"), ["report1.docx", "report12.docx", "Film.mkv"]);
        // OR joins its neighbours; a filter picked from the menu applies to both.
        assert_eq!(found("img OR film druh:video"), ["Film.mkv"]);
        assert_eq!(found("druh:video img OR film"), ["Film.mkv"]);
        assert_eq!(found("jpg OR mkv OR faktury -0001"), ["IMG_0002.JPG", "Faktury", "Film.mkv"]);
        assert_eq!(found("film OR NOT datum:12.2026"), ["Film.mkv"]);
        assert_eq!(found("img AND notes"), ["img_notes.txt"]);
        assert_eq!(found("path:film OR path:faktury"), ["Faktury", "Film.mkv"]);
        // Still being typed, small letters, alone, quoted, a dash of its own: plain words.
        for t in ["img OR", "img NOT", "img -druh:", "img OR druh:"] {
            assert_eq!(found(t), found("img"), "{t}");
        }
        assert_eq!(found("OR"), found("report"));
        for t in ["img or film", "\"-notes\"", "img - notes"] {
            assert_eq!(found(t), [""; 0], "{t}");
        }
        let q = |s: &str| parse_query_at(s, &cal());
        assert!(q("img -a not").is_refinement_of(&q("img -a")));
        assert!(!q("img").is_refinement_of(&q("img -a")) && !q("img -ab").is_refinement_of(&q("img -a")) && !q("a OR bc").is_refinement_of(&q("a OR b")));
    }

    #[test]
    fn says_what_it_does_not_understand() {
        let p = |s: &str| parse_query_at(s, &cal()).problem().map(str::to_owned);
        for (t, want) in [("x artist:abba", "artist:abba"), ("interpret:", "interpret:"), ("datum:brzy", "datum:brzy"), ("velikost:hodně", "velikost:hodně"), ("druh:nesmysl", "druh:nesmysl"), ("-artist:x", "artist:x"), ("a OR artist:x", "artist:x"), ("NOT obsah:x", "obsah:x"), ("a OR -obsah:x", "obsah:x")] {
            assert_eq!(p(t).as_deref(), Some(want), "{t}");
            assert_eq!(found(t), [""; 0], "{t}");
        }
        for t in ["foto", r"c:\x", "12:30", "\"artist:x\"", "name:a", "druh:", "obsah:x -y"] {
            assert_eq!(p(t), None, "{t}");
        }
    }

    #[test]
    fn typing_on_narrows_only_when_the_filters_do() {
        let q = |s: &str| parse_query_at(s, &cal());
        assert!(q("img datum:dnes").is_refinement_of(&q("img")));
        assert!(q("img datum:dnes").is_refinement_of(&q("img datum:12.2026")));
        assert!(!q("img datum:včera").is_refinement_of(&q("img datum:dnes")));
        assert!(!q("img velikost:>1MB").is_refinement_of(&q("img velikost:>10MB")));
        assert!(!q("img_*a").is_refinement_of(&q("img_*")));
        assert!(!q("img").is_refinement_of(&q("img_*")));
    }

    #[test]
    fn the_callers_order_picks_what_is_kept() {
        let ix = index();
        let opts = SearchOptions { include_hidden: false, limit: 2 };
        let first = |order: Order<'_>| {
            let r = ix.search_scoped(&parse_query("*"), None, &opts, Some(&order), &CancelToken::new()).unwrap();
            let mut names: Vec<&str> = r.hits.iter().map(|h| ix.name(h.id)).collect();
            names.sort_unstable();
            assert_eq!(r.total, ITEMS.len() + 1);
            names
        };
        assert_eq!(first(Order { cmp: &|a, b| b.size.cmp(&a.size), kind: None }), ["Film.mkv", "zaloha.tar.gz"]);
        // By kind, as the caller names them.
        let kind = |n: &str, dir: bool| if dir { b"z".to_vec() } else { vec![n.to_lowercase().ends_with(".jpg") as u8] };
        assert_eq!(first(Order { cmp: &|a, b| (a.is_dir, b.kind, a.name).cmp(&(b.is_dir, a.kind, b.name)), kind: Some(&kind) }), ["IMG_0001.jpg", "IMG_0002.JPG"]);
        assert_eq!(first(Order { cmp: &|a, b| b.kind.cmp(&a.kind), kind: Some(&kind) }).len(), 2);
    }

    /// Of many matches each is compared about once, and a kind is worked out once per extension.
    #[test]
    fn picking_the_first_of_many_is_cheap() {
        let ix = crate::r#gen::generate(60_000, 7);
        let opts = SearchOptions { include_hidden: true, limit: 50 };
        let (n, kinds) = (AtomicU64::new(0), AtomicU64::new(0));
        let pick = |order: &Order<'_>| {
            let r = ix.search_scoped(&parse_query("*"), None, &opts, Some(order), &CancelToken::new()).unwrap();
            let mut ids: Vec<EntryId> = r.hits.iter().map(|h| h.id).collect();
            ids.sort_unstable();
            (ids, r.total)
        };
        let ext = |n: &str, dir: bool| if dir { b"/".to_vec() } else { extract_ext(&fold(n)).unwrap_or_default().as_bytes().to_vec() };
        let key = |n: &str, dir: bool| {
            kinds.fetch_add(1, Ordering::Relaxed);
            ext(n, dir)
        };
        let cmp = |a: &SortEntry<'_>, b: &SortEntry<'_>| {
            n.fetch_add(1, Ordering::Relaxed);
            a.kind.cmp(&b.kind).then_with(|| a.name.cmp(b.name))
        };
        let (got, total) = pick(&Order { cmp: &cmp, kind: Some(&key) });
        let mut all: Vec<EntryId> = (0..ix.parent.len() as EntryId).filter(|&i| ix.is_alive(i)).collect();
        assert_eq!(all.len(), total);
        all.sort_by_cached_key(|&i| (ext(ix.name(i), ix.is_dir(i)), ix.name(i).to_owned(), i));
        let mut want = all[..50].to_vec();
        want.sort_unstable();
        assert_eq!(got, want);
        let (n, kinds) = (n.into_inner(), kinds.into_inner());
        assert!(n < total as u64 * 2, "{n} comparisons of {total}");
        assert!(kinds <= ix.exts.len() as u64 + 1, "{kinds} kinds");
    }

    #[test]
    fn says_which_folders_it_does_not_know() {
        let mut ix = index();
        let root = ix.lookup("C:\\").unwrap();
        let dir = |id| Meta { attrs: DIRECTORY, size: 0, mtime: 0, file_id: id };
        let web = ix.insert(root, "web", dir(50));
        let mods = ix.insert(web, "node_modules", dir(51));
        ix.insert(mods, "react", dir(52));
        let covered = |s: &str| ix.search_scoped(&parse_query("x"), Some(s), &SearchOptions::default(), None, &CancelToken::new()).unwrap().covered;
        assert!(covered("C:\\") && covered("C:\\web"));
        assert!(!covered("C:\\web\\node_modules"));
        assert!(!covered("C:\\web\\node_modules\\react"));
        assert!(!covered("E:\\") && !covered("\\\\server\\data") && !covered("C:\\nic"));
        // The query itself does not matter.
        assert!(!ix.search_scoped(&parse_query("druh:"), Some("E:\\"), &SearchOptions::default(), None, &CancelToken::new()).unwrap().covered);
    }
}
