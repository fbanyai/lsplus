//! The MFT search steps over an index, with no thread and no window.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use lsplus::filter::Filter;
use anyhow::anyhow;
use lsplus::index::{record_number, Index, PathResolver, Scope, ROOT_RECORD};
use lsplus::ntfs::meta::{FileMeta, MetadataSource};
use lsplus::output::Item;
use rayon::prelude::*;

use crate::results::{Sort, SortKey};

/// Entries whose metadata is fetched in one parallel batch.
pub const META_BATCH: usize = 2_048;

/// The scope folder of the search. `Scope::Dir` holds an entry number, which is valid only for
/// the index that it came from. After a refresh the scope is lost until it is resolved again.
pub struct ScopeTracker {
    frn: u64,
    scope: Option<Scope>,
}

impl ScopeTracker {
    pub fn new(frn: u64) -> Self {
        Self { frn, scope: None }
    }

    /// Points to another folder. The old scope is dropped.
    pub fn retarget(&mut self, frn: u64) {
        self.frn = frn;
        self.scope = None;
    }

    /// Drops the scope. Call it when the entry numbers can change.
    pub fn lose(&mut self) {
        self.scope = None;
    }

    /// Finds the folder in `index`. On failure the scope stays lost.
    pub fn resolve(&mut self, index: &Index) -> anyhow::Result<Scope> {
        self.scope = None;
        let scope = if record_number(self.frn) == ROOT_RECORD {
            Scope::Root
        } else {
            index.scope_for(self.frn).ok_or_else(|| anyhow!("the scope folder is not in the volume index"))?
        };
        self.scope = Some(scope);
        Ok(scope)
    }

    /// The scope to search with: the resolved one, or a new lookup when it is lost.
    pub fn current_or_resolve(&mut self, index: &Index) -> anyhow::Result<Scope> {
        match self.scope {
            Some(scope) => Ok(scope),
            None => self.resolve(index),
        }
    }
}

/// The matches of a search.
pub struct Found {
    /// Entry numbers in index order. They are valid until the next journal refresh.
    pub ids: Vec<u32>,
    /// Metadata of the matches, by file reference number. Only set for a size or time filter.
    pub metas: HashMap<u64, FileMeta>,
}

/// Finds the entries below `scope` that pass `filter`. With a size or time filter, the metadata
/// of the name matches is fetched in parallel batches. Returns `None` when `cancel` is set.
pub fn search_step(
    index: &Index,
    filter: &Filter,
    scope: Scope,
    meta: &dyn MetadataSource,
    cancel: &AtomicBool,
) -> Option<Found> {
    let candidates = lsplus::search::matches(index, filter, scope, cancel)?;
    if !filter.needs_meta() {
        return Some(Found { ids: candidates, metas: HashMap::new() });
    }
    let mut ids = Vec::new();
    let mut metas = HashMap::new();
    for chunk in candidates.chunks(META_BATCH) {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let fetched: Vec<Option<FileMeta>> = chunk.par_iter().map(|&i| meta.fetch(index.frn(i))).collect();
        for (&i, m) in chunk.iter().zip(fetched) {
            if filter.match_meta(index.attrs(i), m) {
                ids.push(i);
                if let Some(m) = m {
                    metas.insert(index.frn(i), m);
                }
            }
        }
    }
    Some(Found { ids, metas })
}

/// Fetches the metadata that `metas` does not have yet, in parallel.
pub fn fetch_missing(index: &Index, ids: &[u32], src: &dyn MetadataSource, metas: &mut HashMap<u64, FileMeta>) {
    let wanted: Vec<u64> = ids.iter().map(|&i| index.frn(i)).filter(|frn| !metas.contains_key(frn)).collect();
    let fetched: Vec<(u64, Option<FileMeta>)> = wanted.par_iter().map(|&frn| (frn, src.fetch(frn))).collect();
    metas.extend(fetched.into_iter().filter_map(|(frn, m)| m.map(|m| (frn, m))));
}

/// Sorts entries. Size and Modified read `metas`: an entry without metadata counts as 0.
pub fn sort_ids(index: &Index, ids: &mut [u32], sort: Sort, metas: &HashMap<u64, FileMeta>) {
    match sort.key {
        SortKey::Name => ids.sort_by_cached_key(|&i| index.name(i).to_lowercase()),
        SortKey::Path => {
            let mut resolver = PathResolver::new(index);
            let mut path = String::new();
            ids.sort_by_cached_key(|&i| {
                resolver.full_path(i, &mut path);
                let (dir, name) = path.rsplit_once('\\').unwrap_or(("", path.as_str()));
                (dir.to_lowercase(), name.to_lowercase())
            });
        }
        SortKey::Size => ids.sort_by_key(|&i| metas.get(&index.frn(i)).map_or(0, |m| m.size)),
        SortKey::Modified => ids.sort_by_key(|&i| metas.get(&index.frn(i)).map_or(0, |m| m.mtime)),
    }
    if !sort.ascending {
        ids.reverse();
    }
}

