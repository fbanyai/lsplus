//! Compact in-memory index of the entries of one volume.
//!
//! All names live in one UTF-8 arena. The other fields are parallel vectors
//! (struct of arrays), so the index does not allocate one `String` per entry.

use std::collections::HashMap;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::ntfs::records::{
    decode_utf16le_into, UsnRecord, USN_REASON_FILE_DELETE, USN_REASON_HARD_LINK_CHANGE, USN_REASON_RENAME_NEW_NAME,
    USN_REASON_RENAME_OLD_NAME,
};

/// Win32 file attribute bits that lsplus uses.
pub mod attr {
    pub const READONLY: u32 = 0x0001;
    pub const HIDDEN: u32 = 0x0002;
    pub const SYSTEM: u32 = 0x0004;
    pub const DIRECTORY: u32 = 0x0010;
    pub const ARCHIVE: u32 = 0x0020;
    pub const REPARSE_POINT: u32 = 0x0400;
}

/// MFT record number of the root directory.
pub const ROOT_RECORD: u64 = 5;
/// Name of the pseudo directory that holds entries whose parent is unknown.
pub const ORPHAN_DIR: &str = "<orphan>";

const RECORD_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
const NONE: u32 = u32::MAX;
const PARENT_ROOT: u32 = u32::MAX - 1;
const PARENT_ORPHAN: u32 = u32::MAX;
const MAX_ENTRIES: usize = (u32::MAX - 2) as usize;
const FLAG_DEAD: u8 = 1;
const FLAG_ROOT: u8 = 2;
const DENSE_SLACK: u64 = 1 << 20;
/// Longest parent chain that lsplus follows. Longer chains are cycles or corrupt.
pub(crate) const MAX_CHAIN: usize = 16_384;

/// The MFT record number (low 48 bits) of a file reference number.
pub fn record_number(frn: u64) -> u64 {
    frn & RECORD_MASK
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum IndexError {
    #[error("the name arena is larger than 4 GiB")]
    ArenaFull,
    #[error("the index has more than {MAX_ENTRIES} entries")]
    TooManyEntries,
    #[error("a file name is longer than 65535 bytes")]
    NameTooLong,
}

/// The parent of an entry after linking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parent {
    Root,
    Entry(u32),
    Orphan,
}

/// The part of the index that a search covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Root,
    Dir(u32),
}

/// Map from MFT record number to entry. Dense when the record numbers are compact.
#[derive(Debug, Default)]
enum RecordMap {
    #[default]
    Empty,
    Dense(Vec<u32>),
    Sparse(HashMap<u64, u32>),
}

impl RecordMap {
    fn get(&self, rec: u64) -> Option<u32> {
        match self {
            Self::Empty => None,
            Self::Dense(v) => usize::try_from(rec).ok().and_then(|r| v.get(r)).copied().filter(|&i| i != NONE),
            Self::Sparse(m) => m.get(&rec).copied(),
        }
    }

    fn insert(&mut self, rec: u64, idx: u32) {
        if let Self::Empty = self {
            *self = Self::Dense(Vec::new());
        }
        if let Self::Dense(v) = self {
            let len = v.len() as u64;
            if rec < len {
                v[rec as usize] = idx;
                return;
            }
            if rec <= len.saturating_mul(2).saturating_add(DENSE_SLACK) {
                v.resize(rec as usize + 1, NONE);
                v[rec as usize] = idx;
                return;
            }
            let sparse: HashMap<u64, u32> =
                v.iter().enumerate().filter(|(_, &i)| i != NONE).map(|(r, &i)| (r as u64, i)).collect();
            *self = Self::Sparse(sparse);
        }
        if let Self::Sparse(m) = self {
            m.insert(rec, idx);
        }
    }

    fn remove(&mut self, rec: u64) {
        match self {
            Self::Empty => {}
            Self::Dense(v) => {
                if let Some(slot) = usize::try_from(rec).ok().and_then(|r| v.get_mut(r)) {
                    *slot = NONE;
                }
            }
            Self::Sparse(m) => {
                m.remove(&rec);
            }
        }
    }
}

