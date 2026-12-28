//! The sink that feeds the results of a walk or of a running index load to the UI in batches.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lsplus::output::{Item, ItemSink};

/// A batch goes out when it holds this many items, or when this time has passed.
const BATCH_MAX: usize = 512;
const BATCH_EVERY: Duration = Duration::from_millis(60);

/// Keeps the first `cap` items, counts all of them, and stops the walk when `cancel` is set.
/// `emit` gets each batch with the match count so far.
pub struct WalkSink<F: FnMut(Vec<Item>, u64)> {
    cancel: Arc<AtomicBool>,
    cap: usize,
    kept: usize,
    total: u64,
    reported: u64,
    batch: Vec<Item>,
    last_flush: Instant,
    emit: F,
}

impl<F: FnMut(Vec<Item>, u64)> WalkSink<F> {
    pub fn new(cancel: Arc<AtomicBool>, cap: usize, emit: F) -> Self {
        Self { cancel, cap, kept: 0, total: 0, reported: 0, batch: Vec::new(), last_flush: Instant::now(), emit }
    }

    fn flush(&mut self) {
        self.reported = self.total;
        self.last_flush = Instant::now();
        (self.emit)(std::mem::take(&mut self.batch), self.total);
    }

    /// Sends the last items and returns the match count.
    pub fn finish(mut self) -> u64 {
        self.flush_waiting();
        self.total
    }

    /// `true` while the table still takes rows. After that, only the count goes on.
    pub fn keeps_rows(&self) -> bool {
        self.kept < self.cap
    }

    fn flush_waiting(&mut self) {
        if self.reported != self.total {
            self.flush();
        }
    }
}

impl<F: FnMut(Vec<Item>, u64)> ItemSink for WalkSink<F> {
    fn wants_more(&self) -> bool {
        !self.cancel.load(Ordering::Relaxed)
    }

    fn push(&mut self, item: Item) -> io::Result<()> {
        self.total += 1;
        if self.kept < self.cap {
            self.kept += 1;
            self.batch.push(item);
        }
        if self.batch.len() >= BATCH_MAX || (self.total != self.reported && self.last_flush.elapsed() >= BATCH_EVERY) {
            self.flush();
        }
        Ok(())
    }

