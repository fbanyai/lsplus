//! Finds matches while the volume scan still adds entries to the index.
//!
//! The MFT order puts no parent before its children, so an entry can arrive before one of its
//! directories. Such an entry waits for the missing record. An entry whose parent chain is broken
//! (an orphan) is settled only after the scan, on the linked index: see `unresolved`.

use std::collections::HashMap;

use rayon::prelude::*;

use crate::filter::{is_hidden, Filter};
use crate::index::{attr, record_number, Index, MAX_CHAIN, ROOT_RECORD};
use crate::output::join_display;
use crate::search::is_candidate;

/// Entries whose names are checked in one parallel batch.
const STEP: usize = 8_192;

/// Where a directory is, relative to the scope.
enum Place {
    /// Below the scope, at this depth and relative path. The scope itself is not stored.
    In { depth: u32, rel: Box<str> },
    /// Outside the scope, or in a hidden subtree that the filter skips.
    Out,
}

/// The directory that holds an entry.
enum Holder {
    Scope,
    /// The volume root, when the scope is below it.
    Outside,
    /// An entry number with a value in `LiveSearch::dirs`.
    Dir(u32),
}

/// Why the parent chain of an entry does not reach the scope or the root.
enum Gap {
    /// The scan has not reached this MFT record yet.
    Missing(u64),
    /// A parent is not a directory, has another sequence number, or is part of a cycle.
    Broken,
}

/// One search over a growing index. It gives the same entries as `search::matches` on the
/// complete index, but in the order in which their paths become known.
pub struct LiveSearch {
    scope_frn: u64,
    /// The full path of the scope directory.
    scope_path: String,
    /// The first entry that was not looked at.
    next: usize,
    dirs: HashMap<u32, Place>,
    /// File reference numbers of entries that wait, by the missing MFT record.
    waiting: HashMap<u64, Vec<u64>>,
    broken: Vec<u64>,
}

impl LiveSearch {
    pub fn new(scope_frn: u64, scope_path: impl Into<String>) -> Self {
        Self {
            scope_frn,
            scope_path: scope_path.into(),
            next: 0,
            dirs: HashMap::new(),
            waiting: HashMap::new(),
            broken: Vec::new(),
        }
    }

    /// Looks at the entries that were added since the last call. `found` gets each match and its
    /// path relative to the scope; it returns `false` to stop the search for good. Size and time
    /// are not checked.
    pub fn advance(&mut self, index: &Index, filter: &Filter, found: &mut dyn FnMut(u32, &str) -> bool) -> bool {
        while self.next < index.len() {
            let end = (self.next + STEP).min(index.len());
            let mut ready: Vec<u32> = Vec::new();
            if !self.waiting.is_empty() {
                for i in self.next..end {
                    if let Some(frns) = self.waiting.remove(&record_number(index.frn(i as u32))) {
                        ready.extend(frns.into_iter().filter_map(|frn| index.find(frn)));
                    }
                }
            }
            let fresh: Vec<u32> = (self.next as u32..end as u32)
                .into_par_iter()
                .filter(|&i| record_number(index.frn(i)) != ROOT_RECORD && is_candidate(index, filter, i))
                .collect();
            self.next = end;
            for i in ready.into_iter().chain(fresh) {
                match self.check(index, filter, i) {
                    Ok(Some(rel)) => {
                        if !found(i, &rel) {
                            return false;
                        }
                    }
                    Ok(None) => {}
                    Err(Gap::Missing(record)) => self.waiting.entry(record).or_default().push(index.frn(i)),
                    Err(Gap::Broken) => self.broken.push(index.frn(i)),
                }
            }
        }
        true
    }

    /// The candidates that `advance` could not place, as entries of the complete, linked index,
    /// in index order. The caller checks their scope, depth and path.
    pub fn unresolved(self, index: &Index) -> Vec<u32> {
        let mut ids: Vec<u32> =
            self.waiting.into_values().flatten().chain(self.broken).filter_map(|frn| index.find(frn)).collect();
        ids.sort_unstable();
        ids
    }

    /// The relative path of candidate `i` when it is a match.
    fn check(&mut self, index: &Index, filter: &Filter, i: u32) -> Result<Option<String>, Gap> {
        let (depth, dir) = match self.holder(index, filter, index.parent_frn(i))? {
            Holder::Outside => return Ok(None),
            Holder::Scope => (0, ""),
            Holder::Dir(d) => match self.dirs.get(&d) {
                Some(Place::In { depth, rel }) => (*depth, &**rel),
                _ => return Ok(None),
            },
        };
        if depth >= filter.max_depth {
            return Ok(None);
        }
        let rel = join_display(dir, index.name(i));
        let excluded = filter.full_path && !filter.matcher.is_match(&join_display(&self.scope_path, &rel));
        Ok((!excluded).then_some(rel))
    }

