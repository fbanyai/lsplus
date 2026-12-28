//! The worker thread. It owns the volume and the index in MFT mode, and runs the walk otherwise.
//!
//! The UI sends `Request`s and reads `Event`s. It never waits for the worker. Entry numbers
//! of the index stay inside the worker and are dropped at each journal refresh. One worker
//! serves the whole run, so at most one index load runs at a time.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use eframe::egui;
use lsplus::cache::{LiveIndex, Refresh};
use lsplus::filter::Filter;
use lsplus::ntfs::meta::{file_id_of_path, FileMeta, MetadataSource, OpenByIdSource};
use lsplus::ntfs::sys::is_elevated;
use lsplus::ntfs::volume::{self, strip_verbatim, Volume, VolumeInfo};
use lsplus::index::{Index, PathResolver};
use lsplus::output::Item;
use lsplus::walk;

use crate::mft::{self, ScopeTracker};
use crate::results::{cap_results, sort_allowed, Sort, RESULT_CAP};
use crate::walk_sink::WalkSink;

/// The journal is applied before a search when the last refresh is older than this.
const REFRESH_AFTER: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Mft,
    Walk,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mft => "MFT engine",
            Self::Walk => "Directory walk",
        }
    }
}

pub enum Request {
    /// Searches below this folder from now on. `scope_id` names the choice. When several of
    /// these wait in the queue, only the last one runs.
    SetScope { scope_id: u64, path: PathBuf },
    /// `gen` names the search. `cancel` is set by the UI when a newer search starts.
    Search { gen: u64, filter: Arc<Filter>, sort: Option<Sort>, cancel: Arc<AtomicBool> },
    /// The GUI moved or deleted an entry: the next search must read the journal first (MFT mode).
    DiskChanged,
    /// Sorts the current matches (MFT mode). `gen` is the search that the UI shows.
    Sort { gen: u64, sort: Sort },
    /// The rows at these positions of the match list, if `view` is still the current list.
    Rows { view: u64, indices: Vec<usize> },
}

#[derive(Debug)]
pub enum Event {
    /// The engine for `scope_id` is chosen. In MFT mode the index is loaded.
    Ready { scope_id: u64, kind: Kind, entries: u64, journal_active: bool },
    /// A message for the status bar.
    Notice { text: String, error: bool },
    /// MFT mode: a search ended. `view` names the new match list. `sorted_by` is the sort that
    /// was applied.
    Searched {
        gen: u64,
        view: u64,
        total: u64,
        shown: usize,
        entries: u64,
        elapsed: Duration,
        sorted_by: Option<Sort>,
        sort_skipped: bool,
        journal_active: bool,
    },
    /// MFT mode: a search failed. The match list is empty and `view` names it.
    SearchFailed { gen: u64, view: u64, message: String },
    /// MFT mode: the same matches in a new order.
    Sorted { gen: u64, view: u64, skipped: bool },
    Rows { view: u64, rows: Vec<(usize, Item)> },
    /// Walk mode: results that arrived.
    WalkItems { gen: u64, items: Vec<Item>, total: u64 },
    /// Walk mode: the walk ended.
    WalkDone { gen: u64, total: u64, scanned: u64, elapsed: Duration, unreadable: usize, error: Option<String> },
    /// Walk mode: the items of sort job `id`, in the new order.
    WalkSorted { gen: u64, id: u64, items: Vec<Item> },
}

/// The UI side of the worker.
pub struct Engine {
    requests: Sender<Request>,
    pub events: Receiver<Event>,
}

impl Engine {
    /// Starts the worker. It waits for `Request::SetScope`.
    pub fn start(ctx: egui::Context) -> Self {
        let (requests, request_rx) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        std::thread::spawn(move || {
            let emit = |event: Event| {
                // A closed channel means that the UI is gone. The worker ends soon.
                let _ = event_tx.send(event);
                ctx.request_repaint();
            };
            run(&request_rx, &emit);
        });
        Self { requests, events }
    }

    pub fn send(&self, request: Request) {
        // A closed channel means that the worker ended. The UI shows no result then.
        let _ = self.requests.send(request);
    }
}

enum Backend {
    Walk { root: PathBuf, base: String },
    Mft(Box<Mft>),
}

