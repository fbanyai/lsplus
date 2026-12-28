<p align="center">
  <img src="docs/logo/logo.png" alt="The lsplus logo: the letters ls in white with an orange plus sign on a blue tile" width="128">
</p>

# lsplus

A fast `ls` and `find` for Windows. With administrator rights, it reads the NTFS metadata directly, so it searches a whole volume without walking the directories.

<p align="center">
  <img src="docs/images/main-window.png" alt="The lsplus window with the results of a search for report: file type icons, the match in blue, the path, the size and the date of each entry" width="800">
</p>
<p align="center"><em>Type a part of a name and get each match on the drive, with its folder, size and date. The same search runs from the command line.</em></p>

- **Fast**: a recursive search reads the MFT of the volume in one pass. With `--cache`, a repeated search over 5.7 million entries takes about 1 second.
- **Live results**: matches show while the scan runs. On a volume with 1.77 million entries, the first `*.md` match came after 30 ms, and the full scan took 9 seconds.
- **Familiar**: `lsplus` lists a directory like `ls`. `lsplus -r C:\ report` searches like `find` or `locate`. `-l` prints like `ls -l` and `ls -lR`.
- **Flexible matching**: substring with smart case, glob (`*.rs`), regex, full-path matching, and filters for type, extension, size and time.
- **Script-friendly**: NDJSON, CSV, NUL-separated output, `--count`, and clear exit codes.
- **Read-only**: it opens the volume and the files with read access only. The only files it writes are the optional `--cache` file and the settings file of the GUI. The GUI moves or deletes an entry only on your command.
- **Desktop window**: `lsplus-gui` gives the same search in a window with live results, a quick launcher and a tray icon. See [GUI](#gui).
- **Safe fallback**: without administrator rights, or on FAT, exFAT, ReFS or network drives, it uses a parallel directory walk and says so on stderr.

## Quick start

```powershell
git clone https://github.com/fbanyai/lsplus
cd lsplus
cargo install --path .
lsplus -r C: "ls*.exe"
```

From an elevated prompt, the output is similar to this:

```text
C:\Program Files\Git\usr\bin\ls.exe
C:\Program Files\Git\usr\bin\lsattr.exe
C:\Program Files\Tesseract-OCR\lstmeval.exe
lsplus: 3 matches in 1.87s
```

The last line goes to stderr, and only when stdout is a terminal.

## Why lsplus

Windows already has tools that find files. Each one leaves a gap:

- **Windows Search**: it is fast only in the indexed locations. Out of them, it reads each folder, and that is slow. Its index service runs in the background all the time.
- **PowerShell `ls`**: it is an alias of `Get-ChildItem`. Its options (`-Recurse`, `-Force`, `-Filter`) are different from the options of the Unix `ls`, and a recursive search walks each directory.
- **WizTree**: it reads the MFT and it is very fast, but it is a disk space analyser. Its purpose is to show what fills a drive, not to find a file by name. It is free for personal use only.
- **UltraSearch**: it reads the MFT too. The free edition is for home use only. Use at work needs the paid Professional edition, which has many more functions than a name search needs.
- **Everything**: it is fast and free. It keeps a program in memory with an index of each volume, and its command-line tool (`es.exe`) needs that program.

lsplus fills the gap with a small set of functions:

- One open source binary (MIT) for the command line, with no installer, no service and no background index.
- Short options in the Unix style (`-l`, `-r`, `-a`), and output that scripts can read.
- An optional window (`lsplus-gui`) that does the same search and no more.

## Contents

- [Why lsplus](#why-lsplus)
- [Installation](#installation)
- [Usage](#usage)
- [Long format](#long-format)
- [Options](#options)
- [How it works](#how-it-works)
- [GUI](#gui)
- [Development](#development)
- [Benchmarks](#benchmarks)
- [Known limits](#known-limits)

## Installation

### Download

1. Open the [latest release](https://github.com/fbanyai/lsplus/releases/latest).
2. Download `lsplus-<version>-windows-x64.zip`.
3. Extract `lsplus.exe` and `lsplus-gui.exe` to one folder that is on the PATH.

The binaries have no code signature, so Windows SmartScreen can show a warning on the first start.

### Build from source

Requirements:

- Windows 10/11 or Windows Server 2019 and later, x86_64.
- Rust stable 1.80 or later, with the `x86_64-pc-windows-msvc` target. The GUI needs Rust 1.95 or later.
- For the fast path: an elevated prompt (Run as administrator).

Install `lsplus` to `%USERPROFILE%\.cargo\bin` (which is on the PATH after a normal Rust install):

```powershell
cargo install --path .
```

Or build it and copy the binary yourself:

```powershell
cargo build --release
copy target\release\lsplus.exe C:\Tools\
```

The binary is one file and needs no runtime.

`build.ps1` builds the release binaries of the CLI and the GUI and copies them to one folder:

```powershell
.\build.ps1                 # copy to D:\Tools\lsplus
.\build.ps1 -Dest C:\bin    # copy to a different folder
```

To install the GUI (`lsplus-gui.exe`) to the same directory:

```powershell
cargo install --path gui
```

## Usage

```text
lsplus [OPTIONS] [PATH] [PATTERN]
```

- `PATH` is the directory to list or search. The default is the current directory. The results stay in this subtree, also when lsplus reads the full volume. A bare drive such as `C:` means the current directory of that drive; lsplus then prints absolute paths.
- `PATTERN` is a substring of the name by default, with smart case: case is ignored unless the pattern has an upper-case letter.
- A pattern with `*` or `?` is a glob (`lsplus ls*.exe`), because Windows names cannot contain these characters. In such a pattern, `[`, `]`, `{` and `}` match themselves, because they are valid in names. For character classes or `{a,b}`, use `-g`. For a regex, use `-e`.
- With one argument, an existing directory is the `PATH`. Any other value is the `PATTERN`. To search for a pattern that is also a directory name, give both: `lsplus . src`.
- One argument with a directory part, such as `C:\*.log`, is the `PATH` `C:\` and the `PATTERN` `*.log`. This does not apply with `--regex` or `--full-path`, where the pattern can contain a separator.

### Examples

```powershell
# List the current directory
lsplus

# Long format with human-readable sizes
lsplus -l -H C:\Projects

# Find all names that contain "invoice" (any case) on drive D:
lsplus -r D:\ invoice

# Rust and TOML files below the current directory
lsplus -r --ext rs,toml

# Globs and a regex on the name
lsplus -r C:\Logs "*.log"
lsplus -r -g C:\Code "*.{rs,toml}"
lsplus -r -e D:\Archive "^report_\d{4}\.pdf$"

# Glob on the full path (use / or \ as the separator)
lsplus -r -p C:\Code "**/src/**/*.rs"

# Directories only, two levels deep
lsplus --max-depth 2 -t d C:\Users

# Files larger than 1 GiB, changed in the last 7 days
lsplus -r -t f --size +1G --newer 7d C:\

# Files changed before 2026-01-01 (local time)
lsplus -r --older 2026-01-01 D:\Backup

# The 20 largest files, grouped by directory
lsplus -r -t f -l -H --sort size --reverse --limit 20 C:\

# Machine output: NDJSON, CSV, NUL-separated paths
lsplus -r --json C:\Data > files.ndjson
lsplus -r --csv C:\Data > files.csv
lsplus -r -0 C:\Data .rs | xargs -0 -n1 echo

# Only the number of matches, with timings on stderr
lsplus -r --count --stats C:\ .dll

# Keep an index and update it from the USN journal on the next run
lsplus -r --cache C:\ report
```

### Exit codes

| Code | Meaning                                                   |
| ---- | --------------------------------------------------------- |
| 0    | One or more matches                                       |
| 1    | No matches                                                |
| 2    | Error (bad option, missing path, `--require-mft` failure) |

If the MFT scan fails after lsplus printed a match, it ends with an error, partial output and code 2. It does not start the directory walk, which would print matches again. With no match printed, it uses the walk, except with `--require-mft`.

A closed pipe (`lsplus -r C:\ | head`) stops the output without an error message.

When stdout is a terminal, lsplus ends with one line on stderr that gives the number of matches and the time, for example `lsplus: 14 matches in 1.23s`. When the output goes to a pipe or a file, it does not print this line. `--stats` gives the time of each phase.

## Long format

`-l` prints like `ls -l`. Each directory is one group: a `total` line (the sum of the file sizes in the group), then one row for each entry with the local last-write time, the size and the name. A directory shows `<DIR>` in the size column. A time older than about six months, or in the future, shows the year in place of the clock time. With `-H`, the sizes and the totals are human-readable.

With `-r`, each group starts with a `directory:` line, like `ls -lR`:

```text
C:\Projects\app:
total 2010
Dec 12 09:33 <DIR> src
Dec 12 09:33  2000 Cargo.toml
Dec 11 17:02    10 README.md

C:\Projects\app\src:
total 3100
Dec 12 09:33  100 lib.rs
Dec 12 09:34 3000 main.rs
```

- The MFT engine prints groups about every 500 ms during the scan. A directory can then show in more than one group, each with its own partial `total`. The `ls -lR` order (each directory before its subdirectories) holds only inside each part, with the names sorted in each group. With a good `--cache` file, `--sort` or `--reverse`, the full output is in that order.
- The directory walk prints each group when it has read that directory, so the first group comes at once. The groups come in the order in which the directories are read.
- `--sort` and `--reverse` act inside each group. `--limit` counts entries, not groups. With `--sort` or `--reverse`, `--limit N` takes the top N of all results first, then prints them in groups.
- Without `-r` (maximum depth 1), the MFT engine waits for the end of the scan, because no header separates the parts.
- When stdout is a terminal, lsplus flushes the output after each line or group, so that results show as they are found. A pipe or a file gets the matches after about 100 ms at most.

## Options

| Option                          | Meaning                                                                                              |
| ------------------------------- | ---------------------------------------------------------------------------------------------------- |
| `-g`, `--glob`                  | Read `PATTERN` as a full glob (`*.{rs,toml}`, `[0-9]`). Not necessary for `*` and `?` alone          |
| `-e`, `--regex`                 | Read `PATTERN` as a regular expression                                                               |
| `-i`, `--ignore-case`           | Ignore case. The default is smart case: case is ignored unless `PATTERN` has an upper-case letter    |
| `-p`, `--full-path`             | Match on the full path, not on the name                                                              |
| `-r`, `--recursive`             | Search all subdirectories                                                                            |
| `--max-depth N`                 | Maximum depth below `PATH` (1 = direct children). Implies `-r`                                       |
| `-t f\|d\|l`                    | Type: file, directory, reparse point (symbolic link, junction). Repeat it or use commas              |
| `--ext rs,toml`                 | Extensions. Case is ignored; a leading dot is optional                                               |
| `--size +10M` / `--size=-1G`    | At least / at most this size. Units B, K, M, G, T (powers of 1024). Only files match                 |
| `--newer 7d`                    | Changed after this time: `30s`, `15m`, `12h`, `7d`, `2w`, or a local date `YYYY-MM-DD`               |
| `--older 2026-01-01`            | Changed before this time (same values as `--newer`)                                                  |
| `-a`, `--all`                   | Include hidden and system entries, and enter hidden and system directories                           |
| `-l`, `--long`                  | Like `ls -l`: last-write time, size and name, grouped by directory (see [Long format](#long-format)) |
| `-1`                            | One path per line (this is also the default)                                                         |
| `--json`                        | NDJSON: one object per line (`path`, `name`, `type`, `attributes`, `size`, `mtime` in UTC)           |
| `--csv`                         | CSV with the header `path,type,size,mtime,attributes`                                                |
| `-0`, `--print0`                | Separate paths with NUL                                                                              |
| `--color auto\|always\|never`   | Colors for directories, links and executables. `auto` respects `NO_COLOR`                            |
| `-H`, `--human-readable`        | Sizes such as `1.5K`, `20M`                                                                          |
| `--sort name\|size\|mtime\|ext` | Sort ascending. Without `--sort`, results stream in enumeration order                                |
| `--reverse`                     | Reverse the order                                                                                    |
| `--limit N`                     | At most N results. Without `--sort`, they are the first ones found                                   |
| `--count`                       | Print only the number of matches                                                                     |
| `--stats`                       | Engine, entries scanned, matches, time per phase and peak memory, on stderr                          |
| `--require-mft`                 | Fail when the MFT engine is not available                                                            |
| `--cache`                       | Use the on-disk index (see [Cache](#cache))                                                          |
| `--gui`                         | Open the GUI with `PATH` and `PATTERN` (see [GUI](#gui)); other options are not used                 |

Notes:

- To give a negative size, write `--size=-1G` or `--size -1G`.
- With the MFT engine, `--limit N` stops the volume scan early, and `--stats` then counts only the entries scanned so far. The scan does not stop early with `--cache` (the cache file needs the complete index), `--sort`, `--reverse`, `--count`, or `-l` without `-r`.
- A size filter does not match directories. A time filter matches files and directories.
- Without `-a`, lsplus does not show hidden or system entries, and it does not enter hidden or system directories. A hidden `PATH` is still listed.

## How it works

### Engines and elevation

| Engine         | When                                                                                                     | Method                                                       |
| -------------- | -------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------ |
| MFT            | Recursive search (`-r` or `--max-depth`), `--require-mft` or `--cache`, on a local NTFS volume, elevated | Reads all records of the volume with `FSCTL_ENUM_USN_DATA`   |
| Directory walk | A non-recursive listing; or the MFT engine is not available                                              | Parallel `FindFirstFileExW` with `FIND_FIRST_EX_LARGE_FETCH` |

The MFT engine needs administrator rights, because it opens the volume device (`\\.\C:`). lsplus never asks for elevation and never shows a UAC prompt. If it cannot use the MFT engine, it prints one line on stderr and uses the directory walk:

```text
lsplus: using the directory walk, not the MFT: CreateFileW failed for \\.\C:: Access is denied. (Win32 error 5) (run lsplus from an elevated prompt for the fast path)
```

The MFT engine is not available in these cases:

- The process is not elevated.
- The volume is not NTFS (FAT, exFAT, ReFS).
- The path is on a network share or a mapped network drive.
- The USN journal cannot be read.

Use `--require-mft` to make each of these cases an error (exit code 2).

The MFT enumeration does not give the size or the timestamps. lsplus gets them only when the output (`-l`, `--json`, `--csv`), the sort (`--sort size|mtime`) or a filter (`--size`, `--newer`, `--older`) needs them. It gets them only for the entries that pass the name and type filters, in parallel, with `OpenFileById`.

### Live results

The MFT engine prints each match during the scan, when its full path is known.

- **Late folders**: an entry can come before its folders in MFT order. lsplus then asks Windows for each missing folder, one time, so that the match prints at once. These lookups have a time limit (100 ms plus 5% of the scan time). After it, an entry waits for its folders.
- **Changes during the scan**: if a folder is renamed or moved, a match that is already printed keeps the old path.
- **Orphans**: they print at the end.
- **Options that wait for the end of the scan**: `--sort`, `--reverse`, `--count`, and `-l` without `-r`.
- **Cache**: with a good `--cache` file, there is no scan.
- **`--stats`**: it shows the phase "index and search" and, if lsplus read sizes or times, "metadata during the scan". The line "folder lookups during the scan" gives the number of lookups and their time.

### Cache

`--cache` saves the index to `%LOCALAPPDATA%\lsplus\<volume-serial>.idx`, together with the USN journal ID and the next USN.

On the next run with `--cache`, lsplus reads the journal from the saved USN and applies the changes (create, delete, rename, move, hard link changes). It does a full rescan in these cases:

- There is no cache file, or the file is damaged.
- The journal ID changed (the journal was deleted and created again).
- The saved USN is no longer in the journal.
- The journal is not active. In this case, lsplus writes no cache.

To limit disk writes, lsplus writes the cache file again only after a full rescan, or after 20,000 or more journal records. Between these writes, each run reads the same journal records again, which takes some milliseconds. `--stats` shows the time to load the cache and to apply the journal.

For the design decisions and the remaining risks, see [docs/design.md](docs/design.md).

## GUI

`lsplus-gui` is a desktop window for the same search. It uses egui, and it needs Rust 1.95 or later. The look is "Fluent Mica" (reference image: [docs/gui/fluent-mica.png](docs/gui/fluent-mica.png)). It uses the Segoe UI font of Windows.

```powershell
cargo run -p lsplus-gui
cargo build --release -p lsplus-gui
target\release\lsplus-gui.exe [PATH] [PATTERN]
```

`PATH` and `PATTERN` follow the same one-argument rule as the CLI. `PATH` is the scope for that run only.

`lsplus --gui [PATH] [PATTERN]` starts `lsplus-gui.exe` from the folder of `lsplus.exe` and returns immediately. The two files must be in the same folder. If Windows marked a downloaded `lsplus-gui.exe` as blocked, it can show a security question first.

Only one GUI runs for each user. A later start shows the window of the first one, gives it `PATH` and `PATTERN`, and exits. `PATH` must be a drive path (`C:\...`) for this; the first window ignores a network path.

### Engines

- **Elevated, on NTFS**: MFT mode. The index loads one time (from the `--cache` file when it exists). Each change of the query starts a search after about 120 ms. The index follows the USN journal.
  - A query that you type during the index load starts a search. The table shows at most 5,000 matches during the load, and the count includes all matches. After the load, the same search runs on the complete index and replaces the rows. The selection stays. Move and Delete are disabled during the load. A load from a good cache file shows no rows before it ends. If the load fails, the walk starts again from zero.
- **Not elevated, or not NTFS**: walk mode. Press Enter to start the search. Results show while they arrive, also when matches are far apart. The "Restart as administrator" button starts the GUI again with elevation. The GUI never asks for elevation at start.

### Window

- Scope menu: the fixed drives, or "Browse folder...". One scope is active at a time.
- Mode toggle: substring, glob or regex.
- Filter chips: type, extensions, size (for example `+10M`), newer, older, include hidden, match on full path.
- Results table: Name (the match is in blue), Path, Size, Modified. The status bar shows the engine, the entries, the matches, the time and messages.
- Enter or double-click opens the row. Ctrl+Enter shows it in Explorer. A double-click on the Path column opens the folder of the row. Up and Down move the keyboard row, which has a blue bar at its left.
- The context menu has Open, Open folder, Reveal in Explorer, Copy path, Search in this folder, Move to... and Delete.
- "Search in this folder" makes the folder of the row the scope and searches again. A directory row gives the directory itself.

Go from a result to its folder with one right-click: open the folder, show the entry in Explorer, copy its path, or search again inside that folder.

![The context menu on a result row: Open, Open folder, Reveal in Explorer, Copy path, Search in this folder, Move to and Delete](docs/images/row-menu.png)

### Selection, Move and Delete

Clean up many files in one step: select the rows, read the count and the total size, then move them or send them to the Recycle Bin.

![Eleven selected rows and the selection bar with the count, the total size and the buttons Move to, Delete and Clear](docs/images/selection.png)

- A click on any part of a row selects only that row. Ctrl+click adds a row to the selection or removes it. Shift+click selects the rows from the last clicked row to this one, and Ctrl+Shift+click keeps the other selected rows. A new search or a new scope clears the selection.
- The box in the Name header selects all rows, or clears the selection when all rows are selected. It works for 100,000 matches or fewer.
- Each row shows the Windows icon of its file type. The texts in a row are not selectable.
- In walk mode, Enter or a click on the magnifier in the search field starts the search.
- A bar above the status line shows the selection: the number of entries, the files, the folders, the total size and the number of restricted entries. Its buttons are "Move to...", "Delete" and "Clear".
- The buttons, and the context menu on a selected row, use all selected entries in one Windows operation. The context menu on a row that is not selected uses only that row.
- "Move to..." asks for a destination folder. Windows asks before it replaces an entry with the same name.
- A Move is refused when the destination is one of the entries or inside one. It is also refused when an entry and the destination are on the same disk through different paths (for example a local folder and a network share of it), because lsplus cannot compare such paths.
- "Delete" asks for one confirmation, then sends the entries to the Recycle Bin. Windows warns when an entry cannot go to the Recycle Bin.
- An entry inside a selected folder is not a separate job: it goes with its folder.
- Move and Delete skip a name that ends with a dot or a space, a name that is not valid Unicode, and a path longer than 259 characters. The message after the job gives the count of each skip reason. Use Explorer for those entries.

### Restricted paths

Move and Delete never touch a restricted entry. A batch skips these entries and reports the count. There is no switch for this in the window.

- `restricted_trees` in `gui.json`: each folder in this list is restricted, with all that it contains. Default: the Windows folder and `ProgramData`.
- `restricted_entries` in `gui.json`: only the entry itself is restricted. Default: the `Users` folder and your user folder.
- A drive root is always restricted.
- A folder that contains a restricted path is also restricted.
- A folder inside a restricted tree is not permitted as a Move destination.
- To permit an entry, remove its path from the list in `gui.json`. An empty list (`[]`) means no restriction of that type.

### Quick launcher

Find and open a file from any app, without a switch to the main window: press the hotkey, type, press Enter.

<img src="docs/images/quick-launcher.png" alt="The quick launcher with the query report and eight results, each with its icon, name and folder" width="480">

Press Ctrl+Alt+Space to open a small search box with the first 8 results. Enter opens a result, Ctrl+Enter shows it in Explorer, and Escape hides the box. When you close the main window, it hides to the tray. The tray menu has Open and Quit.

### Files and limits

- The GUI writes `%LOCALAPPDATA%\lsplus\gui.json` (scope, mode, hotkey text and the restricted lists), `gui.lock` in the same folder (the lock of the running GUI) and the lsplus cache file. It changes the scanned volume only when you use "Move to..." or "Delete". There is no settings screen: edit `gui.json` to change the hotkey.
- The table holds the first 1,000,000 matches and shows the full count.
- A sort by Path, Size or Modified needs 100,000 matches or fewer. A sort by Name has no limit.
- An empty query starts no search.
- A running index load cannot be cancelled. A new scope waits for it.

## Development

```powershell
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

These tests do not need elevation. They cover:

- USN record parsing from byte fixtures (V2 and V3, 128-bit file IDs, damaged records).
- Path reconstruction: orphans, cycles, deep trees, sequence numbers, journal updates.
- All filters and output formats, including the grouped `-l` format.
- The directory walk against a temporary directory: long paths, invalid UTF-16 names, hidden entries.
- The binary: exit codes and a closed pipe.
- The GUI logic (queries, filters, sorts, selection, stale results), which runs without a window.

The MFT tests need an elevated prompt. They are marked `#[ignore]`. To run them:

1. Open a terminal with Run as administrator.
2. Make sure that `%TEMP%` is on an NTFS volume.
3. Run the command below. Each test reads the full volume of `%TEMP%`, so the run takes some minutes on a large volume.

```powershell
cargo test --test mft -- --ignored --test-threads=1
```

Without elevation, they fail at once. They check these points:

- The MFT engine and the directory walk give the same entries, sizes and times for the same tree.
- A file that changes during the scan is found.
- The matches printed during the scan are complete and not repeated.
- The folder lookups during the scan agree with the scan records.
- `--cache` and a live index follow the USN journal: create, rename, delete and hard link removal, also with a parent path longer than MAX_PATH. These tests use a temporary `LOCALAPPDATA`, so they do not change your real cache.

GitHub Actions runs the lint and the tests on each push to `dev` and `main` and on each pull request (`.github/workflows/ci.yml`).

To publish a release, push a version tag that agrees with the version in the two `Cargo.toml` files:

```powershell
git tag v0.2.0
git push origin v0.2.0
```

The release workflow (`.github/workflows/release.yml`) runs the checks, builds the two binaries, and attaches `lsplus-v0.2.0-windows-x64.zip` to a new GitHub release. The binaries have no code signature, so Windows SmartScreen can show a warning.

## Benchmarks

### Match speed

```powershell
cargo bench --bench match_speed
```

The benchmark matches 2 million synthetic names on one thread. Results on the development machine:

| Case                      | Time for 2 M names |
| ------------------------- | ------------------ |
| All entries (no pattern)  | 13 ms              |
| Substring, case-sensitive | 41 ms              |
| Substring, smart case     | 47 ms              |
| Extension filter          | 36 ms              |
| Regex                     | 69 ms              |
| Glob                      | 235 ms             |

The real search runs this step in parallel on all cores.

### Compare with `dir /s /b` and `fd`

Use [hyperfine](https://github.com/sharkdp/hyperfine) or `Measure-Command`. Send the output to `NUL`, so that the terminal does not set the speed.

1. Open an elevated PowerShell.
2. Build the release binary with `cargo build --release`.
3. Run each tool on the same volume, with hidden and system entries included:

```powershell
hyperfine --warmup 1 --runs 5 `
  'cmd /c "dir /s /b /a C:\ > NUL"' `
  'fd --unrestricted . C:\ > NUL' `
  'target\release\lsplus.exe -r -a C:\ > NUL' `
  'target\release\lsplus.exe -r -a --cache C:\ > NUL'
```

4. For a search with a pattern, compare `fd --unrestricted invoice C:\` with `lsplus -r -a C:\ invoice`.
5. For a cold run, empty the file cache first. Restart the computer, or use Sysinternals RAMMap (Empty > Empty Standby List).
6. Add `--stats` to see the time of each phase of lsplus.

Results on the development machine (volume `D:`, 5.7 million entries, MFT of 6.2 GB):

| Run                                    | Time    |
| -------------------------------------- | ------- |
| Full MFT enumeration, cold             | 24-32 s |
| Full MFT enumeration, warm             | 17 s    |
| `--cache`, warm, count of a pattern    | 1.2 s   |
| Name match of 5.7 M entries (parallel) | 0.2 s   |

On this volume, the enumeration reads 6.2 GB of MFT records, so the disk sets its speed.

Results on the volume `C:` of the same machine (1.77 million entries), with the pattern `*.md` (13,708 matches):

| Run                        | Time      |
| -------------------------- | --------- |
| First match (`--limit 1`)  | 30 ms     |
| All matches                | 8.8-9.1 s |
| `--count`                  | 9.5 s     |

## Known limits

- **Hard links**: the enumeration gives one name for each MFT record. A file with more than one hard link shows one of its names only.
- **Elevation**: the MFT engine needs administrator rights. Without them, lsplus uses the directory walk.
- **Cold start on a large volume**: the first enumeration reads the full MFT. On a disk with a large MFT, this takes seconds or more. Use `--cache` for repeated searches.
- **Order**: without `--sort`, the MFT engine prints in the order in which the paths become known during the scan (MFT order with a good `--cache` file). The directory walk prints the entries of `PATH` first, and the order below it changes from run to run. With `-l`, the MFT engine sorts the groups like `ls -lR`, but only inside each part that it prints during the scan; the directory walk prints each group when its directory is read.
- **Orphans**: an entry whose parent is not in the index shows under `<volume>\<orphan>\`. It appears only when `PATH` is the volume root.
- **Case folding**: smart case with an ASCII pattern uses ASCII case folding. A pattern with non-ASCII letters uses Unicode case folding.
- **Times**: `-l` shows the local time. `--json` and `--csv` show UTC. `--newer` and `--older` read a date as local midnight.
- **Unreadable directories**: the directory walk skips a directory that it cannot read (for example, access denied) and prints one stderr line with the path and the Win32 error code.
- **Metadata errors**: when lsplus cannot open a file by ID (deleted, access denied), its size and time are unknown. It fails a size or time filter, and `-l` shows `?`.
- **Cache location**: `%LOCALAPPDATA%` can be on the volume that lsplus scans. The CLI writes only the cache file, and only with `--cache`. The GUI writes the cache file and `gui.json` there.
- **Single argument**: an existing directory name is read as `PATH`, not as `PATTERN`.
- **Drive-relative paths**: a bare `C:` prints absolute paths, but a path such as `C:foo` prints paths as typed (`C:foo\...`).

## License

[MIT](LICENSE)
