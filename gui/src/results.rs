//! The result table data on the UI side, the sort rule and the result cap.

use std::collections::{HashMap, HashSet};

use lsplus::output::Item;

/// The table keeps at most this many matches (egui scrolls with f32). The count stays complete.
pub const RESULT_CAP: usize = 1_000_000;
/// Path, Size and Modified sorts work only up to this many matches.
pub const SORT_LIMIT: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Path,
    Size,
    Modified,
}

impl SortKey {
    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Path => "Path",
            Self::Size => "Size",
            Self::Modified => "Modified",
        }
    }

    /// `true` when the sort reads size or time.
    pub fn needs_meta(self) -> bool {
        matches!(self, Self::Size | Self::Modified)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub key: SortKey,
    pub ascending: bool,
}

impl Sort {
    /// A click on a header: the first click sorts ascending, the next one flips the direction.
    pub fn after_click(current: Option<Sort>, key: SortKey) -> Sort {
        match current {
            Some(s) if s.key == key => Sort { key, ascending: !s.ascending },
            _ => Sort { key, ascending: true },
        }
    }
}

/// Name sort has no limit. The other keys need the path or the metadata of every match.
pub fn sort_allowed(key: SortKey, matches: usize) -> bool {
    key == SortKey::Name || matches <= SORT_LIMIT
}

pub fn sort_limit_message(key: SortKey) -> String {
    format!("Sorting by {} works for {} matches or fewer", key.label(), crate::format::group_thousands(SORT_LIMIT as u64))
}

/// Keeps the first `cap` items and returns the count before the cut.
pub fn cap_results<T>(items: &mut Vec<T>, cap: usize) -> u64 {
    let total = items.len() as u64;
    items.truncate(cap);
    total
}

/// Sorts walk items. Only the first `RESULT_CAP` items are in the list.
pub fn sort_items(items: &mut [Item], sort: Sort) {
    match sort.key {
        SortKey::Name => items.sort_by_cached_key(|it| it.name().to_lowercase()),
        SortKey::Path => items.sort_by_cached_key(|it| (it.dir().to_lowercase(), it.name().to_lowercase())),
        SortKey::Size => items.sort_by_key(|it| it.file_size().unwrap_or(0)),
        SortKey::Modified => items.sort_by_key(|it| it.meta.map_or(0, |m| m.mtime)),
    }
    if !sort.ascending {
        items.reverse();
    }
}

/// The rows of the table. In walk mode the rows are all here. In MFT mode the worker owns the
/// matches, and this holds only the rows that it sent for the visible part.
#[derive(Default)]
pub struct Results {
    /// Version of the worker's match list. Rows of another version are stale.
    pub view: u64,
    /// All matches, also the ones past the cap.
    pub total: u64,
    /// Rows in the table.
    pub shown: usize,
    walk: bool,
    sorting: bool,
    items: Vec<Item>,
    rows: HashMap<usize, Item>,
    requested: HashSet<usize>,
}

impl Results {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Starts a result set of a walk or of a running index load. Items arrive with `push_items`.
    pub fn begin_walk(&mut self) {
        self.clear();
        self.walk = true;
    }

    pub fn push_items(&mut self, items: Vec<Item>, total: u64) {
        self.items.extend(items);
        self.shown = self.items.len();
        self.total = total;
    }

    /// Hands the walk items to a sort job. Rows show nothing until `restore_items`.
    pub fn take_items(&mut self) -> Vec<Item> {
        self.sorting = true;
        std::mem::take(&mut self.items)
    }

    pub fn restore_items(&mut self, items: Vec<Item>) {
        self.items = items;
        self.sorting = false;
    }

    pub fn is_sorting(&self) -> bool {
        self.sorting
    }

    /// `true` when the rows came in as items: from a walk, or from a running index load.
    pub fn holds_items(&self) -> bool {
        self.walk
    }

    /// The position of the item with this path (walk mode).
    pub fn position_of(&self, path: &str) -> Option<usize> {
        self.items.iter().position(|it| it.path == path)
    }

    /// A new match list from the worker. This drops the rows of the old one.
    pub fn set_view(&mut self, view: u64, total: u64, shown: usize) {
        self.walk = false;
        self.items.clear();
        self.view = view;
        self.total = total;
        self.shown = shown;
        self.rows.clear();
        self.requested.clear();
    }

    /// The same matches in another order.
    pub fn reorder(&mut self, view: u64) {
        self.view = view;
        self.rows.clear();
        self.requested.clear();
    }

    pub fn put_rows(&mut self, view: u64, rows: Vec<(usize, Item)>) {
        if view != self.view {
            return;
        }
        for (index, item) in rows {
            self.rows.insert(index, item);
        }
    }

    pub fn get(&self, index: usize) -> Option<&Item> {
        if self.walk {
            self.items.get(index)
        } else {
            self.rows.get(&index)
        }
    }

