# Session History, Known Bugs & TODOs

> Read this for context on past sessions, known pre-existing bugs, or open follow-ups. Append new session notes at the top of "Sessions".

## Open TODOs

- [ ] GUI: the first query late in a slow index load can stop the worker for some seconds (saved-up lookup time, no cancel check without a match). From the code, not seen.
- [ ] Run `cargo test -p lsplus --lib elevation` from an elevated terminal. `elevation_matches_fsutil` (`src/ntfs/sys.rs`) passed only in the non-elevated case.
- [ ] Check the GUI by hand in MFT mode (elevated): index load, live search, journal updates, sorts, a scope change inside one volume and to another volume, a scope folder that is deleted.
- [ ] Launcher: Enter during the index load, before the first row arrives, is lost and not deferred.
- [ ] Low value: select all above the limit, together with a refused sort, shows only the sort message.
- [ ] Measure a GUI search with a size or time filter and no name pattern during the index load. It reads the metadata of each candidate two times and can make the load much slower (not measured).
- [ ] A full rescan inside `LiveIndex::refresh` (journal gap) does not show rows while it runs.
- [ ] Check by hand: the quick launcher (Ctrl+Alt+Space, also in an elevated process), the tray menu, hide to the tray and show again, the wake-up of a hidden window, the launcher position and focus. Not seen on screen.
- [ ] Compare the Fluent Mica screens with `docs/gui/fluent-mica.png`: a selected row, the summary bar, a message, the dialogs, the quick launcher and the MFT-mode results. Only one walk-mode results screen was seen. Seen in round 3 (walk mode, forced state): selected rows, the selection bar, the launcher, the file type icons. Not seen: hover fill, the resize line and a column drag, a display scale above 100 %, MFT mode, link, `.exe` and `.lnk` icons, the fallback tile.
- [ ] Check the selection and the batch jobs by hand: click, Ctrl+click, Shift+click, the header box (select all, also in MFT mode with many matches, then a new search at once), the summary bar, a batch Move and a batch Delete, a batch with restricted entries (the skip count), a restricted single row (Move and Delete disabled with a hover text).
- [ ] Check the file type icons by hand: a display scale above 100 %, link and folder-link rows, a folder with more than 256 different extensions (later types get the plain file icon), and the painted fallback tile (30x22, it does not line up with the 16x16 icons).
- [ ] Decide if `.exe` and `.ico` rows must show their own picture. `sys::type_icon` gives only the generic icon of the type, because it must not read the entry.
- [ ] Check the single instance by hand: a second start shows the first window (also from the tray) with the new PATH and PATTERN; "Restart as administrator" leaves one window.
- [ ] Run a Move to a network folder and from a mapped drive against a real share. Only a junction was used in the tests.
- [ ] Single instance, minor review findings not fixed: two starts at almost the same moment can give two windows; a later start with a bad argument exits without a message in the first window; "Restart as administrator" does not keep a scope from a later start.
- [ ] Check a damaged Segoe UI font file (valid tag, bad content): `theme.rs` checks only the tag.
- [ ] Run `shell_reveal` with unusual names and the UAC-refused message against the real shell.
- [ ] Check the GUI row actions by hand: double-click on the Path column, "Open folder", "Search in this folder", "Move to..." and "Delete" (walk mode and MFT mode; the row must go away after the operation).
- [ ] Check Delete on a drive with no Recycle Bin (network or removable): Windows must warn before a permanent delete. Not tested, because the test deletes for real.
- [ ] Check `lsplus --gui C:\ *.log` by hand with the release binaries: the window opens with that scope and pattern, and the prompt returns immediately.
- [ ] Let the user cancel a running index load (a new scope waits for it now).
- [ ] Add a settings screen (the hotkey changes only in `gui.json` now).
- [ ] For the next release: set the new version in `Cargo.toml` and `gui/Cargo.toml`, bring `main` to `dev`, push, then push the tag `v<version>`. The release workflow fails when the tag and the versions are different.
- [ ] Decide if the CI must pin the Rust toolchain. It installs `stable`, so a new clippy lint can fail a run that passes locally (it did on 2026-12-28: runner 1.101, local 1.100.1). Also move `actions/checkout@v4` to a newer major: GitHub warns that its Node.js 20 is deprecated.
- [ ] Decide if the release binaries get a code signature (needs a paid certificate).
- [ ] Check the "Why lsplus" section of `README.md` from time to time. Its statements about Windows Search, WizTree, UltraSearch and Everything were checked on the web on 2026-12-28 and can become false.
- [ ] Prove that `winresource` `=0.1.34` builds with Rust 1.80 (the CLI crate `rust-version`). Only stable 1.100 and the runner 1.101 built it; the crate states no `rust-version`.
- [ ] Decide if the GUI additions stay: the `lsplus-gui [PATH] [PATTERN]` start arguments, no search for an empty query, the 1,000,000-row and 100,000-sort limits. The user did not ask for them.
- [ ] Check by hand in a real terminal: the `lsplus: N matches in T` stderr line and the live flush of `-l`. The refuter's shell had no console, so it checked these only by reading the code.
- [ ] Run the walk with an unreadable subdirectory (non-elevated, for example `C:\Windows\System32\config` below the PATH). Expect one stderr line for each such directory, with the path and the Win32 code. Only code-traced so far.
- [ ] Add a `MetadataSource` that parses `$MFT` records (`$STANDARD_INFORMATION`, `$DATA`), so that `-l`, `--json` and size/time filters do not open each file (`src/ntfs/meta.rs` trait).
- [ ] Show all names of a hard-linked file (needs `$FILE_NAME` attributes from a `$MFT` parser).
- [ ] Measure the cold enumeration on an SSD volume with 1-2 M entries and add the numbers to README "Benchmarks". The README has warm or unknown-state runs of `C:` (1.77 M entries, 9 s) and cold runs of `D:` only (5.7 M entries, 6.2 GB MFT, disk-bound).

