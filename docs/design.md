# lsplus: Design Decisions and Risks

> Read this before you change the engines, the index, the cache or the output. User documentation is in the [README](../README.md).

## Design decisions

- **All `unsafe` in `ntfs/`**: the crate root has `#![deny(unsafe_code)]`; only the `ntfs` module allows it. Each `unsafe` block has a `// SAFETY:` comment, and clippy checks this (`undocumented_unsafe_blocks`). Each HANDLE has an RAII wrapper (`OwnedHandle`, `FindHandle`).
- **Library plus binary**: `src/lib.rs` and `src/app.rs` hold the logic, so that the integration tests and the benchmark can drive each engine directly. `main.rs` only parses the CLI and maps the exit code.
- **Compact index**: one UTF-8 name arena, and parallel vectors for the file reference number, parent, attributes and flags. The map from MFT record number to entry is a dense vector. It becomes a hash map when the record numbers are sparse.
- **Parent checks**: a parent must exist, be a directory, and have the same sequence number as in the child's parent reference. Otherwise the entry is an orphan. Path and scope resolution are iterative, with cycle detection, so no input can cause a stack overflow or a loop.
- **Lazy paths**: lsplus builds a path only for an entry that passes the name and type filters. Directory paths are memoized.
- **Hidden subtrees**: without `-a`, both engines skip the inside of hidden and system directories. This keeps the results of the two engines the same.
- **Metadata trait**: `MetadataSource` hides how size and time are read. The current source is `OpenFileById` plus `GetFileInformationByHandle` (one call returns the size, the time and the attributes). A `$MFT` parser can replace it later.
- **Non-recursive listing uses the walk**: one directory is faster to read with `FindFirstFileExW` than a full volume enumeration.
- **No USN limit on the scan**: the enumeration uses `HighUsn = i64::MAX`. A limit at the journal's next USN would drop each entry that changes while the scan runs.
- **Hard link changes**: a journal `HARD_LINK_CHANGE` record names the link that was added or removed, not the links that remain. The cache reads one current link of the file from the file system (`OpenFileById` plus `FileNameInfo`, parent path with `\\?\`). If it cannot, it does a full rescan.
- **Cache writes**: lsplus writes the cache after a full rescan or after 20,000 journal records, not on each run, because a rewrite of a large index costs more than a short journal replay.
- **Glob detection**: a pattern with `*` or `?` is a glob without `-g`. These characters are not valid in Windows names, so a substring with them can never match. `[` and `{` alone do not switch the mode, and in an auto glob they match themselves, because they are valid in names (for example GUID folders).
- **Grouped long format**: `-l` groups adjacent entries of one directory in the sink. The MFT engine sorts its matches by directory first (`output::group_key`: case-insensitive, depth-first, exact directory as a tie-break); the walk sends one batch for each directory, so each batch is one group. With `--limit` and `--sort` or `--reverse`, the sink takes the global top N first, then groups it.
- **Fast caseless match**: an ASCII pattern uses `memchr2` on the first byte plus an ASCII case-insensitive compare. This is 3 times faster than a case-insensitive regex on short names.
- **Parallel enumeration was tested and removed**: 2 to 16 threads on separate volume handles, each with its own MFT range, gave no gain on a 6.2 GB MFT. The kernel call is disk-bound.
- **Pinned versions**: `windows` is pinned to 0.58.0, and the other crates to exact versions. No crate is added beyond the requested list, except `criterion` as a dev-dependency for the benchmark.

## GUI design decisions

The GUI is the workspace crate `gui/` (`lsplus-gui`). It uses eframe/egui 0.38.0 and the "Signal Brutalist" identity (reference: `docs/gui/signal-brutalist.png`; the Archivo fonts in `gui/assets/fonts/` are under the SIL Open Font License).

- **One search path**: the library has a structured API, so that the CLI and the GUI share one search and one journal path. `ItemSink` (`wants_more`, `push`, `end_group`) is the output side; `Sink<W>` implements it, and `walk` is generic over it. `filter::compile_pattern` and `Matcher::find` (the byte range of the first match) serve the highlight. `search::name_candidates` and `search::matches` (scope, depth, hidden, full path, cancel flag; no size or time check) serve both the MFT search and the GUI.
- **Live index**: `cache::LiveIndex` (`open`, `index`, `refresh`, `journal_active`) keeps the index in memory and follows the USN journal. `load_or_build` is a wrapper over the same code. An entry number (`u32`) is valid only until the next `refresh`. An error in a refresh links the index, and the next refresh does a full rescan. A journal that stops gives one rescan and then no more updates. The cache file format did not change.
- **One worker thread**: it owns the `Volume` and the `LiveIndex`. Entry numbers never go to the UI. The UI gets the path, size and time of the visible rows, tagged with a view number. Rows of an old view are dropped. Each search has its own cancel flag. The UI thread never waits for the worker.
- **Scope after a refresh**: a `Scope::Dir` holds an entry number, so the worker resolves the scope again after each refresh that changed the index.
- **Limits**: the table holds 1,000,000 rows, because the egui table scroll position is a 32-bit float. A sort by path, size or time needs a path or metadata for each match, so it has a limit of 100,000 matches.
- **eframe 0.38**: the app uses `App::ui` and `App::logic`. A hidden root window runs only `logic`, so the tray and hotkey events are handled there.
- **Window-free logic**: the UI logic is in the `session` module, so tests can drive it without a window. Most GUI tests are there.
- **Start as invoker**: the GUI has no elevation manifest. It elevates only when the user clicks "Restart as administrator" (`restart_elevated`, `ShellExecuteW` with `runas`, same arguments and current directory).
- **Win32 in the library**: the GUI crate has `#![forbid(unsafe_code)]`. Its Win32 calls (`is_elevated`, `restart_elevated`, `shell_open`, `shell_reveal`, `shell_move`, `shell_recycle`, `fixed_drives`) are in `src/ntfs/sys.rs`.
- **Move and delete**: the row actions call `SHFileOperationW` (`shell_move`, `shell_recycle`), so the Recycle Bin, the replace question and the progress window come from Windows. Delete has `FOF_ALLOWUNDO` and `FOF_WANTNUKEWARNING`: no silent permanent delete. The shell reads some paths as a different entry, so `file_op_list` refuses a relative path, a `\\?\` path, and a name that ends with a dot or a space. The GUI refuses a display path with U+FFFD. Each operation runs on its own thread, one at a time. A context menu action runs only if its row still holds the entry that the menu opened on (`App::menu_path`). After an operation, `Request::DiskChanged` makes the next MFT search read the journal first.
- **Theme**: `theme.rs` forces the light theme (`ctx.set_theme(ThemePreference::Light)`) and sets the style with `ctx.all_styles_mut`. A style set for one theme only is lost when the system theme is dark: the corners become round and the table becomes grey.
- **Start arguments**: `lsplus-gui [PATH] [PATTERN]` sets the scope and the query for one run. `PATH` is made absolute, so an elevated restart keeps it. The arguments also permit a screen check without key input.
- **`lsplus --gui`**: the CLI starts `lsplus-gui.exe` beside itself with `sys::start_program` (`ShellExecuteW`, verb `open`), not with `std::process::Command`. A `Command` child gets the inheritable handles of lsplus, also with null stdio, so the reader of `lsplus --gui x | more` waited until the GUI closed. A test in `tests/cli.rs` uses a copy of `ping.exe` as the stand-in GUI to prove that the reader does not wait.
- **Rust versions**: the `gui` crate has `rust-version = "1.95"`. The CLI crate keeps 1.80. The `thiserror` pin is `=2.0.18`, because an eframe dependency needs it.

## Remaining risks

- **Undocumented behavior**: `FSCTL_ENUM_USN_DATA` with `MFT_ENUM_DATA_V0` returns V2 records on NTFS. If a future Windows version returns V3 records with 128-bit IDs on NTFS, lsplus skips IDs that do not fit in 64 bits.
- **Journal edge cases**: lsplus applies journal records in order and treats them as idempotent. A hard link change is resolved from the file system; if that fails, the cache does a full rescan.
- **Races**: the enumeration has no USN limit, so a file that changes during the scan is still listed. Its name or parent can be stale in that run. The next `--cache` run applies these changes from the journal.
- **`OpenFileById` hint handle**: lsplus opens the volume root directory as the hint handle. On an unusual mount setup, this open can fail. Then the MFT engine fails and lsplus uses the walk.
- **Memory**: the index uses about 60 bytes for each entry, plus the cache file bytes during a load. A volume with 10 million entries needs about 1 GB.
- **GUI, not checked on screen**: the quick launcher, the tray, the hide and show of the window, and the MFT mode were not seen in a real session. Only the start screen and a walk-mode results screen were seen. The elevated MFT tests were not run on the final code.
- **GUI style, not reviewed**: the last style round (`theme.rs`, `widgets.rs`, `view.rs`) came after the refuter pass. The lint and the tests ran on it, but no refuter read it.
- **GUI index load**: a running index load cannot be cancelled, so a new scope waits for it.
- **GUI move and delete, not checked on screen**: the context menu, the double-click on the Path column, the two dialogs and a real move or delete from the window were not seen. `shell_move` and `shell_recycle` have tests against the real shell. Not tested: Delete on a drive with no Recycle Bin (the permanent-delete warning together with `FOF_NOERRORUI`), and a context menu that opens without a right-click (menu key, long press), which the menu check then refuses.
- **GUI shell calls**: `shell_reveal` with unusual names and the message for a refused UAC prompt were not run against the real shell.