/// The entries of one volume.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Index {
    root: String,
    names: String,
    name_off: Vec<u32>,
    name_len: Vec<u16>,
    frn: Vec<u64>,
    parent: Vec<u64>,
    attrs: Vec<u32>,
    flags: Vec<u8>,
    #[serde(skip)]
    dead: usize,
    #[serde(skip)]
    records: RecordMap,
    #[serde(skip)]
    parent_idx: Vec<u32>,
}

impl Index {
    /// Creates an empty index for the volume mounted at `root` (for example `C:\`).
    pub fn new(root: impl Into<String>) -> Self {
        Self { root: root.into(), ..Self::default() }
    }

    pub fn with_capacity(root: impl Into<String>, entries: usize) -> Self {
        Self {
            root: root.into(),
            names: String::with_capacity(entries * 16),
            name_off: Vec::with_capacity(entries),
            name_len: Vec::with_capacity(entries),
            frn: Vec::with_capacity(entries),
            parent: Vec::with_capacity(entries),
            attrs: Vec::with_capacity(entries),
            flags: Vec::with_capacity(entries),
            ..Self::default()
        }
    }

    /// The mount point of the volume, with a trailing backslash.
    pub fn root(&self) -> &str {
        &self.root
    }

    /// Number of slots, dead entries included.
    pub fn len(&self) -> usize {
        self.frn.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frn.is_empty()
    }

    /// Number of entries that a search can return.
    pub fn live_count(&self) -> usize {
        self.flags.iter().filter(|&&f| f & (FLAG_DEAD | FLAG_ROOT) == 0).count()
    }

    pub fn name(&self, i: u32) -> &str {
        let i = i as usize;
        let off = self.name_off[i] as usize;
        self.names.get(off..off + usize::from(self.name_len[i])).unwrap_or("")
    }

    pub fn attrs(&self, i: u32) -> u32 {
        self.attrs[i as usize]
    }

    pub fn frn(&self, i: u32) -> u64 {
        self.frn[i as usize]
    }

    /// `false` for a deleted entry and for the root directory record.
    pub fn is_live(&self, i: u32) -> bool {
        self.flags[i as usize] & (FLAG_DEAD | FLAG_ROOT) == 0
    }

    /// The linked parent. Call `link` after changes, before this.
    pub fn parent(&self, i: u32) -> Parent {
        match self.parent_idx.get(i as usize).copied().unwrap_or(PARENT_ORPHAN) {
            PARENT_ROOT => Parent::Root,
            PARENT_ORPHAN => Parent::Orphan,
            p => Parent::Entry(p),
        }
    }

