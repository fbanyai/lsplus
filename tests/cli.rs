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
