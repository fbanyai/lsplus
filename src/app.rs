//! Drives one run: resolves the options, picks the engine, and feeds the sink.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context};
use rayon::prelude::*;

use crate::cache::{self, CacheOutcome};
use crate::cli::{split_dir_pattern, Cli, ColorChoice};
use crate::filter::{compile_pattern, now_filetime, parse_exts, parse_time, Filter};
use crate::index::{Index, PathResolver, Scope, ScopeFilter};
use crate::live::{Folders, LiveSearch};
use crate::ntfs::error::ERROR_ACCESS_DENIED;
use crate::ntfs::meta::{file_id_of_path, FileMeta, FolderSource, MetadataSource, OpenByIdSource};
use crate::ntfs::sys;
use crate::ntfs::volume::{self, strip_verbatim, Volume};
use crate::ntfs::NtfsError;
use crate::output::{group_key, join_display, Format, Item, Printer, Sink, SortKey};
use crate::search;
use crate::walk;

/// Which engine to use. `Auto` is the CLI behavior; tests force one engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineChoice {
    Auto,
    Walk,
    Mft,
}

/// Number of entries whose metadata is fetched in one parallel batch.
const META_BATCH: usize = 2_048;

/// The observer of a volume scan runs after this many new entries.
const OBSERVE_EVERY: usize = 8_192;

/// During a volume scan, `-l` matches are held for this time and then printed in groups.
/// A longer time splits a directory into fewer groups.
const GROUP_EVERY: Duration = Duration::from_millis(500);

struct Options {
    path: PathBuf,
    display_base: String,
    filter: Filter,
    format: Format,
    color: bool,
    human: bool,
    sort: Option<SortKey>,
    reverse: bool,
    limit: Option<u64>,
    count: bool,
    stats: bool,
    require_mft: bool,
    cache: bool,
}

impl Options {
    /// `true` when the output or a filter needs size or time.
    fn needs_meta(&self) -> bool {
        self.filter.needs_meta()
            || (!self.count && self.format.needs_meta())
            || (!self.count && self.sort.is_some_and(SortKey::needs_meta))
    }

    /// `true` when matches can print during the volume scan. A count and a sort need all of them.
    /// `-l` of one directory has no group headers, so its parts would look like separate listings.
    fn streams(&self) -> bool {
        let one_listing = self.format == Format::Long && self.filter.max_depth <= 1;
        !self.count && self.sort.is_none() && !self.reverse && !one_listing
    }
}

fn resolve(cli: &Cli, stdout_is_terminal: bool) -> anyhow::Result<Options> {
    let (path_arg, pattern) = match (&cli.path, &cli.pattern) {
        (Some(p), Some(pat)) => (Some(p.clone()), Some(pat.clone())),
        (Some(p), None) if Path::new(p).is_dir() => (Some(p.clone()), None),
        (Some(p), None) => {
            // `C:\*.log` is the directory `C:\` and the pattern `*.log`. A regex or a full-path
            // pattern can contain a separator, so those stay whole.
            let split = if cli.regex || cli.full_path { None } else { split_dir_pattern(p) };
            let (dir, pat) = match split {
                Some((dir, name)) => (Some(dir.into_os_string()), name),
                None => (None, p.clone()),
            };
            let pat = pat.to_str().ok_or_else(|| anyhow!("PATTERN is not valid Unicode: {}", p.to_string_lossy()))?;
            (dir, Some(pat.to_string()))
        }
        (None, _) => (None, None),
    };
    let display_base = path_arg.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let path = path_arg.map_or_else(|| PathBuf::from("."), PathBuf::from);

    let matcher = compile_pattern(pattern.as_deref(), cli.regex, cli.glob, cli.ignore_case)?;
    let recursive = cli.recursive || cli.max_depth.is_some();
    let now = now_filetime();
    let filter = Filter {
        matcher,
        full_path: cli.full_path,
        types: cli.types.clone(),
        exts: parse_exts(&cli.ext),
        size: cli.size,
        newer: cli.newer.as_deref().map(|t| parse_time(t, now)).transpose()?,
        older: cli.older.as_deref().map(|t| parse_time(t, now)).transpose()?,
        include_hidden: cli.all,
        max_depth: cli.max_depth.unwrap_or(if recursive { u32::MAX } else { 1 }),
    };

    let format = if cli.long {
        Format::Long
    } else if cli.json {
        Format::Json
    } else if cli.csv {
        Format::Csv
    } else if cli.print0 {
        Format::Null
    } else {
        Format::Plain
    };
    let colored_format = matches!(format, Format::Plain | Format::Long);
    let color = match cli.color {
        ColorChoice::Never => false,
        ColorChoice::Always => {
            if stdout_is_terminal {
                sys::enable_vt_mode();
            }
            colored_format
        }
        ColorChoice::Auto => {
            colored_format && stdout_is_terminal && std::env::var_os("NO_COLOR").is_none() && sys::enable_vt_mode()
        }
    };

    Ok(Options {
        path,
        display_base,
        filter,
        format,
        color,
        human: cli.human,
        sort: cli.sort,
        reverse: cli.reverse,
        limit: cli.limit,
        count: cli.count,
        stats: cli.stats,
        require_mft: cli.require_mft,
        cache: cli.cache,
    })
}