    /// All names, in index order (dead entries included). For benchmarks and diagnostics.
    pub fn names(&self) -> impl Iterator<Item = &str> + '_ {
        (0..self.len() as u32).map(move |i| self.name(i))
    }

    /// Adds an entry. Call `link` when all entries are added.
    pub fn push(&mut self, frn: u64, parent: u64, attrs: u32, name: &str) -> Result<u32, IndexError> {
        self.push_with(frn, parent, attrs, |s| s.push_str(name))
    }

    /// Adds the entry of a USN record. Skips records with a file ID wider than 64 bits.
    pub fn push_record(&mut self, rec: &UsnRecord<'_>) -> Result<Option<u32>, IndexError> {
        let (Ok(frn), Ok(parent)) = (u64::try_from(rec.file_id), u64::try_from(rec.parent_id)) else {
            return Ok(None);
        };
        self.push_with(frn, parent, rec.attributes, |s| decode_utf16le_into(rec.name_utf16le, s)).map(Some)
    }

    fn push_with(&mut self, frn: u64, parent: u64, attrs: u32, write: impl FnOnce(&mut String)) -> Result<u32, IndexError> {
        if self.frn.len() >= MAX_ENTRIES {
            return Err(IndexError::TooManyEntries);
        }
        let off = self.names.len();
        write(&mut self.names);
        let len = self.names.len() - off;
        if self.names.len() > u32::MAX as usize {
            self.names.truncate(off);
            return Err(IndexError::ArenaFull);
        }
        let Ok(len) = u16::try_from(len) else {
            self.names.truncate(off);
            return Err(IndexError::NameTooLong);
        };
        let idx = self.frn.len() as u32;
        self.name_off.push(off as u32);
        self.name_len.push(len);
        self.frn.push(frn);
        self.parent.push(parent);
        self.attrs.push(attrs);
        self.flags.push(0);
        Ok(idx)
    }

    /// Builds the record map and resolves the parent of each entry.
    ///
    /// When two entries have the same record number, the later one wins.
    /// A parent that is missing, is not a directory, or has a different sequence
    /// number makes the entry an orphan.
    pub fn link(&mut self) {
        self.build_record_map();
        let parent_idx: Vec<u32> = (0..self.len()).into_par_iter().map(|i| self.resolve_parent(i)).collect();
        self.parent_idx = parent_idx;
    }

    /// Builds only the record map, which `find`, `upsert`, `remove` and `apply` need.
    /// When two live entries have the same record number, the later one wins.
    pub fn build_record_map(&mut self) {
        let mut max_rec = 0u64;
        let mut live = 0u64;
        for i in 0..self.len() {
            if self.flags[i] & FLAG_DEAD == 0 {
                max_rec = max_rec.max(record_number(self.frn[i]));
                live += 1;
            }
        }
        self.dead = self.len() - live as usize;
        self.records = if max_rec <= live.saturating_mul(4).saturating_add(DENSE_SLACK) {
            RecordMap::Dense(vec![NONE; max_rec as usize + 1])
        } else {
            RecordMap::Sparse(HashMap::with_capacity(live as usize))
        };
        for i in 0..self.len() {
            if self.flags[i] & FLAG_DEAD != 0 {
                continue;
            }
            let rec = record_number(self.frn[i]);
            if let Some(old) = self.records.get(rec) {
                self.kill(old);
            }
            self.records.insert(rec, i as u32);
            if rec == ROOT_RECORD {
                self.flags[i] |= FLAG_ROOT;
            } else {
                self.flags[i] &= !FLAG_ROOT;
            }
        }
    }

    /// Adds one new entry to the record map, so that `find` works before `link`.
    pub(crate) fn map_entry(&mut self, i: u32) {
        self.records.insert(record_number(self.frn(i)), i);
    }

    /// `true` when an entry has this MFT record number, with any sequence number.
    pub(crate) fn has_record(&self, record: u64) -> bool {
        self.records.get(record).is_some()
    }

    /// The parent as the record names it. It is not checked, unlike `parent`.
    pub(crate) fn parent_frn(&self, i: u32) -> u64 {
        self.parent[i as usize]
    }

    fn resolve_parent(&self, i: usize) -> u32 {
        if self.flags[i] & FLAG_ROOT != 0 {
            return PARENT_ROOT;
        }
        let p = self.parent[i];
        let prec = record_number(p);
        if prec == ROOT_RECORD {
            return PARENT_ROOT;
        }
        match self.records.get(prec) {
            Some(j)
                if j as usize != i
                    && self.frn[j as usize] == p
                    && self.attrs[j as usize] & attr::DIRECTORY != 0
                    && self.flags[j as usize] & FLAG_DEAD == 0 =>
            {
                j
            }
            _ => PARENT_ORPHAN,
        }
    }

    fn kill(&mut self, i: u32) {
        let f = &mut self.flags[i as usize];
        if *f & FLAG_DEAD == 0 {
            *f |= FLAG_DEAD;
            self.dead += 1;
        }
    }

    /// Finds a live entry by its full file reference number (the sequence number must match).
    pub fn find(&self, frn: u64) -> Option<u32> {
        self.records
            .get(record_number(frn))
            .filter(|&i| self.frn[i as usize] == frn && self.flags[i as usize] & FLAG_DEAD == 0)
    }

    /// The scope for the directory with file reference number `frn`.
    pub fn scope_for(&self, frn: u64) -> Option<Scope> {
        if record_number(frn) == ROOT_RECORD {
            return Some(Scope::Root);
        }
        self.find(frn).filter(|&i| self.attrs(i) & attr::DIRECTORY != 0).map(Scope::Dir)
    }

    /// Adds or replaces the entry with the record number of `frn`. Call `link` after a batch.
    pub fn upsert(&mut self, frn: u64, parent: u64, attrs: u32, name: &str) -> Result<(), IndexError> {
        self.upsert_with(frn, parent, attrs, |s| s.push_str(name))
    }

    fn upsert_with(&mut self, frn: u64, parent: u64, attrs: u32, write: impl FnOnce(&mut String)) -> Result<(), IndexError> {
        let rec = record_number(frn);
        if let Some(old) = self.records.get(rec) {
            self.kill(old);
        }
        let idx = self.push_with(frn, parent, attrs, write)?;
        self.records.insert(rec, idx);
        Ok(())
    }

    /// Removes the entry with this exact file reference number. Call `link` after a batch.
    pub fn remove(&mut self, frn: u64) -> bool {
        match self.find(frn) {
            Some(i) => {
                self.kill(i);
                self.records.remove(record_number(frn));
                true
            }
            None => false,
        }
    }

    /// Sets the parent and name of a live entry, and keeps its attributes.
    /// Returns `false` when no live entry has this file reference number. Call `link` after a batch.
    pub fn relink(&mut self, frn: u64, parent: u64, name: &str) -> Result<bool, IndexError> {
        let Some(i) = self.find(frn) else {
            return Ok(false);
        };
        let attrs = self.attrs(i);
        self.upsert(frn, parent, attrs, name)?;
        Ok(true)
    }

    /// Applies one USN journal record. Call `link` after a batch.
    ///
    /// A hard link change (without delete) carries the name of the link that was added or
    /// removed, so it cannot tell which name is still valid. The caller must resolve it with
    /// the file system (see `cache`); this method ignores it.
    pub fn apply(&mut self, rec: &UsnRecord<'_>) -> Result<(), IndexError> {
        let (Ok(frn), Ok(parent)) = (u64::try_from(rec.file_id), u64::try_from(rec.parent_id)) else {
            return Ok(());
        };
        if rec.reason & USN_REASON_FILE_DELETE != 0 {
            self.remove(frn);
            return Ok(());
        }
        if rec.reason & USN_REASON_RENAME_OLD_NAME != 0 && rec.reason & USN_REASON_RENAME_NEW_NAME == 0 {
            return Ok(());
        }
        if is_hard_link_change(rec) {
            return Ok(());
        }
        self.upsert_with(frn, parent, rec.attributes, |s| decode_utf16le_into(rec.name_utf16le, s))
    }

    /// Number of dead slots.
    pub fn dead_count(&self) -> usize {
        self.dead
    }

    /// Removes dead slots and rebuilds the name arena, then links again.
    pub fn compact(&mut self) {
        if self.dead == 0 && !self.parent_idx.is_empty() {
            return;
        }
        let live = self.len() - self.dead;
        let mut out = Index::with_capacity(self.root.clone(), live);
        for i in 0..self.len() as u32 {
            if self.flags[i as usize] & FLAG_DEAD != 0 {
                continue;
            }
            // The same entry fits again: the arena only gets smaller.
            if out.push(self.frn(i), self.parent[i as usize], self.attrs(i), self.name(i)).is_err() {
                return;
            }
        }
        out.link();
        *self = out;
    }

    /// Checks the structure after deserialization: equal vector lengths and valid name slices.
    /// Dead slots are allowed; `link` skips them.
    pub fn validate(&self) -> bool {
        let n = self.frn.len();
        if [self.name_off.len(), self.name_len.len(), self.parent.len(), self.attrs.len(), self.flags.len()]
            .iter()
            .any(|&l| l != n)
        {
            return false;
        }
        (0..n).all(|i| {
            let off = self.name_off[i] as usize;
            self.names.get(off..off + usize::from(self.name_len[i])).is_some()
        })
    }
}