## Known bugs

- A drive-relative PATH such as `C:foo` prints paths as typed (`C:foo\x`). Only a bare `C:` is made absolute. Valid Windows paths, but inconsistent.
- GUI Move, not reproduced: a folder can move into its own subfolder in two cases that the volume serial check does not see. (1) Two shares that overlap on a server that gives each share its own serial number (Samba can do this): `\\nas\a\proj` into `\\nas\b\sub`, where `b` is `a\proj`. (2) A target that contains a volume mount point or a junction to the destination volume: move `D:\mnt` into `E:\x`, where `D:\mnt\vol2` is `E:`. No server and no spare volume were available for a test.

## Sessions

### 2026-12-28 (6) - Folder lookups during the scan

- The user ran the elevated tests (all 7 passed) and saw that `*.md` on `C:\` took 7 s to show the first match, `*.log` not. Cause: the `.md` files are read early, but `C:\Users\Admin` and `C:\Program Files` have MFT records near the end, and a match waited for all its folders.
- `senior-engineer` added the folder lookups. See "Live results" in `docs/design.md`.
- Review: round 1 failed with one finding (after a higher folder changed, later matches still got its old path until the nearest folder was read). It was fixed, and the recheck passed: 60,000 random trees with changes, 40,000 without. 24,292 real folders on `C:` agreed with the directory listing.
- The MFT tests now fail at once without elevation (`eedeb59`). Before, a test with a second thread did not end.
- Checks: lint clean, 347 tests pass. Run by the user, elevated: the new test passed (2,431 folders equal to the scan). First `*.md` match on `C:\`: 9.2 s and 1,564,672 entries before, 30 ms and 8,192 entries after. In the GUI, the rows came at once during the load. The full `*.md` scan took 9.1 s to `$null` and 8.8 s to the terminal, so the terminal output does not slow it. One earlier run took 18.7 s; it did not occur again.
- README: a "Live results" section, the measured times of `C:`, and the MFT test description back below its command.
- After the merge (pull request #1), the user ran all 8 elevated tests on the final code: 8 passed (410 s). The user then approved the release `v0.2.0`.
- `v0.2.0` is public, with written release notes. The user checked the search during the index load on screen with this version: the rows arrive, the complete list replaces them, the selection stays, Move and Delete are disabled during the load.

### 2026-12-28 (5) - Live results in the CLI and the GUI

- User request: "show the results in lsplus as they are found". The user chose all four cases: CLI elevated (MFT), GUI elevated (MFT), CLI to a pipe or a file, GUI directory walk. The reason: these cases showed nothing until a step ended.
- `a74bf87` "feat: show matches while the volume scan runs" and `b4586b3` "feat(gui): show matches while the index loads". See "Live results" in `docs/design.md`.
- The orchestrator wrote the first version directly, although the change was large. The user asked about the agent rules and then had three rules added to the global `CLAUDE.md`.
- Review: round 1 failed with four major findings and one minor finding (select all above the limit stayed on; rows of an old query stayed selected; the launcher opened a different entry than the highlighted one; `-l` without `-r` printed parts with no header; the launcher cursor was not reset). `senior-engineer` fixed them, and the recheck passed.
- Checks: 245,139 random cases gave the same set as the search on the complete index; 327 tests pass. The 7 elevated MFT tests passed on 2026-12-28 (475 s, run by the user). The GUI was not seen on screen.

### 2026-12-28 (4) - Licence, CI and release workflows, rationale, logo and icons, first release

- User requests: an MIT licence (user choice), CI with automatic releases, a rationale in the README, a logo from a Higgsfield sheet of 12 ideas (the user chose number 4, the `ls+` monogram), limits for pull requests, the first release.
- `1791834` licence. `928af0d` workflows: `ci.yml` (clippy and tests on a Windows runner) and `release.yml` (a `v*` tag makes a release with one zip file; it fails when the tag and the two crate versions differ). `79d1558` README "Why lsplus": two user statements were corrected (UltraSearch has a free edition for home use; Windows Search is fast in indexed locations) and Everything was added.
- Logo: two Higgsfield generations (1.25 credits). `1e0480d` README header, `84b2168` icon and version data in the two binaries (`winresource`), `1202b35` window, tray and the app mark. Review: round 1 failed (the mark in the title bar and the launcher still had the magnifier), the recheck passed. See "Logo and icons" in `docs/design.md`.
- CI needed four runs. Run 1: a clippy lint that only the newer runner clippy has (`a6c7fa0`). Runs 2 and 3: `bare_drive_shows_absolute_paths` compared with a short (8.3) form of %TEMP%; `std::env::current_dir` also gives the short form there, so the first fix (`2113d04`) was wrong and `bd999e1` compares with `canonicalize`. The errors were in the tests, not in lsplus.
- Release `v0.1.0` is public (made by the workflow on its first run). `dev` and `main` are at `a7365c5` on GitHub. `a7365c5` adds the download step to README "Installation". The user downloaded the zip file (its SHA-256 is the same as the release file) and confirmed that it works and that the logo shows as expected, also in the tray (the user did not state the display scale).
- GitHub settings, set with `gh api` and read back: pull requests from collaborators only, approval for all fork workflows, a ruleset "Protect main and dev" (no force push, no deletion, no pull request requirement). The user asked for the same on `fbanyai/higgskeeper`: there `main` already had a ruleset that also requires a pull request, so the new ruleset "Protect dev" covers only `dev`. The user set the "About" description of `lsplus` by hand.

### 2026-12-28 (3) - Click rules, select all, file type icons, visual corrections

- User requests after a test of the release build: a click selects one row and Ctrl+click toggles; row texts not selectable; closer to the reference image and correct vertical alignment; select and clear all; Program Files not restricted; file type icons in place of the badge. The user confirmed that a double-click (not a single click) opens a file.
- Defaults that the orchestrator picked: Shift+click replaces the selection and Ctrl+Shift+click adds; the select-all control is a box in the Name header, with the 100,000 limit of the sorts; the "Search" button is gone (not in the reference) and the magnifier starts a search; a `gui.json` with the first default restricted list moves to the new defaults.
- `8e9cc9a` click rules, select all, labels, Program Files. The icons and the visual work came from one builder with screenshots (isolated `LOCALAPPDATA`).
- Review: round 1 failed. Major: a double-click on a bottom row hit the new selection bar (also "Delete"; the confirmation still protected the files); a new search waited for all queued select-all parts; the selection bar cost 144 ms a frame with 100,000 members. Minor: the box said "all" past the limit in walk mode; `type_icon` read the file for a full path; no limit on icon types; no mouse way to start a walk search. All fixed. See "Select all", "Selection bar" and "File type icons" in `docs/design.md`.
- `718ffaf` icons and visual work, `80fdec9` worker and limit fixes, `6a60562` docs. The recheck passed with three minor findings, all fixed: the magnifier during an index load, the icon limit also on folders, a click band at the minimum window height (now 520).
- The user tested the release build ("Tests are all working") with the flow of this round: click, Ctrl+click, double-click, the header box, a row in Program Files.
- Merge and push: `dev` and `main` are fast-forwarded to `6a60562`; the work branches `feat/lsplus-cli` and `feat/lsplus-gui` are deleted. The user picked a new public repository, https://github.com/fbanyai/lsplus, with `dev` as the default branch. `718ffaf` does not build alone (it needs `80fdec9`).

### 2026-12-28 (2) - Single instance, multi-select with batch jobs, restricted paths, Fluent Mica theme

- User decisions: the theme follows the reference `docs/gui/fluent-mica.png` (the user gave the image); restricted entries are always blocked, with no switch in the window.
- Defaults that the orchestrator picked: solid colours (no real Mica backdrop), light theme only; a later start hands over PATH and PATTERN and exits; a click toggles a row, Shift+click selects a range, no new keyboard shortcut; the selection clears on a new result set.
- `c72efac` single instance (`gui/src/instance.rs`), `8445993` selection, summary, batch jobs and restricted paths (`selection.rs`, `restricted.rs`, `shell_move`/`shell_recycle` take a slice), `a8af343` theme (Segoe UI from the system, Archivo fonts removed), `dddaffc` review fixes. Details: "Selection and batch", "Restricted paths", "Single instance", "Fonts" and "Theme" in `docs/design.md`.
- Review, single instance and theme: pass, seven minor findings, three fixed (one deadline for a hand-over message, only drive paths from a hand-over, the lost tooltips).
- Review, batch and restricted: five rounds. Round 1, major: a folder that contains a restricted path was not blocked. Round 2: the junction fix refused each network destination. Round 3: with the network fix, a folder on a mapped or `subst` drive could move into its own subfolder (the targets were text, the destination was resolved). The fix checks the destination as picked and as resolved, and resolves each target. Round 4: that fix holds for mapped drives, `subst` drives, junctions and symlinks, but a network share of a local folder still passed (reproduced with `\\localhost\C$`: Windows put `proj` into `proj\sub\proj`). Round 5, pass: the Move is refused when a target and the destination have different roots and the same volume serial number (`meta::volume_serial_of_path`, `same_volume_by_another_root`). The user approved each extra round and picked this fix. Two cases stay open and were not reproduced (see "Known bugs").
- The builders ran on three sequential briefs, because the parts share `app.rs` and `view.rs`.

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
