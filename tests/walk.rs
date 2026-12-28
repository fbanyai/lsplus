//! Integration tests for the fallback engine (directory walk) against a temporary directory.

mod common;

use std::ffi::OsString;
use std::fs;
use std::os::windows::ffi::OsStringExt;

use clap::Parser;
use common::{hide, lines, run, TempTree};
use lsplus::app::{self, EngineChoice};
use lsplus::cli::Cli;
use lsplus::filter::Filter;
use lsplus::output::{Item, ItemSink};
use lsplus::walk;

const WALK: EngineChoice = EngineChoice::Walk;

/// Tests that change the current directory hold this lock, because the directory is process-wide.
static CWD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn tree() -> TempTree {
    let t = TempTree::new("walk");
    t.file("README.md", 10);
    t.file("Cargo.toml", 2_000);
    t.file(r"src\main.rs", 3_000);
    t.file(r"src\lib.rs", 100);
    t.file(r"src\deep\inner\leaf.rs", 5);
    t.file(r"docs\guide.txt", 50);
    t.dir("empty");
    t
}

#[test]
fn lists_direct_children_only_by_default() {
    let t = tree();
    let base = t.arg();
    let (n, out) = run(WALK, &[&base]);
    assert_eq!(n, 5);
    assert_eq!(lines(&out, &base), ["Cargo.toml", "README.md", "docs", "empty", "src"]);
}

#[test]
fn recursive_lists_everything() {
    let t = tree();
    let base = t.arg();
    let (n, out) = run(WALK, &["-r", &base]);
    assert_eq!(n, 11);
    assert!(lines(&out, &base).contains(&r"src\deep\inner\leaf.rs".to_string()));
}

#[test]
fn max_depth_limits_and_implies_recursion() {
    let t = tree();
    let base = t.arg();
    let (_, out) = run(WALK, &["--max-depth", "2", &base]);
    let l = lines(&out, &base);
    assert!(l.contains(&r"src\main.rs".to_string()));
    assert!(l.contains(&r"src\deep".to_string()));
    assert!(!l.contains(&r"src\deep\inner".to_string()));
    let (n, _) = run(WALK, &["--max-depth", "0", &base]);
    assert_eq!(n, 0);
}

#[test]
fn substring_pattern_uses_smart_case() {
    let t = tree();
    let base = t.arg();
    assert_eq!(lines(&run(WALK, &["-r", &base, "readme"]).1, &base), ["README.md"]);
    assert_eq!(run(WALK, &["-r", &base, "Readme"]).0, 0);
    assert_eq!(run(WALK, &["-r", "-i", &base, "Readme"]).0, 1);
}

#[test]
fn glob_regex_and_full_path() {
    let t = tree();
    let base = t.arg();
    let globbed = lines(&run(WALK, &["-r", "-g", &base, "*.rs"]).1, &base);
    assert_eq!(globbed, [r"src\deep\inner\leaf.rs", r"src\lib.rs", r"src\main.rs"]);
    let re = lines(&run(WALK, &["-r", "-e", &base, r"^(main|lib)\.rs$"]).1, &base);
    assert_eq!(re, [r"src\lib.rs", r"src\main.rs"]);
    let full = lines(&run(WALK, &["-r", "-p", "-g", &base, r"**\deep\**\*.rs"]).1, &base);
    assert_eq!(full, [r"src\deep\inner\leaf.rs"]);
    assert_eq!(run(WALK, &["-r", &base, "deep"]).0, 1, "without -p only the name matches");
    assert_eq!(run(WALK, &["-r", "-p", &base, "deep"]).0, 3);
}