/// Counters and timings for `--stats`.
struct Stats {
    enabled: bool,
    start: Instant,
    engine: String,
    scanned: u64,
    phases: Vec<(&'static str, Duration)>,
    notes: Vec<String>,
}

impl Stats {
    fn new(enabled: bool) -> Self {
        Self { enabled, start: Instant::now(), engine: String::new(), scanned: 0, phases: Vec::new(), notes: Vec::new() }
    }

    fn phase(&mut self, name: &'static str, since: Instant) -> Instant {
        let now = Instant::now();
        self.phases.push((name, now - since));
        now
    }

    fn report(&self, matches: u64) {
        if !self.enabled {
            return;
        }
        let phases: Vec<String> = self.phases.iter().map(|(n, d)| format!("{n} {d:.1?}")).collect();
        eprintln!("lsplus: engine:      {}", self.engine);
        eprintln!("lsplus: scanned:     {} entries", self.scanned);
        eprintln!("lsplus: matches:     {matches}");
        eprintln!("lsplus: time:        {}, total {:.1?}", phases.join(", "), self.start.elapsed());
        match sys::peak_memory() {
            Some(b) => eprintln!("lsplus: peak memory: {:.1} MiB", b as f64 / (1024.0 * 1024.0)),
            None => eprintln!("lsplus: peak memory: unknown"),
        }
        for note in &self.notes {
            eprintln!("lsplus: note:        {note}");
        }
    }
}

/// Runs one search and writes the results to `out`. Returns the number of matches.
pub fn run<W: Write>(cli: &Cli, engine: EngineChoice, out: W, stdout_is_terminal: bool) -> anyhow::Result<u64> {
    let mut opts = resolve(cli, stdout_is_terminal)?;
    let mut stats = Stats::new(opts.stats);
    let abs = std::fs::canonicalize(&opts.path).with_context(|| format!("cannot access {}", opts.path.display()))?;
    if !abs.is_dir() {
        bail!("{} is not a directory", opts.path.display());
    }
    // A bare drive (`C:`) means the current directory of that drive. Show absolute paths
    // (`C:\Windows\...`), not drive-relative ones (`C:Windows\...`).
    if is_bare_drive(&opts.display_base) {
        opts.display_base = strip_verbatim(&abs.to_string_lossy()).to_string();
    }

    let printer = Printer::new(out, opts.format, opts.color, opts.human);
    let mut sink = Sink::new(printer, opts.sort, opts.reverse, opts.limit, opts.count)
        .with_headers(opts.filter.max_depth > 1)
        .with_live_flush(stdout_is_terminal);

    let want_mft = match engine {
        EngineChoice::Walk => false,
        EngineChoice::Mft => true,
        EngineChoice::Auto => opts.filter.max_depth > 1 || opts.require_mft || opts.cache,
    };
    let mut use_walk = !want_mft;
    if want_mft {
        let t = Instant::now();
        match prepare_mft(&abs, &opts, &mut sink, &mut stats) {
            Ok(prepared) => {
                let t = stats.phase(if prepared.rest.is_some() { "index and search" } else { "index" }, t);
                search_mft(prepared, &opts, &mut sink, &mut stats)?;
                stats.phase("search", t);
            }
            // After the first match is out, the walk would print it a second time.
            Err(e) if engine == EngineChoice::Auto && !opts.require_mft && sink.matches() == 0 => {
                eprintln!("lsplus: using the directory walk, not the MFT: {}", fallback_reason(&e));
                use_walk = true;
            }
            Err(e) => return Err(e.context(format!("cannot read the MFT for {}", abs.display()))),
        }
    }
    if use_walk {
        let t = Instant::now();
        let outcome = walk::walk(&abs, &opts.display_base, &opts.filter, &mut sink)?;
        stats.phase("walk", t);
        stats.engine = format!("directory walk ({})", strip_verbatim(&abs.to_string_lossy()));
        stats.scanned = outcome.scanned;
        for err in &outcome.unreadable {
            eprintln!("lsplus: skipped a directory: {err}");
        }
    }

    let t = Instant::now();
    let matches = sink.finish()?;
    stats.phase("output", t);
    stats.report(matches);
    // Interactive runs end with the match count and the time. Redirected or piped output
    // stays clean, and `--stats` already shows the total.
    if stdout_is_terminal && !opts.stats {
        let noun = if matches == 1 { "match" } else { "matches" };
        eprintln!("lsplus: {matches} {noun} in {:.2?}", stats.start.elapsed());
    }
    Ok(matches)
}

/// `true` for a drive letter and a colon only, such as `C:` or `d:`.
fn is_bare_drive(path: &str) -> bool {
    matches!(path.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
}

fn fallback_reason(e: &anyhow::Error) -> String {
    let denied = e
        .chain()
        .any(|c| c.downcast_ref::<NtfsError>().and_then(NtfsError::win32_code) == Some(ERROR_ACCESS_DENIED));
    if denied {
        format!("{e:#} (run lsplus from an elevated prompt for the fast path)")
    } else {
        format!("{e:#}")
    }
}

struct Prepared {
    index: Index,
    scope: Scope,
    meta: Option<OpenByIdSource>,
    root: String,
    /// What is left to do when the search ran during the scan. `None`: the whole index.
    rest: Option<Rest>,
}

/// The matches that a search during the scan did not print.
struct Rest {
    /// Entries that only the complete index can place.
    candidates: Vec<u32>,
    /// `-l` matches of the last `GROUP_EVERY`.
    held: Vec<(Item, u64)>,
}

/// Prints matches while the volume scan runs.
struct LiveFeed<'a, W: Write> {
    opts: &'a Options,
    search: LiveSearch,
    folders: Folders<'a>,
    meta: Option<&'a dyn MetadataSource>,
    sink: &'a mut Sink<W>,
    pending: Vec<(Item, u64)>,
    held: Vec<(Item, u64)>,
    last_group: Instant,
    meta_time: Duration,
    /// The scan ran. A good cache file needs no scan.
    ran: bool,
    error: Option<io::Error>,
}

impl<W: Write> LiveFeed<'_, W> {
    /// Handles the entries that are new in `index`. Returns `false` when the scan can stop.
    fn observe(&mut self, index: &Index) -> bool {
        self.ran = true;
        if self.error.is_none() && self.sink.wants_more() {
            self.error = self.step(index).err();
        }
        self.error.is_none() && self.sink.wants_more()
    }

