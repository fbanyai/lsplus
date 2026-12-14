# lsplus

Rust CLI for Windows: `ls` / `find` that enumerates the NTFS MFT (`FSCTL_ENUM_USN_DATA`) when elevated, else a parallel `FindFirstFileExW` walk. User docs: [README.md](README.md).

## Tech Stack

- Rust stable (edition 2021, MSVC target), `windows` crate pinned to `=0.58.0`; all crates pinned with `=`.
- `clap` derive, `rayon`, `regex`, `globset`, `memchr`, `bincode` 1 (cache), `owo-colors`, `criterion` (bench only).

## Commands

- Lint: `cargo clippy --all-targets -- -D warnings`
- Tests: `cargo test`
- Elevated MFT tests (admin prompt, %TEMP% on NTFS, ~5 min): `cargo test --test mft -- --ignored --test-threads=1`
- Bench: `cargo bench --bench match_speed`
- Release: `cargo build --release` → `target\release\lsplus.exe`

## Architecture

- `src/main.rs`: parse CLI, map exit codes (0 match, 1 none, 2 error), silence broken pipe.
- `src/app.rs`: option resolution, engine choice, MFT search loop, metadata batches, `--stats`.
- `src/ntfs/`: the only `unsafe` code (volume, usn, records, meta, find, sys, RAII handles).
- `src/index.rs`: struct-of-arrays index, `PathResolver`, `ScopeFilter`, journal `apply`.
- `src/filter.rs`, `src/output.rs` (formats, `Sink`, grouped `-l`), `src/walk.rs`, `src/cache.rs`, `src/cli.rs`.
- `src/lib.rs` exposes modules so tests and the bench can drive `app::run` with `EngineChoice`.

## Critical Rules

- Never write to the scanned volume. Volume: `GENERIC_READ`; files: `FILE_READ_ATTRIBUTES`. Only `--cache` writes a file.
- `unsafe` only in `src/ntfs/`, each block with `// SAFETY:` (clippy `undocumented_unsafe_blocks` is on). No `unwrap`/`expect` outside tests.
- MFT enumeration uses `HighUsn = i64::MAX`; a cut-off drops files that change during the scan.
- A journal `HARD_LINK_CHANGE` record must not be applied by name; resolve the current link via `OpenFileById` (see `cache::resolve_link_changes`).
- Paths built for Win32 calls need the `\\?\` prefix (long paths, trailing dots).
- Integration tests for the walk must force `EngineChoice::Walk`: the dev shell is elevated, so `Auto` takes the MFT path. Tests that change the CWD hold `CWD_LOCK`.
- In auto-glob mode (pattern has `*`/`?`, no `-g`), `[ ] { }` are escaped (`filter::auto_glob`).

## Detail Docs

| Doc                                              | When to read                                                        |
| ------------------------------------------------ | ------------------------------------------------------------------- |
| [README.md](README.md)                           | User-facing behavior, options, limits, benchmarks |
| [docs/claude-history.md](docs/claude-history.md) | Past sessions, open TODOs, known bugs                               |
| [docs/design.md](docs/design.md) | Design decisions and remaining risks, before changing engines, index, cache or output |

## Session Notes

See [docs/claude-history.md](docs/claude-history.md).
