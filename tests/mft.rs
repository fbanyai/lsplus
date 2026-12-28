//! Tests of the MFT engine against a real NTFS volume.
//!
//! They need an elevated process, and the temp directory must be on an NTFS volume.
//! Run them from an elevated prompt:
//!
//! ```text
//! cargo test --test mft -- --ignored --test-threads=1
//! ```
//!
//! Each run enumerates the whole volume of `%TEMP%`, so they take some seconds.

mod common;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use common::{lines, run, TempTree};
use lsplus::app::{build_index_live, EngineChoice};
use lsplus::cache::{CacheOutcome, LiveIndex};
use lsplus::filter::{compile_pattern, is_hidden, Filter};
use lsplus::index::{attr, PathResolver, Scope};
use lsplus::live::{Folders, LiveSearch};
use lsplus::ntfs::meta::{file_id_of_path, FolderSource, OpenByIdSource};
use lsplus::ntfs::volume::{self, Volume};
use lsplus::search;

const ELEVATED: &str = "needs an elevated prompt: cargo test --test mft -- --ignored --test-threads=1";

/// Fails at once without elevation. Else a test with a second thread would never end.
fn require_admin() {
    assert!(lsplus::ntfs::sys::is_elevated(), "{ELEVATED}");
}

fn tree() -> TempTree {
    let t = TempTree::new("mft");
    t.file("README.md", 10);
    t.file(r"src\main.rs", 3_000);
    t.file(r"src\deep\inner\leaf.rs", 5);
    t.file(r"secret\inside.txt", 1);
    common::hide(&t.path().join("secret"));
    t.dir("empty");
    t
}

/// Runs `lsplus <flags> <base> [pattern]` with both engines.
fn both(base: &str, flags: &[&str], pattern: Option<&str>) -> (Vec<String>, Vec<String>) {
    let mut full: Vec<&str> = flags.to_vec();
    full.push(base);
    full.extend(pattern);
    let mft = lines(&run(EngineChoice::Mft, &full).1, base);
    let walk = lines(&run(EngineChoice::Walk, &full).1, base);
    (mft, walk)
}

#[test]
#[ignore = "needs an elevated prompt: cargo test --test mft -- --ignored --test-threads=1"]
fn mft_results_match_the_walk() {
    require_admin();
    let t = tree();
    let base = t.arg();
    let cases: [(&[&str], Option<&str>); 5] = [
        (&["-r"], None),
        (&["-r", "-a"], None),
        (&["--max-depth", "2", "-g"], Some("*.rs")),
        (&["-r", "-t", "d", "-a"], None),
        (&["-r", "-p"], Some("inner")),
    ];
    for (flags, pattern) in cases {
        let (mft, walk) = both(&base, flags, pattern);
        assert!(!mft.is_empty(), "{flags:?} {pattern:?}: {ELEVATED}");
        assert_eq!(mft, walk, "{flags:?} {pattern:?}");
    }
}

#[test]
#[ignore = "needs an elevated prompt: cargo test --test mft -- --ignored --test-threads=1"]
fn mft_metadata_matches_the_walk() {
    require_admin();
    let t = tree();
    let base = t.arg();
    let fields = |engine| -> BTreeSet<(String, Option<u64>, String)> {
        run(engine, &["-r", "--json", "--size", "+1", &base])
            .1
            .lines()
            .map(|l| {
                let v: serde_json::Value = serde_json::from_str(l).unwrap();
                (v["name"].as_str().unwrap().to_string(), v["size"].as_u64(), v["mtime"].as_str().unwrap().to_string())
            })
            .collect()
    };
    let mft = fields(EngineChoice::Mft);
    assert_eq!(mft.len(), 3);
    assert_eq!(mft, fields(EngineChoice::Walk));
}

#[test]
#[ignore = "needs an elevated prompt: cargo test --test mft -- --ignored --test-threads=1"]
fn volume_root_has_many_entries() {
    require_admin();
    let temp = std::env::temp_dir();
    let root: String = temp.to_string_lossy().chars().take(3).collect();
    let (n, out) = run(EngineChoice::Mft, &["-r", "-a", "--count", &root]);
    assert!(n > 1_000, "only {n} entries on {root}");
    assert_eq!(out, format!("{n}\n"));
}