    fn step(&mut self, index: &Index) -> io::Result<()> {
        let Self { opts, search, folders, meta, sink, pending, held, meta_time, .. } = self;
        let mut result = Ok(());
        search.advance(index, &opts.filter, folders, &mut |i, rel| {
            let entry = (Item::new(join_display(&opts.display_base, rel), index.attrs(i), None), index.frn(i));
            if sink.grouped() {
                held.push(entry);
                return true;
            }
            match feed(entry, *meta, pending, &opts.filter, sink) {
                Ok(spent) => *meta_time += spent,
                Err(e) => result = Err(e),
            }
            result.is_ok() && sink.wants_more()
        });
        result?;
        if !held.is_empty() && self.last_group.elapsed() >= GROUP_EVERY {
            let held = std::mem::take(held);
            *meta_time += feed_grouped(held, *meta, pending, &opts.filter, sink)?;
            self.last_group = Instant::now();
        }
        if let Some(src) = *meta {
            *meta_time += flush_pending(pending, src, &opts.filter, sink)?;
        }
        if sink.grouped() {
            sink.end_group()?;
        }
        sink.idle()
    }
}

fn prepare_mft<W: Write>(abs: &Path, opts: &Options, sink: &mut Sink<W>, stats: &mut Stats) -> anyhow::Result<Prepared> {
    let info = volume::locate(abs)?;
    let vol = Volume::open(info)?;
    let frn = file_id_of_path(abs)?;
    let meta = if opts.needs_meta() { Some(OpenByIdSource::new(&vol.info().root)?) } else { None };
    // Lookups only show matches earlier, so the search also works without this source.
    let folders = if opts.streams() { OpenByIdSource::new(&vol.info().root).ok() } else { None };
    let mut live = LiveFeed {
        opts,
        search: LiveSearch::new(frn, strip_verbatim(&abs.to_string_lossy())),
        folders: Folders::new(folders.as_ref().map(|f| f as &dyn FolderSource)),
        meta: meta.as_ref().map(|m| m as &dyn MetadataSource),
        sink,
        pending: Vec::new(),
        held: Vec::new(),
        last_group: Instant::now(),
        meta_time: Duration::ZERO,
        ran: false,
        error: None,
    };
    let mut observe = |index: &Index| !opts.streams() || live.observe(index);
    let index = if opts.cache {
        let (index, outcome, times) = cache::load_or_build(&vol, &mut |index| {
            observe(index);
        })?;
        stats.notes.push(match outcome {
            CacheOutcome::Loaded { applied, saved } => format!(
                "cache: loaded in {:.1?}, {applied} journal records in {:.1?}{}",
                times.load,
                times.journal,
                if saved { format!(", saved in {:.1?}", times.save) } else { String::new() }
            ),
            CacheOutcome::Rebuilt(reason) => format!("cache: full rescan ({reason}), saved in {:.1?}", times.save),
            CacheOutcome::Disabled => "cache: off, the USN journal is not active".to_string(),
        });
        index
    } else {
        build_index_live(&vol, &mut observe)?
    };
    if let Some(e) = live.error {
        return Err(e.into());
    }
    let limit_reached = live.ran && !live.sink.wants_more();
    let rest = live.ran.then(|| Rest {
        candidates: if limit_reached { Vec::new() } else { live.search.unresolved(&index) },
        held: live.held,
    });
    if live.ran && meta.is_some() {
        stats.phases.push(("metadata during the scan", live.meta_time));
    }
    let (asked, spent) = live.folders.cost();
    if asked > 0 {
        stats.notes.push(format!("folder lookups during the scan: {asked} in {spent:.1?}"));
    }
    let scope = match index.scope_for(frn) {
        Some(scope) => scope,
        // The scan stopped early, maybe before the record of PATH. Nothing is left to search.
        None if limit_reached => Scope::Root,
        None => bail!("{} is not in the volume index", strip_verbatim(&abs.to_string_lossy())),
    };
    let root = vol.info().root.clone();
    stats.engine = format!("mft ({root})");
    stats.scanned = index.live_count() as u64;
    Ok(Prepared { index, scope, meta, root, rest })
}