/// The match list of the worker, in table order.
#[derive(Default)]
pub struct MatchList {
    /// Entry numbers, capped. Dropped at a refresh.
    pub ids: Vec<u32>,
    /// Size and time by file reference number.
    pub metas: HashMap<u64, FileMeta>,
    /// Version of the list. It changes with every change of the list.
    pub view: u64,
}

impl MatchList {
    pub fn reset(&mut self) {
        self.ids.clear();
        self.metas.clear();
        self.view += 1;
    }

    /// `true` when `view` names the current list, so rows for it are still right.
    pub fn accepts_rows(&self, view: u64) -> bool {
        view == self.view
    }

    /// Empties the list and builds the event that ends search `gen`.
    pub fn fail(&mut self, gen: u64, error: &anyhow::Error) -> Event {
        self.reset();
        Event::SearchFailed { gen, view: self.view, message: format!("{error:#}") }
    }
}

struct Mft {
    vol: Volume,
    live: LiveIndex,
    meta: OpenByIdSource,
    scope: ScopeTracker,
    list: MatchList,
    /// `None`: the GUI changed the disk, so the next search applies the journal first.
    last_refresh: Option<Instant>,
}

fn open_mft(root: &Path) -> anyhow::Result<Mft> {
    let info = volume::locate(root)?;
    let vol = Volume::open(info)?;
    let (live, _outcome, _times) = LiveIndex::open(&vol)?;
    let meta = OpenByIdSource::new(&vol.info().root)?;
    let mut scope = ScopeTracker::new(file_id_of_path(root)?);
    scope.resolve(live.index())?;
    Ok(Mft { vol, live, meta, scope, list: MatchList::default(), last_refresh: Some(Instant::now()) })
}

/// Moves a loaded index to another folder of the same volume. Returns `false` when the folder
/// is on another volume, so that the caller loads that volume.
fn retarget(m: &mut Mft, root: &Path, emit: &dyn Fn(Event)) -> bool {
    let Ok(info) = volume::locate(root) else {
        return false;
    };
    if !same_volume(&info, m.vol.info()) {
        return false;
    }
    let Ok(frn) = file_id_of_path(root) else {
        return false;
    };
    m.scope.retarget(frn);
    m.list.reset();
    if let Err(e) = m.scope.resolve(m.live.index()) {
        notice(emit, format!("{e:#}"), true);
    }
    true
}

/// `true` when a loaded index of `loaded` also serves a folder on `wanted`.
fn same_volume(wanted: &VolumeInfo, loaded: &VolumeInfo) -> bool {
    wanted.root == loaded.root && wanted.serial == loaded.serial
}

/// `true` when a newer scope request waits in the queue. Only the last one runs.
fn scope_superseded(queue: &VecDeque<Request>) -> bool {
    queue.iter().any(|r| matches!(r, Request::SetScope { .. }))
}

/// `true` when a request waits that makes a new match list or a new order. A `Rows` request in
/// hand is then for rows that nobody will show: the worker skips it and does not read metadata.
fn rows_superseded(queue: &VecDeque<Request>) -> bool {
    queue.iter().any(|r| matches!(r, Request::SetScope { .. } | Request::Search { .. } | Request::Sort { .. }))
}

/// A refresh that applied records, rebuilt, or failed can renumber the entries. Then the match
/// list and the scope are dropped.
fn apply_refresh(refresh: &anyhow::Result<Refresh>, list: &mut MatchList, scope: &mut ScopeTracker) {
    let changed = refresh.as_ref().map_or(true, |r| r.applied > 0 || r.rebuilt.is_some());
    if changed {
        list.reset();
        scope.lose();
    }
}

/// The name search below the scope. A lost scope is looked up again first. When the folder is
/// gone, this is an error and nothing is listed.
fn find_matches(
    index: &Index,
    scope: &mut ScopeTracker,
    filter: &Filter,
    meta: &dyn MetadataSource,
    cancel: &AtomicBool,
) -> anyhow::Result<Option<mft::Found>> {
    let scope = scope.current_or_resolve(index).context("the scope folder is gone")?;
    Ok(mft::search_step(index, filter, scope, meta, cancel))
}