/// `true` for a hard link change that does not delete the file.
pub fn is_hard_link_change(rec: &UsnRecord<'_>) -> bool {
    rec.reason & USN_REASON_HARD_LINK_CHANGE != 0 && rec.reason & USN_REASON_FILE_DELETE == 0
}

fn push_component(path: &mut String, name: &str) {
    if !path.ends_with('\\') {
        path.push('\\');
    }
    path.push_str(name);
}

/// Builds full paths from the parent chain. Directory paths are memoized.
///
/// Orphans get the prefix `<root>\<orphan>\`. A cycle in the parent chain
/// also ends in the orphan prefix, so no input can make this loop or panic.
pub struct PathResolver<'a> {
    index: &'a Index,
    dirs: HashMap<u32, Box<str>>,
    chain: Vec<u32>,
    orphan_root: String,
    /// The last directory used by `full_path` and its path. Siblings are often adjacent in
    /// MFT order, so this skips most hash lookups.
    last_dir: Option<(u32, String)>,
}

impl<'a> PathResolver<'a> {
    pub fn new(index: &'a Index) -> Self {
        let mut orphan_root = index.root().to_string();
        push_component(&mut orphan_root, ORPHAN_DIR);
        Self { index, dirs: HashMap::new(), chain: Vec::new(), orphan_root, last_dir: None }
    }