#[test]
fn wildcards_switch_to_glob_without_flag() {
    let t = tree();
    let base = t.arg();
    let auto = lines(&run(WALK, &["-r", &base, "*.rs"]).1, &base);
    assert_eq!(auto, [r"src\deep\inner\leaf.rs", r"src\lib.rs", r"src\main.rs"]);
    assert_eq!(lines(&run(WALK, &[&base, "READM?.md"]).1, &base), ["README.md"]);
    assert_eq!(run(WALK, &["-r", "-e", &base, "m.*n"]).0, 1, "-e keeps regex mode");
    t.file("file[1].txt", 1);
    assert_eq!(lines(&run(WALK, &[&base, "[1]"]).1, &base), ["file[1].txt"], "brackets stay a substring");
}

#[test]
fn type_and_extension_filters() {
    let t = tree();
    let base = t.arg();
    let dirs = lines(&run(WALK, &["-r", "-t", "d", &base]).1, &base);
    assert_eq!(dirs, ["docs", "empty", "src", r"src\deep", r"src\deep\inner"]);
    let exts = lines(&run(WALK, &["-r", "--ext", "md,TOML", &base]).1, &base);
    assert_eq!(exts, ["Cargo.toml", "README.md"]);
    assert_eq!(run(WALK, &["-r", "-t", "l", &base]).0, 0);
}

#[test]
fn size_filter() {
    let t = tree();
    let base = t.arg();
    let big = lines(&run(WALK, &["-r", "--size", "+1K", &base]).1, &base);
    assert_eq!(big, ["Cargo.toml", r"src\main.rs"]);
    let small = lines(&run(WALK, &["-r", "--size=-10", &base]).1, &base);
    assert_eq!(small, ["README.md", r"src\deep\inner\leaf.rs"]);
}

#[test]
fn time_filters() {
    let t = tree();
    let base = t.arg();
    assert_eq!(run(WALK, &["-r", "--newer", "1h", "-t", "f", &base]).0, 6);
    assert_eq!(run(WALK, &["-r", "--older", "1h", &base]).0, 0);
    assert_eq!(run(WALK, &["-r", "--older", "2999-01-01", "-t", "f", &base]).0, 6);
}

#[test]
fn hidden_entries_and_subtrees() {
    let t = tree();
    t.file(r"secret\inside.txt", 1);
    hide(&t.path().join("secret"));
    hide(&t.path().join("README.md"));
    let base = t.arg();
    let visible = lines(&run(WALK, &["-r", &base]).1, &base);
    assert!(!visible.iter().any(|l| l.starts_with("secret") || l == "README.md"), "{visible:?}");
    let all = lines(&run(WALK, &["-r", "-a", &base]).1, &base);
    assert!(all.contains(&r"secret\inside.txt".to_string()));
    assert!(all.contains(&"README.md".to_string()));
    let (n, _) = run(WALK, &[&t.path().join("secret").to_string_lossy()]);
    assert_eq!(n, 1, "a hidden PATH is still listed");
}

#[test]
fn json_and_csv_output() {
    let t = tree();
    let base = t.arg();
    let (_, out) = run(WALK, &["--json", &base, "Cargo"]);
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["name"], "Cargo.toml");
    assert_eq!(v["type"], "file");
    assert_eq!(v["size"], 2000);
    assert!(v["mtime"].as_str().unwrap().ends_with('Z'));
    let (_, csv) = run(WALK, &["--csv", &base, "empty"]);
    let rows: Vec<&str> = csv.lines().collect();
    assert_eq!(rows[0], "path,type,size,mtime,attributes");
    assert!(rows[1].contains(",dir,,"), "{csv}");
}

