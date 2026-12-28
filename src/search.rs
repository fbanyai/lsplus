//! Name search over an in-memory index, for the CLI and for callers that keep an index alive.

use std::sync::atomic::{AtomicBool, Ordering};

use rayon::prelude::*;

use crate::filter::Filter;
use crate::index::{Index, PathResolver, Scope, ScopeFilter};

/// Entries checked between two looks at the cancel flag.
const CANCEL_CHECK_EVERY: usize = 4_096;

/// The live entries that pass the attribute, extension and name checks of `filter`, in index order.
/// With `full_path`, the name check is left to the caller.
pub fn name_candidates(index: &Index, filter: &Filter) -> Vec<u32> {
    // The name checks need no shared state, so they run in parallel. `collect` keeps the order.
    (0..index.len() as u32)
        .into_par_iter()
        .filter(|&i| is_candidate(index, filter, i))
        .collect()
}

/// `true` when entry `i` is live and passes the attribute, extension and name checks.
pub(crate) fn is_candidate(index: &Index, filter: &Filter, i: u32) -> bool {
    let name = index.name(i);
    index.is_live(i) && filter.match_attrs(index.attrs(i)) && filter.match_ext(name) && filter.match_name(name)
}

/// The entries below `scope` that match `filter`, in index order. This does not check size or
/// time, because they need metadata. Returns `None` when `cancel` is set during the search.
pub fn matches(index: &Index, filter: &Filter, scope: Scope, cancel: &AtomicBool) -> Option<Vec<u32>> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    scan(index, filter, scope, name_candidates(index, filter), || cancel.load(Ordering::Relaxed))
}

