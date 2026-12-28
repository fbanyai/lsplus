# Session History, Known Bugs & TODOs

> Read this for context on past sessions, known pre-existing bugs, or open follow-ups. Append new session notes at the top of "Sessions".

## Open TODOs

- [ ] Run the elevated MFT tests on the final code: `cargo test --test mft -- --ignored --test-threads=1`. The last run was before commits `18233e7`..`9c82b24` (glob detection, bare drive, timing line, grouped `-l`; `app.rs` `search_mft` changed) and before the GUI session, which added `live_index_follows_the_journal`. The GUI session shell was not elevated.
- [ ] Find why a non-elevated run of the ignored MFT tests did not end (20+ minutes, stopped by hand). The tests must fail fast without elevation.
- [ ] Run `cargo test -p lsplus --lib elevation` from an elevated terminal. `elevation_matches_fsutil` (`src/ntfs/sys.rs`) passed only in the non-elevated case.
- [ ] Check the GUI by hand in MFT mode (elevated): index load, live search, journal updates, sorts, a scope change inside one volume and to another volume, a scope folder that is deleted.
- [ ] Check by hand: the quick launcher (Ctrl+Alt+Space, also in an elevated process), the tray menu, hide to the tray and show again, the wake-up of a hidden window, the launcher position and focus. Not seen on screen.
- [ ] Compare the launcher and the MFT-mode results screen with `docs/gui/signal-brutalist.png`. The start screen and a walk-mode results screen were seen, and they are close to the mockup.
- [ ] Review the last style round (`gui/src/theme.rs`, `widgets.rs`, `view.rs`, in commit `d2843f5`). It came after the refuter pass, so no refuter read it.
- [ ] Run `shell_reveal` with unusual names and the UAC-refused message against the real shell.
- [ ] Check the GUI row actions by hand: double-click on the Path column, "Open folder", "Search in this folder", "Move to..." and "Delete" (walk mode and MFT mode; the row must go away after the operation).
- [ ] Check Delete on a drive with no Recycle Bin (network or removable): Windows must warn before a permanent delete. Not tested, because the test deletes for real.
- [ ] Check `lsplus --gui C:\ *.log` by hand with the release binaries: the window opens with that scope and pattern, and the prompt returns immediately.
- [ ] Let the user cancel a running index load (a new scope waits for it now).
- [ ] Add a settings screen (the hotkey changes only in `gui.json` now).
- [ ] Add an application icon and a version resource to `lsplus-gui.exe`.
- [ ] Decide if the GUI additions stay: the `lsplus-gui [PATH] [PATTERN]` start arguments, no search for an empty query, the 1,000,000-row and 100,000-sort limits. The user did not ask for them.
- [ ] Check by hand in a real terminal: the `lsplus: N matches in T` stderr line and the live flush of `-l`. The refuter's shell had no console, so it checked these only by reading the code.
- [ ] Run the walk with an unreadable subdirectory (non-elevated, for example `C:\Windows\System32\config` below the PATH). Expect one stderr line for each such directory, with the path and the Win32 code. Only code-traced so far.
- [ ] Decide push and merge. No branch is pushed. `feat/lsplus-gui` depends on the unmerged `feat/lsplus-cli` (from `dev`), so merge the CLI branch first. Commits that do not build alone: each commit before `cb3b562`, and `d3b1f57` (its `windows` features are in `d2843f5`). Squash on merge if that matters.
- [ ] Add a `MetadataSource` that parses `$MFT` records (`$STANDARD_INFORMATION`, `$DATA`), so that `-l`, `--json` and size/time filters do not open each file (`src/ntfs/meta.rs` trait).
- [ ] Show all names of a hard-linked file (needs `$FILE_NAME` attributes from a `$MFT` parser).
- [ ] Measure the cold enumeration on an SSD volume with 1-2 M entries and add the numbers to README "Benchmarks". The only numbers are from `D:` (5.7 M entries, 6.2 GB MFT, disk-bound).

## Known bugs

- A drive-relative PATH such as `C:foo` prints paths as typed (`C:foo\x`). Only a bare `C:` is made absolute. Valid Windows paths, but inconsistent.

## Sessions

### 2026-12-28 - One-argument `C:\*.log`, `build.ps1`, GUI row actions (open folder, search in folder, move, delete)