/// The event to send for the result of a search. An error ends the search with `SearchFailed`.
fn search_event(list: &mut MatchList, gen: u64, result: anyhow::Result<Option<Event>>) -> Option<Event> {
    match result {
        Ok(event) => event,
        Err(e) => Some(list.fail(gen, &e)),
    }
}

fn notice(emit: &dyn Fn(Event), text: impl Into<String>, error: bool) {
    emit(Event::Notice { text: text.into(), error });
}

fn switch_scope(backend: &mut Option<Backend>, scope_id: u64, path: &Path, emit: &dyn Fn(Event)) {
    let root = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if is_elevated() {
        if let Some(Backend::Mft(m)) = backend {
            if retarget(m, &root, emit) {
                let entries = m.live.index().live_count() as u64;
                emit(Event::Ready { scope_id, kind: Kind::Mft, entries, journal_active: m.live.journal_active() });
                return;
            }
        }
        // Free the old index before the new one loads.
        *backend = None;
        match open_mft(&root) {
            Ok(m) => {
                let entries = m.live.index().live_count() as u64;
                let journal_active = m.live.journal_active();
                *backend = Some(Backend::Mft(Box::new(m)));
                emit(Event::Ready { scope_id, kind: Kind::Mft, entries, journal_active });
                return;
            }
            Err(e) => notice(emit, format!("MFT engine unavailable, using the directory walk: {e:#}"), true),
        }
    }
    let base = strip_verbatim(&root.to_string_lossy()).to_string();
    *backend = Some(Backend::Walk { root, base });
    emit(Event::Ready { scope_id, kind: Kind::Walk, entries: 0, journal_active: true });
}

fn run(requests: &Receiver<Request>, emit: &dyn Fn(Event)) {
    let mut backend: Option<Backend> = None;
    let mut queue: VecDeque<Request> = VecDeque::new();
    loop {
        if queue.is_empty() {
            match requests.recv() {
                Ok(request) => queue.push_back(request),
                Err(_) => break,
            }
        }
        queue.extend(requests.try_iter());
        let Some(request) = queue.pop_front() else {
            continue;
        };
        match (request, &mut backend) {
            (Request::SetScope { scope_id, path }, backend) => {
                // The last request wins: an older one that is still waiting is skipped.
                if !scope_superseded(&queue) {
                    switch_scope(backend, scope_id, &path, emit);
                }
            }
            (Request::Search { gen, filter, cancel, sort }, Some(Backend::Mft(m))) => {
                if !cancel.load(Ordering::Relaxed) {
                    let result = search_mft(m, gen, &filter, sort, &cancel, emit);
                    if let Some(event) = search_event(&mut m.list, gen, result) {
                        emit(event);
                    }
                }
            }
            (Request::Search { gen, filter, cancel, .. }, Some(Backend::Walk { root, base })) => {
                if !cancel.load(Ordering::Relaxed) {
                    search_walk(root, base, gen, &filter, &cancel, emit);
                }
            }
            (Request::Sort { gen, sort }, Some(Backend::Mft(m))) => {
                let skipped = !sort_allowed(sort.key, m.list.ids.len());
                if !skipped {
                    sort_matches(m, sort);
                }
                emit(Event::Sorted { gen, view: m.list.view, skipped });
            }
            (Request::Rows { view, indices }, Some(Backend::Mft(m))) if m.list.accepts_rows(view) && !rows_superseded(&queue) => {
                emit(Event::Rows { view, rows: rows(m, &indices) });
            }
            (Request::DiskChanged, Some(Backend::Mft(m))) => m.last_refresh = None,
            _ => {}
        }
    }
}