#[test]
#[ignore = "needs an elevated prompt: cargo test --test mft -- --ignored --test-threads=1"]
fn cache_follows_the_journal() {
    require_admin();
    let t = tree();
    let appdata = TempTree::new("appdata");
    // The test must not touch the real cache. No other test reads LOCALAPPDATA.
    std::env::set_var("LOCALAPPDATA", appdata.path());
    let base = t.arg();
    let find = || run(EngineChoice::Mft, &["-r", "--cache", &base, "journal-probe"]).0;

    assert_eq!(find(), 0, "first run: full scan and cache write");
    let cache_dir = appdata.path().join("lsplus");
    assert_eq!(std::fs::read_dir(&cache_dir).unwrap().count(), 1, "one cache file");

    let probe = t.file(r"src\journal-probe.txt", 1);
    assert_eq!(find(), 1, "a new file comes from the journal");

    std::fs::rename(&probe, t.path().join("journal-probe-renamed.txt")).unwrap();
    let (_, out) = run(EngineChoice::Mft, &["-r", "--cache", &base, "journal-probe"]);
    assert_eq!(lines(&out, &base), ["journal-probe-renamed.txt"], "a rename moves the entry");

    std::fs::remove_file(t.path().join("journal-probe-renamed.txt")).unwrap();
    assert_eq!(find(), 0, "a deleted file is removed");

    // Hard links: the cache must never show a link that was deleted.
    let a = t.file("hl-probe-a.txt", 1);
    let b = t.path().join("hl-probe-b.txt");
    let run_hl = || lines(&run(EngineChoice::Mft, &["-r", "--cache", &base, "hl-probe"]).1, &base);
    assert_eq!(run_hl(), ["hl-probe-a.txt"]);
    std::fs::hard_link(&a, &b).unwrap();
    assert_eq!(run_hl().len(), 1, "one name for each file");
    std::fs::remove_file(&b).unwrap();
    assert_eq!(run_hl(), ["hl-probe-a.txt"], "the deleted link b is not shown");
    std::fs::hard_link(&a, &b).unwrap();
    std::fs::remove_file(&a).unwrap();
    assert_eq!(run_hl(), ["hl-probe-b.txt"], "the deleted link a is not shown");

    // The same with a parent path longer than MAX_PATH.
    let mut deep = String::new();
    for _ in 0..5 {
        deep.push_str(&"p".repeat(60));
        deep.push('\\');
    }
    let long_dir = format!(r"\\?\{}\{deep}", t.arg());
    std::fs::create_dir_all(&long_dir).unwrap();
    assert!(long_dir.len() > 300);
    let la = format!("{long_dir}hl-probe-long-a.txt");
    let lb = format!("{long_dir}hl-probe-long-b.txt");
    std::fs::write(&la, b"x").unwrap();
    let run_long = || lines(&run(EngineChoice::Mft, &["-r", "--cache", &base, "hl-probe-long"]).1, &base);
    assert_eq!(run_long().len(), 1);
    std::fs::hard_link(&la, &lb).unwrap();
    std::fs::remove_file(&la).unwrap();
    let names = run_long();
    assert_eq!(names.len(), 1);
    assert!(names[0].ends_with("hl-probe-long-b.txt"), "long path: {names:?}");
}