- `4b3c804`: one argument with an existing directory part (`C:\*.log`) is PATH and PATTERN, in the CLI and in the GUI start arguments (`cli::split_dir_pattern`). Not with `--regex` or `--full-path`.
- `3ba9518`: `build.ps1` builds the release binaries and copies them to `D:\Tools\lsplus` (`-Dest` changes the folder). Cargo has no after-build event.
- GUI row actions: see "Move and delete" in `docs/design.md`. User decision: Delete goes to the Recycle Bin only, after a confirmation. The rule "never write to the scanned volume" now has this one exception (`CLAUDE.md`).
- Review: the refuter failed the first round. Blocker: a name that ends with a dot or a space made the shell act on a different entry. Major: the context menu used the row index of the click, not the entry that the menu opened on. Minor: U+FFFD display paths, and no journal refresh inside 2 s. All fixed; the second round passed.
- `lsplus --gui [PATH] [PATTERN]`: starts `lsplus-gui.exe` from the folder of `lsplus.exe`. The first version used `Command` and failed the refuter two times (a pipe reader waited for the GUI). The user picked the `ShellExecuteW` start (`sys::start_program`); that version passed. See "`lsplus --gui`" in `docs/design.md`.

### 2026-12-15 - GUI crate (egui, Signal Brutalist), structured library API

- Branch `feat/lsplus-gui`, made from the unmerged `feat/lsplus-cli`. The user picked the "Signal Brutalist" identity from 5 generated samples (`docs/gui/signal-brutalist.png`).
- User decisions: egui (pure Rust); start as invoker with a "Restart as administrator" button (no manifest elevation); a full window and a quick launcher in the first version; the index stays in memory and follows the USN journal; one scope that the user selects (a drive or a folder); global hotkey Ctrl+Alt+Space.
- Library: `ItemSink`, `compile_pattern`, `Matcher::find`, `src/search.rs`, `cache::LiveIndex`, and the Win32 helpers in `src/ntfs/sys.rs` (`is_elevated`, `restart_elevated`, `shell_open`, `shell_reveal`, `fixed_drives`). The root `Cargo.toml` is now a workspace; `thiserror` moved to `=2.0.18`.
- GUI crate `gui/` (`lsplus-gui`): engine worker thread, window-free `session` logic, results table, quick launcher, tray, `gui.json` config. Details are in `docs/design.md`.
- Review: library had one major finding (a half-updated index after a failed refresh), fixed. GUI had a blocker (an old entry number stayed as the scope after a refresh) and defects (Enter opened a row of an older query), fixed. Three refuter rounds for the GUI.
- Style round after the review: the first window had round corners and a grey table. The cause was the dark system theme; see "Theme" in `docs/design.md`. Start arguments (`lsplus-gui [PATH] [PATTERN]`) were added so that a screen capture needs no key input.
- Gotchas: the dev shell was not elevated (the old rule said it was). Editor diagnostics were stale several times; trust `cargo clippy`. A window capture can show the lock screen or take a key press from the user.
- Final checks: lint clean; 95 library unit tests, 21 walk tests, 100 GUI tests. The shell was not elevated, so the MFT tests and the manual GUI checks did not run (see the open TODOs).

### 2026-12-14 — lsplus built from spec; glob detection, bare drive, timing line, grouped -l

- Built the full tool in the spec order (ntfs → index → filter/output → walk → cache) with clippy and tests after each step. Commits `5a7695b`..`3c64a2e`.
- Speed on `D:` (5.7 M entries): cold scan 24-32 s, warm 17 s, `--cache` warm 1.2 s. `FSCTL_ENUM_USN_DATA` is disk-bound (~3 µs/record); 2-16 parallel range threads on separate handles gave no gain, so that code was removed.
- Cache speed-ups: decode bincode from one slice, save only after a rescan or ≥ 20 000 journal records, compact at > 10 % dead slots, parallel parent resolution. ASCII smart-case search uses `memchr2` (3× faster than a caseless regex on short names).
- Refuter findings fixed: the scan had a `HighUsn` cut-off; `HARD_LINK_CHANGE` showed deleted names (now resolved through the file system, with a `\\?\` parent path); walk errors only had a count; the auto glob read `[ ] { }` as syntax; grouped `-l` did not take the global top N with `--sort --limit`, and split case-variant directories.
- User requests: `*`/`?` patterns are globs without `-g` (`18233e7`); a bare `C:` shows absolute paths (`4dc4c63`); interactive runs end with the match count and time on stderr (`2092657`); `-l` is grouped like `ls -lR` and streams, replacing the old flat `-l` line (`9c82b24`, breaking change).