fn search_mft(
    m: &mut Mft,
    gen: u64,
    filter: &Filter,
    sort: Option<Sort>,
    cancel: &AtomicBool,
    emit: &dyn Fn(Event),
) -> anyhow::Result<Option<Event>> {
    let start = Instant::now();
    if m.last_refresh.is_none_or(|at| at.elapsed() > REFRESH_AFTER) {
        let refresh = m.live.refresh(&m.vol);
        m.last_refresh = Some(Instant::now());
        // After a failed refresh the entry numbers are not known to be valid either.
        apply_refresh(&refresh, &mut m.list, &mut m.scope);
        if let Some(reason) = refresh.context("cannot read the USN journal")?.rebuilt {
            notice(emit, format!("The index was rebuilt: {reason}"), false);
        }
    }
    let index = m.live.index();
    let Some(found) = find_matches(index, &mut m.scope, filter, &m.meta, cancel)? else {
        return Ok(None);
    };
    let mut ids = found.ids;
    let total = cap_results(&mut ids, RESULT_CAP);
    let mut metas = found.metas;
    let mut sorted_by = None;
    let mut sort_skipped = false;
    if let Some(sort) = sort {
        if sort_allowed(sort.key, ids.len()) {
            if sort.key.needs_meta() {
                mft::fetch_missing(index, &ids, &m.meta, &mut metas);
            }
            mft::sort_ids(index, &mut ids, sort, &metas);
            sorted_by = Some(sort);
        } else {
            sort_skipped = true;
        }
    }
    let shown = ids.len();
    let entries = index.live_count() as u64;
    m.list.ids = ids;
    m.list.metas = metas;
    m.list.view += 1;
    Ok(Some(Event::Searched {
        gen,
        view: m.list.view,
        total,
        shown,
        entries,
        elapsed: start.elapsed(),
        sorted_by,
        sort_skipped,
        journal_active: m.live.journal_active(),
    }))
}

fn sort_matches(m: &mut Mft, sort: Sort) {
    let index = m.live.index();
    if sort.key.needs_meta() {
        mft::fetch_missing(index, &m.list.ids, &m.meta, &mut m.list.metas);
    }
    mft::sort_ids(index, &mut m.list.ids, sort, &m.list.metas);
    m.list.view += 1;
}

/// The table rows at `indices`. Size and time come from the cache or from the volume.
fn rows(m: &mut Mft, indices: &[usize]) -> Vec<(usize, Item)> {
    let index = m.live.index();
    let mut resolver = PathResolver::new(index);
    let mut out = Vec::with_capacity(indices.len());
    for &position in indices {
        let Some(&i) = m.list.ids.get(position) else {
            continue;
        };
        let frn = index.frn(i);
        let meta = match m.list.metas.get(&frn) {
            Some(meta) => Some(*meta),
            None => {
                let fetched = m.meta.fetch(frn);
                if let Some(meta) = fetched {
                    m.list.metas.insert(frn, meta);
                }
                fetched
            }
        };
        out.push((position, mft::row_item(index, &mut resolver, i, meta)));
    }
    out
}

