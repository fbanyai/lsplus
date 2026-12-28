//! The search session: what the UI knows about the engine, the results and the selection.
//! It has no window, no thread and no volume, so tests can drive it with events.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lsplus::filter::{now_filetime, Filter};
use lsplus::output::Item;

use crate::engine::{Event, Kind, Request};
use crate::query::{QueryError, QueryState};
use crate::results::{sort_allowed, sort_items, sort_limit_message, Results, Sort, SortKey, SORT_LIMIT};
use crate::selection::Selection;

pub struct Message {
    pub text: String,
    pub error: bool,
}

/// "Select all" asks the worker for the rows in parts of this size. The worker drops the parts
/// that still wait when a new search, sort or scope arrives.
const ROWS_PART: usize = 5_000;

fn select_all_limit_message() -> String {
    format!("Select all works for {} matches or fewer", crate::format::group_thousands(SORT_LIMIT as u64))
}

pub enum Phase {
    /// The worker picks the engine and loads the index.
    Loading { since: Instant },
    Ready(Kind),
}

pub enum SearchState {
    Idle,
    Running { since: Instant },
    Done { elapsed: Duration },
}

/// A walk-mode sort that runs off the UI thread. `run` gives the event with the sorted items.
pub struct SortJob {
    gen: u64,
    id: u64,
    sort: Sort,
    items: Vec<Item>,
}

impl SortJob {
    pub fn run(mut self) -> Event {
        sort_items(&mut self.items, self.sort);
        Event::WalkSorted { gen: self.gen, id: self.id, items: self.items }
    }
}

pub struct Session {
    /// The scope choice that the engine must answer for.
    pub scope_id: u64,
    pub generation: u64,
    cancel: Arc<AtomicBool>,
    /// The filter of the latest search. The table reads its matcher for the highlight.
    pub filter: Option<Arc<Filter>>,
    pub state: SearchState,
    pub phase: Phase,
    /// Entries indexed (MFT) or scanned (walk).
    pub entries: u64,
    pub journal_active: bool,
    pub results: Results,
    pub sort: Option<Sort>,
    /// The keyboard cursor: Up and Down move it, Enter opens it.
    pub selected: Option<usize>,
    /// The rows that a batch job acts on.
    pub selection: Selection,
    pub launcher_sel: usize,
    /// A message of the last action. A new search clears it.
    pub message: Option<Message>,
    /// Messages that stay: startup problems and engine notices.
    pub notices: Vec<String>,
    /// The query changed since the last search started.
    pub stale: bool,
    pub last_change: Option<Instant>,
    pub filter_error: Option<QueryError>,
    /// A PATTERN argument starts the first search when the engine is ready.
    pub autostart: bool,
    /// An open that waits for the results of the current query. `true` reveals.
    pub pending_open: Option<bool>,
    pub scroll_to: Option<usize>,
    sort_id: u64,
    /// The search that the items in `results` belong to.
    items_gen: u64,
    /// Paths of the selected rows while a sort job holds the items.
    kept_paths: (Option<String>, Option<String>),
    /// Requests for the engine. The app sends them.
    pub outbox: Vec<Request>,
    /// Sort jobs for the app to start on a thread.
    pub sort_jobs: Vec<SortJob>,
}

impl Session {
    pub fn new(scope_id: u64) -> Self {
        Self {
            scope_id,
            generation: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            filter: None,
            state: SearchState::Idle,
            phase: Phase::Loading { since: Instant::now() },
            entries: 0,
            journal_active: true,
            results: Results::default(),
            sort: None,
            selected: None,
            selection: Selection::default(),
            launcher_sel: 0,
            message: None,
            notices: Vec::new(),
            stale: false,
            last_change: None,
            filter_error: None,
            autostart: false,
            pending_open: None,
            scroll_to: None,
            sort_id: 0,
            items_gen: 0,
            kept_paths: (None, None),
            outbox: Vec::new(),
            sort_jobs: Vec::new(),
        }
    }

    pub fn kind(&self) -> Option<Kind> {
        match self.phase {
            Phase::Ready(kind) => Some(kind),
            Phase::Loading { .. } => None,
        }
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.message = Some(Message { text: text.into(), error: true });
    }

    /// A new scope: everything of the old one is dropped. Late events of the old one are ignored.
    pub fn reset_for_scope(&mut self, scope_id: u64, query: &QueryState) {
        self.cancel.store(true, Ordering::Relaxed);
        self.scope_id = scope_id;
        self.generation += 1;
        self.phase = Phase::Loading { since: Instant::now() };
        self.entries = 0;
        self.state = SearchState::Idle;
        self.filter = None;
        self.filter_error = None;
        self.results.clear();
        self.selected = None;
        self.selection.clear();
        self.launcher_sel = 0;
        self.pending_open = None;
        self.message = None;
        self.stale = !query.is_idle();
        self.last_change = self.stale.then(Instant::now);
    }