#[test]
#[ignore = "needs an elevated prompt: cargo test --test mft -- --ignored --test-threads=1"]
fn live_index_follows_the_journal() {
    require_admin();
    let t = tree();
    let appdata = TempTree::new("appdata-live");
    // The test must not touch the real cache. It sets a process-wide variable, like
    // `cache_follows_the_journal`, so the tests run with --test-threads=1.
    std::env::set_var("LOCALAPPDATA", appdata.path());
    let vol = Volume::open(volume::locate(t.path()).unwrap()).unwrap();
    let has = |live: &LiveIndex, name: &str| (0..live.index().len() as u32).any(|i| live.index().is_live(i) && live.index().name(i) == name);
    // The full path of the live entry with this name, built from the parent links.
    let path_of = |live: &LiveIndex, name: &str| -> Option<String> {
        let index = live.index();
        let i = (0..index.len() as u32).find(|&i| index.is_live(i) && index.name(i) == name)?;
        let mut out = String::new();
        PathResolver::new(index).full_path(i, &mut out);
        Some(out)
    };
    let base = std::fs::canonicalize(t.path()).unwrap();
    let base = volume::strip_verbatim(&base.to_string_lossy()).to_string();
    let same = |got: Option<String>, want: String| {
        assert!(got.as_deref().is_some_and(|g| g.eq_ignore_ascii_case(&want)), "{got:?} != {want}");
    };

    let (mut live, outcome, _) = LiveIndex::open(&vol).unwrap();
    assert!(matches!(outcome, CacheOutcome::Rebuilt(_)), "no cache file yet: {outcome:?}");
    assert!(has(&live, "README.md"), "{ELEVATED}");
    assert!(!has(&live, "live-probe.txt"));

    let probe = t.file(r"src\live-probe.txt", 1);
    let r = live.refresh(&vol).unwrap();
    assert_eq!(r.rebuilt, None);
    assert!(r.applied > 0, "the journal has the new file");
    assert!(has(&live, "live-probe.txt"), "a new file comes from the journal");
    same(path_of(&live, "live-probe.txt"), format!(r"{base}\src\live-probe.txt"));

    let renamed = t.path().join("live-probe-renamed.txt");
    std::fs::rename(&probe, &renamed).unwrap();
    live.refresh(&vol).unwrap();
    assert!(has(&live, "live-probe-renamed.txt"));
    assert!(!has(&live, "live-probe.txt"), "the old name is gone after a rename");
    same(path_of(&live, "live-probe-renamed.txt"), format!(r"{base}\live-probe-renamed.txt"));

    std::fs::remove_file(&renamed).unwrap();
    live.refresh(&vol).unwrap();
    assert!(!has(&live, "live-probe-renamed.txt"), "a deleted file is removed");

    let quiet = live.refresh(&vol).unwrap();
    assert_eq!(quiet.rebuilt, None);

    // A second open loads the saved file and replays the journal.
    t.file("after-open.txt", 1);
    let (live2, outcome, _) = LiveIndex::open(&vol).unwrap();
    assert!(matches!(outcome, CacheOutcome::Loaded { .. }), "{outcome:?}");
    assert!(has(&live2, "after-open.txt"));
}

#[test]
#[ignore = "needs an elevated prompt: cargo test --test mft -- --ignored --test-threads=1"]
fn file_that_changes_during_the_scan_is_found() {
    require_admin();
    use std::io::Write as _;
    use std::sync::atomic::{AtomicBool, Ordering};
    let t = TempTree::new("busy");
    let path = t.file("busy-probe.txt", 1);
    let stop = AtomicBool::new(false);
    let base = t.arg();
    let n = std::thread::scope(|s| {
        s.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&path) {
                    let _ = f.write_all(b"x");
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        });
        let n = run(EngineChoice::Mft, &["-r", &base, "busy-probe"]).0;
        stop.store(true, Ordering::Relaxed);
        n
    });
    assert_eq!(n, 1, "a file written during the scan must be in the results");
}

#[test]
#[ignore = "needs an elevated prompt: cargo test --test mft -- --ignored --test-threads=1"]
fn matches_printed_during_the_scan_are_complete_and_not_repeated() {
    require_admin();
    let t = tree();
    let appdata = TempTree::new("appdata-stream");
    std::env::set_var("LOCALAPPDATA", appdata.path());
    let base = t.arg();
    let walk = lines(&run(EngineChoice::Walk, &["-r", "-a", &base]).1, &base);
    // The first run scans the volume and prints during the scan. The second one uses the cache file.
    for round in ["scan", "cache file"] {
        assert_eq!(lines(&run(EngineChoice::Mft, &["-r", "-a", "--cache", &base]).1, &base), walk, "{round}");
    }
    let (n, out) = run(EngineChoice::Mft, &["-r", "-a", "--limit", "2", &base]);
    assert_eq!((n, out.lines().count()), (2, 2));
    // A sort waits for all matches.
    let (_, sorted) = run(EngineChoice::Mft, &["-r", "-t", "f", "--sort", "size", &base]);
    let names: Vec<&str> = sorted.lines().map(|l| l.rsplit('\\').next().unwrap()).collect();
    assert_eq!(names, ["leaf.rs", "README.md", "main.rs"]);
    // Each file is one `-l` row, also when a directory has more than one group.
    let (n, long) = run(EngineChoice::Mft, &["-r", "-a", "-l", "-t", "f", &base]);
    assert_eq!(n, 4);
    for name in ["README.md", "main.rs", "leaf.rs", "inside.txt"] {
        assert_eq!(long.lines().filter(|l| l.ends_with(&format!(" {name}"))).count(), 1, "{name}: {long}");
    }
}

