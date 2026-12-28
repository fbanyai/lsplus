//! Finds matches while the volume scan still adds entries to the index.
//!
//! The MFT order puts no parent before its children, so an entry can arrive before one of its
//! directories. Then `Folders` asks the file system for the missing directory. Such an answer can
//! be out of date when the scan reaches the record, so it may only show a match early. An entry
//! that is no match with it, or that has no answer, waits for the missing record. An entry whose
//! parent chain is broken (an orphan) is settled only after the scan, on the linked index: see
//! `unresolved`.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rayon::prelude::*;

use crate::filter::{is_hidden, Filter};
use crate::index::{attr, record_number, Index, MAX_CHAIN, ROOT_RECORD};
use crate::ntfs::meta::{Folder, FolderSource};
use crate::output::join_display;
use crate::search::is_candidate;

/// Entries whose names are checked in one parallel batch.
const STEP: usize = 8_192;

/// Lookup time that is free at the start of a scan. One lookup takes about 0.1 to 0.2 ms on an
/// SSD. On a hard disk it can take 10 ms, and this is still enough for a first parent chain.
const LOOKUP_BURST: Duration = Duration::from_millis(100);

/// After the burst, lookups may use one part in this many of the time since the start. So a
/// search that matches almost everything makes the scan about 5% longer, not several times longer.
/// The upper folders are the parents of most entries: the first lookups find them, and all later
/// entries use the stored answers.
const LOOKUP_SHARE: u32 = 20;

/// The first MFT record that is not reserved for NTFS itself. An entry below a reserved record
/// other than the root is an orphan when the scan does not return that record, so a lookup must
/// not give it a folder.
const FIRST_USER_RECORD: u64 = 24;

/// Folders that the scan has not reached, as the file system knows them now. They never go into
/// the index. One value serves all searches of one scan: it asks for each folder at most once and
/// it limits the total time.
pub struct Folders<'a> {
    source: Option<&'a dyn FolderSource>,
    /// The answers by file reference number. `None`: there is no usable answer.
    answers: HashMap<u64, Option<Rc<Folder>>>,
    /// The folders with a usable answer whose record the scan had not reached at the last look.
    unread: Vec<u64>,
    /// How many scan records were different from the answer.
    changed: usize,
    started: Instant,
    spent: Duration,
}

impl<'a> Folders<'a> {
    /// The time limit counts from now. Without a source, no folder has an answer.
    pub fn new(source: Option<&'a dyn FolderSource>) -> Self {
        Self { source, answers: HashMap::new(), unread: Vec::new(), changed: 0, started: Instant::now(), spent: Duration::ZERO }
    }

    /// The number of folders that were asked for, and the time that this took.
    pub fn cost(&self) -> (usize, Duration) {
        (self.answers.len(), self.spent)
    }

    /// Compares the answers with the scan records that arrived since the last call. The time limit
    /// keeps `unread` short, and each answer is compared one time.
    fn compare(&mut self, index: &Index) {
        let Self { answers, unread, changed, .. } = self;
        unread.retain(|frn| {
            if !index.has_record(record_number(*frn)) {
                return true;
            }
            let answer = answers.get(frn).and_then(Option::as_ref);
            let same = answer.zip(index.find(*frn)).is_some_and(|(folder, i)| {
                folder.parent == index.parent_frn(i)
                    && folder.name == index.name(i)
                    && index.attrs(i) & attr::DIRECTORY != 0
                    && is_hidden(folder.attrs) == is_hidden(index.attrs(i))
            });
            *changed += usize::from(!same);
            false
        });
    }

    /// The directory with exactly this file reference number. `None` also when the time limit is
    /// reached; a later call can then ask again.
    fn get(&mut self, frn: u64) -> Option<Rc<Folder>> {
        if let Some(answer) = self.answers.get(&frn) {
            return answer.clone();
        }
        let source = self.source?;
        if record_number(frn) < FIRST_USER_RECORD || self.spent > LOOKUP_BURST + self.started.elapsed() / LOOKUP_SHARE {
            return None;
        }
        let t = Instant::now();
        let answer = source.folder(frn).filter(|f| f.frn == frn && f.attrs & attr::DIRECTORY != 0).map(Rc::new);
        self.spent += t.elapsed();
        if answer.is_some() {
            self.unread.push(frn);
        }
        self.answers.insert(frn, answer.clone());
        answer
    }
}

