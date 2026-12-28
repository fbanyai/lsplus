//! Output formats, sorting and the result sink.

use std::io::{self, Write};
use std::time::{Duration, Instant};

use clap::ValueEnum;
use owo_colors::{OwoColorize, Style};
use serde::Serialize;

use crate::filter::{entry_type, extension, now_filetime, EntryType, TICKS_PER_SECOND, UNIX_EPOCH_FILETIME};
use crate::index::attr;
use crate::ntfs::meta::FileMeta;
use crate::ntfs::sys;

/// One result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// Display path.
    pub path: String,
    /// Byte offset of the name in `path`.
    pub name_start: usize,
    pub attrs: u32,
    pub meta: Option<FileMeta>,
}

impl Item {
    pub fn new(path: String, attrs: u32, meta: Option<FileMeta>) -> Self {
        let name_start = path.rfind(['\\', '/']).map_or(0, |p| p + 1);
        Self { path, name_start, attrs, meta }
    }

    pub fn name(&self) -> &str {
        self.path.get(self.name_start..).unwrap_or(&self.path)
    }

    /// The directory part of the display path, without the last separator.
    /// A drive root keeps its backslash (`C:\`). Empty for a name without a directory.
    pub fn dir(&self) -> &str {
        let d = self.path.get(..self.name_start).unwrap_or("");
        match d.strip_suffix(['\\', '/']) {
            Some(t) if !t.is_empty() && !t.ends_with(':') => t,
            _ => d,
        }
    }

    /// The size of a file. Directories have no size.
    pub fn file_size(&self) -> Option<u64> {
        if self.attrs & attr::DIRECTORY != 0 {
            None
        } else {
            self.meta.map(|m| m.size)
        }
    }
}

/// Joins the display base (PATH as typed, or empty) and a relative path.
pub fn join_display(base: &str, rel: &str) -> String {
    if base.is_empty() {
        return rel.to_string();
    }
    let mut s = String::with_capacity(base.len() + 1 + rel.len());
    s.push_str(base);
    if !(base.ends_with('\\') || base.ends_with('/') || base.ends_with(':')) {
        s.push('\\');
    }
    s.push_str(rel);
    s
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Plain,
    Long,
    Json,
    Csv,
    Null,
}

