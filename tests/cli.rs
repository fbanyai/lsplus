//! Tests of the binary: exit codes and a closed pipe. Non-recursive runs use the directory walk.

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use common::TempTree;

fn lsplus() -> Command {
    Command::new(env!("CARGO_BIN_EXE_lsplus"))
}

#[test]
fn exit_codes() {
    let t = TempTree::new("exit");
    t.file("a.txt", 1);
    let found = lsplus().arg(t.path()).arg("a").output().unwrap();
    assert_eq!(found.status.code(), Some(0));
    let none = lsplus().arg(t.path()).arg("zzz").output().unwrap();
    assert_eq!(none.status.code(), Some(1));
    assert!(none.stdout.is_empty());
    let error = lsplus().arg(t.path().join("missing")).arg("x").output().unwrap();
    assert_eq!(error.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&error.stderr).contains("cannot access"));
    let usage = lsplus().args(["--size", "bad"]).output().unwrap();
    assert_eq!(usage.status.code(), Some(2));
    let help = lsplus().arg("--help").output().unwrap();
    assert_eq!(help.status.code(), Some(0));
}

#[test]
fn closed_pipe_is_silent() {
    let t = TempTree::new("pipe");
    for i in 0..3_000 {
        t.file(&format!("{i:05}-{}.txt", "n".repeat(90)), 0);
    }
    let mut child = lsplus().arg(t.path()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut first = String::new();
    BufReader::new(stdout).read_line(&mut first).unwrap();
    // The reader is dropped here, like `lsplus | head -1`.
    let out = child.wait_with_output().unwrap();
    assert!(first.ends_with(".txt\n") || first.ends_with(".txt\r\n"));
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn gui_without_the_gui_binary_is_an_error() {
    // A copy in an empty folder has no lsplus-gui.exe beside it, so no window opens.
    let t = TempTree::new("gui");
    let exe = t.path().join("lsplus.exe");
    std::fs::copy(env!("CARGO_BIN_EXE_lsplus"), &exe).unwrap();
    let out = Command::new(&exe).args(["--gui", "x"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cannot start") && stderr.contains("lsplus-gui.exe"), "{stderr}");
    assert!(out.stdout.is_empty());
}

#[test]
fn gui_starts_the_sibling_binary_and_a_pipe_reader_does_not_wait_for_it() {
    // A copy of ping.exe is the stand-in for lsplus-gui.exe: `ping 127.0.0.1` runs for about
    // 3 seconds and writes to its stdout. `output()` reads the pipes to their end. If the
    // stand-in had a handle of lsplus, `output()` would wait for it and capture its lines.
    let t = TempTree::new("gui-ok");
    let exe = t.path().join("lsplus.exe");
    let gui = t.path().join("lsplus-gui.exe");
    std::fs::copy(env!("CARGO_BIN_EXE_lsplus"), &exe).unwrap();
    let ping = std::path::Path::new(&std::env::var_os("SystemRoot").unwrap()).join(r"System32\ping.exe");
    std::fs::copy(ping, &gui).unwrap();

    let start = std::time::Instant::now();
    let out = Command::new(&exe).args(["--gui", "127.0.0.1"]).output().unwrap();
    let waited = start.elapsed();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");

    // The stand-in runs: its file cannot be deleted until it ends. This proves that it started
    // and that `output()` did not wait for it.
    assert!(std::fs::remove_file(&gui).is_err(), "the stand-in must still run after {waited:?}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::fs::remove_file(&gui).is_err() {
        assert!(std::time::Instant::now() < deadline, "the stand-in did not end");
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}