    /// Writes the full path of entry `i` to `out`. `out` is cleared first.
    pub fn full_path(&mut self, i: u32, out: &mut String) {
        out.clear();
        match self.index.parent(i) {
            Parent::Root => out.push_str(self.index.root()),
            Parent::Orphan => out.push_str(&self.orphan_root),
            Parent::Entry(d) => {
                if self.last_dir.as_ref().map(|(ld, _)| *ld) != Some(d) {
                    let path = self.dir_path(d).to_string();
                    self.last_dir = Some((d, path));
                }
                if let Some((_, path)) = &self.last_dir {
                    out.push_str(path);
                }
            }
        }
        push_component(out, self.index.name(i));
    }

    /// The full path of directory entry `d`.
    pub fn dir_path(&mut self, d: u32) -> &str {
        if !self.dirs.contains_key(&d) {
            self.build_dir(d);
        }
        self.dirs.get(&d).map_or(self.orphan_root.as_str(), |s| s)
    }

    fn build_dir(&mut self, d: u32) {
        self.chain.clear();
        let mut cur = d;
        let mut path = loop {
            if let Some(p) = self.dirs.get(&cur) {
                break p.to_string();
            }
            if self.chain.len() >= MAX_CHAIN || self.chain.contains(&cur) {
                break self.orphan_root.clone();
            }
            self.chain.push(cur);
            match self.index.parent(cur) {
                Parent::Root => break self.index.root().to_string(),
                Parent::Orphan => break self.orphan_root.clone(),
                Parent::Entry(p) => cur = p,
            }
        };
        for &n in self.chain.iter().rev() {
            push_component(&mut path, self.index.name(n));
            self.dirs.insert(n, path.clone().into_boxed_str());
        }
    }
}

const S_UNKNOWN: u16 = u16::MAX;
const S_EXCLUDED: u16 = u16::MAX - 1;
const S_MAX_DEPTH: u16 = u16::MAX - 2;

/// Decides if an entry is below the scope and at which depth. Memoized per directory.
///
/// With `include_hidden == false`, the subtree of a hidden or system directory is
/// excluded, like a directory walk that does not enter it. The scope itself can be hidden.
pub struct ScopeFilter<'a> {
    index: &'a Index,
    scope: Scope,
    include_hidden: bool,
    memo: Vec<u16>,
    chain: Vec<u32>,
}

impl<'a> ScopeFilter<'a> {
    pub fn new(index: &'a Index, scope: Scope, include_hidden: bool) -> Self {
        Self { index, scope, include_hidden, memo: vec![S_UNKNOWN; index.len()], chain: Vec::new() }
    }

    /// Depth of entry `i` below the scope (1 = direct child), or `None` when it is outside
    /// the scope or under an excluded directory.
    pub fn depth(&mut self, i: u32) -> Option<u32> {
        let state = match self.index.parent(i) {
            Parent::Root | Parent::Orphan => self.top_state(),
            Parent::Entry(d) => self.dir_state(d),
        };
        (state < S_MAX_DEPTH).then(|| u32::from(state) + 1)
    }