    pub fn on_event(&mut self, event: Event, query: &QueryState) {
        match event {
            Event::Ready { scope_id, kind, entries, journal_active } => {
                if scope_id != self.scope_id {
                    return;
                }
                self.phase = Phase::Ready(kind);
                if kind == Kind::Walk && self.results.holds_items() {
                    // The index load failed after it sent rows. The walk sends them all again.
                    self.results.begin_walk();
                    self.selected = None;
                    self.selection.clear();
                    self.launcher_sel = 0;
                }
                self.entries = entries;
                self.journal_active = journal_active;
                // MFT mode starts it after the debounce. Walk mode waits for Enter otherwise.
                if kind == Kind::Walk && self.autostart && self.stale {
                    self.start_search(query);
                }
                self.autostart = false;
            }
            Event::Notice { text, error } => {
                if error {
                    self.error(text);
                } else {
                    self.notices.push(text);
                }
            }
            Event::Searched { gen, view, total, shown, entries, elapsed, sorted_by, sort_skipped, journal_active } => {
                if gen != self.generation {
                    return;
                }
                // Rows that the index load found for this search are the same matches in another
                // order, so the selection stays. The keyboard cursor does not: its new row is not
                // known. Rows of an older search are other matches.
                let same_matches = self.holds_current_items();
                self.results.set_view(view, total, shown);
                self.entries = entries;
                self.journal_active = journal_active;
                self.selected = None;
                if !same_matches {
                    self.selection.clear();
                } else if self.selection.is_all() {
                    // It starts again only when the complete list permits it. The members stay.
                    self.selection.end_all();
                    self.select_all();
                } else {
                    self.selection.forget_anchor();
                }
                self.launcher_sel = 0;
                self.state = SearchState::Done { elapsed };
                if sort_skipped {
                    self.reject_sort();
                } else if self.sort != sorted_by {
                    // The sort changed while this search ran.
                    if let Some(sort) = self.sort {
                        self.outbox.push(Request::Sort { gen, sort });
                    }
                }
            }
            Event::SearchFailed { gen, view, message } => {
                if gen != self.generation {
                    return;
                }
                self.results.set_view(view, 0, 0);
                self.selected = None;
                self.selection.clear();
                self.launcher_sel = 0;
                self.pending_open = None;
                self.state = SearchState::Idle;
                self.error(message);
            }
            Event::Sorted { gen, view, skipped } => {
                if gen != self.generation {
                    return;
                }
                if skipped {
                    self.reject_sort();
                } else {
                    self.results.reorder(view);
                    self.selection.forget_anchor();
                    if self.selection.is_all() {
                        // The rows of the old order that did not arrive are lost: ask again.
                        self.select_all();
                    }
                }
            }
            Event::Rows { view, rows } => {
                if view == self.results.view && self.selection.is_all() {
                    for (_, item) in &rows {
                        self.selection.add(item);
                    }
                }
                self.results.put_rows(view, rows);
            }
            Event::WalkItems { gen, items, total } => {
                if gen == self.generation {
                    if self.selection.is_all() {
                        if self.results.shown + items.len() > SORT_LIMIT {
                            // The members stay, but the box must not say "all" any more.
                            self.selection.end_all();
                            self.error(select_all_limit_message());
                        } else {
                            for item in &items {
                                self.selection.add(item);
                            }
                        }
                    }
                    self.results.push_items(items, total);
                }
            }
            Event::WalkDone { gen, total, scanned, elapsed, unreadable, error } => {
                if gen != self.generation {
                    return;
                }
                self.entries = scanned;
                self.state = SearchState::Done { elapsed };
                if let Some(e) = error {
                    self.error(e);
                } else if unreadable > 0 {
                    self.error(format!("{unreadable} folders could not be read"));
                }
                if let Some(sort) = self.sort {
                    if sort_allowed(sort.key, total as usize) {
                        self.begin_walk_sort(sort);
                    } else {
                        self.reject_sort();
                    }
                }
            }
            Event::WalkSorted { gen, id, items } => {
                if gen != self.generation || id != self.sort_id {
                    return;
                }
                self.results.restore_items(items);
                self.selection.forget_anchor();
                let (selected, launcher) = std::mem::take(&mut self.kept_paths);
                self.selected = selected.and_then(|p| self.results.position_of(&p));
                self.launcher_sel = launcher.and_then(|p| self.results.position_of(&p)).unwrap_or(0);
                self.scroll_to = self.selected;
            }
        }
    }

    /// The sort of the UI is not applied: the match count is above the limit.
    fn reject_sort(&mut self) {
        if let Some(sort) = self.sort.take() {
            self.error(sort_limit_message(sort.key));
        }
    }

    /// Hands the walk items to a sort job and remembers the selected rows by path.
    fn begin_walk_sort(&mut self, sort: Sort) {
        if self.results.is_sorting() {
            return;
        }
        let path_of = |index: Option<usize>| index.and_then(|i| self.results.get(i)).map(|it| it.path.clone());
        let kept = (path_of(self.selected), path_of(Some(self.launcher_sel)));
        self.kept_paths = kept;
        self.sort_id += 1;
        let items = self.results.take_items();
        self.sort_jobs.push(SortJob { gen: self.generation, id: self.sort_id, sort, items });
    }

    // ---- search ----------------------------------------------------------------------------

    /// Starts the search for `query`, and cancels the running one.
    pub fn start_search(&mut self, query: &QueryState) {
        self.stale = false;
        self.last_change = None;
        if query.is_idle() {
            self.cancel.store(true, Ordering::Relaxed);
            self.filter_error = None;
            self.filter = None;
            self.generation += 1;
            self.state = SearchState::Idle;
            self.results.clear();
            self.selected = None;
            self.selection.clear();
            self.pending_open = None;
            return;
        }
        let filter = match query.to_filter(now_filetime()) {
            Ok(filter) => Arc::new(filter),
            Err(e) => {
                self.filter_error = Some(e);
                // The shown results belong to an older query: no open may act on them.
                self.pending_open = None;
                return;
            }
        };
        self.filter_error = None;
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.generation += 1;
        self.filter = Some(filter.clone());
        self.selection.clear();
        self.message = None;
        self.state = SearchState::Running { since: Instant::now() };
        if self.kind() != Some(Kind::Mft) {
            // A walk, or a search while the index loads: the rows arrive one batch at a time.
            self.results.begin_walk();
            self.items_gen = self.generation;
            self.selected = None;
            self.launcher_sel = 0;
        }
        self.outbox.push(Request::Search { gen: self.generation, filter, sort: self.sort, cancel: self.cancel.clone() });
    }

    /// `true` when the table has rows that arrived as items for the latest search.
    fn holds_current_items(&self) -> bool {
        self.results.holds_items() && self.results.shown > 0 && self.items_gen == self.generation
    }

    /// `true` while the shown results do not match the query: the query is invalid, a search is
    /// due (not in walk mode), or in MFT mode a search runs and the index load found no rows for it.
    pub fn results_outdated(&self) -> bool {
        let running = matches!(self.state, SearchState::Running { .. });
        self.filter_error.is_some()
            || (self.kind().is_none() && self.stale)
            || (self.kind() == Some(Kind::Mft) && (self.stale || (running && !self.holds_current_items())))
    }

    /// Compares `query` with the last one seen. On a change the search is due, and an open that
    /// waits for results is dropped, because the user asked for it under another query.
    /// Returns `true` on a change.
    pub fn sync_query(&mut self, query: &QueryState, seen: &mut QueryState) -> bool {
        if query == seen {
            return false;
        }
        seen.clone_from(query);
        self.stale = true;
        self.last_change = Some(Instant::now());
        self.pending_open = None;
        true
    }

