//! Fallback engine: a parallel directory walk with `FindFirstFileExW`.
//!
//! The walk does not follow reparse points (junctions, symbolic links), so it cannot loop.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::Duration;

use crate::filter::{is_hidden, Filter};
use crate::index::attr;
use crate::ntfs::find::{read_dir, FindData};
use crate::ntfs::meta::FileMeta;
use crate::ntfs::volume::strip_verbatim;
use crate::ntfs::NtfsError;
use crate::output::{join_display, Item, ItemSink};

/// Counters of one walk.
#[derive(Debug, Default)]
pub struct WalkOutcome {
    pub scanned: u64,
    /// Directories below PATH that could not be read (for example, access denied),
    /// each with its Win32 error code and path.
    pub unreadable: Vec<NtfsError>,
}

struct Shared<'a> {
    filter: &'a Filter,
    display_base: &'a str,
    abs_base: &'a str,
    stop: AtomicBool,
    scanned: AtomicU64,
    unreadable: Mutex<Vec<NtfsError>>,
}

/// Without a new match for this time, the sink is told to send on what it holds.
const IDLE_AFTER: Duration = Duration::from_millis(100);

type SubDir = (Vec<u16>, String);

fn join_rel(rel: &str, name: &str) -> String {
    if rel.is_empty() {
        name.to_string()
    } else {
        let mut s = String::with_capacity(rel.len() + 1 + name.len());
        s.push_str(rel);
        s.push('\\');
        s.push_str(name);
        s
    }
}

/// Reads one directory. Collects matches in `items` and the directories to enter in `subdirs`.
/// `depth` is the depth of `dir` (PATH = 0).
fn visit(shared: &Shared<'_>, dir: &[u16], rel: &str, depth: u32, items: &mut Vec<Item>, subdirs: &mut Vec<SubDir>) -> Result<(), NtfsError> {
    let filter = shared.filter;
    let entry_depth = depth.saturating_add(1);
    let mut scanned = 0u64;
    let result = read_dir(dir, |e: &FindData<'_>| {
        scanned += 1;
        let attrs = e.attributes;
        let name = String::from_utf16_lossy(e.name);
        let child_rel = join_rel(rel, &name);
        let enter = attrs & attr::DIRECTORY != 0
            && attrs & attr::REPARSE_POINT == 0
            && entry_depth < filter.max_depth
            && (filter.include_hidden || !is_hidden(attrs));
        if enter {
            let mut w = Vec::with_capacity(dir.len() + 1 + e.name.len());
            w.extend_from_slice(dir);
            if w.last() != Some(&u16::from(b'\\')) {
                w.push(u16::from(b'\\'));
            }
            w.extend_from_slice(e.name);
            subdirs.push((w, child_rel.clone()));
        }
        if entry_depth > filter.max_depth
            || !filter.match_attrs(attrs)
            || !filter.match_ext(&name)
            || !filter.match_name(&name)
        {
            return;
        }
        if filter.full_path && !filter.matcher.is_match(&join_display(shared.abs_base, &child_rel)) {
            return;
        }
        let meta = FileMeta { size: e.size, mtime: e.mtime };
        if !filter.match_meta(attrs, Some(meta)) {
            return;
        }
        items.push(Item::new(join_display(shared.display_base, &child_rel), attrs, Some(meta)));
    });
    shared.scanned.fetch_add(scanned, Ordering::Relaxed);
    result
}

fn spawn_dir<'s>(scope: &rayon::Scope<'s>, shared: &'s Shared<'s>, dir: Vec<u16>, rel: String, depth: u32, tx: Sender<Vec<Item>>) {
    scope.spawn(move |s| {
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        let mut items = Vec::new();
        let mut subdirs = Vec::new();
        if let Err(e) = visit(shared, &dir, &rel, depth, &mut items, &mut subdirs) {
            if let Ok(mut errors) = shared.unreadable.lock() {
                errors.push(e);
            }
            return;
        }
        if !items.is_empty() && tx.send(items).is_err() {
            return;
        }
        for (d, r) in subdirs {
            spawn_dir(s, shared, d, r, depth + 1, tx.clone());
        }
    });
}