#[test]
fn long_format_groups_by_directory() {
    let t = tree();
    let base = t.arg();
    let (n, out) = run(WALK, &["-l", "-r", &base]);
    assert_eq!(n, 11);
    let src_header = format!("{base}\\src:");
    assert!(out.starts_with(&format!("{base}:\ntotal 2010\n")), "{out}");
    let src_at = out.find(&src_header).expect("a src: header");
    let src_group: Vec<&str> = out[src_at..].lines().take(5).collect();
    assert_eq!(src_group[1], "total 3100");
    assert!(src_group[2].ends_with("<DIR> deep"), "{src_group:?}");
    assert!(src_group[3].ends_with(" 100 lib.rs"), "{src_group:?}");
    assert!(src_group[4].ends_with("3000 main.rs"), "{src_group:?}");
    assert!(out.contains(&format!("\n\n{base}\\src\\deep\\inner:\ntotal 5\n")), "{out}");
    let (_, flat) = run(WALK, &["-l", &base]);
    assert!(flat.starts_with("total 2010\n"), "no header without -r: {flat}");
    assert!(!flat.contains(':') || !flat.lines().any(|l| l.ends_with(':')));
}

#[test]
fn print0_sort_limit_and_count() {
    let t = tree();
    let base = t.arg();
    let (_, out) = run(WALK, &["-0", "--sort", "size", "--reverse", "--limit", "2", "-t", "f", "-r", &base]);
    let parts: Vec<&str> = out.split('\0').collect();
    assert_eq!(parts.len(), 3);
    assert!(parts[0].ends_with(r"src\main.rs"));
    assert!(parts[1].ends_with("Cargo.toml"));
    assert_eq!(parts[2], "");
    let (n, out) = run(WALK, &["--count", "-r", &base]);
    assert_eq!((n, out.as_str()), (11, "11\n"));
}

#[test]
fn display_path_keeps_typed_base() {
    let t = tree();
    let base = format!("{}\\", t.arg());
    let (_, out) = run(WALK, &[&base, "README"]);
    assert_eq!(out, format!("{base}README.md\n"));
}