/// Where a directory is, relative to the scope.
#[derive(Clone)]
enum Place {
    /// The scope (depth 0, empty path) or below it, at this depth and relative path.
    In { depth: u32, rel: Rc<str> },
    /// Outside the scope, or in a hidden subtree that the filter skips.
    Out,
}

/// The place of a directory when at least one folder of its chain comes from a lookup.
struct EarlyPlace {
    place: Place,
    /// The nearest MFT record of the chain that the scan had not reached. When it arrives, this
    /// place is not used any more.
    missing: u64,
}

/// One directory of a parent chain.
enum Link {
    /// An entry number.
    Read(u32),
    LookedUp(Rc<Folder>),
}

/// Why an entry has no final answer yet.
enum Gap {
    /// The scan has not reached this MFT record yet.
    Missing(u64),
    /// A parent is not a directory, has another sequence number, or is part of a cycle.
    Broken,
}

/// One search over a growing index. While the volume does not change, it gives the same entries
/// as `search::matches` on the complete index, but in the order in which their paths become known.
///
/// Each candidate is given at most once. When a folder changes between its lookup and its scan
/// record, the matches found before the record keep the path of the lookup, and the later ones
/// get the path of the record. No match is lost, because a lookup never excludes an entry.
pub struct LiveSearch {
    scope_frn: u64,
    /// The full path of the scope directory.
    scope_path: String,
    /// The place of the scope directory itself.
    scope: Place,
    /// The first entry that was not looked at.
    next: usize,
    /// Final places, from scan records only, by entry number.
    dirs: HashMap<u32, Place>,
    /// Places that depend on a lookup, by file reference number.
    early: HashMap<u64, EarlyPlace>,
    /// `Folders::changed` when `early` was last checked.
    changed: usize,
    /// File reference numbers of entries that wait, by the missing MFT record.
    waiting: HashMap<u64, Vec<u64>>,
    broken: Vec<u64>,
}

impl LiveSearch {
    pub fn new(scope_frn: u64, scope_path: impl Into<String>) -> Self {
        Self {
            scope_frn,
            scope_path: scope_path.into(),
            scope: Place::In { depth: 0, rel: Rc::from("") },
            next: 0,
            dirs: HashMap::new(),
            early: HashMap::new(),
            changed: 0,
            waiting: HashMap::new(),
            broken: Vec::new(),
        }
    }