    /// Follows the parents from `frn` up to a known place, and stores the place of each
    /// directory on the way.
    fn holder(&mut self, index: &Index, filter: &Filter, frn: u64) -> Result<Holder, Gap> {
        let mut chain: Vec<u32> = Vec::new();
        let mut cur = frn;
        let top = loop {
            if cur == self.scope_frn {
                break Holder::Scope;
            }
            let record = record_number(cur);
            if record == ROOT_RECORD {
                break if record_number(self.scope_frn) == ROOT_RECORD { Holder::Scope } else { Holder::Outside };
            }
            let Some(d) = index.find(cur) else {
                return Err(if index.has_record(record) { Gap::Broken } else { Gap::Missing(record) });
            };
            if self.dirs.contains_key(&d) {
                break Holder::Dir(d);
            }
            if index.attrs(d) & attr::DIRECTORY == 0 || chain.len() >= MAX_CHAIN || chain.contains(&d) {
                return Err(Gap::Broken);
            }
            chain.push(d);
            cur = index.parent_frn(d);
        };
        let mut holder = top;
        for d in chain.into_iter().rev() {
            let above = match holder {
                Holder::Scope => Some((0, "")),
                Holder::Outside => None,
                Holder::Dir(p) => match self.dirs.get(&p) {
                    Some(Place::In { depth, rel }) => Some((*depth, &**rel)),
                    _ => None,
                },
            };
            let place = match above {
                Some((depth, rel)) if filter.include_hidden || !is_hidden(index.attrs(d)) => {
                    Place::In { depth: depth + 1, rel: join_display(rel, index.name(d)).into_boxed_str() }
                }
                _ => Place::Out,
            };
            self.dirs.insert(d, place);
            holder = Holder::Dir(d);
        }
        Ok(holder)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::filter::compile_pattern;
    use crate::index::PathResolver;
    use crate::search;

    const DIR: u32 = attr::DIRECTORY;
    const FILE: u32 = attr::ARCHIVE;
    const ROOT: u64 = (5 << 48) | 5;

    fn frn(rec: u64) -> u64 {
        (1 << 48) | rec
    }

    type Entry = (u64, u64, u32, &'static str);

    /// Children before their parents, a hidden folder, orphans of each kind and a cycle.
    fn entries() -> Vec<Entry> {
        vec![
            (ROOT, ROOT, DIR, "."),
            (frn(10), frn(40), FILE, "early.rs"),       // two missing parents: 40, then 50
            (frn(11), ROOT, FILE, "top.rs"),
            (frn(12), frn(60), FILE, "secret.rs"),      // in a hidden folder that comes later
            (frn(13), frn(999), FILE, "lost.rs"),       // the parent never comes
            (frn(14), (2 << 48) | 50, FILE, "stale.rs"), // wrong sequence number of 50
            (frn(15), frn(11), FILE, "child.rs"),       // the parent is a file
            (frn(20), frn(21), DIR, "loop_a.rs"),
            (frn(21), frn(20), DIR, "loop_b.rs"),
            (frn(40), frn(50), DIR, "deep"),
            (frn(50), ROOT, DIR, "src"),
            (frn(51), frn(50), FILE, "main.rs"),
            (frn(60), frn(50), DIR | attr::HIDDEN, "hid"),
            (frn(61), frn(40), FILE, "late.rs"),
            (frn(62), frn(50), FILE, "notes.txt"),
        ]
    }

    fn filter(pattern: Option<&str>) -> Filter {
        Filter { matcher: compile_pattern(pattern, false, false, false).unwrap(), max_depth: u32::MAX, ..Filter::default() }
    }

    fn full_path(index: &Index, i: u32) -> String {
        let mut path = String::new();
        PathResolver::new(index).full_path(i, &mut path);
        path
    }

    /// The paths found during a scan that looks after every `every` entries, and the paths that
    /// are settled only after it.
    fn scan(entries: &[Entry], scope: (u64, &str), filter: &Filter, every: usize) -> (Vec<String>, Vec<String>) {
        let mut index = Index::new(r"C:\");
        let mut live = LiveSearch::new(scope.0, scope.1);
        let mut found = Vec::new();
        for (n, &(id, parent, attrs, name)) in entries.iter().enumerate() {
            let i = index.push(id, parent, attrs, name).unwrap();
            index.map_entry(i);
            if (n + 1) % every == 0 {
                live.advance(&index, filter, &mut |_, rel| {
                    found.push(join_display(scope.1, rel));
                    true
                });
            }
        }
        live.advance(&index, filter, &mut |_, rel| {
            found.push(join_display(scope.1, rel));
            true
        });
        index.link();
        let rest = live.unresolved(&index);
        let rest = match index.scope_for(scope.0) {
            Some(s) => search::scan(&index, filter, s, rest, || false).unwrap(),
            None => Vec::new(),
        };
        (found, rest.into_iter().map(|i| full_path(&index, i)).collect())
    }

    /// The paths of the search on the complete index.
    fn reference(entries: &[Entry], scope: u64, filter: &Filter) -> Vec<String> {
        let mut index = Index::new(r"C:\");
        for &(id, parent, attrs, name) in entries {
            index.push(id, parent, attrs, name).unwrap();
        }
        index.link();
        let ids = search::matches(&index, filter, index.scope_for(scope).unwrap(), &AtomicBool::new(false)).unwrap();
        let mut paths: Vec<String> = ids.into_iter().map(|i| full_path(&index, i)).collect();
        paths.sort();
        paths
    }

    #[test]
    fn it_finds_the_same_entries_as_the_search_on_the_complete_index() {
        let filters = [
            filter(None),
            filter(Some(".rs")),
            Filter { include_hidden: true, ..filter(Some(".rs")) },
            Filter { max_depth: 1, ..filter(None) },
            Filter { max_depth: 2, ..filter(None) },
            Filter { max_depth: 0, ..filter(None) },
            Filter { full_path: true, ..filter(Some(r"src\deep")) },
            Filter { full_path: true, include_hidden: true, ..filter(Some(r"c:\src\hid")) },
        ];
        let scopes = [(ROOT, r"C:\"), (frn(50), r"C:\src"), (frn(40), r"C:\src\deep"), (frn(60), r"C:\src\hid")];
        let forward = entries();
        let backward: Vec<Entry> = entries().into_iter().rev().collect();
        for order in [&forward, &backward] {
            for (f, filter) in filters.iter().enumerate() {
                for scope in scopes {
                    for every in [1, 3, 100] {
                        let (mut all, rest) = scan(order, scope, filter, every);
                        all.extend(rest);
                        all.sort();
                        assert_eq!(all, reference(order, scope.0, filter), "filter {f}, scope {}, every {every}", scope.1);
                    }
                }
            }
        }
    }

    #[test]
    fn a_match_is_found_as_soon_as_its_last_folder_arrives() {
        let filter = filter(Some("early"));
        let mut index = Index::new(r"C:\");
        let mut live = LiveSearch::new(ROOT, r"C:\");
        let mut found = Vec::new();
        for (id, parent, attrs, name, want) in [
            (frn(10), frn(40), FILE, "early.rs", 0),
            (frn(40), frn(50), DIR, "deep", 0),
            (frn(50), ROOT, DIR, "src", 1),
            (frn(51), frn(50), FILE, "main.rs", 1),
        ] {
            let i = index.push(id, parent, attrs, name).unwrap();
            index.map_entry(i);
            live.advance(&index, &filter, &mut |i, rel| {
                found.push((i, rel.to_string()));
                true
            });
            assert_eq!(found.len(), want, "after {name}");
        }
        assert_eq!(found, [(0, r"src\deep\early.rs".to_string())]);
    }

    #[test]
    fn a_scope_needs_only_the_folders_below_it() {
        // The parent of the scope (record 50) never arrives, and the match is known anyway.
        let entries = [(frn(40), frn(50), DIR, "deep"), (frn(10), frn(40), FILE, "early.rs")];
        let (found, _) = scan(&entries, (frn(40), r"C:\src\deep"), &filter(None), 1);
        assert_eq!(found, [r"C:\src\deep\early.rs"]);
    }

    #[test]
    fn orphans_wait_for_the_end_of_the_scan() {
        let (found, rest) = scan(&entries(), (ROOT, r"C:\"), &filter(Some(".rs")), 1);
        assert!(!found.iter().any(|p| p.contains("lost") || p.contains("stale") || p.contains("child")), "{found:?}");
        assert_eq!(rest, [r"C:\<orphan>\lost.rs", r"C:\<orphan>\stale.rs", r"C:\<orphan>\child.rs"]);
    }

    #[test]
    fn a_new_search_can_start_in_the_middle_of_the_scan_and_can_stop() {
        let mut index = Index::new(r"C:\");
        for n in 0..(STEP as u64 * 2 + 10) {
            let i = index.push(frn(100 + n), ROOT, FILE, &format!("f{n}.txt")).unwrap();
            index.map_entry(i);
        }
        let mut count = 0;
        assert!(LiveSearch::new(ROOT, r"C:\").advance(&index, &filter(None), &mut |_, _| {
            count += 1;
            true
        }));
        assert_eq!(count, index.len(), "the entries before the start of the search are included");
        let mut count = 0;
        assert!(!LiveSearch::new(ROOT, r"C:\").advance(&index, &filter(None), &mut |_, _| {
            count += 1;
            count < 3
        }));
        assert_eq!(count, 3);
    }
}
