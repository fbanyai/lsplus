//! Output formats, sorting and the result sink.

use std::io::{self, Write};

use clap::ValueEnum;
use owo_colors::{OwoColorize, Style};
use serde::Serialize;

use crate::filter::{entry_type, extension, EntryType, TICKS_PER_SECOND, UNIX_EPOCH_FILETIME};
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

fn format_local(ft: i64) -> String {
    match sys::filetime_to_local(ft) {
        Some(t) => format!("{:04}-{:02}-{:02} {:02}:{:02}", t.year, t.month, t.day, t.hour, t.minute),
        None => "-".to_string(),
    }
}

fn type_name(attrs: u32) -> &'static str {
    match entry_type(attrs) {
        EntryType::File => "file",
        EntryType::Dir => "dir",
        EntryType::Link => "link",
    }
}

/// Five attribute letters: type (`d`, `l` or `-`), then `r`, `h`, `s`, `a`.
pub fn attr_string(attrs: u32) -> String {
    let kind = match entry_type(attrs) {
        EntryType::File => '-',
        EntryType::Dir => 'd',
        EntryType::Link => 'l',
    };
    let flag = |bit, c| if attrs & bit != 0 { c } else { '-' };
    [
        kind,
        flag(attr::READONLY, 'r'),
        flag(attr::HIDDEN, 'h'),
        flag(attr::SYSTEM, 's'),
        flag(attr::ARCHIVE, 'a'),
    ]
    .iter()
    .collect()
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
}

impl<W: Write> Printer<W> {
    pub fn new(out: W, format: Format, color: bool, human: bool) -> Self {
        Self { out, format, color, human, wrote_header: false }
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
            (None, Some(_)) => "-".to_string(),
            (None, None) if item.attrs & attr::DIRECTORY != 0 => "-".to_string(),
            (None, None) => "?".to_string(),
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
                let size = self.size_text(item);
                let time = item.meta.map_or_else(|| "-".to_string(), |m| format_local(m.mtime));
                let width = if self.human { 6 } else { 14 };
                write!(self.out, "{} {size:>width$} {time:<16} ", attr_string(item.attrs))?;
                self.write_path(item)?;
                self.out.write_all(b"\n")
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

/// Receives results: streams them, or buffers them to sort, and applies `--limit` and `--count`.
pub struct Sink<W: Write> {
    printer: Printer<W>,
    sort: Option<SortKey>,
    reverse: bool,
    limit: Option<u64>,
    count_only: bool,
    buffered: Vec<Item>,
    matches: u64,
}

impl<W: Write> Sink<W> {
    pub fn new(printer: Printer<W>, sort: Option<SortKey>, reverse: bool, limit: Option<u64>, count_only: bool) -> Self {
        Self { printer, sort, reverse, limit, count_only, buffered: Vec::new(), matches: 0 }
    }

    fn buffering(&self) -> bool {
        !self.count_only && (self.sort.is_some() || self.reverse)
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
        self.printer.print(&item)
    }

    /// Sorts and prints buffered results, prints the count, and flushes. Returns the number of matches.
    pub fn finish(mut self) -> io::Result<u64> {
        if self.buffering() {
            let mut items = std::mem::take(&mut self.buffered);
            if let Some(key) = self.sort {
                sort_items(&mut items, key);
            }
            if self.reverse {
                items.reverse();
            }
            let take = self.limit.map_or(items.len(), |l| items.len().min(usize::try_from(l).unwrap_or(usize::MAX)));
            for item in &items[..take] {
                self.printer.print(item)?;
            }
            self.matches = take as u64;
        }
        if self.count_only {
            self.printer.write_count(self.matches)?;
        }
        self.printer.flush()?;
        Ok(self.matches)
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
    fn attribute_letters() {
        assert_eq!(attr_string(attr::DIRECTORY | attr::HIDDEN), "d-h--");
        assert_eq!(attr_string(attr::ARCHIVE | attr::READONLY | attr::SYSTEM), "-r-sa");
        assert_eq!(attr_string(attr::REPARSE_POINT | attr::DIRECTORY), "l----");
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
    fn long_output_columns() {
        let text = render(Format::Long, true, &[item(r"x\big.iso", attr::ARCHIVE, 3 << 30, T_SAMPLE)]);
        assert!(text.starts_with("----a   3.0G 2025-12-1"), "{text}");
        assert!(text.ends_with(" x\\big.iso\n"));
        let dir = render(Format::Long, false, &[Item::new("d".into(), attr::DIRECTORY, None)]);
        assert!(dir.starts_with("d----              - -"), "{dir}");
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