    fn end_group(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn idle(&mut self) -> io::Result<()> {
        self.flush_waiting();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsplus::filter::{compile_pattern, Filter};
    use lsplus::index::attr;
    use lsplus::walk::walk;

    fn item(n: usize) -> Item {
        Item::new(format!(r"C:\dir\file{n}.txt"), attr::ARCHIVE, None)
    }

    fn collect(cap: usize, count: usize) -> (Vec<Item>, Vec<u64>, u64) {
        let mut items = Vec::new();
        let mut totals = Vec::new();
        let mut sink = WalkSink::new(Arc::new(AtomicBool::new(false)), cap, |batch, total| {
            items.extend(batch);
            totals.push(total);
        });
        for n in 0..count {
            sink.push(item(n)).unwrap();
        }
        let total = sink.finish();
        (items, totals, total)
    }

    #[test]
    fn it_collects_every_item_in_order() {
        let (items, totals, total) = collect(5_000, 1_300);
        assert_eq!(total, 1_300);
        assert_eq!(items.len(), 1_300);
        assert_eq!(items[0].path, r"C:\dir\file0.txt");
        assert_eq!(items[1_299].path, r"C:\dir\file1299.txt");
        assert!(totals.windows(2).all(|w| w[0] <= w[1]), "the count never goes down");
        assert_eq!(totals.last(), Some(&1_300));
    }

    #[test]
    fn it_keeps_only_the_first_items_past_the_cap_but_counts_all() {
        let (items, totals, total) = collect(5, 900);
        assert_eq!(total, 900);
        assert_eq!(items.len(), 5);
        assert_eq!(items[4].path, r"C:\dir\file4.txt");
        assert_eq!(totals.last(), Some(&900), "the last count is sent although no item is kept");
    }

    #[test]
    fn waiting_items_go_out_when_no_match_arrives() {
        let sent = std::cell::RefCell::new(Vec::new());
        let mut sink = WalkSink::new(Arc::new(AtomicBool::new(false)), 1, |batch, total| sent.borrow_mut().push((batch.len(), total)));
        sink.last_flush = Instant::now() + Duration::from_secs(60); // no flush by time in `push`
        sink.push(item(0)).unwrap();
        assert!(sent.borrow().is_empty());
        sink.idle().unwrap();
        sink.idle().unwrap();
        assert_eq!(*sent.borrow(), [(1, 1)], "one flush, and none when nothing waits");
        sink.last_flush = Instant::now() + Duration::from_secs(60);
        sink.push(item(1)).unwrap();
        assert!(!sink.keeps_rows());
        sink.idle().unwrap();
        assert_eq!(*sent.borrow(), [(1, 1), (0, 2)], "past the cap the count still goes out");
    }

    #[test]
    fn a_walk_stops_accepting_items_after_the_flag_is_set() {
        let dir = std::env::temp_dir().join(format!("lsplus-gui-walk-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let files = BATCH_MAX * 4;
        for n in 0..files {
            std::fs::write(dir.join(format!("f{n}.txt")), "x").unwrap();
        }
        let root = std::fs::canonicalize(&dir).unwrap();
        let filter = Filter { max_depth: u32::MAX, ..Filter::default() };
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let mut received = 0usize;
        // The first batch reaches the UI, which then starts a new search and sets the flag.
        let mut sink = WalkSink::new(cancel, usize::MAX, |batch, _| {
            received += batch.len();
            flag.store(true, Ordering::Relaxed);
        });
        walk(&root, "", &filter, &mut sink).unwrap();
        assert!(!sink.wants_more());
        let total = sink.finish();
        assert_eq!(total as usize, BATCH_MAX, "the walk stopped right after the first batch");
        assert!(total < files as u64);
        assert_eq!(received, BATCH_MAX);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn it_receives_the_matches_of_a_real_walk() {
        let dir = std::env::temp_dir().join(format!("lsplus-gui-walk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub").join("deep")).unwrap();
        for path in ["needle1.txt", "hay.txt", "sub/needle2.txt", "sub/deep/needle3.log"] {
            std::fs::write(dir.join(path), "x").unwrap();
        }
        let root = std::fs::canonicalize(&dir).unwrap();
        let filter = Filter {
            matcher: compile_pattern(Some("needle"), false, false, false).unwrap(),
            max_depth: u32::MAX,
            ..Filter::default()
        };
        let mut items = Vec::new();
        let mut sink = WalkSink::new(Arc::new(AtomicBool::new(false)), 100, |batch, _| items.extend(batch));
        walk(&root, "BASE", &filter, &mut sink).unwrap();
        assert_eq!(sink.finish(), 3);
        let mut names: Vec<&str> = items.iter().map(Item::name).collect();
        names.sort_unstable();
        assert_eq!(names, ["needle1.txt", "needle2.txt", "needle3.log"]);
        assert!(items.iter().all(|it| it.path.starts_with("BASE\\")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_cancelled_walk_ends_early() {
        let dir = std::env::temp_dir().join(format!("lsplus-gui-walk-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for n in 0..50 {
            std::fs::write(dir.join(format!("f{n}.txt")), "x").unwrap();
        }
        let root = std::fs::canonicalize(&dir).unwrap();
        let filter = Filter { max_depth: u32::MAX, ..Filter::default() };
        let cancel = Arc::new(AtomicBool::new(true));
        let mut sink = WalkSink::new(cancel, 100, |_, _| {});
        walk(&root, "", &filter, &mut sink).unwrap();
        assert_eq!(sink.finish(), 0, "a walk that starts cancelled reports nothing");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