impl Format {
    /// `true` when the format prints size or time.
    pub fn needs_meta(self) -> bool {
        matches!(self, Self::Long | Self::Json | Self::Csv)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SortKey {
    Name,
    Size,
    Mtime,
    Ext,
}

impl SortKey {
    pub fn needs_meta(self) -> bool {
        matches!(self, Self::Size | Self::Mtime)
    }
}

/// Sorts ascending. Equal keys keep the enumeration order.
pub fn sort_items(items: &mut [Item], key: SortKey) {
    match key {
        SortKey::Name => items.sort_by_cached_key(|it| it.name().to_lowercase()),
        SortKey::Size => items.sort_by_key(|it| it.file_size().unwrap_or(0)),
        SortKey::Mtime => items.sort_by_key(|it| it.meta.map_or(i64::MIN, |m| m.mtime)),
        SortKey::Ext => items.sort_by_cached_key(|it| {
            (extension(it.name()).unwrap_or("").to_lowercase(), it.name().to_lowercase())
        }),
    }
}

/// `1536` becomes `1.5K`. Units use powers of 1024.
pub fn human_size(n: u64) -> String {
    const UNITS: [&str; 6] = ["K", "M", "G", "T", "P", "E"];
    if n < 1024 {
        return format!("{n}B");
    }
    let mut v = n as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if v < 9.95 {
        format!("{v:.1}{}", UNITS[unit])
    } else {
        format!("{v:.0}{}", UNITS[unit])
    }
}

/// Days since 1970-01-01 to (year, month, day). From Howard Hinnant's `civil_from_days`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A FILETIME as RFC 3339 in UTC, for example `2026-12-13T21:48:00Z`.
pub fn format_utc(ft: i64) -> String {
    let secs = (ft - UNIX_EPOCH_FILETIME).div_euclid(TICKS_PER_SECOND);
    let (y, mo, d) = civil_from_days(secs.div_euclid(86_400));
    let sod = secs.rem_euclid(86_400);
    format!("{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}Z", sod / 3_600, sod % 3_600 / 60, sod % 60)
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
/// About six months, like `ls`: older or future times show the year, not the clock time.
const HALF_YEAR: i64 = (365 * 86_400 / 2) * TICKS_PER_SECOND;

/// A FILETIME in local time, in the `ls -l` style: `Dec 12 09:33`, or `Dec 12  2025` when
/// it is more than six months old or in the future. Always 12 characters.
pub fn ls_time(ft: i64, now: i64) -> String {
    let Some(t) = sys::filetime_to_local(ft) else {
        return format!("{:<12}", "?");
    };
    let month = usize::from(t.month).checked_sub(1).and_then(|m| MONTHS.get(m)).copied().unwrap_or("???");
    if ft <= now && now - ft < HALF_YEAR {
        format!("{month} {:>2} {:02}:{:02}", t.day, t.hour, t.minute)
    } else {
        format!("{month} {:>2}  {:>4}", t.day, t.year)
    }
}

fn type_name(attrs: u32) -> &'static str {
    match entry_type(attrs) {
        EntryType::File => "file",
        EntryType::Dir => "dir",
        EntryType::Link => "link",
    }
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

#[derive(Serialize)]
struct JsonItem<'a> {
    path: &'a str,
    name: &'a str,
    #[serde(rename = "type")]
    kind: &'static str,
    attributes: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mtime: Option<String>,
}

fn style_for(item: &Item) -> Option<Style> {
    match entry_type(item.attrs) {
        EntryType::Dir => Some(Style::new().blue().bold()),
        EntryType::Link => Some(Style::new().cyan()),
        EntryType::File => {
            let ext = extension(item.name())?;
            ["exe", "bat", "cmd", "ps1", "com"]
                .iter()
                .any(|e| e.eq_ignore_ascii_case(ext))
                .then(|| Style::new().green())
        }
    }
}

/// Writes items in one format.
pub struct Printer<W: Write> {
    out: W,
    format: Format,
    color: bool,
    human: bool,
    wrote_header: bool,
    now: i64,
}

impl<W: Write> Printer<W> {
    pub fn new(out: W, format: Format, color: bool, human: bool) -> Self {
        Self { out, format, color, human, wrote_header: false, now: now_filetime() }
    }

    pub fn format(&self) -> Format {
        self.format
    }

    fn write_name(&mut self, item: &Item) -> io::Result<()> {
        match style_for(item).filter(|_| self.color) {
            Some(style) => write!(self.out, "{}", item.name().style(style)),
            None => self.out.write_all(item.name().as_bytes()),
        }
    }

    /// One `-l` row: time, size (right-aligned to `width`), name.
    fn write_row(&mut self, item: &Item, size: &str, width: usize) -> io::Result<()> {
        let time = item.meta.map_or_else(|| format!("{:<12}", "?"), |m| ls_time(m.mtime, self.now));
        write!(self.out, "{time} {size:>width$} ")?;
        self.write_name(item)?;
        self.out.write_all(b"\n")
    }

    /// One `-l` group, like `ls -l`: an optional `header:` line, a `total` line (the sum of
    /// the file sizes), then one row for each item. Groups after the first start with a blank line.
    pub fn print_group(&mut self, header: Option<&str>, items: &[Item], first: bool) -> io::Result<()> {
        if let Some(h) = header {
            if !first {
                self.out.write_all(b"\n")?;
            }
            writeln!(self.out, "{h}:")?;
        }
        let total: u64 = items.iter().filter_map(Item::file_size).sum();
        let total = if self.human { human_size(total) } else { total.to_string() };
        writeln!(self.out, "total {total}")?;
        let sizes: Vec<String> = items.iter().map(|it| self.size_text(it)).collect();
        let width = sizes.iter().map(String::len).max().unwrap_or(0);
        for (item, size) in items.iter().zip(&sizes) {
            self.write_row(item, size, width)?;
        }
        Ok(())
    }

    fn write_path(&mut self, item: &Item) -> io::Result<()> {
        match style_for(item).filter(|_| self.color) {
            Some(style) => write!(self.out, "{}", item.path.style(style)),
            None => self.out.write_all(item.path.as_bytes()),
        }
    }

    fn size_text(&self, item: &Item) -> String {
        match (item.file_size(), item.meta) {
            (Some(n), _) if self.human => human_size(n),
            (Some(n), _) => n.to_string(),
            (None, _) if item.attrs & attr::DIRECTORY != 0 => "<DIR>".to_string(),
            (None, _) => "?".to_string(),
        }
    }

    pub fn print(&mut self, item: &Item) -> io::Result<()> {
        match self.format {
            Format::Plain => {
                self.write_path(item)?;
                self.out.write_all(b"\n")
            }
            Format::Null => {
                self.out.write_all(item.path.as_bytes())?;
                self.out.write_all(b"\0")
            }
            Format::Long => {
                // The sink sends `-l` items as groups; a single item is one row.
                let size = self.size_text(item);
                self.write_row(item, &size, 0)
            }
            Format::Json => {
                let json = JsonItem {
                    path: &item.path,
                    name: item.name(),
                    kind: type_name(item.attrs),
                    attributes: item.attrs,
                    size: item.file_size(),
                    mtime: item.meta.map(|m| format_utc(m.mtime)),
                };
                serde_json::to_writer(&mut self.out, &json).map_err(io::Error::from)?;
                self.out.write_all(b"\n")
            }
            Format::Csv => {
                if !self.wrote_header {
                    self.out.write_all(b"path,type,size,mtime,attributes\n")?;
                    self.wrote_header = true;
                }
                let size = item.file_size().map(|n| n.to_string()).unwrap_or_default();
                let mtime = item.meta.map(|m| format_utc(m.mtime)).unwrap_or_default();
                writeln!(self.out, "{},{},{size},{mtime},{}", csv_field(&item.path), type_name(item.attrs), item.attrs)
            }
        }
    }

    pub fn write_count(&mut self, n: u64) -> io::Result<()> {
        writeln!(self.out, "{n}")
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// Sort key that puts the `-l` groups in `ls -lR` order: each directory before its
/// subdirectories (the separator maps to a character below every name character), case
/// ignored, and the exact directory as a tie-break so that two names that differ only in
/// case never interleave.
pub fn group_key(item: &Item) -> (String, String) {
    let dir = item.dir();
    (dir.to_lowercase().replace(['\\', '/'], "\u{1}"), dir.to_string())
}

/// Longest time that a pipe or a file waits for matches that are already found.
const FLUSH_EVERY: Duration = Duration::from_millis(100);

/// Receives results: streams them, or buffers them to sort, and applies `--limit` and `--count`.
///
/// With `-l`, the sink groups adjacent items of the same directory and prints each group
/// like `ls -l`. `--sort` and `--reverse` then apply inside each group.
pub struct Sink<W: Write> {
    printer: Printer<W>,
    sort: Option<SortKey>,
    reverse: bool,
    limit: Option<u64>,
    count_only: bool,
    buffered: Vec<Item>,
    matches: u64,
    grouped: bool,
    headers: bool,
    group: Vec<Item>,
    groups_printed: u64,
    live: bool,
    last_flush: Instant,
    /// Printed output can still be in the buffer.
    unflushed: bool,
}

impl<W: Write> Sink<W> {
    pub fn new(printer: Printer<W>, sort: Option<SortKey>, reverse: bool, limit: Option<u64>, count_only: bool) -> Self {
        let grouped = printer.format() == Format::Long && !count_only;
        Self {
            printer,
            sort,
            reverse,
            limit,
            count_only,
            buffered: Vec::new(),
            matches: 0,
            grouped,
            headers: false,
            group: Vec::new(),
            groups_printed: 0,
            live: false,
            last_flush: Instant::now(),
            unflushed: false,
        }
    }

    /// Prints a `directory:` line in front of each `-l` group (for recursive listings).
    pub fn with_headers(mut self, headers: bool) -> Self {
        self.headers = headers;
        self
    }

    /// Flushes after each line or group, so that a terminal shows results as they are found.
    /// Without this, the output is flushed when `FLUSH_EVERY` has passed since the last flush.
    pub fn with_live_flush(mut self, live: bool) -> Self {
        self.live = live;
        self
    }

    /// `true` when `-l` output is grouped by directory.
    pub fn grouped(&self) -> bool {
        self.grouped
    }

    /// `true` when all results must arrive before the first one prints. With `-l`, only a
    /// global top N (`--limit` with `--sort` or `--reverse`) needs this; otherwise the order
    /// options act inside each group, which gives the same entries.
    fn buffering(&self) -> bool {
        let ordered = self.sort.is_some() || self.reverse;
        !self.count_only && ordered && (!self.grouped || self.limit.is_some())
    }

    /// Number of matches so far. It stays 0 while the results are buffered for a sort.
    pub fn matches(&self) -> u64 {
        self.matches
    }

    fn live_flush(&mut self) -> io::Result<()> {
        self.unflushed = true;
        if self.live || self.last_flush.elapsed() >= FLUSH_EVERY {
            self.idle()?;
        }
        Ok(())
    }

    /// Sends the printed output on. Engines call this when no match arrives for some time.
    pub fn idle(&mut self) -> io::Result<()> {
        if self.unflushed {
            self.printer.flush()?;
            self.unflushed = false;
            self.last_flush = Instant::now();
        }
        Ok(())
    }

    /// Prints the current `-l` group. Engines call this when a directory is complete.
    pub fn end_group(&mut self) -> io::Result<()> {
        if self.group.is_empty() {
            return Ok(());
        }
        let mut items = std::mem::take(&mut self.group);
        sort_items(&mut items, self.sort.unwrap_or(SortKey::Name));
        if self.reverse {
            items.reverse();
        }
        let header = items
            .first()
            .filter(|_| self.headers)
            .map(|it| if it.dir().is_empty() { ".".to_string() } else { it.dir().to_string() });
        self.printer.print_group(header.as_deref(), &items, self.groups_printed == 0)?;
        self.groups_printed += 1;
        self.live_flush()
    }

    /// `false` when more results change nothing (the limit is reached).
    pub fn wants_more(&self) -> bool {
        self.buffering() || self.limit.map_or(true, |l| self.matches < l)
    }

    pub fn push(&mut self, item: Item) -> io::Result<()> {
        if self.buffering() {
            self.buffered.push(item);
            return Ok(());
        }
        if !self.wants_more() {
            return Ok(());
        }
        self.matches += 1;
        if self.count_only {
            return Ok(());
        }
        if self.grouped {
            if self.group.first().is_some_and(|g| g.dir() != item.dir()) {
                self.end_group()?;
            }
            self.group.push(item);
            return Ok(());
        }
        self.printer.print(&item)?;
        self.live_flush()
    }

    /// Sorts and prints buffered results, prints the count, and flushes. Returns the number of matches.
    pub fn finish(mut self) -> io::Result<u64> {
        self.end_group()?;
        if self.buffering() {
            let mut items = std::mem::take(&mut self.buffered);
            if let Some(key) = self.sort {
                sort_items(&mut items, key);
            }
            if self.reverse {
                items.reverse();
            }
            let take = self.limit.map_or(items.len(), |l| items.len().min(usize::try_from(l).unwrap_or(usize::MAX)));
            items.truncate(take);
            self.matches = take as u64;
            if self.grouped {
                // The top N is chosen; now print it in directory groups. The stable sort keeps
                // the chosen order inside each directory.
                items.sort_by_cached_key(group_key);
                for item in items {
                    if self.group.first().is_some_and(|g| g.dir() != item.dir()) {
                        self.end_group()?;
                    }
                    self.group.push(item);
                }
                self.end_group()?;
            } else {
                for item in &items {
                    self.printer.print(item)?;
                }
            }
        }
        if self.count_only {
            self.printer.write_count(self.matches)?;
        }
        self.printer.flush()?;
        Ok(self.matches)
    }
}

/// Where an engine sends its matches. The CLI uses `Sink`; a GUI can supply its own.
pub trait ItemSink {
    /// `false` when more results change nothing, so the engine can stop.
    fn wants_more(&self) -> bool;
    fn push(&mut self, item: Item) -> io::Result<()>;
    /// Called when one directory is complete.
    fn end_group(&mut self) -> io::Result<()>;
    /// Called when no match arrives for some time: a sink that holds matches back sends them on.
    fn idle(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<W: Write> ItemSink for Sink<W> {
    fn wants_more(&self) -> bool {
        Sink::wants_more(self)
    }

    fn push(&mut self, item: Item) -> io::Result<()> {
        Sink::push(self, item)
    }

    fn end_group(&mut self) -> io::Result<()> {
        Sink::end_group(self)
    }

    fn idle(&mut self) -> io::Result<()> {
        Sink::idle(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &str, attrs: u32, size: u64, mtime: i64) -> Item {
        Item::new(path.to_string(), attrs, Some(FileMeta { size, mtime }))
    }

    fn render(format: Format, human: bool, items: &[Item]) -> String {
        let mut out = Vec::new();
        let mut p = Printer::new(&mut out, format, false, human);
        for it in items {
            p.print(it).unwrap();
        }
        String::from_utf8(out).unwrap()
    }

    const T_SAMPLE: i64 = UNIX_EPOCH_FILETIME + 1_765_662_480 * TICKS_PER_SECOND; // 2025-12-13T21:48:00Z

    #[test]
    fn item_name_and_join() {
        assert_eq!(Item::new(r"src\main.rs".into(), 0, None).name(), "main.rs");
        assert_eq!(Item::new("a/b".into(), 0, None).name(), "b");
        assert_eq!(Item::new("plain".into(), 0, None).name(), "plain");
        assert_eq!(join_display("", "x"), "x");
        assert_eq!(join_display(".", r"a\b"), r".\a\b");
        assert_eq!(join_display(r"C:\", "x"), r"C:\x");
        assert_eq!(join_display("C:", "x"), "C:x");
        assert_eq!(join_display("src/", "x"), "src/x");
    }

    /// Counts the flushes, like a pipe behind a buffer.
    struct FlushCount<'a>(&'a std::cell::Cell<usize>);

    impl Write for FlushCount<'_> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            self.0.set(self.0.get() + 1);
            Ok(())
        }
    }

    #[test]
    fn a_pipe_gets_its_matches_after_a_short_time_or_when_the_engine_is_idle() {
        let flushes = std::cell::Cell::new(0);
        let printer = Printer::new(FlushCount(&flushes), Format::Plain, false, false);
        let mut sink = Sink::new(printer, None, false, None, false);
        sink.idle().unwrap();
        assert_eq!(flushes.get(), 0, "nothing waits");
        sink.last_flush = Instant::now() + Duration::from_secs(60);
        sink.push(item("a", 0, 1, 0)).unwrap();
        assert_eq!(flushes.get(), 0, "not one flush for each line");
        sink.idle().unwrap();
        sink.idle().unwrap();
        assert_eq!(flushes.get(), 1);
        sink.last_flush = Instant::now().checked_sub(FLUSH_EVERY).unwrap();
        sink.push(item("b", 0, 1, 0)).unwrap();
        assert_eq!(flushes.get(), 2, "the time has passed");
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_size(0), "0B");
        assert_eq!(human_size(1023), "1023B");
        assert_eq!(human_size(1024), "1.0K");
        assert_eq!(human_size(1536), "1.5K");
        assert_eq!(human_size(10 * 1024 * 1024), "10M");
        assert_eq!(human_size(5 << 30), "5.0G");
        assert_eq!(human_size(u64::MAX), "16E");
    }

    #[test]
    fn utc_format() {
        assert_eq!(format_utc(UNIX_EPOCH_FILETIME), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(T_SAMPLE), "2025-12-13T21:48:00Z");
        assert_eq!(format_utc(0), "1601-01-01T00:00:00Z");
        assert_eq!(format_utc(UNIX_EPOCH_FILETIME + 951_782_400 * TICKS_PER_SECOND), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn plain_and_null_output() {
        let items = [item("a.txt", attr::ARCHIVE, 1, 0), item(r"d\b c", attr::DIRECTORY, 0, 0)];
        assert_eq!(render(Format::Plain, false, &items), "a.txt\nd\\b c\n");
        assert_eq!(render(Format::Null, false, &items), "a.txt\0d\\b c\0");
    }

    #[test]
    fn json_output_escapes_and_omits_dir_size() {
        let items = [item("q\"x\\y.txt", attr::ARCHIVE, 42, T_SAMPLE), item("dir", attr::DIRECTORY, 0, T_SAMPLE)];
        let text = render(Format::Json, false, &items);
        let lines: Vec<serde_json::Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines[0]["path"], "q\"x\\y.txt");
        assert_eq!(lines[0]["name"], "y.txt");
        assert_eq!(lines[0]["type"], "file");
        assert_eq!(lines[0]["size"], 42);
        assert_eq!(lines[0]["mtime"], "2025-12-13T21:48:00Z");
        assert_eq!(lines[1]["type"], "dir");
        assert!(lines[1].get("size").is_none());
        let no_meta = render(Format::Json, false, &[Item::new("x".into(), attr::ARCHIVE, None)]);
        assert_eq!(no_meta, "{\"path\":\"x\",\"name\":\"x\",\"type\":\"file\",\"attributes\":32}\n");
    }

    #[test]
    fn csv_output_quotes() {
        let items = [item("a,b.txt", attr::ARCHIVE, 7, T_SAMPLE), item("say \"hi\"", attr::DIRECTORY, 0, T_SAMPLE)];
        let text = render(Format::Csv, false, &items);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "path,type,size,mtime,attributes");
        assert_eq!(lines[1], "\"a,b.txt\",file,7,2025-12-13T21:48:00Z,32");
        assert_eq!(lines[2], "\"say \"\"hi\"\"\",dir,,2025-12-13T21:48:00Z,16");
        assert_eq!(lines.len(), 3, "one header only");
    }

    #[test]
    fn long_row_shows_time_size_and_name() {
        let text = render(Format::Long, true, &[item(r"x\big.iso", attr::ARCHIVE, 3 << 30, T_SAMPLE)]);
        assert!(text.contains("  2025 3.0G big.iso\n") || text.contains("  2025 3.0G big.iso"), "{text:?}");
        assert_eq!(text.find(" 3.0G"), Some(12), "the time column is 12 characters: {text:?}");
        let dir = render(Format::Long, false, &[Item::new("d".into(), attr::DIRECTORY, None)]);
        assert_eq!(dir, "?            <DIR> d\n");
    }

    #[test]
    fn ls_time_shows_clock_for_recent_and_year_for_old() {
        let now = now_filetime();
        let recent = ls_time(now - 3_600 * TICKS_PER_SECOND, now);
        assert_eq!(recent.len(), 12);
        assert_eq!(&recent[9..10], ":", "{recent}");
        let old = ls_time(now - 400 * 86_400 * TICKS_PER_SECOND, now);
        assert_eq!(old.len(), 12);
        assert!(old.ends_with(&(sys::filetime_to_local(now).unwrap().year - 1).to_string()), "{old}");
        let future = ls_time(now + 30 * 86_400 * TICKS_PER_SECOND, now);
        assert!(!future.contains(':'), "a future time shows the year: {future}");
    }

    #[test]
    fn item_dir_keeps_drive_root() {
        assert_eq!(Item::new(r"C:\x.txt".into(), 0, None).dir(), r"C:\");
        assert_eq!(Item::new(r"C:\a\x.txt".into(), 0, None).dir(), r"C:\a");
        assert_eq!(Item::new("x.txt".into(), 0, None).dir(), "");
        assert_eq!(Item::new("src/x".into(), 0, None).dir(), "src");
    }

    fn grouped_run(headers: bool, sort: Option<SortKey>, reverse: bool, limit: Option<u64>, items: Vec<Item>) -> (u64, Vec<String>) {
        let mut out = Vec::new();
        let printer = Printer::new(&mut out, Format::Long, false, false);
        let mut sink = Sink::new(printer, sort, reverse, limit, false).with_headers(headers);
        assert!(sink.grouped());
        for it in items {
            sink.push(it).unwrap();
        }
        let n = sink.finish().unwrap();
        let text = String::from_utf8(out).unwrap();
        // Drop the 12-character time column, which depends on the time zone.
        let lines = text.lines().map(|l| if l.len() > 13 && !l.ends_with(':') && !l.starts_with("total") { l[13..].to_string() } else { l.to_string() }).collect();
        (n, lines)
    }

    fn tree_items() -> Vec<Item> {
        let t = now_filetime();
        vec![
            item(r"a\y.txt", attr::ARCHIVE, 2, t),
            item(r"a\x.txt", attr::ARCHIVE, 100, t),
            item(r"a\sub", attr::DIRECTORY, 0, t),
            item(r"a\sub\z.txt", attr::ARCHIVE, 5, t),
        ]
    }

    #[test]
    fn grouped_output_like_ls_lr() {
        let (n, lines) = grouped_run(true, None, false, None, tree_items());
        assert_eq!(n, 4);
        assert_eq!(lines, ["a:", "total 102", "<DIR> sub", "  100 x.txt", "    2 y.txt", "", r"a\sub:", "total 5", "5 z.txt"]);
    }

    #[test]
    fn grouped_output_without_headers_sorts_and_limits_in_groups() {
        let (_, lines) = grouped_run(false, None, false, None, tree_items()[..2].to_vec());
        assert_eq!(lines, ["total 102", "100 x.txt", "  2 y.txt"]);
        let (_, by_size) = grouped_run(false, Some(SortKey::Size), true, None, tree_items()[..2].to_vec());
        assert_eq!(by_size, ["total 102", "100 x.txt", "  2 y.txt"]);
        let (_, by_size_up) = grouped_run(false, Some(SortKey::Size), false, None, tree_items()[..2].to_vec());
        assert_eq!(by_size_up, ["total 102", "  2 y.txt", "100 x.txt"]);
        let (n, limited) = grouped_run(true, None, false, Some(1), tree_items());
        assert_eq!(n, 1);
        assert_eq!(limited, ["a:", "total 2", "2 y.txt"], "without a sort, the limit takes the first arrivals");
    }

    #[test]
    fn grouped_top_n_is_global() {
        let (n, lines) = grouped_run(true, Some(SortKey::Size), true, Some(2), tree_items());
        assert_eq!(n, 2);
        assert_eq!(lines, ["a:", "total 100", "100 x.txt", "", r"a\sub:", "total 5", "5 z.txt"]);
    }

    #[test]
    fn group_key_separates_case_variants_and_orders_depth_first() {
        let k = |p: &str| group_key(&Item::new(p.to_string(), 0, None));
        assert_ne!(k(r"kv\Kx\f"), k(r"kv\kx\f"));
        assert_ne!(k("kv\\\u{212A}x\\f"), k(r"kv\kx\f"));
        assert!(k(r"a\f") < k(r"a\b\f"));
        assert!(k(r"a\b\f") < k(r"a-x\f"), "a subdirectory comes before a sibling with a lower character");
    }

    #[test]
    fn count_is_not_grouped() {
        let mut out = Vec::new();
        let sink = Sink::new(Printer::new(&mut out, Format::Long, false, false), None, false, None, true);
        assert!(!sink.grouped());
    }

    #[test]
    fn color_marks_dirs_only_when_enabled() {
        let mut out = Vec::new();
        let mut p = Printer::new(&mut out, Format::Plain, true, false);
        p.print(&Item::new("d".into(), attr::DIRECTORY, None)).unwrap();
        p.print(&Item::new("f.txt".into(), attr::ARCHIVE, None)).unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.starts_with("\u{1b}["), "{s:?}");
        assert!(s.ends_with("f.txt\n"), "plain files have no color");
    }

    fn sink_run(sort: Option<SortKey>, reverse: bool, limit: Option<u64>, count: bool, items: Vec<Item>) -> (u64, String) {
        let mut out = Vec::new();
        let mut sink = Sink::new(Printer::new(&mut out, Format::Plain, false, false), sort, reverse, limit, count);
        for it in items {
            sink.push(it).unwrap();
        }
        let n = sink.finish().unwrap();
        (n, String::from_utf8(out).unwrap())
    }

    fn three() -> Vec<Item> {
        vec![
            item(r"x\b.rs", attr::ARCHIVE, 300, 2),
            item(r"y\A.txt", attr::ARCHIVE, 100, 3),
            item(r"z\c.md", attr::ARCHIVE, 200, 1),
        ]
    }

    #[test]
    fn sink_streams_and_limits() {
        assert_eq!(sink_run(None, false, None, false, three()), (3, "x\\b.rs\ny\\A.txt\nz\\c.md\n".into()));
        assert_eq!(sink_run(None, false, Some(2), false, three()), (2, "x\\b.rs\ny\\A.txt\n".into()));
        assert_eq!(sink_run(None, false, Some(0), false, three()), (0, String::new()));
    }

    #[test]
    fn sink_sorts() {
        assert_eq!(sink_run(Some(SortKey::Name), false, None, false, three()).1, "y\\A.txt\nx\\b.rs\nz\\c.md\n");
        assert_eq!(sink_run(Some(SortKey::Size), false, None, false, three()).1, "y\\A.txt\nz\\c.md\nx\\b.rs\n");
        assert_eq!(sink_run(Some(SortKey::Mtime), true, None, false, three()).1, "y\\A.txt\nx\\b.rs\nz\\c.md\n");
        assert_eq!(sink_run(Some(SortKey::Ext), false, Some(2), false, three()), (2, "z\\c.md\nx\\b.rs\n".into()));
        assert_eq!(sink_run(None, true, None, false, three()).1, "z\\c.md\ny\\A.txt\nx\\b.rs\n");
    }

    #[test]
    fn sink_counts() {
        assert_eq!(sink_run(Some(SortKey::Name), false, None, true, three()), (3, "3\n".into()));
        assert_eq!(sink_run(None, false, Some(2), true, three()), (2, "2\n".into()));
        assert_eq!(sink_run(None, false, None, true, Vec::new()), (0, "0\n".into()));
    }
}