    /// Looks at the entries that were added since the last call. `found` gets each match and its
    /// path relative to the scope; it returns `false` to stop the search for good. Size and time
    /// are not checked.
    pub fn advance(
        &mut self,
        index: &Index,
        filter: &Filter,
        folders: &mut Folders<'_>,
        found: &mut dyn FnMut(u32, &str) -> bool,
    ) -> bool {
        folders.compare(index);
        if self.changed != folders.changed {
            // Any of these places can be below a folder that changed after its lookup. This is
            // rare, and the stored answers make the places again without a new lookup.
            self.early.clear();
            self.changed = folders.changed;
        }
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
                match self.check(index, filter, folders, i) {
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
    fn check(&mut self, index: &Index, filter: &Filter, folders: &mut Folders<'_>, i: u32) -> Result<Option<String>, Gap> {
        let (place, missing) = self.place(index, filter, folders, index.parent_frn(i))?;
        if let Place::In { depth, rel } = place {
            if depth < filter.max_depth {
                let rel = join_display(&rel, index.name(i));
                if !filter.full_path || filter.matcher.is_match(&join_display(&self.scope_path, &rel)) {
                    return Ok(Some(rel));
                }
            }
        }
        // A looked-up folder can still change before the scan reaches it, so its record decides.
        missing.map_or(Ok(None), |record| Err(Gap::Missing(record)))
    }

    /// The stored place of directory `frn`, in the form that `place` returns. `entry` is its entry
    /// number when the scan has reached it.
    fn known(&mut self, index: &Index, frn: u64, entry: Option<u32>) -> Option<(Place, Option<u64>)> {
        if let Some(place) = entry.and_then(|d| self.dirs.get(&d)) {
            return Some((place.clone(), None));
        }
        let early = self.early.get(&frn)?;
        if index.has_record(early.missing) {
            self.early.remove(&frn);
            return None;
        }
        Some((early.place.clone(), Some(early.missing)))
    }

    /// Follows the parents from directory `frn` up to a known place, and stores the place of each
    /// directory on the way. The second value is `None` when the place is final. Else it is the
    /// nearest record that the scan has not reached.
    fn place(
        &mut self,
        index: &Index,
        filter: &Filter,
        folders: &mut Folders<'_>,
        frn: u64,
    ) -> Result<(Place, Option<u64>), Gap> {
        let mut chain: Vec<(u64, Link)> = Vec::new();
        let mut nearest: Option<u64> = None;
        let mut cur = frn;
        let (mut place, mut missing) = loop {
            if cur == self.scope_frn {
                break (self.scope.clone(), None);
            }
            let record = record_number(cur);
            if record == ROOT_RECORD {
                let in_scope = record_number(self.scope_frn) == ROOT_RECORD;
                break (if in_scope { self.scope.clone() } else { Place::Out }, None);
            }
            let entry = index.find(cur);
            if let Some(known) = self.known(index, cur, entry) {
                break known;
            }
            let (link, parent, attrs) = match entry {
                Some(d) => (Link::Read(d), index.parent_frn(d), index.attrs(d)),
                None if index.has_record(record) => return Err(nearest.map_or(Gap::Broken, Gap::Missing)),
                None => {
                    let nearest = *nearest.get_or_insert(record);
                    let folder = folders.get(cur).ok_or(Gap::Missing(nearest))?;
                    let (parent, attrs) = (folder.parent, folder.attrs);
                    (Link::LookedUp(folder), parent, attrs)
                }
            };
            if attrs & attr::DIRECTORY == 0 || chain.len() >= MAX_CHAIN || chain.iter().any(|&(f, _)| f == cur) {
                return Err(nearest.map_or(Gap::Broken, Gap::Missing));
            }
            chain.push((cur, link));
            // Nothing below a hidden directory can match, so its parents do not matter.
            if !filter.include_hidden && is_hidden(attrs) {
                break (Place::Out, None);
            }
            cur = parent;
        };
        for (frn, link) in chain.into_iter().rev() {
            if let Link::LookedUp(_) = link {
                missing = Some(record_number(frn));
            }
            if let Place::In { depth, rel } = &place {
                let name = match &link {
                    Link::Read(d) => index.name(*d),
                    Link::LookedUp(folder) => &folder.name,
                };
                place = Place::In { depth: depth + 1, rel: join_display(rel, name).into() };
            }
            if let Some(missing) = missing {
                self.early.insert(frn, EarlyPlace { place: place.clone(), missing });
            } else if let Link::Read(d) = link {
                self.dirs.insert(d, place.clone());
            }
        }
        Ok((place, missing))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::filter::compile_pattern;
    use crate::index::{PathResolver, Scope, ORPHAN_DIR};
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
        scan_with(entries, scope, filter, every, None)
    }

    fn scan_with(entries: &[Entry], scope: (u64, &str), filter: &Filter, every: usize, source: Option<&dyn FolderSource>) -> (Vec<String>, Vec<String>) {
        let mut index = Index::new(r"C:\");
        let mut live = LiveSearch::new(scope.0, scope.1);
        let mut folders = Folders::new(source);
        let mut found = Vec::new();
        for (n, &(id, parent, attrs, name)) in entries.iter().enumerate() {
            let i = index.push(id, parent, attrs, name).unwrap();
            index.map_entry(i);
            if (n + 1) % every == 0 {
                live.advance(&index, filter, &mut folders, &mut |_, rel| {
                    found.push(join_display(scope.1, rel));
                    true
                });
            }
        }
        live.advance(&index, filter, &mut folders, &mut |_, rel| {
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

    /// The path of directory `scope` in the complete index.
    fn scope_path(entries: &[Entry], scope: u64) -> String {
        let mut index = Index::new(r"C:\");
        for &(id, parent, attrs, name) in entries {
            index.push(id, parent, attrs, name).unwrap();
        }
        index.link();
        match index.scope_for(scope).unwrap() {
            Scope::Root => index.root().to_string(),
            Scope::Dir(d) => PathResolver::new(&index).dir_path(d).to_string(),
        }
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
            live.advance(&index, &filter, &mut Folders::new(None), &mut |i, rel| {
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
        assert!(LiveSearch::new(ROOT, r"C:\").advance(&index, &filter(None), &mut Folders::new(None), &mut |_, _| {
            count += 1;
            true
        }));
        assert_eq!(count, index.len(), "the entries before the start of the search are included");
        let mut count = 0;
        assert!(!LiveSearch::new(ROOT, r"C:\").advance(&index, &filter(None), &mut Folders::new(None), &mut |_, _| {
            count += 1;
            count < 3
        }));
        assert_eq!(count, 3);
    }

    /// Folders by the number that is asked for. It notes each question.
    #[derive(Default)]
    struct Fake {
        folders: HashMap<u64, Folder>,
        asked: RefCell<Vec<u64>>,
    }

    impl Fake {
        /// Answers for the folders of `entries` that pass `known`.
        fn of(entries: &[Entry], mut known: impl FnMut(u64) -> bool) -> Self {
            let folders = entries
                .iter()
                .filter(|&&(id, _, attrs, _)| attrs & DIR != 0 && known(id))
                .map(|&(id, parent, attrs, name)| (id, folder(id, parent, attrs, name)))
                .collect();
            Self { folders, ..Self::default() }
        }

        fn assert_asked_once(&self) {
            let mut asked = self.asked.borrow().clone();
            asked.sort_unstable();
            let all = asked.len();
            asked.dedup();
            assert_eq!(asked.len(), all, "a folder was asked for again");
        }
    }

    impl FolderSource for Fake {
        fn folder(&self, frn: u64) -> Option<Folder> {
            self.asked.borrow_mut().push(frn);
            self.folders.get(&frn).cloned()
        }
    }

    fn folder(frn: u64, parent: u64, attrs: u32, name: &str) -> Folder {
        Folder { frn, parent, attrs, name: name.to_string() }
    }

    /// A growing index with one search over the volume root.
    struct Live<'a> {
        index: Index,
        search: LiveSearch,
        folders: Folders<'a>,
        filter: Filter,
    }

    impl<'a> Live<'a> {
        fn new(source: &'a Fake, filter: Filter) -> Self {
            Self { index: Index::new(r"C:\"), search: LiveSearch::new(ROOT, r"C:\"), folders: Folders::new(Some(source)), filter }
        }

        /// The matches that this new scan record makes known.
        fn add(&mut self, id: u64, parent: u64, attrs: u32, name: &str) -> Vec<String> {
            let i = self.index.push(id, parent, attrs, name).unwrap();
            self.index.map_entry(i);
            let mut found = Vec::new();
            self.search.advance(&self.index, &self.filter, &mut self.folders, &mut |_, rel| {
                found.push(rel.to_string());
                true
            });
            found
        }

        /// The matches that are settled only on the complete index.
        fn finish(mut self) -> Vec<String> {
            self.index.link();
            let rest = self.search.unresolved(&self.index);
            let rest = search::scan(&self.index, &self.filter, Scope::Root, rest, || false).unwrap();
            rest.into_iter().map(|i| full_path(&self.index, i)).collect()
        }
    }

    #[test]
    fn a_lookup_gives_the_match_before_its_folders_arrive() {
        let folders = [(frn(140), frn(150), DIR, "deep"), (frn(150), ROOT, DIR, "src")];
        let source = Fake::of(&folders, |_| true);
        let mut live = Live::new(&source, filter(Some(".rs")));
        assert_eq!(live.add(frn(110), frn(140), FILE, "early.rs"), [r"src\deep\early.rs"]);
        assert_eq!(live.add(frn(111), frn(140), FILE, "next.rs"), [r"src\deep\next.rs"]);
        assert_eq!(*source.asked.borrow(), [frn(140), frn(150)], "each folder is asked for once");
        for (id, parent, attrs, name) in folders {
            assert!(live.add(id, parent, attrs, name).is_empty(), "no match comes a second time");
        }
        assert_eq!(live.index.len(), 4, "only scan records are in the index");
        assert_eq!(live.add(frn(160), frn(140), FILE, "late.rs"), [r"src\deep\late.rs"]);
        assert!(live.finish().is_empty());
    }

    #[test]
    fn a_failed_lookup_is_not_repeated_and_the_entry_waits() {
        let source = Fake::of(&[(frn(140), frn(150), DIR, "deep")], |_| true); // nothing about 150
        let mut live = Live::new(&source, filter(Some(".rs")));
        assert!(live.add(frn(110), frn(140), FILE, "a.rs").is_empty());
        assert!(live.add(frn(111), frn(140), FILE, "b.rs").is_empty());
        assert_eq!(*source.asked.borrow(), [frn(140), frn(150)], "a failure is stored too");
        assert!(live.add(frn(140), frn(150), DIR, "deep").is_empty());
        assert_eq!(live.add(frn(150), ROOT, DIR, "src"), [r"src\deep\a.rs", r"src\deep\b.rs"]);
        assert!(live.finish().is_empty());
    }

    #[test]
    fn after_the_time_limit_entries_wait_and_stored_answers_still_count() {
        let source = Fake::of(&[(frn(140), ROOT, DIR, "one"), (frn(150), ROOT, DIR, "two")], |_| true);
        let mut live = Live::new(&source, filter(Some(".rs")));
        assert_eq!(live.add(frn(110), frn(140), FILE, "a.rs"), [r"one\a.rs"]);
        live.folders.spent = Duration::from_secs(3_600);
        assert_eq!(live.add(frn(111), frn(140), FILE, "b.rs"), [r"one\b.rs"]);
        assert!(live.add(frn(112), frn(150), FILE, "c.rs").is_empty());
        assert_eq!(*source.asked.borrow(), [frn(140)]);
        live.folders.spent = Duration::ZERO;
        assert_eq!(live.add(frn(113), frn(150), FILE, "d.rs"), [r"two\d.rs"], "the limit is not stored as a failure");
        assert_eq!(live.add(frn(150), ROOT, DIR, "two"), [r"two\c.rs"]);
        assert!(live.finish().is_empty());
    }

    #[test]
    fn the_time_of_a_slow_lookup_counts_against_the_limit() {
        struct Slow;
        impl FolderSource for Slow {
            fn folder(&self, frn: u64) -> Option<Folder> {
                std::thread::sleep(LOOKUP_BURST * 2);
                Some(folder(frn, ROOT, DIR, "slow"))
            }
        }
        let mut folders = Folders::new(Some(&Slow));
        assert!(folders.get(frn(140)).is_some());
        assert!(folders.get(frn(150)).is_none(), "one lookup used all the time");
        assert_eq!(folders.cost().0, 1);
        assert!(folders.get(frn(140)).is_some());
    }

    #[test]
    fn a_looked_up_hidden_folder_follows_the_hidden_rule() {
        for hidden in [attr::HIDDEN, attr::SYSTEM] {
            let entries = [(frn(140), frn(150), DIR, "deep"), (frn(150), ROOT, DIR | hidden, "hid")];
            let source = Fake::of(&entries, |_| true);
            let mut live = Live::new(&source, filter(Some(".rs")));
            assert!(live.add(frn(110), frn(140), FILE, "a.rs").is_empty());
            for (id, parent, attrs, name) in entries {
                assert!(live.add(id, parent, attrs, name).is_empty());
            }
            assert!(live.finish().is_empty());
            let mut all = Live::new(&source, Filter { include_hidden: true, ..filter(Some(".rs")) });
            assert_eq!(all.add(frn(110), frn(140), FILE, "a.rs"), [r"hid\deep\a.rs"]);
        }
    }

    #[test]
    fn a_reused_record_or_a_file_is_not_a_folder() {
        let mut source = Fake::default();
        // The file system answers with the record as it is now: another sequence number, or a file.
        source.folders.insert(frn(140), folder((2 << 48) | 140, ROOT, DIR, "new"));
        source.folders.insert(frn(150), folder(frn(150), ROOT, FILE, "file"));
        let mut live = Live::new(&source, filter(Some(".rs")));
        assert!(live.add(frn(110), frn(140), FILE, "a.rs").is_empty());
        assert!(live.add(frn(111), frn(150), FILE, "b.rs").is_empty());
        assert!(live.add((2 << 48) | 140, ROOT, DIR, "new").is_empty());
        assert_eq!(live.finish(), [r"C:\<orphan>\a.rs", r"C:\<orphan>\b.rs"]);
    }

    #[test]
    fn a_reserved_record_is_never_looked_up() {
        let mut source = Fake::default();
        source.folders.insert(frn(11), folder(frn(11), ROOT, DIR, "$Extend"));
        let mut live = Live::new(&source, filter(None));
        assert!(live.add(frn(110), frn(11), FILE, "$Txf").is_empty());
        assert!(source.asked.borrow().is_empty());
        assert_eq!(live.finish(), [r"C:\<orphan>\$Txf"]);
    }

    #[test]
    fn a_folder_that_is_renamed_after_its_lookup_shows_the_old_path_and_then_the_new_one() {
        let source = Fake::of(&[(frn(150), ROOT, DIR, "old")], |_| true);
        let mut live = Live::new(&source, filter(Some(".rs")));
        assert!(live.add(frn(140), frn(150), DIR, "deep").is_empty());
        assert_eq!(live.add(frn(110), frn(140), FILE, "a.rs"), [r"old\deep\a.rs"]);
        assert!(live.add(frn(150), ROOT, DIR, "new").is_empty(), "a.rs does not come again");
        assert_eq!(live.add(frn(160), frn(140), FILE, "b.rs"), [r"new\deep\b.rs"]);
        assert!(live.finish().is_empty());
    }

    /// `old` (140) and `old\b` (150) are looked up for a first match. Then record 140 arrives as
    /// `changed`, and `after.rs` in 150 is checked before record 150 arrives. Gives the matches at `after.rs`,
    /// at record 150, and at the end of the scan.
    fn upper_folder_changes(scope: (u64, &str), changed: Entry) -> [Vec<String>; 3] {
        let source = Fake::of(&[(frn(140), frn(130), DIR, "old"), (frn(150), frn(140), DIR, "b")], |_| true);
        let mut live = Live::new(&source, filter(Some(".rs")));
        live.search = LiveSearch::new(scope.0, scope.1);
        assert!(live.add(frn(130), ROOT, DIR, "top").is_empty());
        assert_eq!(live.add(frn(110), frn(150), FILE, "first.rs").len(), 1);
        assert!(live.add(changed.0, changed.1, changed.2, changed.3).is_empty());
        let before = live.add(frn(145), frn(150), FILE, "after.rs");
        let after = live.add(frn(150), frn(140), DIR, "b");
        source.assert_asked_once();
        live.index.link();
        let rest = live.search.unresolved(&live.index);
        let rest = search::scan(&live.index, &live.filter, live.index.scope_for(scope.0).unwrap(), rest, || false).unwrap();
        [before, after, rest.into_iter().map(|i| full_path(&live.index, i)).collect()]
    }

    #[test]
    fn an_upper_folder_that_was_renamed_gives_later_matches_the_new_path() {
        let found = upper_folder_changes((ROOT, r"C:\"), (frn(140), frn(130), DIR, "new"));
        assert_eq!(found, [vec![r"top\new\b\after.rs".to_string()], vec![], vec![]]);
    }

    #[test]
    fn an_upper_folder_that_became_hidden_excludes_later_entries() {
        let found = upper_folder_changes((ROOT, r"C:\"), (frn(140), frn(130), DIR | attr::HIDDEN, "old"));
        assert_eq!(found, [vec![], vec![], vec![""; 0]]);
    }

    #[test]
    fn an_upper_folder_with_a_reused_record_makes_later_entries_wait() {
        let found = upper_folder_changes((ROOT, r"C:\"), ((2 << 48) | 140, frn(130), DIR, "old"));
        // Record 150 names the old folder as its parent, so its content is an orphan.
        assert_eq!(found, [vec![], vec![], vec![r"C:\<orphan>\b\after.rs".to_string()]]);
    }

    #[test]
    fn an_upper_folder_that_left_the_scope_excludes_later_entries() {
        let found = upper_folder_changes((frn(130), r"C:\top"), (frn(140), ROOT, DIR, "old"));
        assert_eq!(found, [vec![], vec![], vec![""; 0]]);
    }

    #[test]
    fn a_change_reaches_every_search_that_uses_the_same_answers() {
        let source = Fake::of(&[(frn(140), ROOT, DIR, "old"), (frn(150), frn(140), DIR, "b")], |_| true);
        let mut folders = Folders::new(Some(&source));
        let filter = filter(Some(".rs"));
        let mut index = Index::new(r"C:\");
        let mut add = |entry: Entry, searches: &mut [LiveSearch]| -> Vec<Vec<String>> {
            let i = index.push(entry.0, entry.1, entry.2, entry.3).unwrap();
            index.map_entry(i);
            let mut all = Vec::new();
            for search in searches {
                let mut found = Vec::new();
                search.advance(&index, &filter, &mut folders, &mut |_, rel| {
                    found.push(rel.to_string());
                    true
                });
                all.push(found);
            }
            all
        };
        let mut searches = vec![LiveSearch::new(ROOT, r"C:\")];
        assert_eq!(add((frn(110), frn(150), FILE, "a.rs"), &mut searches), [[r"old\b\a.rs"]]);
        // The second search starts in the middle of the scan, with the stored answers.
        searches.push(LiveSearch::new(ROOT, r"C:\"));
        assert_eq!(add((frn(111), ROOT, FILE, "x.txt"), &mut searches), [vec![], vec![r"old\b\a.rs"]]);
        assert_eq!(add((frn(140), ROOT, DIR, "new"), &mut searches), [[""; 0]; 2]);
        // A third one starts after the change.
        searches.push(LiveSearch::new(ROOT, r"C:\"));
        let (a, b) = (r"new\b\a.rs", r"new\b\b.rs");
        assert_eq!(add((frn(145), frn(150), FILE, "b.rs"), &mut searches), [vec![b], vec![b], vec![a, b]]);
        source.assert_asked_once();
    }

    #[test]
    fn a_folder_that_is_deleted_after_its_lookup_keeps_its_path() {
        let source = Fake::of(&[(frn(150), ROOT, DIR, "gone")], |_| true);
        let mut live = Live::new(&source, filter(Some(".rs")));
        assert_eq!(live.add(frn(110), frn(150), FILE, "a.rs"), [r"gone\a.rs"]);
        assert!(live.finish().is_empty(), "a.rs does not come again as an orphan");
    }

    #[test]
    fn a_lookup_never_excludes_an_entry() {
        // At the lookup the folder is hidden, too deep, or has another path. Then it changes.
        let one_level = || Filter { max_depth: 2, ..filter(Some(".rs")) };
        let by_path = || Filter { full_path: true, ..filter(Some(r"\new\")) };
        let cases = [
            (filter(Some(".rs")), vec![(frn(150), ROOT, DIR | attr::HIDDEN, "new")]),
            (one_level(), vec![(frn(150), frn(151), DIR, "new"), (frn(151), ROOT, DIR, "up")]),
            (by_path(), vec![(frn(150), ROOT, DIR, "old")]),
            (filter(Some(".rs")), vec![(frn(150), frn(151), DIR, "x"), (frn(151), frn(150), DIR, "cycle")]),
        ];
        for (n, (filter, before)) in cases.into_iter().enumerate() {
            let source = Fake::of(&before, |_| true);
            let mut live = Live::new(&source, filter);
            assert!(live.add(frn(110), frn(150), FILE, "a.rs").is_empty(), "case {n}");
            assert_eq!(live.add(frn(150), ROOT, DIR, "new"), [r"new\a.rs"], "case {n}");
            assert!(live.finish().is_empty(), "case {n}");
        }
    }

    /// A small generator with a fixed start value, so that a failure can be repeated.
    struct Random(u64);

    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) % n as u64) as usize
        }
    }

    /// Folders and files in random order, with some orphans, cycles and hidden folders.
    fn random_tree(random: &mut Random) -> Vec<Entry> {
        const NAMES: [&str; 5] = ["a", "b.rs", "src", "deep.rs", "x.txt"];
        let count = 4 + random.below(36);
        let mut out: Vec<Entry> = (0..count as u64)
            .map(|n| {
                let parent = match random.below(12) {
                    0 | 1 => ROOT,
                    2 => frn(999),
                    3 => (2 << 48) | (100 + random.below(count) as u64),
                    4 => frn(100 + random.below(count) as u64), // can be a file, itself or a cycle
                    _ if n == 0 => ROOT,
                    _ => frn(100 + random.below(n as usize) as u64),
                };
                let attrs = match random.below(8) {
                    0 => DIR | attr::HIDDEN,
                    1 | 2 => FILE,
                    _ => DIR,
                };
                (frn(100 + n), parent, attrs, NAMES[random.below(NAMES.len())])
            })
            .collect();
        for n in (1..out.len()).rev() {
            out.swap(n, random.below(n + 1));
        }
        out
    }

    fn random_filter(random: &mut Random) -> Filter {
        let full_path = random.below(4) == 0;
        let pattern = if full_path { r"src\" } else { ".rs" };
        Filter {
            full_path,
            include_hidden: random.below(2) == 0,
            max_depth: if random.below(3) == 0 { 1 + random.below(3) as u32 } else { u32::MAX },
            ..filter((random.below(3) > 0).then_some(pattern))
        }
    }

    #[test]
    fn random_trees_give_the_reference_with_lookups_that_succeed_or_fail() {
        let mut random = Random(1);
        let mut early = 0;
        for round in 0..3_000 {
            let entries = random_tree(&mut random);
            let filter = random_filter(&mut random);
            let source = Fake::of(&entries, |_| random.below(4) > 0);
            // The scope is the root or a random folder.
            let dirs: Vec<u64> = entries.iter().filter(|e| e.2 & DIR != 0).map(|e| e.0).collect();
            let scope = if dirs.is_empty() || random.below(2) == 0 { ROOT } else { dirs[random.below(dirs.len())] };
            // A real scope is opened by its path, so it is never an orphan or part of a cycle.
            let path = scope_path(&entries, scope);
            let scope = if path.contains(ORPHAN_DIR) { (ROOT, r"C:\".to_string()) } else { (scope, path) };
            let every = 1 + random.below(6);
            let (mut all, rest) = scan_with(&entries, (scope.0, &scope.1), &filter, every, Some(&source));
            source.assert_asked_once();
            early += all.len();
            all.extend(rest);
            all.sort();
            assert_eq!(all, reference(&entries, scope.0, &filter), "round {round}, scope {}, {entries:?}", scope.1);
        }
        assert!(early > 1_000, "most rounds must find matches during the scan");
    }

    /// `true` when each folder in the real chain of `id` has its record in `index`, or has a
    /// lookup answer that is equal to its record. Then a match must be like in the complete index.
    fn chain_is_right(entries: &[Entry], source: &Fake, index: &Index, scope: u64, id: u64) -> bool {
        let entry = |id: u64| entries.iter().find(|e| e.0 == id);
        let mut seen = vec![id];
        let mut cur = entry(id).unwrap().1;
        while cur != scope && cur != ROOT && !seen.contains(&cur) {
            let Some(&(frn, parent, attrs, name)) = entry(cur) else {
                return true; // the parent does not exist
            };
            if index.find(frn).is_none() && source.folders.get(&frn) != Some(&folder(frn, parent, attrs, name)) {
                return false;
            }
            seen.push(cur);
            cur = parent;
        }
        true
    }

    #[test]
    fn wrong_lookups_lose_no_match_and_repeat_none() {
        let mut random = Random(2);
        let mut checked = 0;
        for round in 0..3_000 {
            let entries = random_tree(&mut random);
            let filter = random_filter(&mut random);
            let dirs: Vec<u64> = entries.iter().filter(|e| e.2 & DIR != 0).map(|e| e.0).collect();
            let scope = if dirs.is_empty() || random.below(2) == 0 { ROOT } else { dirs[random.below(dirs.len())] };
            let path = scope_path(&entries, scope);
            let (scope, path) = if path.contains(ORPHAN_DIR) { (ROOT, r"C:\".to_string()) } else { (scope, path) };
            // Some folders are as they were in another tree: other names, parents and attributes.
            let mut source = Fake::of(&entries, |_| true);
            source.folders.extend(Fake::of(&random_tree(&mut random), |_| random.below(3) == 0).folders);

            let mut index = Index::new(r"C:\");
            let mut live = LiveSearch::new(scope, path.as_str());
            let mut folders = Folders::new(Some(&source));
            let mut ids = Vec::new();
            let mut right: Vec<(u32, String)> = Vec::new();
            for &(id, parent, attrs, name) in &entries {
                let i = index.push(id, parent, attrs, name).unwrap();
                index.map_entry(i);
                live.advance(&index, &filter, &mut folders, &mut |i, rel| {
                    ids.push(i);
                    if chain_is_right(&entries, &source, &index, scope, index.frn(i)) {
                        right.push((i, join_display(&path, rel)));
                    }
                    true
                });
            }
            index.link();
            let scope = index.scope_for(scope).unwrap();
            let want = search::matches(&index, &filter, scope, &AtomicBool::new(false)).unwrap();
            for (i, shown) in &right {
                assert!(want.contains(i), "round {round}: {shown} is not a match, {entries:?}");
                assert_eq!(*shown, full_path(&index, *i), "round {round}: {entries:?}");
            }
            checked += right.len();
            ids.extend(search::scan(&index, &filter, scope, live.unresolved(&index), || false).unwrap());
            ids.sort_unstable();
            let all = ids.len();
            ids.dedup();
            assert_eq!(ids.len(), all, "round {round}: an entry came two times");
            assert!(want.iter().all(|i| ids.binary_search(i).is_ok()), "round {round}: {want:?} not all in {ids:?}");
        }
        assert!(checked > 1_000, "only {checked} paths were checked");
    }
}