    /// Enter or Ctrl+Enter on `row`. Returns the row to open now. In walk mode a due search starts
    /// instead. In MFT mode the row belongs to old results while the results are outdated: with
    /// `defer` the open waits for the new results, else it is ignored.
    pub fn activate(&mut self, query: &QueryState, row: Option<usize>, reveal: bool, defer: bool) -> Option<usize> {
        if self.kind() == Some(Kind::Walk) && self.stale {
            // Enter and Ctrl+Enter both start the due search. Nothing opens.
            self.start_search(query);
            return None;
        }
        if self.results_outdated() {
            // Only a search that is due or running can bring the results to wait for.
            let search_coming = self.stale || matches!(self.state, SearchState::Running { .. });
            if defer && search_coming {
                self.pending_open = Some(reveal);
            }
            return None;
        }
        row
    }

    /// The deferred open, once the results of the current query are here and the row is loaded.
    pub fn take_ready_open(&mut self) -> Option<(usize, bool)> {
        let reveal = self.pending_open?;
        if self.results_outdated() || !matches!(self.state, SearchState::Done { .. } | SearchState::Idle) {
            return None;
        }
        if self.results.shown == 0 {
            self.pending_open = None;
            return None;
        }
        self.results.get(self.launcher_sel)?;
        self.pending_open = None;
        Some((self.launcher_sel, reveal))
    }

    /// A click on a header. Returns `false` when the sort is refused.
    pub fn click_sort(&mut self, key: SortKey) -> bool {
        if self.results.is_sorting() {
            return false;
        }
        let sort = Sort::after_click(self.sort, key);
        if !sort_allowed(key, self.results.total as usize) {
            self.error(sort_limit_message(key));
            return false;
        }
        self.sort = Some(sort);
        self.selected = None;
        match (self.kind(), &self.state) {
            (Some(Kind::Mft), _) => self.outbox.push(Request::Sort { gen: self.generation, sort }),
            (Some(Kind::Walk), SearchState::Done { .. }) => self.begin_walk_sort(sort),
            _ => {}
        }
        true
    }

    /// Asks the worker for the rows that the table or the launcher shows and does not have.
    pub fn request_rows(&mut self, wanted: impl Iterator<Item = usize>) {
        let indices = self.results.missing(wanted);
        if !indices.is_empty() {
            self.outbox.push(Request::Rows { view: self.results.view, indices });
        }
    }

    /// A click on a row: the row gets the keyboard cursor. A plain click selects only that row.
    /// A Ctrl+click adds the row to the selection or removes it. A Shift+click selects the rows
    /// from the anchor, and with Ctrl it keeps the old members. A row that is not loaded is not
    /// selected.
    pub fn click_row(&mut self, index: usize, ctrl: bool, shift: bool) {
        self.selected = Some(index);
        let results = &self.results;
        if shift {
            self.selection.select_range(index, ctrl, |i| results.get(i));
        } else if let Some(item) = results.get(index) {
            if ctrl {
                self.selection.toggle(index, item);
            } else {
                self.selection.select_only(index, item);
            }
        }
    }

    /// `true` when "select all" is in effect or each row of the table is a member.
    pub fn all_selected(&self) -> bool {
        self.results.shown > 0 && (self.selection.is_all() || self.selection.len() >= self.results.shown)
    }

    /// The header box: selects all rows, or clears the selection when all rows are selected.
    pub fn toggle_all(&mut self) {
        if self.all_selected() {
            self.selection.clear();
        } else {
            self.select_all();
        }
    }

