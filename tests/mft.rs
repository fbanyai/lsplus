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

use common::{lines, run, TempTree};
use lsplus::app::EngineChoice;

const ELEVATED: &str = "needs an elevated prompt: cargo test --test mft -- --ignored --test-threads=1";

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
    let temp = std::env::temp_dir();
    let root: String = temp.to_string_lossy().chars().take(3).collect();
    let (n, out) = run(EngineChoice::Mft, &["-r", "-a", "--count", &root]);
    assert!(n > 1_000, "only {n} entries on {root}");
    assert_eq!(out, format!("{n}\n"));
}

#[test]
#[ignore = "needs an elevated prompt: cargo test --test mft -- --ignored --test-threads=1"]
fn cache_follows_the_journal() {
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
fn file_that_changes_during_the_scan_is_found() {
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