#[test]
fn bare_drive_shows_absolute_paths() {
    let t = tree();
    let _guard = CWD_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(t.path()).unwrap();
    // lsplus resolves the directory, so it prints the long form also when %TEMP% has a short
    // (8.3) name, as on the GitHub runner.
    let here = std::fs::canonicalize(t.path()).unwrap();
    let here = here.to_str().unwrap().trim_start_matches(r"\\?\").to_owned();
    let drive: String = t.arg().chars().take(2).collect();
    let cli = Cli::try_parse_from(["lsplus", drive.as_str(), "README"]).unwrap();
    let mut out = Vec::new();
    let result = app::run(&cli, WALK, &mut out, false);
    std::env::set_current_dir(cwd).unwrap();
    assert_eq!(result.unwrap(), 1);
    let line = String::from_utf8(out).unwrap();
    assert_eq!(line.trim_end(), format!(r"{here}\README.md"), "C: lists its current directory, with absolute paths");
}

#[test]
fn single_argument_is_pattern_when_not_a_directory() {
    let t = tree();
    let _guard = CWD_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let cwd = std::env::current_dir().unwrap();
    let cli = Cli::try_parse_from(["lsplus", "Cargo.toml"]).unwrap();
    let mut out = Vec::new();
    // The crate root has Cargo.toml; the argument is not a directory, so it is a pattern on ".".
    std::env::set_current_dir(env!("CARGO_MANIFEST_DIR")).unwrap();
    let n = app::run(&cli, WALK, &mut out, false).unwrap();
    std::env::set_current_dir(cwd).unwrap();
    assert_eq!((n, String::from_utf8(out).unwrap()), (1, "Cargo.toml\n".to_string()));
    let (n, _) = run(WALK, &[&t.arg()]);
    assert_eq!(n, 5, "an existing directory is the PATH");
}

#[test]
fn single_argument_with_a_directory_part_is_path_and_pattern() {
    let t = tree();
    let base = t.arg();
    let (n, out) = run(WALK, &["-r", &format!(r"{base}\*.rs")]);
    assert_eq!(n, 3, "{out}");
    assert_eq!(lines(&out, &base), [r"src\deep\inner\leaf.rs", r"src\lib.rs", r"src\main.rs"]);
    let (n, out) = run(WALK, &[&format!("{base}/src/main")]);
    assert_eq!((n, out.trim_end().ends_with("main.rs")), (1, true), "{out}");
    let cli = Cli::try_parse_from(["lsplus", "-e", &format!(r"{base}\*.rs")]).unwrap();
    let err = app::run(&cli, WALK, Vec::new(), false).unwrap_err();
    assert!(err.to_string().contains("invalid regex"), "a regex stays whole: {err}");
}

#[test]
fn long_paths_are_walked() {
    let t = TempTree::new("long");
    let segment = "d".repeat(60);
    let mut rel = String::new();
    for _ in 0..6 {
        rel.push_str(&segment);
        rel.push('\\');
    }
    let deep = format!(r"\\?\{}\{rel}", t.arg());
    fs::create_dir_all(&deep).unwrap();
    fs::write(format!("{deep}target.txt"), b"x").unwrap();
    assert!(deep.len() > 300);
    let base = t.arg();
    let (n, out) = run(WALK, &["-r", &base, "target"]);
    assert_eq!(n, 1);
    assert!(out.trim_end().len() > 260, "the printed path is longer than MAX_PATH");
}

#[test]
fn invalid_utf16_names_are_listed() {
    let t = TempTree::new("utf16");
    let name = OsString::from_wide(&[0xD800, u16::from(b'x')]);
    fs::write(t.path().join(name), b"x").unwrap();
    let base = t.arg();
    let (n, out) = run(WALK, &[&base]);
    assert_eq!(n, 1);
    assert!(out.ends_with("\u{FFFD}x\n"), "{out:?}");
}

#[test]
fn file_path_argument_is_an_error() {
    let t = tree();
    let file = t.path().join("README.md");
    let cli = Cli::try_parse_from(["lsplus".into(), file.into_os_string(), OsString::from("x")]).unwrap();
    let err = app::run(&cli, WALK, Vec::new(), false).unwrap_err();
    assert!(err.to_string().contains("is not a directory"), "{err}");
}

/// Collects the items. It stops asking for more once `limit` items arrived.
struct CollectSink {
    items: Vec<Item>,
    limit: Option<usize>,
    groups: usize,
}

impl ItemSink for CollectSink {
    fn wants_more(&self) -> bool {
        self.limit.map_or(true, |l| self.items.len() < l)
    }

    fn push(&mut self, item: Item) -> std::io::Result<()> {
        self.items.push(item);
        Ok(())
    }

    fn end_group(&mut self) -> std::io::Result<()> {
        self.groups += 1;
        Ok(())
    }
}

fn walk_into(t: &TempTree, limit: Option<usize>) -> CollectSink {
    let filter = Filter { max_depth: u32::MAX, ..Filter::default() };
    let mut sink = CollectSink { items: Vec::new(), limit, groups: 0 };
    walk::walk(t.path(), &t.arg(), &filter, &mut sink).unwrap();
    sink
}

#[test]
fn walk_feeds_a_custom_sink() {
    let t = tree();
    let sink = walk_into(&t, None);
    let mut names: Vec<String> = sink.items.iter().map(|i| i.path.strip_prefix(&t.arg()).unwrap().trim_start_matches('\\').to_string()).collect();
    names.sort();
    assert_eq!(names.len(), 11);
    assert!(names.contains(&r"src\deep\inner\leaf.rs".to_string()));
    assert!(names.contains(&"README.md".to_string()));
    let readme = sink.items.iter().find(|i| i.name() == "README.md").unwrap();
    assert_eq!(readme.meta.map(|m| m.size), Some(10), "the walk fills the metadata");
    assert!(sink.groups >= 1, "a directory ends a group");
}

#[test]
fn walk_stops_when_the_sink_wants_no_more() {
    let t = tree();
    for limit in [0, 1, 3, 6] {
        let sink = walk_into(&t, Some(limit));
        assert_eq!(sink.items.len(), limit, "limit {limit}: nothing is pushed after wants_more is false");
    }
}