#[test]
#[ignore = "needs an elevated prompt: cargo test --test mft -- --ignored --test-threads=1"]
fn folder_lookups_during_the_scan_agree_with_the_scan() {
    require_admin();
    let t = tree();
    t.file(r"src\deep\lookup-probe.md", 1);
    let vol = Volume::open(volume::locate(t.path()).unwrap()).unwrap();
    let root = vol.info().root.clone();
    let source = OpenByIdSource::new(&root).unwrap();
    let root_frn = file_id_of_path(Path::new(&root)).unwrap();
    let matcher = compile_pattern(Some("*.md"), false, false, false).unwrap();
    let filter = Filter { matcher, max_depth: u32::MAX, include_hidden: true, ..Filter::default() };

    // The same search two times over one scan: with lookups and without them.
    let mut folders = Folders::new(Some(&source));
    let mut none = Folders::new(None);
    let mut with = LiveSearch::new(root_frn, root.as_str());
    let mut without = LiveSearch::new(root_frn, root.as_str());
    let mut found: Vec<(u32, String)> = Vec::new();
    let (mut first_with, mut first_without) = (usize::MAX, usize::MAX);
    let index = build_index_live(&vol, &mut |index| {
        with.advance(index, &filter, &mut folders, &mut |i, rel| {
            first_with = first_with.min(index.len());
            found.push((i, rel.to_string()));
            true
        });
        without.advance(index, &filter, &mut none, &mut |_, _| {
            first_without = first_without.min(index.len());
            false
        });
        true
    })
    .unwrap();
    let (asked, spent) = folders.cost();
    println!("first match after {first_with} entries, without lookups after {first_without}; {asked} lookups in {spent:?}");
    assert!(first_with <= first_without);
    let probes: Vec<&str> = found.iter().map(|(_, rel)| rel.as_str()).filter(|rel| rel.contains("lookup-probe.md")).collect();
    assert!(probes.len() == 1 && probes[0].ends_with(r"\src\deep\lookup-probe.md"), "{probes:?}");

    let mut ids: BTreeSet<u32> = found.iter().map(|(i, _)| *i).collect();
    assert_eq!(ids.len(), found.len(), "no match comes two times");
    ids.extend(with.unresolved(&index));
    let want = search::matches(&index, &filter, Scope::Root, &AtomicBool::new(false)).unwrap();
    assert!(!want.is_empty() && want.iter().all(|i| ids.contains(i)), "a match is lost");

    // A lookup and the scan must agree on what a folder is and on what is hidden. This takes a
    // part of the folders, and all junctions and other reparse points.
    let (mut checked, mut reparse, mut hidden) = (0, 0, 0);
    for i in (0..index.len() as u32).filter(|&i| index.is_live(i) && index.attrs(i) & attr::DIRECTORY != 0) {
        let is_reparse = index.attrs(i) & attr::REPARSE_POINT != 0;
        if i % 200 != 0 && !is_reparse {
            continue;
        }
        // A folder can be deleted, renamed or protected in the meantime.
        let Some(folder) = source.folder(index.frn(i)).filter(|f| f.name == index.name(i)) else {
            continue;
        };
        assert_eq!(folder.frn, index.frn(i));
        assert!(folder.attrs & attr::DIRECTORY != 0, "{}", folder.name);
        assert_eq!(is_hidden(folder.attrs), is_hidden(index.attrs(i)), "{}", folder.name);
        checked += 1;
        reparse += usize::from(is_reparse);
        hidden += usize::from(is_hidden(folder.attrs));
    }
    println!("{checked} folders are equal: {reparse} reparse points, {hidden} hidden");
    assert!(checked > 0);
}