/// Enumerates the whole volume into a linked index.
///
/// `HighUsn` is `i64::MAX`: a cut-off at the journal's next USN would drop every entry that
/// changes while the scan runs. The cache replays from an earlier USN, which is idempotent.
pub fn build_index(vol: &Volume) -> anyhow::Result<Index> {
    build_index_live(vol, &mut |_| true)
}

/// Like `build_index`. `observe` sees the growing index after each `OBSERVE_EVERY` new entries
/// and once at the end. The index is not linked at that time. `observe` returns `false` to stop
/// the scan; the index then holds only the entries so far.
pub fn build_index_live(vol: &Volume, observe: &mut dyn FnMut(&Index) -> bool) -> anyhow::Result<Index> {
    let high_usn = i64::MAX;
    let mut index = Index::with_capacity(vol.info().root.clone(), 1 << 16);
    let mut push_err = None;
    let mut stopped = false;
    vol.enum_records(high_usn, |rec| match index.push_record(rec) {
        Ok(None) => true,
        Ok(Some(i)) => {
            index.map_entry(i);
            stopped = index.len() % OBSERVE_EVERY == 0 && !observe(&index);
            !stopped
        }
        Err(e) => {
            push_err = Some(e);
            false
        }
    })?;
    if let Some(e) = push_err {
        return Err(anyhow!(e).context(format!("cannot index {}", vol.info().root)));
    }
    if !stopped {
        observe(&index);
    }
    index.link();
    Ok(index)
}