/// The scope, depth and full path checks on `candidates`. `cancelled` is called every
/// `CANCEL_CHECK_EVERY` entries.
pub(crate) fn scan(index: &Index, filter: &Filter, scope: Scope, candidates: Vec<u32>, cancelled: impl Fn() -> bool) -> Option<Vec<u32>> {
    let mut scope_filter = ScopeFilter::new(index, scope, filter.include_hidden);
    let mut resolver = PathResolver::new(index);
    let mut path = String::new();
    let mut found = Vec::new();
    for (n, i) in candidates.into_iter().enumerate() {
        if n % CANCEL_CHECK_EVERY == 0 && cancelled() {
            return None;
        }
        match scope_filter.depth(i) {
            Some(d) if d <= filter.max_depth => {}
            _ => continue,
        }
        if filter.full_path {
            resolver.full_path(i, &mut path);
            if !filter.matcher.is_match(&path) {
                continue;
            }
        }
        found.push(i);
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::{compile_pattern, EntryType};
    use crate::index::attr;

    const DIR: u32 = attr::DIRECTORY;
    const FILE: u32 = attr::ARCHIVE;

    fn frn(rec: u64) -> u64 {
        (1 << 48) | rec
    }

    const ROOT: u64 = (5 << 48) | 5;

    /// Index 0 `src`, 1 `src\main.rs`, 2 `src\deep`, 3 `src\deep\leaf.rs`, 4 `top.rs`,
    /// 5 `.hid` (hidden dir), 6 `.hid\secret.rs`, 7 `gone.rs` (removed).
    fn sample() -> Index {
        let mut x = Index::new(r"C:\");
        x.push(frn(10), ROOT, DIR, "src").unwrap();
        x.push(frn(11), frn(10), FILE, "main.rs").unwrap();
        x.push(frn(12), frn(10), DIR, "deep").unwrap();
        x.push(frn(13), frn(12), FILE, "leaf.rs").unwrap();
        x.push(frn(14), ROOT, FILE, "top.rs").unwrap();
        x.push(frn(15), ROOT, DIR | attr::HIDDEN, ".hid").unwrap();
        x.push(frn(16), frn(15), FILE, "secret.rs").unwrap();
        x.push(frn(17), ROOT, FILE, "gone.rs").unwrap();
        x.link();
        assert!(x.remove(frn(17)));
        x
    }

    fn filter(pattern: Option<&str>, max_depth: u32) -> Filter {
        Filter { matcher: compile_pattern(pattern, false, false, false).unwrap(), max_depth, ..Filter::default() }
    }

    fn names(index: &Index, ids: &[u32]) -> Vec<String> {
        ids.iter().map(|&i| index.name(i).to_string()).collect()
    }

    fn run(index: &Index, f: &Filter, scope: Scope) -> Vec<String> {
        names(index, &matches(index, f, scope, &AtomicBool::new(false)).unwrap())
    }

    #[test]
    fn root_scope_respects_max_depth() {
        let x = sample();
        assert_eq!(run(&x, &filter(Some(".rs"), 1), Scope::Root), ["top.rs"]);
        assert_eq!(run(&x, &filter(Some(".rs"), 2), Scope::Root), ["main.rs", "top.rs"]);
        assert_eq!(run(&x, &filter(Some(".rs"), u32::MAX), Scope::Root), ["main.rs", "leaf.rs", "top.rs"]);
        assert!(run(&x, &filter(Some(".rs"), 0), Scope::Root).is_empty());
    }

    #[test]
    fn dir_scope_limits_to_the_subtree() {
        let x = sample();
        let src = x.find(frn(10)).unwrap();
        assert_eq!(run(&x, &filter(Some(".rs"), 1), Scope::Dir(src)), ["main.rs"]);
        assert_eq!(run(&x, &filter(Some(".rs"), u32::MAX), Scope::Dir(src)), ["main.rs", "leaf.rs"]);
        assert_eq!(run(&x, &filter(None, u32::MAX), Scope::Dir(src)), ["main.rs", "deep", "leaf.rs"]);
    }

    #[test]
    fn hidden_directories_and_dead_entries_are_excluded() {
        let x = sample();
        let all = filter(Some("secret"), u32::MAX);
        assert!(run(&x, &all, Scope::Root).is_empty(), "content of a hidden directory");
        let shown = Filter { include_hidden: true, ..filter(Some("secret"), u32::MAX) };
        assert_eq!(run(&x, &shown, Scope::Root), ["secret.rs"]);
        assert!(run(&x, &filter(Some("gone"), u32::MAX), Scope::Root).is_empty(), "a removed entry");
    }

    #[test]
    fn type_filter_applies() {
        let x = sample();
        let dirs = Filter { types: vec![EntryType::Dir], ..filter(None, u32::MAX) };
        assert_eq!(run(&x, &dirs, Scope::Root), ["src", "deep"]);
    }

    #[test]
    fn full_path_matches_the_path_not_the_name() {
        let x = sample();
        let by_name = filter(Some(r"deep\leaf"), u32::MAX);
        assert!(run(&x, &by_name, Scope::Root).is_empty(), "the name has no backslash");
        let by_path = Filter { full_path: true, ..filter(Some(r"deep\leaf"), u32::MAX) };
        assert_eq!(run(&x, &by_path, Scope::Root), ["leaf.rs"]);
        let by_dir = Filter { full_path: true, ..filter(Some(r"c:\src\"), u32::MAX) };
        assert_eq!(run(&x, &by_dir, Scope::Root), ["main.rs", "deep", "leaf.rs"]);
    }

    #[test]
    fn a_set_cancel_flag_gives_none() {
        let x = sample();
        assert_eq!(matches(&x, &filter(None, 1), Scope::Root, &AtomicBool::new(true)), None);
    }

    #[test]
    fn cancel_is_checked_while_scanning() {
        let mut x = Index::new(r"C:\");
        let total = CANCEL_CHECK_EVERY * 3;
        for n in 0..total as u64 {
            x.push(frn(100 + n), ROOT, FILE, &format!("f{n}.txt")).unwrap();
        }
        x.link();
        let all: Vec<u32> = (0..total as u32).collect();
        let f = filter(None, 1);
        let calls = std::cell::Cell::new(0usize);
        // Not cancelled: the check runs every CANCEL_CHECK_EVERY entries, and all entries pass.
        let done = scan(&x, &f, Scope::Root, all.clone(), || {
            calls.set(calls.get() + 1);
            false
        });
        assert_eq!(done.map(|v| v.len()), Some(total));
        assert_eq!(calls.get(), 3);
        // Cancelled at the second check: the scan stops there, not at the start or the end.
        calls.set(0);
        let stopped = scan(&x, &f, Scope::Root, all, || {
            calls.set(calls.get() + 1);
            calls.get() == 2
        });
        assert_eq!(stopped, None);
        assert_eq!(calls.get(), 2);
        assert_eq!(matches(&x, &f, Scope::Root, &AtomicBool::new(false)).map(|v| v.len()), Some(total));
    }
}
