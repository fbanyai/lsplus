//! Helpers for the integration tests.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::Parser;
use lsplus::app::{self, EngineChoice};
use lsplus::cli::Cli;

/// A temporary directory that is deleted on drop.
pub struct TempTree(pub PathBuf);

impl TempTree {
    pub fn new(tag: &str) -> Self {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("lsplus-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn arg(&self) -> String {
        self.0.to_str().unwrap().to_string()
    }

    /// Creates a file with `len` bytes; parent directories are created.
    pub fn file(&self, rel: &str, len: usize) -> PathBuf {
        let p = self.0.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, vec![b'x'; len]).unwrap();
        p
    }

    pub fn dir(&self, rel: &str) -> PathBuf {
        let p = self.0.join(rel);
        fs::create_dir_all(&p).unwrap();
        p
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Sets the hidden attribute with `attrib +h`.
pub fn hide(path: &Path) {
    let status = Command::new("attrib").arg("+h").arg(path).status().unwrap();
    assert!(status.success());
}

/// Runs lsplus in-process with one engine. Returns the match count and stdout.
pub fn run(engine: EngineChoice, args: &[&str]) -> (u64, String) {
    let cli = Cli::try_parse_from(std::iter::once("lsplus").chain(args.iter().copied())).unwrap();
    let mut out = Vec::new();
    let n = app::run(&cli, engine, &mut out, false).unwrap();
    (n, String::from_utf8(out).unwrap())
}

/// Sorted output lines, with the base directory removed.
pub fn lines(out: &str, base: &str) -> Vec<String> {
    let mut v: Vec<String> = out
        .lines()
        .map(|l| l.strip_prefix(base).unwrap_or(l).trim_start_matches('\\').to_string())
        .collect();
    v.sort();
    v
}
