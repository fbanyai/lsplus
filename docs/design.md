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

## Remaining risks

- **Undocumented behavior**: `FSCTL_ENUM_USN_DATA` with `MFT_ENUM_DATA_V0` returns V2 records on NTFS. If a future Windows version returns V3 records with 128-bit IDs on NTFS, lsplus skips IDs that do not fit in 64 bits.
- **Journal edge cases**: lsplus applies journal records in order and treats them as idempotent. A hard link change is resolved from the file system; if that fails, the cache does a full rescan.
- **Races**: the enumeration has no USN limit, so a file that changes during the scan is still listed. Its name or parent can be stale in that run. The next `--cache` run applies these changes from the journal.
- **`OpenFileById` hint handle**: lsplus opens the volume root directory as the hint handle. On an unusual mount setup, this open can fail. Then the MFT engine fails and lsplus uses the walk.
- **Memory**: the index uses about 60 bytes for each entry, plus the cache file bytes during a load. A volume with 10 million entries needs about 1 GB.