    /// Selects each row of the table. In MFT mode the worker sends the rows that are not loaded,
    /// in parts, and each joins the selection on arrival.
    pub fn select_all(&mut self) {
        let shown = self.results.shown;
        // A sort job holds the items.
        if shown == 0 || self.results.is_sorting() {
            return;
        }
        if shown > SORT_LIMIT {
            self.error(select_all_limit_message());
            return;
        }
        self.selection.begin_all();
        for index in 0..shown {
            if let Some(item) = self.results.get(index) {
                self.selection.add(item);
            }
        }
        let view = self.results.view;
        for part in self.results.missing(0..shown).chunks(ROWS_PART) {
            self.outbox.push(Request::Rows { view, indices: part.to_vec() });
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        let shown = self.results.shown;
        // A sort job holds the items and will set the selection when it ends.
        if shown == 0 || self.results.is_sorting() {
            return;
        }
        let next = match self.selected {
            None if delta > 0 => 0,
            None => shown - 1,
            Some(i) => i.saturating_add_signed(delta).min(shown - 1),
        };
        self.selected = Some(next);
        self.scroll_to = Some(next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsplus::index::attr;
    use lsplus::ntfs::meta::FileMeta;

    fn query(text: &str) -> QueryState {
        QueryState { text: text.to_string(), ..QueryState::default() }
    }

    fn item(path: &str, size: u64) -> Item {
        Item::new(path.to_string(), attr::ARCHIVE, Some(FileMeta { size, mtime: 1 }))
    }

    fn ready(kind: Kind) -> Session {
        let mut s = Session::new(1);
        s.on_event(Event::Ready { scope_id: 1, kind, entries: 10, journal_active: true }, &query(""));
        s
    }

    fn searched(gen: u64, view: u64, shown: usize) -> Event {
        Event::Searched {
            gen,
            view,
            total: shown as u64,
            shown,
            entries: 10,
            elapsed: Duration::from_millis(5),
            sorted_by: None,
            sort_skipped: false,
            journal_active: true,
        }
    }

    fn running_mft(text: &str) -> (Session, QueryState) {
        let q = query(text);
        let mut s = ready(Kind::Mft);
        s.start_search(&q);
        (s, q)
    }

    fn rows_event(view: u64, rows: &[(usize, &str)]) -> Event {
        Event::Rows { view, rows: rows.iter().map(|&(i, p)| (i, item(p, 1))).collect() }
    }

    #[test]
    fn a_failed_search_ends_the_running_state_and_rows_load_again() {
        let (mut s, q) = running_mft("a");
        s.on_event(searched(s.generation, 3, 10), &q);
        assert_eq!(s.results.missing(0..2), [0, 1]);
        s.start_search(&query("ab"));
        assert!(matches!(s.state, SearchState::Running { .. }));
        let gen = s.generation;
        s.on_event(Event::SearchFailed { gen, view: 5, message: "boom".into() }, &q);
        assert!(matches!(s.state, SearchState::Idle), "no endless 'searching'");
        assert_eq!(s.results.shown, 0);
        assert_eq!(s.message.as_ref().map(|m| m.text.as_str()), Some("boom"));
        // The next successful search is accepted and its rows can be requested.
        s.start_search(&query("abc"));
        s.on_event(searched(s.generation, 6, 4), &q);
        assert_eq!(s.results.missing(0..2), [0, 1], "rows of the new view are requested again");
    }

    /// A search that starts while the index loads, with two rows.
    fn loading_with_rows() -> (Session, QueryState) {
        let q = query("a");
        let mut s = Session::new(1);
        s.start_search(&q);
        let items = vec![item(r"C:\b\a2", 1), item(r"C:\a1", 1)];
        s.on_event(Event::WalkItems { gen: s.generation, items, total: 2 }, &q);
        (s, q)
    }

    #[test]
    fn rows_of_the_index_load_show_and_the_complete_search_replaces_them() {
        let (mut s, q) = loading_with_rows();
        assert!(s.kind().is_none() && s.results.shown == 2);
        assert_eq!(s.activate(&q, Some(1), false, false), Some(1), "a row can open during the load");
        s.click_row(1, false, false);
        s.on_event(Event::Ready { scope_id: 1, kind: Kind::Mft, entries: 9, journal_active: true }, &q);
        assert_eq!(s.results.shown, 2, "the rows stay until the search on the index ends");
        s.on_event(searched(s.generation, 4, 3), &q);
        assert_eq!((s.results.shown, s.results.get(0)), (3, None), "the worker sends the rows of the new list");
        assert_eq!(s.selected, None);
        assert_eq!(selected_paths(&s), [r"C:\a1"], "the selection is by path");
        s.on_event(searched(s.generation, 5, 3), &q);
        assert!(s.selection.is_empty(), "only the change from the load to the index keeps it");
    }

    #[test]
    fn select_all_during_the_load_covers_the_complete_list_later() {
        let (mut s, q) = loading_with_rows();
        s.toggle_all();
        s.on_event(Event::Ready { scope_id: 1, kind: Kind::Mft, entries: 9, journal_active: true }, &q);
        s.outbox.clear();
        s.on_event(searched(s.generation, 4, 3), &q);
        assert!(matches!(s.outbox.as_slice(), [Request::Rows { view: 4, indices }] if indices.len() == 3));
    }

    /// The index is complete, and the search on it runs.
    fn index_ready(s: &mut Session, q: &QueryState) {
        s.on_event(Event::Ready { scope_id: 1, kind: Kind::Mft, entries: 9, journal_active: true }, q);
    }

    #[test]
    fn select_all_during_the_load_ends_when_the_complete_list_is_too_long_or_empty() {
        for (shown, limit_message) in [(SORT_LIMIT + 1, true), (0, false)] {
            let (mut s, q) = loading_with_rows();
            s.toggle_all();
            index_ready(&mut s, &q);
            s.on_event(searched(s.generation, 4, shown), &q);
            assert!(!s.selection.is_all() && !s.all_selected(), "{shown} rows");
            assert_eq!(s.message.as_ref().is_some_and(|m| m.text.starts_with("Select all works for")), limit_message, "{shown} rows");
            s.on_event(rows_event(4, &[(0, r"C:\x")]), &q);
            assert_eq!(selected_paths(&s), [r"C:\a1", r"C:\b\a2"], "only the old members: {shown} rows");
        }
    }

    #[test]
    fn a_selected_load_row_of_an_older_query_does_not_stay_selected() {
        let selects: [fn(&mut Session); 2] = [|s| s.click_row(0, false, false), Session::toggle_all];
        for select in selects {
            let (mut s, q) = loading_with_rows();
            index_ready(&mut s, &q);
            let q2 = query("zzz");
            s.start_search(&q2);
            select(&mut s); // the rows of "a" are still on the screen
            assert!(!s.selection.is_empty());
            s.on_event(searched(s.generation, 4, 1), &q2);
            s.on_event(rows_event(4, &[(0, r"C:\zzz")]), &q2);
            assert!(s.selection.is_empty(), "{:?}", selected_paths(&s));
        }
    }

    #[test]
    fn enter_opens_the_highlighted_load_row_while_the_search_on_the_index_runs() {
        let (mut s, q) = loading_with_rows();
        s.launcher_sel = 1;
        index_ready(&mut s, &q);
        assert_eq!(s.activate(&q, Some(1), false, true), Some(1), "the row on the screen opens");
        assert!(s.pending_open.is_none(), "nothing opens later");
        // A due search, and then a running one for a new query, make the rows old.
        let q2 = query("ab");
        s.stale = true;
        assert_eq!(s.activate(&q2, Some(1), false, false), None);
        s.start_search(&q2);
        assert_eq!(s.activate(&q2, Some(1), false, false), None);
    }

    #[test]
    fn an_open_without_current_load_rows_waits_for_the_search_on_the_index() {
        let q = query("a");
        let mut s = Session::new(1);
        s.start_search(&q);
        index_ready(&mut s, &q);
        assert_eq!(s.activate(&q, None, false, true), None);
        assert_eq!(s.pending_open, Some(false));
        s.on_event(searched(s.generation, 4, 1), &q);
        s.on_event(rows_event(4, &[(0, r"C:\a1")]), &q);
        assert_eq!(s.take_ready_open(), Some((0, false)));

        // Deferred before the search started. Rows of the load arrive, but it still waits.
        let mut s = Session::new(1);
        s.stale = true;
        assert_eq!(s.activate(&q, None, true, true), None);
        s.start_search(&q);
        s.on_event(Event::WalkItems { gen: s.generation, items: vec![item(r"C:\a1", 1)], total: 1 }, &q);
        index_ready(&mut s, &q);
        assert_eq!(s.take_ready_open(), None);
        s.on_event(searched(s.generation, 4, 1), &q);
        s.on_event(rows_event(4, &[(0, r"C:\a1")]), &q);
        assert_eq!(s.take_ready_open(), Some((0, true)));
    }

    #[test]
    fn a_new_query_during_the_load_moves_the_launcher_cursor_to_the_first_row() {
        let (mut s, _) = loading_with_rows();
        s.launcher_sel = 1;
        s.start_search(&query("ab"));
        assert_eq!((s.results.shown, s.launcher_sel), (0, 0));
    }

    #[test]
    fn a_walk_after_a_failed_load_does_not_repeat_the_rows() {
        let (mut s, q) = loading_with_rows();
        s.click_row(1, false, false);
        s.on_event(Event::Ready { scope_id: 1, kind: Kind::Walk, entries: 0, journal_active: true }, &q);
        assert!(s.results.shown == 0 && s.selection.is_empty() && s.selected.is_none());
        s.on_event(Event::WalkItems { gen: s.generation, items: vec![item(r"C:\a1", 1)], total: 1 }, &q);
        assert_eq!(s.results.shown, 1);
    }

    #[test]
    fn a_row_of_an_older_query_does_not_open_during_the_load() {
        let (mut s, _) = loading_with_rows();
        s.stale = true;
        assert_eq!(s.activate(&query("ab"), Some(0), false, false), None);
    }

    #[test]
    fn a_failure_of_an_old_search_is_ignored() {
        let (mut s, q) = running_mft("a");
        let old = s.generation;
        s.start_search(&query("ab"));
        s.on_event(Event::SearchFailed { gen: old, view: 9, message: "old".into() }, &q);
        assert!(matches!(s.state, SearchState::Running { .. }));
        assert!(s.message.is_none());
    }

    #[test]
    fn events_and_rows_of_an_old_generation_or_view_are_dropped() {
        let (mut s, q) = running_mft("a");
        let old = s.generation;
        s.start_search(&query("ab"));
        s.on_event(searched(old, 7, 5), &q);
        assert_eq!(s.results.shown, 0, "a result of an old search is dropped");
        s.on_event(searched(s.generation, 8, 5), &q);
        assert_eq!(s.results.shown, 5);
        s.on_event(rows_event(7, &[(0, r"C:\stale")]), &q);
        assert!(s.results.get(0).is_none(), "rows of an old view are dropped");
        s.on_event(rows_event(8, &[(0, r"C:\fresh")]), &q);
        assert_eq!(s.results.get(0).map(|i| i.path.as_str()), Some(r"C:\fresh"));
    }

    #[test]
    fn a_ready_event_of_an_old_scope_is_ignored() {
        let q = query("");
        let mut s = Session::new(1);
        s.reset_for_scope(2, &q);
        s.on_event(Event::Ready { scope_id: 1, kind: Kind::Walk, entries: 0, journal_active: true }, &q);
        assert!(s.kind().is_none(), "still loading scope 2");
        s.on_event(Event::Ready { scope_id: 2, kind: Kind::Mft, entries: 5, journal_active: false }, &q);
        assert_eq!(s.kind(), Some(Kind::Mft));
        assert!(!s.journal_active);
    }

    #[test]
    fn a_sorted_event_of_an_older_search_is_dropped() {
        let (mut s, q) = running_mft("a");
        let first = s.generation;
        s.on_event(searched(first, 3, 4), &q);
        s.start_search(&query("ab"));
        s.on_event(searched(s.generation, 4, 6), &q);
        s.on_event(Event::Sorted { gen: first, view: 5, skipped: false }, &q);
        assert_eq!(s.results.view, 4, "the list of the older search does not come back");
        s.on_event(Event::Sorted { gen: s.generation, view: 5, skipped: false }, &q);
        assert_eq!(s.results.view, 5);
    }

    #[test]
    fn a_skipped_sort_of_an_older_search_does_not_clear_the_sort() {
        let (mut s, q) = running_mft("a");
        let first = s.generation;
        s.on_event(searched(first, 3, 4), &q);
        s.sort = Some(Sort { key: SortKey::Name, ascending: true });
        s.start_search(&query("ab"));
        s.on_event(Event::Sorted { gen: first, view: 9, skipped: true }, &q);
        assert!(s.sort.is_some());
    }

    #[test]
    fn a_search_that_ran_with_an_old_sort_asks_for_the_new_one() {
        let (mut s, q) = running_mft("a");
        s.outbox.clear();
        s.sort = Some(Sort { key: SortKey::Name, ascending: false });
        s.on_event(searched(s.generation, 3, 4), &q);
        assert!(matches!(s.outbox.as_slice(), [Request::Sort { sort, .. }] if !sort.ascending));
    }

    #[test]
    fn enter_with_a_stale_query_opens_nothing_now_and_the_new_row_later() {
        let (mut s, q) = running_mft("a");
        s.on_event(searched(s.generation, 3, 3), &q);
        s.on_event(rows_event(3, &[(0, r"C:\old_result")]), &q);
        // The user types more. The search for the new text has not started yet.
        let q2 = query("ab");
        s.stale = true;
        assert_eq!(s.activate(&q2, Some(0), false, true), None, "the old row must not open");
        assert_eq!(s.pending_open, Some(false));
        assert_eq!(s.take_ready_open(), None, "still waiting for the search");
        s.start_search(&q2);
        assert_eq!(s.take_ready_open(), None, "the search runs");
        s.on_event(searched(s.generation, 4, 2), &q2);
        assert_eq!(s.take_ready_open(), None, "the row of the new results is not loaded yet");
        s.on_event(rows_event(4, &[(0, r"C:\new_result")]), &q2);
        let (index, reveal) = s.take_ready_open().unwrap();
        assert_eq!((index, reveal), (0, false));
        assert_eq!(s.results.get(index).map(|i| i.path.as_str()), Some(r"C:\new_result"));
        assert!(s.pending_open.is_none());
    }

    #[test]
    fn enter_while_a_search_runs_is_deferred_and_without_defer_ignored() {
        let (mut s, q) = running_mft("a");
        assert_eq!(s.activate(&q, Some(0), true, false), None);
        assert!(s.pending_open.is_none(), "the main window ignores it");
        assert_eq!(s.activate(&q, Some(0), true, true), None);
        assert_eq!(s.pending_open, Some(true), "the launcher defers a reveal");
    }

    #[test]
    fn enter_opens_at_once_when_the_results_are_current() {
        let (mut s, q) = running_mft("a");
        s.on_event(searched(s.generation, 3, 3), &q);
        assert_eq!(s.activate(&q, Some(1), false, true), Some(1));
    }

    #[test]
    fn a_deferred_open_is_dropped_when_the_new_search_finds_nothing() {
        let (mut s, q) = running_mft("a");
        s.activate(&q, Some(0), false, true);
        s.on_event(searched(s.generation, 3, 0), &q);
        assert_eq!(s.take_ready_open(), None);
        assert!(s.pending_open.is_none());
    }

    #[test]
    fn enter_in_walk_mode_starts_a_due_search_and_opens_nothing() {
        let mut s = ready(Kind::Walk);
        s.stale = true;
        let q = query("a");
        assert_eq!(s.activate(&q, Some(0), false, true), None);
        assert!(matches!(s.state, SearchState::Running { .. }));
        assert!(matches!(s.outbox.as_slice(), [Request::Search { .. }]));
    }

    fn walk_session() -> Session {
        let q = query("a");
        let mut s = ready(Kind::Walk);
        s.start_search(&q);
        let gen = s.generation;
        s.on_event(
            Event::WalkItems {
                gen,
                items: vec![item(r"C:\b\beta.txt", 20), item(r"C:\a\alpha.txt", 10), item(r"C:\c\gamma.txt", 30)],
                total: 3,
            },
            &q,
        );
        s
    }

    fn finish_walk(s: &mut Session) {
        let q = query("a");
        let gen = s.generation;
        s.on_event(
            Event::WalkDone { gen, total: 3, scanned: 9, elapsed: Duration::from_millis(1), unreadable: 0, error: None },
            &q,
        );
    }

    fn run_jobs(s: &mut Session) {
        let q = query("a");
        for job in std::mem::take(&mut s.sort_jobs) {
            s.on_event(job.run(), &q);
        }
    }

    fn invalid_regex(text: &str) -> QueryState {
        QueryState { mode: crate::query::PatternMode::Regex, ..query(text) }
    }

    /// A launcher state: results for `foo` are shown and current, then the user types.
    fn mft_with_results() -> (Session, QueryState) {
        let q = invalid_regex("foo");
        let mut s = ready(Kind::Mft);
        s.start_search(&q);
        s.on_event(searched(s.generation, 3, 3), &q);
        s.on_event(rows_event(3, &[(0, r"C:\foo_result")]), &q);
        (s, q)
    }

    #[test]
    fn enter_after_a_bad_regex_opens_nothing_in_the_launcher() {
        let (mut s, _) = mft_with_results();
        let bad = invalid_regex("foo(");
        s.stale = true; // typed less than the debounce ago
        assert_eq!(s.activate(&bad, Some(0), false, true), None);
        assert_eq!(s.pending_open, Some(false));
        s.start_search(&bad); // the debounce fires and the filter does not compile
        assert!(s.filter_error.is_some());
        assert!(s.pending_open.is_none(), "the deferred open is dropped");
        assert_eq!(s.take_ready_open(), None, "row 0 of the old query must not open");
        assert_eq!(s.activate(&bad, Some(0), false, true), None, "a new Enter is not acted on either");
        assert!(s.pending_open.is_none(), "no search is coming, so nothing waits");
    }

    #[test]
    fn enter_after_a_bad_regex_opens_nothing_in_the_main_window() {
        let (mut s, _) = mft_with_results();
        let bad = invalid_regex("foo(");
        s.start_search(&bad);
        assert!(s.filter_error.is_some() && !s.stale);
        assert_eq!(s.activate(&bad, Some(0), false, false), None);
        assert_eq!(s.activate(&bad, Some(0), true, false), None);
    }

    #[test]
    fn enter_after_a_bad_regex_opens_nothing_in_walk_mode_either() {
        let mut s = ready(Kind::Walk);
        let q = invalid_regex("foo");
        s.stale = true;
        s.start_search(&q);
        let gen = s.generation;
        s.on_event(Event::WalkItems { gen, items: vec![item(r"C:\foo.txt", 1)], total: 1 }, &q);
        finish_walk(&mut s);
        let bad = invalid_regex("foo(");
        s.stale = true;
        assert_eq!(s.activate(&bad, Some(0), false, false), None, "the first Enter starts the search");
        assert!(s.filter_error.is_some());
        assert_eq!(s.activate(&bad, Some(0), false, false), None, "the old results do not open");
    }

    #[test]
    fn an_invalid_chip_value_blocks_an_open_like_a_bad_regex() {
        let (mut s, q) = mft_with_results();
        let bad = QueryState { size: Some("10M".into()), ..q };
        s.stale = true;
        assert_eq!(s.activate(&bad, Some(0), false, true), None);
        s.start_search(&bad);
        assert_eq!(s.filter_error.as_ref().map(|e| e.field), Some("size"));
        assert_eq!(s.take_ready_open(), None);
        assert_eq!(s.activate(&bad, Some(0), false, false), None);
        // Fixing the value starts a real search again and the filter error is gone.
        let fixed = QueryState { size: Some("+10M".into()), ..bad };
        s.start_search(&fixed);
        assert!(s.filter_error.is_none());
        assert!(s.results_outdated(), "the new search runs");
    }

    fn with_pending() -> (Session, QueryState, QueryState) {
        let (mut s, q) = mft_with_results();
        s.stale = true;
        assert_eq!(s.activate(&q, Some(0), false, true), None);
        assert_eq!(s.pending_open, Some(false));
        let seen = q.clone();
        (s, q, seen)
    }

    #[test]
    fn a_change_of_text_mode_or_filter_after_enter_drops_the_pending_open() {
        type Change = fn(&mut QueryState);
        let changes: [(&str, Change); 5] = [
            ("text", |q| q.text.push('x')),
            ("mode", |q| q.mode = crate::query::PatternMode::Glob),
            ("type", |q| q.entry_type = Some(lsplus::filter::EntryType::Dir)),
            ("chip", |q| q.ext = Some("pdf".into())),
            ("flag", |q| q.full_path = true),
        ];
        for (name, change) in changes {
            let (mut s, mut q, mut seen) = with_pending();
            assert!(!s.sync_query(&q, &mut seen), "no change yet");
            assert_eq!(s.pending_open, Some(false), "{name}: no change keeps it");
            change(&mut q);
            assert!(s.sync_query(&q, &mut seen), "{name}");
            assert!(s.pending_open.is_none(), "{name}: the open belongs to the old query");
            assert!(s.stale && s.last_change.is_some());
        }
    }

    #[test]
    fn a_scope_change_after_enter_drops_the_pending_open() {
        let (mut s, q, _) = with_pending();
        s.reset_for_scope(2, &q);
        assert!(s.pending_open.is_none());
    }

    #[test]
    fn the_arrow_keys_do_nothing_while_a_walk_sort_runs() {
        let mut s = walk_session();
        finish_walk(&mut s);
        s.selected = Some(1);
        assert!(s.click_sort(SortKey::Name));
        assert!(s.results.is_sorting());
        s.move_selection(1);
        assert_eq!(s.selected, None, "the header click cleared it and the arrows do not set it");
        run_jobs(&mut s);
        s.move_selection(1);
        assert_eq!(s.selected, Some(0), "after the sort the arrows work again");
    }

    #[test]
    fn ctrl_enter_starts_a_due_walk_search_and_reveals_nothing() {
        let mut s = ready(Kind::Walk);
        s.stale = true;
        assert_eq!(s.activate(&query("a"), Some(0), true, true), None);
        assert!(matches!(s.state, SearchState::Running { .. }), "it started the search");
        assert!(matches!(s.outbox.as_slice(), [Request::Search { .. }]));
        assert!(s.pending_open.is_none());
    }

    #[test]
    fn a_walk_header_click_sorts_off_the_ui_thread() {
        let mut s = walk_session();
        finish_walk(&mut s);
        assert!(s.click_sort(SortKey::Name));
        assert!(s.sort_jobs.len() == 1 && s.results.is_sorting(), "the items go to a job");
        assert!(s.results.get(0).is_none());
        run_jobs(&mut s);
        assert_eq!(s.results.get(0).map(|i| i.path.as_str()), Some(r"C:\a\alpha.txt"), "sorted by name");
        assert!(!s.results.is_sorting());
    }

    #[test]
    fn the_sort_at_the_end_of_a_walk_keeps_the_selection_and_launcher_row() {
        let mut s = walk_session();
        s.sort = Some(Sort { key: SortKey::Name, ascending: true });
        s.selected = Some(0); // beta.txt in arrival order
        s.launcher_sel = 2; // gamma.txt
        finish_walk(&mut s);
        run_jobs(&mut s);
        let at = |i: usize| s.results.get(i).map(|it| it.path.clone());
        assert_eq!(at(0).as_deref(), Some(r"C:\a\alpha.txt"));
        assert_eq!(s.selected.and_then(at).as_deref(), Some(r"C:\b\beta.txt"), "still beta.txt");
        assert_eq!(at(s.launcher_sel).as_deref(), Some(r"C:\c\gamma.txt"), "still gamma.txt");
    }

    #[test]
    fn a_walk_sort_result_of_an_old_search_is_dropped() {
        let mut s = walk_session();
        s.sort = Some(Sort { key: SortKey::Size, ascending: false });
        finish_walk(&mut s);
        let jobs = std::mem::take(&mut s.sort_jobs);
        s.start_search(&query("ab"));
        let q = query("ab");
        for job in jobs {
            s.on_event(job.run(), &q);
        }
        assert_eq!(s.results.shown, 0);
        assert!(s.results.get(0).is_none(), "the old items do not come back");
    }

    #[test]
    fn a_header_click_is_ignored_while_a_sort_runs() {
        let mut s = walk_session();
        finish_walk(&mut s);
        assert!(s.click_sort(SortKey::Name));
        assert!(!s.click_sort(SortKey::Size));
        assert_eq!(s.sort_jobs.len(), 1);
    }

    #[test]
    fn a_sort_above_the_limit_is_refused_with_a_message() {
        let q = query("a");
        let mut s = ready(Kind::Mft);
        s.start_search(&q);
        s.on_event(
            Event::Searched {
                gen: s.generation,
                view: 1,
                total: 200_000,
                shown: 200_000,
                entries: 1,
                elapsed: Duration::ZERO,
                sorted_by: None,
                sort_skipped: false,
                journal_active: true,
            },
            &q,
        );
        assert!(!s.click_sort(SortKey::Size));
        assert!(s.message.is_some() && s.sort.is_none() && s.outbox.iter().all(|r| !matches!(r, Request::Sort { .. })));
        assert!(s.click_sort(SortKey::Name), "name sort has no limit");
    }

    fn selected_paths(s: &Session) -> Vec<String> {
        s.selection.entries().into_iter().map(|(p, _)| p).collect()
    }

    /// Five rows of view 3, and row 2 is not loaded.
    fn session_with_rows() -> (Session, QueryState) {
        let (mut s, q) = running_mft("a");
        s.on_event(searched(s.generation, 3, 5), &q);
        s.on_event(rows_event(3, &[(0, r"C:\a"), (1, r"C:\b"), (3, r"C:\d"), (4, r"C:\e")]), &q);
        (s, q)
    }

    #[test]
    fn a_plain_click_selects_only_that_row_and_a_ctrl_shift_click_keeps_the_others() {
        let (mut s, _) = session_with_rows();
        s.click_row(0, true, false);
        s.click_row(1, true, false);
        s.click_row(3, false, false);
        assert_eq!((s.selected, selected_paths(&s)), (Some(3), vec![r"C:\d".to_string()]));
        s.click_row(3, false, false);
        assert_eq!(selected_paths(&s), [r"C:\d"], "a double-click keeps the row");
        s.click_row(4, false, true);
        assert_eq!(selected_paths(&s), [r"C:\d", r"C:\e"]);
        s.click_row(0, true, false);
        s.click_row(1, true, true);
        assert_eq!(selected_paths(&s), [r"C:\a", r"C:\b", r"C:\d", r"C:\e"], "Ctrl+Shift adds the range");
        s.click_row(1, false, true);
        assert_eq!(selected_paths(&s), [r"C:\a", r"C:\b"], "Shift alone replaces the selection");
    }

    #[test]
    fn select_all_takes_the_loaded_rows_and_asks_for_the_others() {
        let (mut s, q) = session_with_rows();
        assert!(!s.all_selected());
        s.outbox.clear();
        s.toggle_all();
        assert_eq!(selected_paths(&s).len(), 4);
        assert!(s.all_selected(), "the box is set while row 2 loads");
        assert!(matches!(s.outbox.as_slice(), [Request::Rows { view: 3, indices }] if indices == &[2]));
        s.on_event(rows_event(9, &[(2, r"C:\old")]), &q);
        assert_eq!(selected_paths(&s).len(), 4, "a row of an old view does not join");
        s.on_event(rows_event(3, &[(2, r"C:\c")]), &q);
        assert_eq!(selected_paths(&s), [r"C:\a", r"C:\b", r"C:\c", r"C:\d", r"C:\e"]);
        // A Ctrl+click ends "select all": the box is clear again.
        s.click_row(0, true, false);
        assert!(!s.all_selected() && selected_paths(&s).len() == 4);
        s.click_row(0, true, false);
        assert!(s.all_selected(), "each row is a member");
        s.toggle_all();
        assert!(s.selection.is_empty() && !s.all_selected());
    }

    #[test]
    fn select_all_asks_again_after_a_sort_and_has_a_limit() {
        let (mut s, q) = session_with_rows();
        s.toggle_all();
        s.outbox.clear();
        s.sort = Some(Sort { key: SortKey::Name, ascending: true });
        s.on_event(Event::Sorted { gen: s.generation, view: 4, skipped: false }, &q);
        assert!(matches!(s.outbox.as_slice(), [Request::Rows { view: 4, indices }] if indices.len() == 5));
        s.on_event(searched(s.generation, 5, SORT_LIMIT + 1), &q);
        s.toggle_all();
        assert!(s.selection.is_empty() && !s.all_selected());
        assert!(s.message.as_ref().is_some_and(|m| m.error && m.text.starts_with("Select all works for")));
        s.on_event(searched(s.generation, 6, ROWS_PART * 2 + 1), &q);
        s.outbox.clear();
        s.toggle_all();
        assert_eq!(s.outbox.len(), 3, "the rows are asked for in parts");
    }

    #[test]
    fn select_all_in_a_walk_takes_the_later_items_up_to_the_limit() {
        let q = query("a");
        let mut s = Session::new(1);
        s.on_event(Event::Ready { scope_id: 1, kind: Kind::Walk, entries: 0, journal_active: true }, &q);
        s.start_search(&q);
        let gen = s.generation;
        let items = |from: usize, count: usize| -> Vec<Item> { (from..from + count).map(|i| item(&format!(r"C:\f{i}"), 1)).collect() };
        s.on_event(Event::WalkItems { gen, items: items(0, 2), total: 2 }, &q);
        s.toggle_all();
        s.on_event(Event::WalkItems { gen, items: items(2, 3), total: 5 }, &q);
        assert!(s.all_selected() && s.selection.len() == 5);
        s.on_event(Event::WalkItems { gen, items: items(5, SORT_LIMIT), total: SORT_LIMIT as u64 + 5 }, &q);
        assert!(!s.all_selected() && s.selection.len() == 5, "past the limit the box is clear and the members stay");
        assert!(s.message.as_ref().is_some_and(|m| m.text.starts_with("Select all works for")));
    }

    #[test]
    fn a_ctrl_click_toggles_the_row_and_moves_the_cursor() {
        let (mut s, _) = session_with_rows();
        s.click_row(1, true, false);
        assert_eq!((s.selected, selected_paths(&s)), (Some(1), vec![r"C:\b".to_string()]));
        s.click_row(3, true, false);
        assert_eq!(selected_paths(&s), [r"C:\b", r"C:\d"]);
        s.click_row(1, true, false);
        assert_eq!((s.selected, selected_paths(&s)), (Some(1), vec![r"C:\d".to_string()]), "the cursor moves also on removal");
    }

    #[test]
    fn a_shift_click_selects_the_loaded_rows_of_the_range() {
        let (mut s, _) = session_with_rows();
        s.click_row(0, true, false);
        s.click_row(4, false, true);
        assert_eq!(selected_paths(&s), [r"C:\a", r"C:\b", r"C:\d", r"C:\e"], "row 2 is not loaded");
        assert_eq!(s.selected, Some(4));
    }

    #[test]
    fn a_click_on_a_row_that_is_not_loaded_moves_only_the_cursor() {
        let (mut s, _) = session_with_rows();
        s.click_row(2, true, false);
        assert_eq!(s.selected, Some(2));
        assert!(s.selection.is_empty());
    }

    #[test]
    fn a_new_search_a_new_scope_and_new_results_clear_the_selection_and_a_sort_keeps_it() {
        let (mut s, q) = session_with_rows();
        s.click_row(0, true, false);
        s.click_row(1, true, false);
        s.sort = Some(Sort { key: SortKey::Name, ascending: true });
        s.on_event(Event::Sorted { gen: s.generation, view: 4, skipped: false }, &q);
        assert_eq!(selected_paths(&s), [r"C:\a", r"C:\b"], "a sort keeps it");
        s.start_search(&query("ab"));
        assert!(s.selection.is_empty(), "a new search");
        s.on_event(searched(s.generation, 5, 5), &q);
        s.on_event(rows_event(5, &[(0, r"C:\a")]), &q);
        s.click_row(0, true, false);
        s.on_event(searched(s.generation, 6, 5), &q);
        assert!(s.selection.is_empty(), "new results");
        s.click_row(0, true, false);
        s.reset_for_scope(2, &q);
        assert!(s.selection.is_empty(), "a new scope");
        let (mut s, _) = session_with_rows();
        s.click_row(0, true, false);
        s.start_search(&query(""));
        assert!(s.selection.is_empty(), "an empty query clears the results");
    }

    #[test]
    fn a_query_that_does_not_compile_keeps_the_selection_of_the_shown_results() {
        let (mut s, _) = session_with_rows();
        s.click_row(0, true, false);
        s.start_search(&invalid_regex("a("));
        assert!(s.filter_error.is_some());
        assert_eq!(selected_paths(&s), [r"C:\a"], "the results did not change");
    }
}