    fn top_state(&self) -> u16 {
        if self.scope == Scope::Root {
            0
        } else {
            S_EXCLUDED
        }
    }

    fn dir_state(&mut self, d: u32) -> u16 {
        self.chain.clear();
        let mut cur = d;
        let mut state = loop {
            if self.scope == Scope::Dir(cur) {
                break 0;
            }
            let m = self.memo[cur as usize];
            if m != S_UNKNOWN {
                break m;
            }
            if self.chain.len() >= MAX_CHAIN || self.chain.contains(&cur) {
                break S_EXCLUDED;
            }
            self.chain.push(cur);
            match self.index.parent(cur) {
                Parent::Root | Parent::Orphan => break self.top_state(),
                Parent::Entry(p) => cur = p,
            }
        };
        for &n in self.chain.iter().rev() {
            state = if state >= S_MAX_DEPTH
                || (!self.include_hidden && self.index.attrs(n) & (attr::HIDDEN | attr::SYSTEM) != 0)
                || state + 1 >= S_MAX_DEPTH
            {
                S_EXCLUDED
            } else {
                state + 1
            };
            self.memo[n as usize] = state;
        }
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIR: u32 = attr::DIRECTORY;
    const FILE: u32 = attr::ARCHIVE;

    fn r(rec: u64, seq: u64) -> u64 {
        (seq << 48) | rec
    }

    const ROOT: u64 = (5 << 48) | 5;

    fn path_of(idx: &Index, i: u32) -> String {
        let mut out = String::new();
        PathResolver::new(idx).full_path(i, &mut out);
        out
    }

    fn sample() -> Index {
        let mut idx = Index::new(r"C:\");
        idx.push(r(100, 1), ROOT, DIR, "Users").unwrap(); // 0
        idx.push(r(101, 1), r(100, 1), DIR, "me").unwrap(); // 1
        idx.push(r(102, 3), r(101, 1), FILE, "notes.txt").unwrap(); // 2
        idx.push(r(103, 1), ROOT, FILE, "boot.ini").unwrap(); // 3
        idx.push(r(104, 1), r(101, 1), DIR | attr::HIDDEN, "AppData").unwrap(); // 4
        idx.push(r(105, 1), r(104, 1), FILE, "cache.db").unwrap(); // 5
        idx.link();
        idx
    }

    #[test]
    fn builds_full_paths() {
        let idx = sample();
        assert_eq!(path_of(&idx, 2), r"C:\Users\me\notes.txt");
        assert_eq!(path_of(&idx, 3), r"C:\boot.ini");
        assert_eq!(path_of(&idx, 5), r"C:\Users\me\AppData\cache.db");
        let mut res = PathResolver::new(&idx);
        assert_eq!(res.dir_path(1), r"C:\Users\me");
    }

    #[test]
    fn mount_folder_root_has_one_separator() {
        let mut idx = Index::new(r"D:\Mount\");
        idx.push(r(40, 1), ROOT, FILE, "a").unwrap();
        idx.link();
        assert_eq!(path_of(&idx, 0), r"D:\Mount\a");
    }

    #[test]
    fn missing_parent_is_orphan() {
        let mut idx = Index::new(r"C:\");
        idx.push(r(200, 1), r(999, 1), FILE, "lost.txt").unwrap();
        idx.link();
        assert_eq!(idx.parent(0), Parent::Orphan);
        assert_eq!(path_of(&idx, 0), r"C:\<orphan>\lost.txt");
    }

    #[test]
    fn stale_sequence_number_is_orphan() {
        let mut idx = Index::new(r"C:\");
        idx.push(r(300, 2), ROOT, DIR, "new").unwrap();
        idx.push(r(301, 1), r(300, 1), FILE, "old-child").unwrap();
        idx.link();
        assert_eq!(idx.parent(1), Parent::Orphan);
    }

    #[test]
    fn file_parent_is_orphan() {
        let mut idx = Index::new(r"C:\");
        idx.push(r(300, 1), ROOT, FILE, "plain").unwrap();
        idx.push(r(301, 1), r(300, 1), FILE, "child").unwrap();
        idx.link();
        assert_eq!(idx.parent(1), Parent::Orphan);
    }

    #[test]
    fn cycle_does_not_hang_or_panic() {
        let mut idx = Index::new(r"C:\");
        idx.push(r(10, 1), r(11, 1), DIR, "a").unwrap();
        idx.push(r(11, 1), r(10, 1), DIR, "b").unwrap();
        idx.push(r(12, 1), r(11, 1), FILE, "f").unwrap();
        idx.push(r(13, 1), r(13, 1), DIR, "self").unwrap();
        idx.link();
        assert_eq!(path_of(&idx, 2), r"C:\<orphan>\a\b\f");
        assert_eq!(idx.parent(3), Parent::Orphan, "a self parent is an orphan");
        let mut sf = ScopeFilter::new(&idx, Scope::Dir(0), true);
        assert_eq!(sf.depth(2), Some(2));
        let mut sf = ScopeFilter::new(&idx, Scope::Root, true);
        assert_eq!(sf.depth(2), None, "a cycle without the scope is excluded");
    }

    #[test]
    fn deep_tree_has_no_stack_overflow() {
        let depth = 10_000u64;
        let mut idx = Index::new(r"C:\");
        idx.push(r(1000, 1), ROOT, DIR, "d").unwrap();
        for k in 1..depth {
            idx.push(r(1000 + k, 1), r(1000 + k - 1, 1), DIR, "d").unwrap();
        }
        idx.push(r(1000 + depth, 1), r(1000 + depth - 1, 1), FILE, "leaf").unwrap();
        idx.link();
        let p = path_of(&idx, depth as u32);
        assert_eq!(p.len(), 3 + (depth as usize) * 2 + 4);
        assert!(p.ends_with(r"d\d\leaf"));
        let mut sf = ScopeFilter::new(&idx, Scope::Root, true);
        assert_eq!(sf.depth(depth as u32), Some(depth as u32 + 1));
    }

    #[test]
    fn duplicate_record_number_keeps_last() {
        let mut idx = Index::new(r"C:\");
        idx.push(r(50, 1), ROOT, FILE, "first").unwrap();
        idx.push(r(50, 2), ROOT, FILE, "second").unwrap();
        idx.link();
        assert!(!idx.is_live(0));
        assert!(idx.is_live(1));
        assert_eq!(idx.find(r(50, 2)), Some(1));
        assert_eq!(idx.find(r(50, 1)), None);
        assert_eq!(idx.live_count(), 1);
    }

    #[test]
    fn root_record_is_not_listed() {
        let mut idx = Index::new(r"C:\");
        idx.push(ROOT, ROOT, DIR, ".").unwrap();
        idx.push(r(60, 1), ROOT, FILE, "a").unwrap();
        idx.link();
        assert!(!idx.is_live(0));
        assert_eq!(idx.scope_for(ROOT), Some(Scope::Root));
        assert_eq!(path_of(&idx, 1), r"C:\a");
    }

    #[test]
    fn scope_depth_and_hidden_subtree() {
        let idx = sample();
        let mut sf = ScopeFilter::new(&idx, Scope::Dir(0), false);
        assert_eq!(sf.depth(1), Some(1)); // Users\me
        assert_eq!(sf.depth(2), Some(2)); // Users\me\notes.txt
        assert_eq!(sf.depth(4), Some(2)); // the hidden dir itself: the caller checks its attribute
        assert_eq!(sf.depth(5), None); // inside the hidden dir
        assert_eq!(sf.depth(3), None); // outside the scope
        assert_eq!(sf.depth(0), None); // the scope itself

        let mut all = ScopeFilter::new(&idx, Scope::Dir(0), true);
        assert_eq!(all.depth(5), Some(3));

        let mut hidden_scope = ScopeFilter::new(&idx, Scope::Dir(4), false);
        assert_eq!(hidden_scope.depth(5), Some(1), "a hidden scope is still searched");

        let mut root = ScopeFilter::new(&idx, Scope::Root, false);
        assert_eq!(root.depth(3), Some(1));
        assert_eq!(root.depth(2), Some(3));
    }

    #[test]
    fn scope_for_needs_directory_and_sequence() {
        let idx = sample();
        assert_eq!(idx.scope_for(r(101, 1)), Some(Scope::Dir(1)));
        assert_eq!(idx.scope_for(r(101, 2)), None);
        assert_eq!(idx.scope_for(r(102, 3)), None, "a file is not a scope");
    }

    #[test]
    fn upsert_remove_and_compact() {
        let mut idx = sample();
        idx.upsert(r(102, 3), r(100, 1), FILE, "moved.txt").unwrap();
        idx.upsert(r(106, 1), ROOT, FILE, "new.txt").unwrap();
        assert!(idx.remove(r(103, 1)));
        assert!(!idx.remove(r(103, 1)), "a second remove finds nothing");
        assert!(!idx.remove(r(104, 9)), "a wrong sequence number removes nothing");
        idx.link();
        let moved = idx.find(r(102, 3)).unwrap();
        assert_eq!(path_of(&idx, moved), r"C:\Users\moved.txt");
        assert_eq!(idx.find(r(103, 1)), None);
        assert_eq!(idx.dead_count(), 2);

        idx.compact();
        assert_eq!(idx.dead_count(), 0);
        assert_eq!(idx.len(), 6);
        assert!(idx.validate());
        let moved = idx.find(r(102, 3)).unwrap();
        assert_eq!(path_of(&idx, moved), r"C:\Users\moved.txt");
        let new = idx.find(r(106, 1)).unwrap();
        assert_eq!(path_of(&idx, new), r"C:\new.txt");
    }

    #[test]
    fn relink_keeps_attributes_and_ignores_unknown() {
        let mut idx = sample();
        assert!(idx.relink(r(102, 3), ROOT, "other-link.txt").unwrap());
        assert!(!idx.relink(r(999, 1), ROOT, "x").unwrap());
        idx.link();
        let i = idx.find(r(102, 3)).unwrap();
        assert_eq!(path_of(&idx, i), r"C:\other-link.txt");
        assert_eq!(idx.attrs(i), FILE);
    }

    #[test]
    fn hard_link_change_is_not_applied_by_name() {
        let mut idx = sample();
        let name: Vec<u8> = "deleted-link.txt".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let rec = UsnRecord {
            major_version: 2,
            file_id: u128::from(r(102, 3)),
            parent_id: u128::from(ROOT),
            usn: 1,
            reason: USN_REASON_HARD_LINK_CHANGE,
            attributes: FILE,
            name_utf16le: &name,
        };
        idx.apply(&rec).unwrap();
        idx.link();
        assert_eq!(path_of(&idx, idx.find(r(102, 3)).unwrap()), r"C:\Users\me\notes.txt");
        let delete = UsnRecord { reason: USN_REASON_HARD_LINK_CHANGE | USN_REASON_FILE_DELETE, ..rec };
        idx.apply(&delete).unwrap();
        assert_eq!(idx.find(r(102, 3)), None, "the last link removed deletes the file");
    }

    #[test]
    fn sparse_record_numbers_work() {
        let mut idx = Index::new(r"C:\");
        idx.push(r(1 << 40, 1), ROOT, DIR, "far").unwrap();
        idx.push(r(7, 1), r(1 << 40, 1), FILE, "near").unwrap();
        idx.link();
        assert_eq!(path_of(&idx, 1), r"C:\far\near");
        idx.upsert(r((1 << 40) + 1, 1), r(1 << 40, 1), FILE, "x").unwrap();
        idx.link();
        assert_eq!(idx.find(r((1 << 40) + 1, 1)), Some(2));
    }

    #[test]
    fn rejects_too_long_name() {
        let mut idx = Index::new(r"C:\");
        let long = "x".repeat(70_000);
        assert_eq!(idx.push(1, ROOT, FILE, &long), Err(IndexError::NameTooLong));
        assert_eq!(idx.len(), 0);
        assert!(idx.names.is_empty());
    }

    #[test]
    fn validate_rejects_broken_layout() {
        let mut idx = sample();
        assert!(idx.validate());
        idx.name_len[0] = 60_000;
        assert!(!idx.validate());
        let mut idx = sample();
        idx.attrs.pop();
        assert!(!idx.validate());
    }
}
