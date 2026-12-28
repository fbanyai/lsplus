# lsplus

Rust CLI for Windows: `ls` / `find` that enumerates the NTFS MFT (`FSCTL_ENUM_USN_DATA`) when elevated, else a parallel `FindFirstFileExW` walk. User docs: [README.md](README.md).

## Tech Stack

- Rust stable (edition 2021, MSVC target), `windows` crate pinned to `=0.58.0`; all crates pinned with `=`.
- `clap` derive, `rayon`, `regex`, `globset`, `memchr`, `bincode` 1 (cache), `owo-colors`, `criterion` (bench only).
- Workspace: the `gui/` crate (`lsplus-gui`) uses eframe/egui `=0.38.0` and needs Rust 1.95. The CLI crate keeps 1.80.

## Commands

- Lint: `cargo clippy --workspace --all-targets -- -D warnings`
- Tests: `cargo test --workspace`
- GUI: `cargo run -p lsplus-gui`
- Elevated MFT tests (admin prompt, %TEMP% on NTFS, ~5 min): `cargo test --test mft -- --ignored --test-threads=1`
- Bench: `cargo bench --bench match_speed`
- Release: `cargo build --release` → `target\release\lsplus.exe`
- GitHub release: push a `v<version>` tag that agrees with the two `Cargo.toml` versions (`.github/workflows/release.yml`); CI is `.github/workflows/ci.yml`
- Release and copy: `.\build.ps1` builds the two binaries and copies them to `D:\Tools\lsplus` (`-Dest` changes the folder)

## Architecture

- `src/main.rs`: parse CLI, map exit codes (0 match, 1 none, 2 error), silence broken pipe.
- `src/app.rs`: option resolution, engine choice, MFT search loop, metadata batches, `--stats`.
- `src/ntfs/`: the only `unsafe` code (volume, usn, records, meta, find, sys, RAII handles).
- `src/index.rs`: struct-of-arrays index, `PathResolver`, `ScopeFilter`, journal `apply`.
- `src/filter.rs`, `src/output.rs` (formats, `Sink`, grouped `-l`), `src/walk.rs`, `src/cache.rs`, `src/cli.rs`.
- `src/search.rs`: search shared by the CLI and the GUI (`name_candidates`, `matches`).
- `src/live.rs`: `LiveSearch`, the search over the index while the volume scan still fills it (CLI and GUI). `Folders` looks up parent folders that the scan has not reached; a lookup can only add a match, never exclude an entry.
- `gui/src/`: the egui app. One worker thread (`engine`), window-free logic in `session`. See `docs/design.md`.
- Logo: `docs/logo/logo.png` is the source. `assets/lsplus.ico` (the two `build.rs` files embed it; needs `rc.exe` of the Windows SDK), `gui/assets/icon-32.rgba` (window and tray) and `gui/assets/icon-64.rgba` (the mark in the title bar and the launcher) are made from it with ImageMagick; make them again when the logo changes.
- `src/lib.rs` exposes modules so tests and the bench can drive `app::run` with `EngineChoice`.

## Critical Rules

- Never write to the scanned volume. Volume: `GENERIC_READ`; files: `FILE_READ_ATTRIBUTES`. Only `--cache` writes a file. The one exception is the GUI row actions "Move to..." and "Delete" (`shell_move`, `shell_recycle`), which run only on a user command.
- Delete goes to the Recycle Bin only (`FOF_ALLOWUNDO`), after a confirmation. `file_op_list` must refuse each path that the shell could read as a different entry (relative, `\\?\`, a name that ends with a dot or a space).
- `unsafe` only in `src/ntfs/`, each block with `// SAFETY:` (clippy `undocumented_unsafe_blocks` is on). No `unwrap`/`expect` outside tests.
- MFT enumeration uses `HighUsn = i64::MAX`; a cut-off drops files that change during the scan.
- A journal `HARD_LINK_CHANGE` record must not be applied by name; resolve the current link via `OpenFileById` (see `cache::resolve_link_changes`).
- Paths built for Win32 calls need the `\\?\` prefix (long paths, trailing dots).
- The GUI writes only `%LOCALAPPDATA%\lsplus\gui.json`, `gui.lock` and the cache file, plus the two row actions above.
- Each Move or Delete target goes through `selection::Plan::build`, and each Move destination through `Plan::resolve_destination`. Never call `shell_move` or `shell_recycle` with a path that skipped them: they apply the restricted paths (`gui/src/restricted.rs`).
- The GUI selection is keyed by path, never by row index: the rows move when the results change.
- A hand-over message from a later GUI start is untrusted (`gui/src/instance.rs`): it may set only the scope of this run and the query text. `gui` has `#![forbid(unsafe_code)]`: put its Win32 calls in `src/ntfs/sys.rs`.
- A `LiveIndex` entry number is valid only until the next `refresh`.
- A partial index must never reach the cache file: the observer of `LiveIndex::open_live` cannot stop the scan.
- Integration tests for the walk must force `EngineChoice::Walk`: the dev shell can be elevated (check with `lsplus::ntfs::sys::is_elevated` or `fsutil dirty query C:`), and then `Auto` takes the MFT path. Tests that change the CWD hold `CWD_LOCK`.
- In auto-glob mode (pattern has `*`/`?`, no `-g`), `[ ] { }` are escaped (`filter::auto_glob`).

## Detail Docs

| Doc                                                  | When to read                                                                                   |
| ---------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| [README.md](README.md)                               | User-facing behavior, options, limits, benchmarks                                              |
| [docs/claude-history.md](docs/claude-history.md)     | Past sessions, open TODOs, known bugs                                                          |
| [docs/design.md](docs/design.md)                     | Design decisions and remaining risks, before changing engines, index, cache, output or the GUI |
| [docs/gui/fluent-mica.png](docs/gui/fluent-mica.png) | Visual reference for the GUI identity                                                          |

## Session Notes

See [docs/claude-history.md](docs/claude-history.md).