/// The table row of entry `i`.
pub fn row_item(index: &Index, resolver: &mut PathResolver, i: u32, meta: Option<FileMeta>) -> Item {
    let mut path = String::new();
    resolver.full_path(i, &mut path);
    Item::new(path, index.attrs(i), meta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsplus::filter::{compile_pattern, SizeFilter};
    use lsplus::index::attr;

    const DIR: u32 = attr::DIRECTORY;
    const FILE: u32 = attr::ARCHIVE;
    const ROOT: u64 = (5 << 48) | 5;

    fn frn(rec: u64) -> u64 {
        (1 << 48) | rec
    }

    /// 0 `docs`, 1 `docs\Report.pdf`, 2 `docs\notes.txt`, 3 `big.iso`, 4 `Report2.txt`, 5 `report_dir`.
    fn sample() -> Index {
        let mut x = Index::new(r"C:\");
        x.push(frn(10), ROOT, DIR, "docs").unwrap();
        x.push(frn(11), frn(10), FILE, "Report.pdf").unwrap();
        x.push(frn(12), frn(10), FILE, "notes.txt").unwrap();
        x.push(frn(13), ROOT, FILE, "big.iso").unwrap();
        x.push(frn(14), ROOT, FILE, "Report2.txt").unwrap();
        x.push(frn(15), ROOT, DIR, "report_dir").unwrap();
        x.link();
        x
    }

    struct Stub(HashMap<u64, FileMeta>);

    impl Stub {
        fn new(entries: &[(u64, u64, i64)]) -> Self {
            Self(entries.iter().map(|&(rec, size, mtime)| (frn(rec), FileMeta { size, mtime })).collect())
        }
    }

    impl MetadataSource for Stub {
        fn fetch(&self, file_id: u64) -> Option<FileMeta> {
            self.0.get(&file_id).copied()
        }
    }

    /// Sets the cancel flag on every fetch, like a user who starts a new search.
    struct CancelOnFetch<'a>(&'a AtomicBool);

    impl MetadataSource for CancelOnFetch<'_> {
        fn fetch(&self, _: u64) -> Option<FileMeta> {
            self.0.store(true, Ordering::Relaxed);
            None
        }
    }

    fn filter(pattern: Option<&str>) -> Filter {
        Filter { matcher: compile_pattern(pattern, false, false, false).unwrap(), max_depth: u32::MAX, ..Filter::default() }
    }

    fn names(index: &Index, ids: &[u32]) -> Vec<String> {
        ids.iter().map(|&i| index.name(i).to_string()).collect()
    }

    fn no_cancel() -> AtomicBool {
        AtomicBool::new(false)
    }

    #[test]
    fn a_name_filter_needs_no_metadata() {
        let x = sample();
        let stub = Stub::new(&[]);
        let found = search_step(&x, &filter(Some("report")), Scope::Root, &stub, &no_cancel()).unwrap();
        assert_eq!(names(&x, &found.ids), ["Report.pdf", "Report2.txt", "report_dir"]);
        assert!(found.metas.is_empty());
    }

    #[test]
    fn the_size_filter_keeps_files_that_pass_and_drops_the_rest() {
        let x = sample();
        let stub = Stub::new(&[(11, 5_000, 1), (12, 50, 1), (13, 9_000, 1), (14, 4_999, 1)]);
        let f = Filter { size: Some(SizeFilter::AtLeast(5_000)), ..filter(None) };
        let found = search_step(&x, &f, Scope::Root, &stub, &no_cancel()).unwrap();
        assert_eq!(names(&x, &found.ids), ["Report.pdf", "big.iso"], "dirs and the entry without metadata fail");
        assert_eq!(found.metas.len(), 2);
        assert_eq!(found.metas[&frn(13)].size, 9_000);
        let small = Filter { size: Some(SizeFilter::AtMost(100)), ..filter(None) };
        let found = search_step(&x, &small, Scope::Root, &stub, &no_cancel()).unwrap();
        assert_eq!(names(&x, &found.ids), ["notes.txt"]);
    }

    #[test]
    fn the_time_filters_use_the_modified_time() {
        let x = sample();
        let stub = Stub::new(&[(11, 1, 100), (12, 1, 200), (13, 1, 300), (14, 1, 400)]);
        let newer = Filter { newer: Some(250), ..filter(None) };
        let found = search_step(&x, &newer, Scope::Root, &stub, &no_cancel()).unwrap();
        assert_eq!(names(&x, &found.ids), ["big.iso", "Report2.txt"]);
        let older = Filter { older: Some(250), ..filter(None) };
        let found = search_step(&x, &older, Scope::Root, &stub, &no_cancel()).unwrap();
        assert_eq!(names(&x, &found.ids), ["Report.pdf", "notes.txt"]);
    }

    #[test]
    fn a_cancel_flag_gives_none() {
        let x = sample();
        let stub = Stub::new(&[]);
        assert!(search_step(&x, &filter(None), Scope::Root, &stub, &AtomicBool::new(true)).is_none());
    }

    #[test]
    fn cancel_during_the_metadata_batches_gives_none() {
        let mut x = Index::new(r"C:\");
        for n in 0..(META_BATCH as u64 * 3) {
            x.push(frn(100 + n), ROOT, FILE, &format!("f{n}.bin")).unwrap();
        }
        x.link();
        let cancel = AtomicBool::new(false);
        let src = CancelOnFetch(&cancel);
        let f = Filter { size: Some(SizeFilter::AtLeast(0)), ..filter(None) };
        assert!(search_step(&x, &f, Scope::Root, &src, &cancel).is_none());
    }

    #[test]
    fn fetch_missing_skips_cached_entries() {
        let x = sample();
        let stub = Stub::new(&[(11, 7, 7), (12, 8, 8)]);
        let mut metas = HashMap::from([(frn(11), FileMeta { size: 1, mtime: 1 })]);
        fetch_missing(&x, &[1, 2, 3], &stub, &mut metas);
        assert_eq!(metas[&frn(11)].size, 1, "a cached value is not replaced");
        assert_eq!(metas[&frn(12)].size, 8);
        assert!(!metas.contains_key(&frn(13)), "no metadata stays absent");
    }

    #[test]
    fn sorting_by_each_key_in_both_directions() {
        let x = sample();
        let metas: HashMap<u64, FileMeta> = [(11, 300, 20), (12, 100, 30), (13, 900, 10)]
            .into_iter()
            .map(|(rec, size, mtime)| (frn(rec), FileMeta { size, mtime }))
            .collect();
        let sorted = |key, ascending| {
            let mut ids = vec![1u32, 2, 3];
            sort_ids(&x, &mut ids, Sort { key, ascending }, &metas);
            names(&x, &ids)
        };
        assert_eq!(sorted(SortKey::Name, true), ["big.iso", "notes.txt", "Report.pdf"]);
        assert_eq!(sorted(SortKey::Name, false), ["Report.pdf", "notes.txt", "big.iso"]);
        assert_eq!(sorted(SortKey::Size, true), ["notes.txt", "Report.pdf", "big.iso"]);
        assert_eq!(sorted(SortKey::Modified, true), ["big.iso", "Report.pdf", "notes.txt"]);
        assert_eq!(sorted(SortKey::Modified, false), ["notes.txt", "Report.pdf", "big.iso"]);
        assert_eq!(sorted(SortKey::Path, true), ["big.iso", "notes.txt", "Report.pdf"], "C:\\ before C:\\docs");
    }

    #[test]
    fn rows_have_the_full_path_and_the_metadata() {
        let x = sample();
        let mut resolver = PathResolver::new(&x);
        let item = row_item(&x, &mut resolver, 1, Some(FileMeta { size: 5, mtime: 6 }));
        assert_eq!(item.path, r"C:\docs\Report.pdf");
        assert_eq!(item.name(), "Report.pdf");
        assert_eq!(item.dir(), r"C:\docs");
        assert_eq!(item.file_size(), Some(5));
        let dir = row_item(&x, &mut resolver, 0, Some(FileMeta { size: 0, mtime: 1 }));
        assert_eq!(dir.file_size(), None);
    }

    #[test]
    fn a_lost_scope_is_not_reused_on_another_index() {
        let old = sample();
        let mut tracker = ScopeTracker::new(frn(10));
        let first = tracker.current_or_resolve(&old).unwrap();
        assert_eq!(first, Scope::Dir(0));
        // A refresh happened and the folder is gone from the new index.
        tracker.lose();
        let mut renumbered = Index::new(r"C:\");
        renumbered.push(frn(20), ROOT, FILE, "other.txt").unwrap();
        renumbered.link();
        assert!(tracker.current_or_resolve(&renumbered).is_err(), "the old entry number must not be used");
        assert!(tracker.current_or_resolve(&renumbered).is_err(), "it stays lost");
    }

    #[test]
    fn the_scope_follows_the_folder_to_its_new_entry_number() {
        let mut tracker = ScopeTracker::new(frn(10));
        assert_eq!(tracker.current_or_resolve(&sample()).unwrap(), Scope::Dir(0));
        let mut moved = Index::new(r"C:\");
        moved.push(frn(30), ROOT, FILE, "a.txt").unwrap();
        moved.push(frn(31), ROOT, FILE, "b.txt").unwrap();
        moved.push(frn(10), ROOT, DIR, "docs").unwrap();
        moved.link();
        tracker.lose();
        assert_eq!(tracker.current_or_resolve(&moved).unwrap(), Scope::Dir(2));
    }

    #[test]
    fn a_failed_resolve_clears_the_old_scope() {
        let mut tracker = ScopeTracker::new(frn(10));
        tracker.resolve(&sample()).unwrap();
        let empty = Index::new(r"C:\");
        assert!(tracker.resolve(&empty).is_err());
        assert!(tracker.current_or_resolve(&empty).is_err());
    }

    #[test]
    fn a_file_is_not_a_scope_and_the_root_always_is() {
        assert!(ScopeTracker::new(frn(11)).resolve(&sample()).is_err());
        assert_eq!(ScopeTracker::new(ROOT).resolve(&sample()).unwrap(), Scope::Root);
        let mut t = ScopeTracker::new(frn(10));
        t.retarget(ROOT);
        assert_eq!(t.current_or_resolve(&sample()).unwrap(), Scope::Root);
    }
}