fn search_walk(root: &Path, base: &str, gen: u64, filter: &Filter, cancel: &Arc<AtomicBool>, emit: &dyn Fn(Event)) {
    let start = Instant::now();
    let mut sink = WalkSink::new(cancel.clone(), RESULT_CAP, |items, total| emit(Event::WalkItems { gen, items, total }));
    let outcome = walk::walk(root, base, filter, &mut sink);
    let total = sink.finish();
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    let (scanned, unreadable, error) = match outcome {
        Ok(o) => (o.scanned, o.unreadable.len(), None),
        Err(e) => (0, 0, Some(format!("{e:#}"))),
    };
    emit(Event::WalkDone { gen, total, scanned, elapsed: start.elapsed(), unreadable, error });
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsplus::filter::{compile_pattern, Filter};
    use lsplus::index::{attr, Scope};

    const ROOT: u64 = (5 << 48) | 5;

    fn frn(rec: u64) -> u64 {
        (1 << 48) | rec
    }

    /// 0 `docs`, 1 `docs\a.txt`, 2 `top.txt`.
    fn index_with_docs() -> Index {
        let mut x = Index::new(r"C:\");
        x.push(frn(10), ROOT, attr::DIRECTORY, "docs").unwrap();
        x.push(frn(11), frn(10), attr::ARCHIVE, "a.txt").unwrap();
        x.push(frn(12), ROOT, attr::ARCHIVE, "top.txt").unwrap();
        x.link();
        x
    }

    fn index_without_docs() -> Index {
        let mut x = Index::new(r"C:\");
        x.push(frn(12), ROOT, attr::ARCHIVE, "top.txt").unwrap();
        x.link();
        x
    }

    struct NoMeta;

    impl MetadataSource for NoMeta {
        fn fetch(&self, _: u64) -> Option<FileMeta> {
            None
        }
    }

    fn filter() -> Filter {
        Filter { matcher: compile_pattern(Some("txt"), false, false, false).unwrap(), max_depth: u32::MAX, ..Filter::default() }
    }

    fn list_of_three() -> MatchList {
        let mut list = MatchList { ids: vec![1, 2, 3], metas: HashMap::new(), view: 4 };
        list.metas.insert(7, FileMeta { size: 1, mtime: 1 });
        list
    }

    fn resolved_scope() -> ScopeTracker {
        let mut scope = ScopeTracker::new(frn(10));
        assert_eq!(scope.current_or_resolve(&index_with_docs()).unwrap(), Scope::Dir(0));
        scope
    }

    fn refresh(applied: u64, rebuilt: Option<&str>) -> anyhow::Result<Refresh> {
        Ok(Refresh { applied, rebuilt: rebuilt.map(str::to_string) })
    }

    #[test]
    fn a_failed_search_empties_the_list_and_ends_with_a_terminal_event() {
        let mut list = list_of_three();
        let error = anyhow::anyhow!("inner cause").context("the scope folder is gone");
        match list.fail(9, &error) {
            Event::SearchFailed { gen, view, message } => {
                assert_eq!((gen, view), (9, 5));
                assert_eq!(message, "the scope folder is gone: inner cause");
            }
            other => panic!("expected SearchFailed, got {other:?}"),
        }
        assert!(list.ids.is_empty() && list.metas.is_empty());
    }

    #[test]
    fn an_error_in_the_search_path_gives_the_terminal_event_of_that_generation() {
        let mut list = list_of_three();
        let event = search_event(&mut list, 12, Err(anyhow::anyhow!("journal unreadable")));
        match event {
            Some(Event::SearchFailed { gen, view, message }) => {
                assert_eq!((gen, view), (12, 5), "the generation of the search and the new view");
                assert!(message.contains("journal unreadable"));
            }
            other => panic!("expected SearchFailed, got {other:?}"),
        }
        assert!(list.ids.is_empty());
    }

    #[test]
    fn a_good_or_cancelled_search_sends_no_failure_and_keeps_the_list() {
        let mut list = list_of_three();
        assert!(search_event(&mut list, 1, Ok(None)).is_none(), "a cancelled search sends nothing");
        let done = Event::WalkDone { gen: 1, total: 0, scanned: 0, elapsed: Duration::ZERO, unreadable: 0, error: None };
        assert!(matches!(search_event(&mut list, 1, Ok(Some(done))), Some(Event::WalkDone { .. })));
        assert_eq!(list.ids, [1, 2, 3]);
        assert_eq!(list.view, 4);
    }

    #[test]
    fn rows_of_an_old_view_are_refused_after_a_reset() {
        let mut list = list_of_three();
        let old = list.view;
        assert!(list.accepts_rows(old));
        list.reset();
        assert!(!list.accepts_rows(old), "the rows were asked for the list before the reset");
        assert!(list.accepts_rows(list.view));
    }

    #[test]
    fn applied_records_lose_the_scope_and_the_list() {
        let (mut list, mut scope) = (list_of_three(), resolved_scope());
        apply_refresh(&refresh(3, None), &mut list, &mut scope);
        assert!(list.ids.is_empty());
        assert!(scope.current_or_resolve(&index_without_docs()).is_err(), "the old entry number is not reused");
    }

    #[test]
    fn a_rebuild_loses_the_scope_and_the_list() {
        let (mut list, mut scope) = (list_of_three(), resolved_scope());
        apply_refresh(&refresh(0, Some("journal id changed")), &mut list, &mut scope);
        assert!(list.ids.is_empty());
        assert!(scope.current_or_resolve(&index_without_docs()).is_err());
    }

    #[test]
    fn a_failed_refresh_loses_the_scope_and_the_list() {
        let (mut list, mut scope) = (list_of_three(), resolved_scope());
        apply_refresh(&Err(anyhow::anyhow!("read error")), &mut list, &mut scope);
        assert!(list.ids.is_empty());
        assert!(scope.current_or_resolve(&index_without_docs()).is_err());
    }

    #[test]
    fn a_quiet_refresh_keeps_the_scope_and_the_list() {
        let (mut list, mut scope) = (list_of_three(), resolved_scope());
        apply_refresh(&refresh(0, None), &mut list, &mut scope);
        assert_eq!(list.ids, [1, 2, 3]);
        assert_eq!(list.view, 4);
        // Still the resolved scope: no new lookup happens, so another index does not matter.
        assert_eq!(scope.current_or_resolve(&index_without_docs()).unwrap(), Scope::Dir(0));
    }

    #[test]
    fn a_search_with_a_lost_scope_whose_folder_is_gone_fails_and_lists_nothing() {
        let (mut list, mut scope) = (list_of_three(), resolved_scope());
        apply_refresh(&refresh(5, None), &mut list, &mut scope);
        let gone = index_without_docs();
        let result = find_matches(&gone, &mut scope, &filter(), &NoMeta, &AtomicBool::new(false)).map(|_| None);
        let event = search_event(&mut list, 3, result);
        assert!(matches!(event, Some(Event::SearchFailed { gen: 3, .. })));
        assert!(list.ids.is_empty());
    }

    #[test]
    fn a_search_with_a_lost_scope_that_still_exists_uses_the_new_entry_number() {
        let (mut list, mut scope) = (list_of_three(), resolved_scope());
        apply_refresh(&refresh(5, None), &mut list, &mut scope);
        let mut moved = Index::new(r"C:\");
        moved.push(frn(12), ROOT, attr::ARCHIVE, "top.txt").unwrap();
        moved.push(frn(10), ROOT, attr::DIRECTORY, "docs").unwrap();
        moved.push(frn(11), frn(10), attr::ARCHIVE, "a.txt").unwrap();
        moved.link();
        let found = find_matches(&moved, &mut scope, &filter(), &NoMeta, &AtomicBool::new(false)).unwrap().unwrap();
        let names: Vec<&str> = found.ids.iter().map(|&i| moved.name(i)).collect();
        assert_eq!(names, ["a.txt"], "only the files below docs, not top.txt");
    }

    fn set_scope(id: u64) -> Request {
        Request::SetScope { scope_id: id, path: PathBuf::from(r"C:\") }
    }

    fn rows_request() -> Request {
        Request::Rows { view: 1, indices: vec![0] }
    }

    #[test]
    fn only_the_last_queued_scope_request_runs() {
        let mut queue: VecDeque<Request> = VecDeque::new();
        assert!(!scope_superseded(&queue));
        queue.push_back(rows_request());
        assert!(!scope_superseded(&queue), "other requests do not replace a scope request");
        queue.push_back(set_scope(3));
        assert!(scope_superseded(&queue), "the one in hand is older than the one waiting");
        // The worker pops the older one, sees the newer one waiting, and skips it.
        queue.clear();
        queue.push_back(set_scope(4));
        assert!(scope_superseded(&queue));
        queue.pop_front();
        assert!(!scope_superseded(&queue), "the last one runs");
    }

    #[test]
    fn a_rows_request_is_skipped_when_a_search_a_sort_or_a_scope_waits() {
        let mut queue: VecDeque<Request> = VecDeque::new();
        assert!(!rows_superseded(&queue));
        queue.push_back(rows_request());
        queue.push_back(Request::DiskChanged);
        assert!(!rows_superseded(&queue), "other rows requests do not stop this one");
        queue.push_back(Request::Sort { gen: 1, sort: Sort { key: crate::results::SortKey::Name, ascending: true } });
        assert!(rows_superseded(&queue));
        queue.clear();
        queue.push_back(set_scope(2));
        assert!(rows_superseded(&queue));
    }

    fn volume(root: &str, serial: u32) -> VolumeInfo {
        VolumeInfo { root: root.into(), device: format!(r"\\.\{}", &root[..2]), fs_name: "NTFS".into(), serial }
    }

    #[test]
    fn a_folder_on_the_same_volume_reuses_the_index_and_another_volume_does_not() {
        assert!(same_volume(&volume(r"C:\", 7), &volume(r"C:\", 7)));
        assert!(!same_volume(&volume(r"D:\", 8), &volume(r"C:\", 7)), "another volume");
        assert!(!same_volume(&volume(r"C:\", 9), &volume(r"C:\", 7)), "the same letter with another volume");
        assert!(!same_volume(&volume(r"C:\Mount\", 7), &volume(r"C:\", 7)), "another mount point");
    }
}