fn search_mft<W: Write>(mut p: Prepared, opts: &Options, sink: &mut Sink<W>, stats: &mut Stats) -> io::Result<()> {
    let (candidates, mut collected) = match p.rest.take() {
        Some(rest) => (rest.candidates, rest.held),
        None => (search::name_candidates(&p.index, &opts.filter), Vec::new()),
    };
    let index = &p.index;
    let filter = &opts.filter;
    let mut resolver = PathResolver::new(index);
    let scope_path = match p.scope {
        Scope::Root => p.root.clone(),
        Scope::Dir(d) => resolver.dir_path(d).to_string(),
    };
    let mut scope = ScopeFilter::new(index, p.scope, filter.include_hidden);
    let meta_src: Option<&dyn MetadataSource> = p.meta.as_ref().map(|m| m as &dyn MetadataSource);
    let mut pending: Vec<(Item, u64)> = Vec::new();
    let mut full = String::new();
    let mut meta_time = Duration::ZERO;
    // `-l` groups need all matches of a directory together, so they are sorted first.
    let grouped = sink.grouped();

    for i in candidates {
        if !sink.wants_more() {
            break;
        }
        let attrs = index.attrs(i);
        match scope.depth(i) {
            Some(d) if d <= filter.max_depth => {}
            _ => continue,
        }
        if opts.count && !filter.full_path && meta_src.is_none() {
            sink.push(Item::new(String::new(), attrs, None))?;
            continue;
        }
        resolver.full_path(i, &mut full);
        if filter.full_path && !filter.matcher.is_match(&full) {
            continue;
        }
        let rel = full.get(scope_path.len()..).unwrap_or("").trim_start_matches('\\');
        let entry = (Item::new(join_display(&opts.display_base, rel), attrs, None), index.frn(i));
        if grouped {
            collected.push(entry);
            continue;
        }
        meta_time += feed(entry, meta_src, &mut pending, filter, sink)?;
    }
    if grouped {
        meta_time += feed_grouped(collected, meta_src, &mut pending, filter, sink)?;
    }
    if let Some(src) = meta_src {
        meta_time += flush_pending(&mut pending, src, filter, sink)?;
        stats.phases.push(("metadata", meta_time));
    }
    Ok(())
}

/// Sends `-l` matches on in `ls -lR` order: each directory before its subdirectories (see
/// `group_key`).
fn feed_grouped<W: Write>(mut entries: Vec<(Item, u64)>, meta_src: Option<&dyn MetadataSource>, pending: &mut Vec<(Item, u64)>, filter: &Filter, sink: &mut Sink<W>) -> io::Result<Duration> {
    entries.sort_by_cached_key(|(it, _)| (group_key(it), it.name().to_lowercase()));
    let mut spent = Duration::ZERO;
    for entry in entries {
        if !sink.wants_more() {
            break;
        }
        spent += feed(entry, meta_src, pending, filter, sink)?;
    }
    Ok(spent)
}

