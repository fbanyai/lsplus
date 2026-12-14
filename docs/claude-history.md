# Session History, Known Bugs & TODOs

> Read this for context on past sessions, known pre-existing bugs, or open follow-ups. Append new session notes at the top of "Sessions".

## Open TODOs

- [ ] Rerun the elevated MFT tests on the final code: `cargo test --test mft -- --ignored --test-threads=1`. The last run was before commits `18233e7`..`9c82b24` (glob detection, bare drive, timing line, grouped `-l`). The grouped `-l` change touched `app.rs` `search_mft`.
- [ ] Check by hand in a real terminal: the `lsplus: N matches in T` stderr line and the live flush of `-l`. The refuter's shell had no console, so it checked these only by reading the code.
- [ ] Run the walk with an unreadable subdirectory (non-elevated, for example `C:\Windows\System32\config` below the PATH). Expect one stderr line for each such directory, with the path and the Win32 code. Only code-traced so far.
- [ ] Decide push and merge: branch `feat/lsplus-cli` (from `dev`) is not pushed. Each commit before `cb3b562` does not build alone; squash on merge if that matters.
- [ ] Add a `MetadataSource` that parses `$MFT` records (`$STANDARD_INFORMATION`, `$DATA`), so that `-l`, `--json` and size/time filters do not open each file (`src/ntfs/meta.rs` trait).
- [ ] Show all names of a hard-linked file (needs `$FILE_NAME` attributes from a `$MFT` parser).
- [ ] Measure the cold enumeration on an SSD volume with 1-2 M entries and add the numbers to README "Benchmarks". The only numbers are from `D:` (5.7 M entries, 6.2 GB MFT, disk-bound).

## Known bugs

- A drive-relative PATH such as `C:foo` prints paths as typed (`C:foo\x`). Only a bare `C:` is made absolute. Valid Windows paths, but inconsistent.

## Sessions

### 2026-12-14 — lsplus built from spec; glob detection, bare drive, timing line, grouped -l

- Built the full tool in the spec order (ntfs → index → filter/output → walk → cache) with clippy and tests after each step. Commits `5a7695b`..`3c64a2e`.
- Speed on `D:` (5.7 M entries): cold scan 24-32 s, warm 17 s, `--cache` warm 1.2 s. `FSCTL_ENUM_USN_DATA` is disk-bound (~3 µs/record); 2-16 parallel range threads on separate handles gave no gain, so that code was removed.
- Cache speed-ups: decode bincode from one slice, save only after a rescan or ≥ 20 000 journal records, compact at > 10 % dead slots, parallel parent resolution. ASCII smart-case search uses `memchr2` (3× faster than a caseless regex on short names).
- Refuter findings fixed: the scan had a `HighUsn` cut-off; `HARD_LINK_CHANGE` showed deleted names (now resolved through the file system, with a `\\?\` parent path); walk errors only had a count; the auto glob read `[ ] { }` as syntax; grouped `-l` did not take the global top N with `--sort --limit`, and split case-variant directories.
- User requests: `*`/`?` patterns are globs without `-g` (`18233e7`); a bare `C:` shows absolute paths (`4dc4c63`); interactive runs end with the match count and time on stderr (`2092657`); `-l` is grouped like `ls -lR` and streams, replacing the old flat `-l` line (`9c82b24`, breaking change).