/// Feeds the batches of the workers to `sink` until all workers end or the sink wants no more.
fn receive<S: ItemSink>(rx: &Receiver<Vec<Item>>, sink: &mut S) -> io::Result<()> {
    loop {
        let batch = match rx.recv_timeout(IDLE_AFTER) {
            Ok(batch) => batch,
            Err(RecvTimeoutError::Timeout) => {
                sink.idle()?;
                if !sink.wants_more() {
                    return Ok(());
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        for item in batch {
            if !sink.wants_more() {
                return Ok(());
            }
            sink.push(item)?;
        }
        // One batch is one complete directory: print its `-l` group now.
        sink.end_group()?;
    }
}

/// Walks `root` (an absolute path, `\\?\` form allowed) and pushes matches to `sink`.
///
/// The entries of `root` come first, in directory order. The subdirectories are read in
/// parallel, so their order changes from run to run. An error on `root` itself is returned;
/// errors below it are collected in `unreadable`.
pub fn walk<S: ItemSink>(root: &Path, display_base: &str, filter: &Filter, sink: &mut S) -> anyhow::Result<WalkOutcome> {
    let root_wide: Vec<u16> = root.as_os_str().encode_wide().collect();
    let root_text = root.to_string_lossy();
    let shared = Shared {
        filter,
        display_base,
        abs_base: strip_verbatim(&root_text),
        stop: AtomicBool::new(false),
        scanned: AtomicU64::new(0),
        unreadable: Mutex::new(Vec::new()),
    };

    let mut items = Vec::new();
    let mut subdirs = Vec::new();
    visit(&shared, &root_wide, "", 0, &mut items, &mut subdirs)?;
    for item in items {
        if !sink.wants_more() {
            break;
        }
        sink.push(item)?;
    }
    sink.end_group()?;

    if !subdirs.is_empty() && sink.wants_more() {
        let (tx, rx) = mpsc::channel::<Vec<Item>>();
        let shared_ref = &shared;
        std::thread::scope(|s| {
            s.spawn(move || {
                rayon::scope(|rs| {
                    for (d, r) in subdirs {
                        spawn_dir(rs, shared_ref, d, r, 1, tx.clone());
                    }
                });
            });
            let result = receive(&rx, sink);
            // The workers see the closed channel and the stop flag, and end.
            drop(rx);
            shared.stop.store(true, Ordering::Relaxed);
            result
        })?;
    }

    let unreadable = shared.unreadable.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    Ok(WalkOutcome { scanned: shared.scanned.load(Ordering::Relaxed), unreadable })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reports each call to the test thread. It wants no more after `idle_max` idle calls.
    struct Probe {
        calls: Sender<&'static str>,
        idle: usize,
        idle_max: usize,
    }

    impl ItemSink for Probe {
        fn wants_more(&self) -> bool {
            self.idle < self.idle_max
        }
        fn push(&mut self, _: Item) -> io::Result<()> {
            let _ = self.calls.send("push");
            Ok(())
        }
        fn end_group(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn idle(&mut self) -> io::Result<()> {
            self.idle += 1;
            let _ = self.calls.send("idle");
            Ok(())
        }
    }

    #[test]
    fn a_slow_walk_tells_the_sink_that_it_is_idle_and_sees_a_cancel() {
        let (tx, rx) = mpsc::channel();
        let (calls, seen) = mpsc::channel();
        tx.send(vec![Item::new("a".into(), 0, None)]).unwrap();
        // `tx` stays open, like a worker in a slow directory. Without the idle check, this hangs.
        receive(&rx, &mut Probe { calls, idle: 0, idle_max: 2 }).unwrap();
        assert_eq!(seen.iter().collect::<Vec<_>>(), ["push", "idle", "idle"]);
        drop(tx);
    }
}