    /// The rows in `wanted` that the worker still has to send. Each is asked for only once.
    pub fn missing(&mut self, wanted: impl Iterator<Item = usize>) -> Vec<usize> {
        if self.walk {
            return Vec::new();
        }
        let mut missing = Vec::new();
        for index in wanted {
            if index < self.shown && !self.rows.contains_key(&index) && self.requested.insert(index) {
                missing.push(index);
            }
        }
        missing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsplus::index::attr;
    use lsplus::ntfs::meta::FileMeta;

    fn item(path: &str, attrs: u32, size: u64, mtime: i64) -> Item {
        Item::new(path.to_string(), attrs, Some(FileMeta { size, mtime }))
    }

    fn paths(r: &Results) -> Vec<&str> {
        (0..r.shown).filter_map(|i| r.get(i)).map(|it| it.path.as_str()).collect()
    }

    fn resort(r: &mut Results, sort: Sort) {
        let mut items = r.take_items();
        sort_items(&mut items, sort);
        r.restore_items(items);
    }

    fn walk_results() -> Results {
        let mut r = Results::default();
        r.begin_walk();
        r.push_items(
            vec![
                item(r"C:\b\Beta.txt", attr::ARCHIVE, 300, 20),
                item(r"C:\a\alpha.txt", attr::ARCHIVE, 100, 30),
                item(r"C:\c", attr::DIRECTORY, 0, 10),
            ],
            3,
        );
        r
    }

    #[test]
    fn name_sort_is_case_insensitive_and_flips() {
        let mut r = walk_results();
        resort(&mut r, Sort { key: SortKey::Name, ascending: true });
        assert_eq!(paths(&r), [r"C:\a\alpha.txt", r"C:\b\Beta.txt", r"C:\c"]);
        resort(&mut r, Sort { key: SortKey::Name, ascending: false });
        assert_eq!(paths(&r), [r"C:\c", r"C:\b\Beta.txt", r"C:\a\alpha.txt"]);
    }

    #[test]
    fn path_size_and_modified_sorts_use_their_column() {
        let mut r = walk_results();
        resort(&mut r, Sort { key: SortKey::Path, ascending: true });
        assert_eq!(paths(&r), [r"C:\c", r"C:\a\alpha.txt", r"C:\b\Beta.txt"], "the drive root sorts first");
        resort(&mut r, Sort { key: SortKey::Size, ascending: true });
        assert_eq!(paths(&r), [r"C:\c", r"C:\a\alpha.txt", r"C:\b\Beta.txt"], "a directory has no size");
        resort(&mut r, Sort { key: SortKey::Size, ascending: false });
        assert_eq!(paths(&r)[0], r"C:\b\Beta.txt");
        resort(&mut r, Sort { key: SortKey::Modified, ascending: true });
        assert_eq!(paths(&r), [r"C:\c", r"C:\b\Beta.txt", r"C:\a\alpha.txt"]);
    }

    #[test]
    fn items_are_hidden_while_a_sort_job_holds_them() {
        let mut r = walk_results();
        let items = r.take_items();
        assert!(r.is_sorting() && r.get(0).is_none() && r.shown == 3);
        r.restore_items(items);
        assert!(!r.is_sorting() && r.get(0).is_some());
        assert_eq!(r.position_of(r"C:\c"), Some(2));
        assert_eq!(r.position_of(r"C:
one"), None);
    }

    #[test]
    fn header_clicks_go_ascending_then_flip_and_a_new_column_starts_ascending() {
        let first = Sort::after_click(None, SortKey::Size);
        assert_eq!(first, Sort { key: SortKey::Size, ascending: true });
        let second = Sort::after_click(Some(first), SortKey::Size);
        assert!(!second.ascending);
        assert!(Sort::after_click(Some(second), SortKey::Size).ascending);
        assert_eq!(Sort::after_click(Some(second), SortKey::Path), Sort { key: SortKey::Path, ascending: true });
    }

    #[test]
    fn sort_limit_applies_to_all_keys_but_name() {
        assert!(sort_allowed(SortKey::Name, 5_000_000));
        for key in [SortKey::Path, SortKey::Size, SortKey::Modified] {
            assert!(sort_allowed(key, SORT_LIMIT));
            assert!(!sort_allowed(key, SORT_LIMIT + 1), "{key:?}");
        }
        assert_eq!(sort_limit_message(SortKey::Size), "Sorting by Size works for 100,000 matches or fewer");
    }

    #[test]
    fn the_cap_keeps_the_first_matches_and_reports_the_full_count() {
        let mut v: Vec<u32> = (0..10).collect();
        assert_eq!(cap_results(&mut v, 4), 10);
        assert_eq!(v, [0, 1, 2, 3]);
        let mut small = vec![1, 2];
        assert_eq!(cap_results(&mut small, RESULT_CAP), 2);
        assert_eq!(small, [1, 2]);
        let mut big: Vec<u32> = vec![0; RESULT_CAP + 5];
        assert_eq!(cap_results(&mut big, RESULT_CAP), RESULT_CAP as u64 + 5, "the count stays complete");
        assert_eq!(big.len(), RESULT_CAP, "the table keeps the cap");
    }

    #[test]
    fn missing_rows_are_asked_for_once_and_only_inside_the_table() {
        let mut r = Results::default();
        r.set_view(7, 50, 20);
        assert_eq!(r.missing([0, 1, 2, 25].into_iter()), [0, 1, 2], "row 25 is past the end");
        assert!(r.missing([1, 2].into_iter()).is_empty(), "already requested");
        r.put_rows(7, vec![(1, item(r"C:\x", attr::ARCHIVE, 1, 1))]);
        assert!(r.get(1).is_some() && r.get(0).is_none());
        r.put_rows(6, vec![(0, item(r"C:\stale", attr::ARCHIVE, 1, 1))]);
        assert!(r.get(0).is_none(), "rows of an old view are dropped");
        r.reorder(8);
        assert!(r.get(1).is_none());
        assert_eq!(r.missing([1].into_iter()), [1], "a new view asks again");
    }
}