/// Sends one match on: to the metadata batch when the output needs metadata, else to the sink.
fn feed<W: Write>(entry: (Item, u64), meta_src: Option<&dyn MetadataSource>, pending: &mut Vec<(Item, u64)>, filter: &Filter, sink: &mut Sink<W>) -> io::Result<Duration> {
    match meta_src {
        Some(src) => {
            pending.push(entry);
            if pending.len() >= META_BATCH {
                return flush_pending(pending, src, filter, sink);
            }
            Ok(Duration::ZERO)
        }
        None => {
            sink.push(entry.0)?;
            Ok(Duration::ZERO)
        }
    }
}

/// Fetches metadata for a batch in parallel, then filters and pushes in order.
fn flush_pending<W: Write>(pending: &mut Vec<(Item, u64)>, src: &dyn MetadataSource, filter: &Filter, sink: &mut Sink<W>) -> io::Result<Duration> {
    let t = Instant::now();
    let metas: Vec<Option<FileMeta>> = pending.par_iter().map(|(_, id)| src.fetch(*id)).collect();
    let spent = t.elapsed();
    for ((mut item, _), meta) in pending.drain(..).zip(metas) {
        if !sink.wants_more() {
            break;
        }
        if filter.match_meta(item.attrs, meta) {
            item.meta = meta;
            sink.push(item)?;
        }
    }
    Ok(spent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::attr;
    use crate::ntfs::meta::Folder;
    use clap::Parser;

    const ROOT: u64 = (5 << 48) | 5;

    fn frn(rec: u64) -> u64 {
        (1 << 48) | rec
    }

    struct NoMeta;

    impl MetadataSource for NoMeta {
        fn fetch(&self, _: u64) -> Option<FileMeta> {
            Some(FileMeta { size: 7, mtime: 0 })
        }
    }

    fn options(args: &[&str]) -> Options {
        let cli = Cli::try_parse_from(["lsplus", "-r"].iter().chain(args).chain(&[r"C:\", "txt"])).unwrap();
        resolve(&cli, false).unwrap()
    }

    fn sink<'a>(opts: &Options, out: &'a mut Vec<u8>) -> Sink<&'a mut Vec<u8>> {
        Sink::new(Printer::new(out, opts.format, false, false), opts.sort, opts.reverse, opts.limit, opts.count).with_headers(true)
    }

    fn feed_of<'a, W: Write>(opts: &'a Options, sink: &'a mut Sink<W>, meta: Option<&'a dyn MetadataSource>) -> LiveFeed<'a, W> {
        LiveFeed {
            opts,
            search: LiveSearch::new(ROOT, r"C:\"),
            folders: Folders::new(None),
            meta,
            sink,
            pending: Vec::new(),
            held: Vec::new(),
            last_group: Instant::now(),
            meta_time: Duration::ZERO,
            ran: false,
            error: None,
        }
    }

    fn add(index: &mut Index, rec: u64, parent: u64, attrs: u32, name: &str) {
        let i = index.push(frn(rec), parent, attrs, name).unwrap();
        index.map_entry(i);
    }

    #[test]
    fn a_count_and_a_sort_do_not_stream() {
        assert!(options(&[]).streams() && options(&["-l"]).streams() && options(&["--limit", "3"]).streams());
        for args in [&["--count"][..], &["--sort", "name"], &["--reverse"], &["-l", "--sort", "size"]] {
            assert!(!options(args).streams(), "{args:?}");
        }
    }

    #[test]
    fn long_format_of_one_directory_waits_for_the_end_of_the_scan() {
        let streams = |args: &[&str]| {
            let cli = Cli::try_parse_from(["lsplus", "--require-mft"].iter().chain(args).chain(&[r"C:\", "txt"])).unwrap();
            resolve(&cli, false).unwrap().streams()
        };
        assert!(!streams(&["-l"]) && !streams(&["-l", "--max-depth", "1"]), "no headers separate the parts");
        assert!(streams(&["-l", "-r"]) && streams(&["-l", "--max-depth", "2"]) && streams(&[]));
    }

    #[test]
    fn matches_with_metadata_go_out_at_each_look_and_the_limit_stops_the_scan() {
        let opts = options(&["--csv", "--limit", "2"]);
        let mut out = Vec::new();
        let mut sink = sink(&opts, &mut out);
        let mut live = feed_of(&opts, &mut sink, Some(&NoMeta));
        let mut index = Index::new(r"C:\");
        add(&mut index, 10, ROOT, attr::ARCHIVE, "a.txt");
        assert!(live.observe(&index));
        assert_eq!((live.sink.matches(), live.pending.len()), (1, 0), "no match waits for a full metadata batch");
        add(&mut index, 11, ROOT, attr::ARCHIVE, "b.txt");
        add(&mut index, 12, ROOT, attr::ARCHIVE, "c.txt");
        assert!(!live.observe(&index), "the limit is reached");
        sink.finish().unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("a.txt") && text.contains("b.txt") && !text.contains("c.txt"), "{text}");
    }

    #[test]
    fn a_match_below_a_folder_that_is_not_read_yet_prints_at_the_first_look() {
        struct Users;
        impl FolderSource for Users {
            fn folder(&self, frn: u64) -> Option<Folder> {
                Some(Folder { frn, parent: ROOT, attrs: attr::DIRECTORY, name: "Users".to_string() })
            }
        }
        let opts = options(&["--limit", "1"]);
        let mut out = Vec::new();
        let mut sink = sink(&opts, &mut out);
        let mut live = LiveFeed { folders: Folders::new(Some(&Users)), ..feed_of(&opts, &mut sink, None) };
        let mut index = Index::new(r"C:\");
        add(&mut index, 30, frn(900), attr::ARCHIVE, "a.txt");
        assert!(!live.observe(&index), "the limit is reached before the scan reads the folder");
        assert_eq!(index.len(), 1, "a looked-up folder does not go into the index");
        sink.finish().unwrap();
        assert_eq!(String::from_utf8(out).unwrap().trim_end(), r"C:\Users\a.txt");
    }

    #[test]
    fn long_format_holds_matches_and_then_prints_whole_groups() {
        let opts = options(&["-l"]);
        let mut out = Vec::new();
        let mut sink = sink(&opts, &mut out);
        let mut live = feed_of(&opts, &mut sink, Some(&NoMeta));
        let mut index = Index::new(r"C:\");
        add(&mut index, 9, ROOT, attr::DIRECTORY, "dir");
        add(&mut index, 10, frn(9), attr::ARCHIVE, "b.txt");
        add(&mut index, 11, ROOT, attr::ARCHIVE, "top.txt");
        assert!(live.observe(&index));
        assert_eq!((live.held.len(), live.sink.matches()), (2, 0), "too early for a group");
        add(&mut index, 12, frn(9), attr::ARCHIVE, "a.txt");
        live.last_group = Instant::now().checked_sub(GROUP_EVERY).unwrap();
        assert!(live.observe(&index));
        assert!(live.held.is_empty());
        sink.finish().unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.matches("total ").count(), 2, "one group for each directory: {text}");
        let at = |name: &str| text.find(name).unwrap();
        assert!(at("top.txt") < at("a.txt") && at("a.txt") < at("b.txt"), "{text}");
    }

    #[test]
    fn a_closed_pipe_stops_the_scan() {
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let opts = options(&[]);
        let mut sink = Sink::new(Printer::new(Closed, opts.format, false, false), None, false, None, false);
        let mut live = feed_of(&opts, &mut sink, None);
        let mut index = Index::new(r"C:\");
        add(&mut index, 10, ROOT, attr::ARCHIVE, "a.txt");
        assert!(!live.observe(&index));
        assert_eq!(live.error.as_ref().map(io::Error::kind), Some(io::ErrorKind::BrokenPipe));
        assert!(live.sink.matches() > 0, "so the directory walk does not start");
    }
}
