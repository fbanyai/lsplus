//! Name matching and entry filters.

use std::ops::Range;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::ValueEnum;
use globset::{GlobBuilder, GlobMatcher};
use memchr::memmem;
use regex::{Regex, RegexBuilder};
use thiserror::Error;

use crate::index::attr;
use crate::ntfs::meta::FileMeta;
use crate::ntfs::sys::{self, CivilTime};

/// FILETIME ticks (100 ns) in one second.
pub const TICKS_PER_SECOND: i64 = 10_000_000;
/// FILETIME of 1970-01-01T00:00:00Z.
pub const UNIX_EPOCH_FILETIME: i64 = 116_444_736_000_000_000;

#[derive(Debug, Error)]
pub enum FilterError {
    #[error("invalid glob {pattern:?}: {source}")]
    Glob { pattern: String, source: globset::Error },
    #[error("invalid regex {pattern:?}: {source}")]
    Regex { pattern: String, source: regex::Error },
    #[error("invalid size {0:?}: use +N (at least) or -N (at most) with an optional unit B, K, M, G or T, for example +10M")]
    Size(String),
    #[error("invalid time {0:?}: use a duration such as 30s, 15m, 12h, 7d, 2w or a date YYYY-MM-DD (local time)")]
    Time(String),
}

/// How to read the pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PatternKind {
    #[default]
    Substring,
    Glob,
    Regex,
}

/// A compiled pattern.
#[derive(Debug)]
pub enum Matcher {
    All,
    Literal(memmem::Finder<'static>),
    /// Case-insensitive ASCII literal, stored in lower case.
    CaselessAscii(Vec<u8>),
    Caseless(Regex),
    Glob(GlobMatcher),
    Regex(Regex),
}

impl Matcher {
    /// Compiles `pattern`. An empty or missing pattern matches everything.
    pub fn new(pattern: Option<&str>, kind: PatternKind, ignore_case: bool) -> Result<Self, FilterError> {
        let Some(p) = pattern.filter(|p| !p.is_empty()) else {
            return Ok(Self::All);
        };
        let regex_err = |source| FilterError::Regex { pattern: p.to_string(), source };
        Ok(match kind {
            PatternKind::Substring if !ignore_case => Self::Literal(memmem::Finder::new(p.as_bytes()).into_owned()),
            PatternKind::Substring if p.is_ascii() => Self::CaselessAscii(p.to_ascii_lowercase().into_bytes()),
            PatternKind::Substring => {
                Self::Caseless(RegexBuilder::new(&regex::escape(p)).case_insensitive(true).build().map_err(regex_err)?)
            }
            PatternKind::Regex => {
                Self::Regex(RegexBuilder::new(p).case_insensitive(ignore_case).build().map_err(regex_err)?)
            }
            PatternKind::Glob => {
                // globset compares paths with `/` separators, also on Windows.
                let normalized = p.replace('\\', "/");
                let glob = GlobBuilder::new(&normalized)
                    .case_insensitive(ignore_case)
                    .literal_separator(false)
                    .backslash_escape(false)
                    .build()
                    .map_err(|source| FilterError::Glob { pattern: p.to_string(), source })?;
                Self::Glob(glob.compile_matcher())
            }
        })
    }

    pub fn is_match(&self, s: &str) -> bool {
        match self {
            Self::All => true,
            Self::Literal(f) => f.find(s.as_bytes()).is_some(),
            Self::CaselessAscii(needle) => find_ascii_caseless(s.as_bytes(), needle).is_some(),
            Self::Caseless(r) | Self::Regex(r) => r.is_match(s),
            Self::Glob(g) => g.is_match(s),
        }
    }

    /// The byte range of the first match in `s`, on char boundaries. `None` when there is no
    /// match, and always `None` for `All` and `Glob`, which match the whole name.
    pub fn find(&self, s: &str) -> Option<Range<usize>> {
        match self {
            Self::All | Self::Glob(_) => None,
            Self::Literal(f) => f.find(s.as_bytes()).map(|start| start..start + f.needle().len()),
            Self::CaselessAscii(needle) => find_ascii_caseless(s.as_bytes(), needle).map(|start| start..start + needle.len()),
            Self::Caseless(r) | Self::Regex(r) => r.find(s).map(|m| m.range()),
        }
    }
}

/// The start of the first match of `needle` (lower-case ASCII) in `hay`, with ASCII case folding.
/// Non-ASCII bytes in `hay` only match themselves, so UTF-8 stays intact.
fn find_ascii_caseless(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let Some((&first, rest)) = needle.split_first() else {
        return Some(0);
    };
    if hay.len() < needle.len() {
        return None;
    }
    let last_start = hay.len() - needle.len();
    memchr::memchr2_iter(first, first.to_ascii_uppercase(), &hay[..=last_start])
        .find(|&i| hay[i + 1..i + needle.len()].eq_ignore_ascii_case(rest))
}

/// Compiles the pattern of one search: reads it as a regex, a glob or a substring, and applies
/// smart case. A pattern with `*` or `?` and no `glob` flag is an auto glob, where `[ ] { }`
/// match themselves. `force_ignore_case` always ignores case.
pub fn compile_pattern(pattern: Option<&str>, regex: bool, glob: bool, force_ignore_case: bool) -> Result<Matcher, FilterError> {
    let kind = if regex {
        PatternKind::Regex
    } else if glob || pattern.is_some_and(looks_like_glob) {
        PatternKind::Glob
    } else {
        PatternKind::Substring
    };
    let ignore_case = ignore_case_for(pattern, force_ignore_case);
    let auto = (kind == PatternKind::Glob && !glob).then(|| pattern.map(auto_glob)).flatten();
    Matcher::new(auto.as_deref().or(pattern), kind, ignore_case)
}

/// `true` when a pattern has `*` or `?`. Windows names cannot contain these characters,
/// so such a substring can never match: lsplus reads it as a glob. `[` alone does not count,
/// because it is valid in names.
pub fn looks_like_glob(pattern: &str) -> bool {
    pattern.contains(['*', '?'])
}

/// Makes an auto-detected glob: only `*` and `?` stay wildcards. `[`, `]`, `{` and `}` are
/// valid in Windows names (for example GUID folders), so they match themselves.
/// Character classes and `{a,b}` need `-g`.
pub fn auto_glob(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 8);
    for c in pattern.chars() {
        match c {
            '[' | ']' | '{' | '}' => {
                out.push('[');
                out.push(c);
                out.push(']');
            }
            _ => out.push(c),
        }
    }
    out
}

/// Smart case: ignore case unless the pattern has an upper-case letter. `force` always ignores case.
pub fn ignore_case_for(pattern: Option<&str>, force: bool) -> bool {
    force || !pattern.is_some_and(|p| p.chars().any(char::is_uppercase))
}

/// Entry type for `-t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EntryType {
    /// Regular file
    #[value(name = "f", alias = "file")]
    File,
    /// Directory
    #[value(name = "d", alias = "dir")]
    Dir,
    /// Reparse point (symbolic link, junction, mount point)
    #[value(name = "l", alias = "link")]
    Link,
}

/// The type of an entry from its attributes. A reparse point is a link, also when it is a directory.
pub fn entry_type(attrs: u32) -> EntryType {
    if attrs & attr::REPARSE_POINT != 0 {
        EntryType::Link
    } else if attrs & attr::DIRECTORY != 0 {
        EntryType::Dir
    } else {
        EntryType::File
    }
}

/// `true` when the entry has the hidden or the system attribute.
pub fn is_hidden(attrs: u32) -> bool {
    attrs & (attr::HIDDEN | attr::SYSTEM) != 0
}

/// The extension of `name` without the dot. A leading dot alone (`.gitignore`) is not an extension.
pub fn extension(name: &str) -> Option<&str> {
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty()).then_some(ext)
}

/// Size limit for `--size`. Only files match a size filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeFilter {
    AtLeast(u64),
    AtMost(u64),
}

impl SizeFilter {
    /// Parses `+10M`, `-1G`, `+500`, `-1.5K`. Units use powers of 1024.
    pub fn parse(s: &str) -> Result<Self, FilterError> {
        let err = || FilterError::Size(s.to_string());
        let (at_least, rest) = match s.as_bytes().first() {
            Some(b'+') => (true, &s[1..]),
            Some(b'-') => (false, &s[1..]),
            _ => return Err(err()),
        };
        let split = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
        let (num, unit) = rest.split_at(split);
        if num.is_empty() {
            return Err(err());
        }
        let value: f64 = num.parse().map_err(|_| err())?;
        let mult: u64 = match unit.to_ascii_lowercase().as_str() {
            "" | "b" => 1,
            "k" | "kb" | "kib" => 1 << 10,
            "m" | "mb" | "mib" => 1 << 20,
            "g" | "gb" | "gib" => 1 << 30,
            "t" | "tb" | "tib" => 1 << 40,
            _ => return Err(err()),
        };
        let bytes = value * mult as f64;
        if !bytes.is_finite() || bytes > u64::MAX as f64 {
            return Err(err());
        }
        let bytes = bytes as u64;
        Ok(if at_least { Self::AtLeast(bytes) } else { Self::AtMost(bytes) })
    }

    pub fn matches(self, size: u64) -> bool {
        match self {
            Self::AtLeast(n) => size >= n,
            Self::AtMost(n) => size <= n,
        }
    }
}

/// The current time as a FILETIME.
pub fn now_filetime() -> i64 {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    UNIX_EPOCH_FILETIME + d.as_secs() as i64 * TICKS_PER_SECOND + i64::from(d.subsec_nanos() / 100)
}

/// Parses a time bound: a duration before `now` (`7d`) or a local date (`2026-01-01`, at midnight).
pub fn parse_time(s: &str, now: i64) -> Result<i64, FilterError> {
    let err = || FilterError::Time(s.to_string());
    if let Some(date) = parse_date(s) {
        return sys::local_to_filetime(date).ok_or_else(err);
    }
    let split = s.find(|c: char| !c.is_ascii_digit()).ok_or_else(err)?;
    let (num, unit) = s.split_at(split);
    let n: i64 = num.parse().map_err(|_| err())?;
    let secs: i64 = match unit {
        "s" => 1,
        "m" | "min" => 60,
        "h" => 3_600,
        "d" => 86_400,
        "w" => 604_800,
        _ => return Err(err()),
    };
    n.checked_mul(secs)
        .and_then(|v| v.checked_mul(TICKS_PER_SECOND))
        .and_then(|ticks| now.checked_sub(ticks))
        .ok_or_else(err)
}

fn parse_date(s: &str) -> Option<CivilTime> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let year = s[0..4].parse().ok()?;
    let month = s[5..7].parse().ok()?;
    let day = s[8..10].parse().ok()?;
    Some(CivilTime { year, month, day, hour: 0, minute: 0, second: 0 })
}

/// Parses `--ext` values: case is ignored and a leading dot is optional.
pub fn parse_exts(values: &[String]) -> Vec<String> {
    values
        .iter()
        .map(|v| v.trim().trim_start_matches('.').to_string())
        .filter(|v| !v.is_empty())
        .collect()
}

/// All filters of one search.
#[derive(Debug)]
pub struct Filter {
    pub matcher: Matcher,
    /// Match the pattern on the full path, not on the name.
    pub full_path: bool,
    pub types: Vec<EntryType>,
    pub exts: Vec<String>,
    pub size: Option<SizeFilter>,
    pub newer: Option<i64>,
    pub older: Option<i64>,
    pub include_hidden: bool,
    /// 1 = only the direct children of PATH.
    pub max_depth: u32,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            matcher: Matcher::All,
            full_path: false,
            types: Vec::new(),
            exts: Vec::new(),
            size: None,
            newer: None,
            older: None,
            include_hidden: false,
            max_depth: 1,
        }
    }
}

impl Filter {
    /// `true` when a filter needs the size or the last-write time.
    pub fn needs_meta(&self) -> bool {
        self.size.is_some() || self.newer.is_some() || self.older.is_some()
    }

    /// Type and hidden/system checks.
    pub fn match_attrs(&self, attrs: u32) -> bool {
        (self.include_hidden || !is_hidden(attrs)) && (self.types.is_empty() || self.types.contains(&entry_type(attrs)))
    }

    pub fn match_ext(&self, name: &str) -> bool {
        self.exts.is_empty() || extension(name).is_some_and(|e| self.exts.iter().any(|x| x.eq_ignore_ascii_case(e)))
    }

    /// The pattern check on the name. With `full_path`, the caller matches the path instead.
    pub fn match_name(&self, name: &str) -> bool {
        self.full_path || self.matcher.is_match(name)
    }

    /// Size and time checks. An entry without metadata fails when a check needs it.
    pub fn match_meta(&self, attrs: u32, meta: Option<FileMeta>) -> bool {
        if !self.needs_meta() {
            return true;
        }
        let Some(m) = meta else {
            return false;
        };
        if let Some(s) = self.size {
            if attrs & attr::DIRECTORY != 0 || !s.matches(m.size) {
                return false;
            }
        }
        self.newer.map_or(true, |t| m.mtime > t) && self.older.map_or(true, |t| m.mtime < t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400 * TICKS_PER_SECOND;

    fn m(p: &str, kind: PatternKind) -> Matcher {
        Matcher::new(Some(p), kind, ignore_case_for(Some(p), false)).unwrap()
    }

    #[test]
    fn substring_uses_smart_case() {
        let lower = m("readme", PatternKind::Substring);
        assert!(lower.is_match("README.md"));
        assert!(lower.is_match("my-readme.txt"));
        assert!(!lower.is_match("read.me"));
        let upper = m("README", PatternKind::Substring);
        assert!(upper.is_match("README.md"));
        assert!(!upper.is_match("readme.md"));
        let forced = Matcher::new(Some("README"), PatternKind::Substring, true).unwrap();
        assert!(forced.is_match("readme.md"));
    }

    #[test]
    fn substring_escapes_regex_characters() {
        let p = m("a+b(1)", PatternKind::Substring);
        assert!(p.is_match("x a+b(1) y"));
        assert!(!p.is_match("aab1"));
        let p = m("a.b", PatternKind::Substring);
        assert!(!p.is_match("axb"));
    }

    #[test]
    fn ascii_caseless_matches_inside_non_ascii_names() {
        let p = m("readme", PatternKind::Substring);
        assert!(matches!(p, Matcher::CaselessAscii(_)));
        assert!(p.is_match("Ünïcode-ReadMe-文件.txt"));
        assert!(!p.is_match("Ünïcode-Read-Me.txt"));
        assert!(m("me.txt", PatternKind::Substring).is_match("README.TXT"), "a match at the end");
        assert!(!m("readme.txt", PatternKind::Substring).is_match("readme"), "a needle longer than the name");
        assert!(m("1-2", PatternKind::Substring).is_match("x1-2y"), "a first byte without case");
    }

    #[test]
    fn non_ascii_smart_case() {
        assert!(!ignore_case_for(Some("Ölfass"), false));
        assert!(ignore_case_for(Some("ölfass"), false));
        assert!(m("ölfass", PatternKind::Substring).is_match("ÖLFASS.txt"));
    }

    #[test]
    fn empty_pattern_matches_all() {
        assert!(Matcher::new(None, PatternKind::Substring, true).unwrap().is_match("x"));
        assert!(Matcher::new(Some(""), PatternKind::Regex, true).unwrap().is_match(""));
    }

    #[test]
    fn glob_matches_names_and_paths() {
        let g = m("*.rs", PatternKind::Glob);
        assert!(g.is_match("main.rs"));
        assert!(g.is_match("MAIN.RS"), "lower-case pattern ignores case");
        assert!(!g.is_match("main.rsx"));
        let p = m(r"**\src\*.rs", PatternKind::Glob);
        assert!(p.is_match(r"C:\code\app\src\main.rs"));
        assert!(!p.is_match(r"C:\code\app\tests\main.rs"));
        let q = m("file?.txt", PatternKind::Glob);
        assert!(q.is_match("file1.txt"));
        assert!(!q.is_match("file10.txt"));
    }

    #[test]
    fn glob_is_detected_by_wildcards_only() {
        assert!(looks_like_glob("ls*.exe"));
        assert!(looks_like_glob("file?.txt"));
        assert!(!looks_like_glob("file[1].txt"), "brackets are valid in names");
        assert!(!looks_like_glob("readme"));
    }

    #[test]
    fn auto_glob_keeps_brackets_and_braces_literal() {
        let g = |p: &str| Matcher::new(Some(&auto_glob(p)), PatternKind::Glob, ignore_case_for(Some(p), false)).unwrap();
        assert!(g("{6F2B-AA}*").is_match("{6F2B-AA}.dat"));
        assert!(g("file{1}*").is_match("file{1}x.txt"));
        assert!(!g("file{1}*").is_match("file1x.txt"));
        assert!(g("{6F2B*").is_match("{6F2B.txt"), "an unclosed brace is literal");
        assert!(g("a[1]*").is_match("a[1]b.txt"));
        assert!(!g("a[1]*").is_match("a1b.txt"));
        assert!(g("a[*").is_match("a[x"), "an unclosed bracket is literal");
        assert!(g("x]*").is_match("x]y"));
        assert!(g("ls*.exe").is_match("lsplus.exe"));
        assert!(g("READM?.md").is_match("README.md"));
    }

    #[test]
    fn invalid_patterns_fail() {
        assert!(matches!(Matcher::new(Some("a[b"), PatternKind::Glob, false), Err(FilterError::Glob { .. })));
        assert!(matches!(Matcher::new(Some("(x"), PatternKind::Regex, false), Err(FilterError::Regex { .. })));
    }

    #[test]
    fn regex_matches() {
        let r = m(r"^\d{4}-.*\.log$", PatternKind::Regex);
        assert!(r.is_match("2026-app.log"));
        assert!(!r.is_match("app-2026.log"));
        assert!(m("^ab", PatternKind::Regex).is_match("ABC"));
        assert!(!m("^AB", PatternKind::Regex).is_match("abc"));
    }

    #[test]
    fn entry_types() {
        assert_eq!(entry_type(attr::ARCHIVE), EntryType::File);
        assert_eq!(entry_type(attr::DIRECTORY), EntryType::Dir);
        assert_eq!(entry_type(attr::DIRECTORY | attr::REPARSE_POINT), EntryType::Link);
        assert_eq!(entry_type(attr::REPARSE_POINT), EntryType::Link);
    }

    #[test]
    fn type_and_hidden_filter() {
        let mut f = Filter { types: vec![EntryType::Dir], ..Filter::default() };
        assert!(f.match_attrs(attr::DIRECTORY));
        assert!(!f.match_attrs(attr::ARCHIVE));
        assert!(!f.match_attrs(attr::DIRECTORY | attr::HIDDEN), "hidden is excluded by default");
        assert!(!f.match_attrs(attr::DIRECTORY | attr::SYSTEM), "system is excluded by default");
        f.include_hidden = true;
        assert!(f.match_attrs(attr::DIRECTORY | attr::HIDDEN));
        f.types = vec![EntryType::File, EntryType::Link];
        assert!(f.match_attrs(attr::ARCHIVE));
        assert!(f.match_attrs(attr::REPARSE_POINT | attr::DIRECTORY));
        assert!(!f.match_attrs(attr::DIRECTORY));
    }

    #[test]
    fn extension_filter() {
        let f = Filter { exts: parse_exts(&["rs".into(), ".TOML".into(), " ".into()]), ..Filter::default() };
        assert_eq!(f.exts, ["rs", "TOML"]);
        assert!(f.match_ext("main.rs"));
        assert!(f.match_ext("Cargo.toml"));
        assert!(f.match_ext("X.RS"));
        assert!(!f.match_ext("rs"));
        assert!(!f.match_ext(".rs"), "a dot file has no extension");
        assert!(!f.match_ext("main.rs.bak"));
        assert!(!f.match_ext("name."));
        assert!(Filter::default().match_ext("anything"));
    }

    #[test]
    fn size_parse() {
        assert_eq!(SizeFilter::parse("+10M").unwrap(), SizeFilter::AtLeast(10 << 20));
        assert_eq!(SizeFilter::parse("-1G").unwrap(), SizeFilter::AtMost(1 << 30));
        assert_eq!(SizeFilter::parse("+500").unwrap(), SizeFilter::AtLeast(500));
        assert_eq!(SizeFilter::parse("+1.5k").unwrap(), SizeFilter::AtLeast(1536));
        assert_eq!(SizeFilter::parse("-2KiB").unwrap(), SizeFilter::AtMost(2048));
        assert_eq!(SizeFilter::parse("+1tb").unwrap(), SizeFilter::AtLeast(1 << 40));
        for bad in ["10M", "+", "+M", "+10X", "+1.2.3K", "", "+-5", "+1e9"] {
            assert!(SizeFilter::parse(bad).is_err(), "{bad:?} must fail");
        }
    }

    #[test]
    fn size_filter_bounds_and_dirs() {
        let f = Filter { size: Some(SizeFilter::parse("+1K").unwrap()), ..Filter::default() };
        let meta = |size| Some(FileMeta { size, mtime: 0 });
        assert!(f.match_meta(attr::ARCHIVE, meta(1024)), "the bound is inclusive");
        assert!(!f.match_meta(attr::ARCHIVE, meta(1023)));
        assert!(!f.match_meta(attr::DIRECTORY, meta(4096)), "directories never match a size filter");
        assert!(!f.match_meta(attr::ARCHIVE, None), "unknown metadata fails");
        let f = Filter { size: Some(SizeFilter::parse("-1K").unwrap()), ..Filter::default() };
        assert!(f.match_meta(attr::ARCHIVE, meta(0)));
        assert!(!f.match_meta(attr::ARCHIVE, meta(1025)));
        assert!(Filter::default().match_meta(attr::ARCHIVE, None), "no filter needs no metadata");
    }

    #[test]
    fn time_parse_durations() {
        let now = 200 * DAY;
        assert_eq!(parse_time("7d", now).unwrap(), 193 * DAY);
        assert_eq!(parse_time("2w", now).unwrap(), 186 * DAY);
        assert_eq!(parse_time("12h", now).unwrap(), now - DAY / 2);
        assert_eq!(parse_time("30m", now).unwrap(), now - 30 * 60 * TICKS_PER_SECOND);
        assert_eq!(parse_time("45s", now).unwrap(), now - 45 * TICKS_PER_SECOND);
        for bad in ["7", "d", "7y", "-7d", "7 d", "2026-13-01", "2026-02-30", "26-01-01", "99999999999999999d"] {
            assert!(parse_time(bad, now).is_err(), "{bad:?} must fail");
        }
    }

    #[test]
    fn time_parse_local_date() {
        let ft = parse_time("2026-01-01", 0).unwrap();
        let back = sys::filetime_to_local(ft).unwrap();
        assert_eq!((back.year, back.month, back.day, back.hour, back.minute), (2026, 1, 1, 0, 0));
    }

    #[test]
    fn newer_and_older_are_exclusive() {
        let f = Filter { newer: Some(100), older: Some(200), ..Filter::default() };
        let at = |t| Some(FileMeta { size: 0, mtime: t });
        assert!(f.match_meta(attr::ARCHIVE, at(150)));
        assert!(!f.match_meta(attr::ARCHIVE, at(100)));
        assert!(!f.match_meta(attr::ARCHIVE, at(200)));
        assert!(f.match_meta(attr::DIRECTORY, at(150)), "time filters apply to directories");
    }

    #[test]
    fn full_path_defers_name_match() {
        let f = Filter { matcher: m("src", PatternKind::Substring), full_path: true, ..Filter::default() };
        assert!(f.match_name("main.rs"));
        let f = Filter { matcher: m("src", PatternKind::Substring), ..Filter::default() };
        assert!(!f.match_name("main.rs"));
    }

    #[test]
    fn find_returns_the_first_match_range() {
        let literal = m("Read", PatternKind::Substring);
        assert!(matches!(literal, Matcher::Literal(_)));
        assert_eq!(literal.find("my-Read-Read"), Some(3..7));
        assert_eq!(literal.find("my-read"), None, "case matters for a literal");

        let ascii = m("readme", PatternKind::Substring);
        assert!(matches!(ascii, Matcher::CaselessAscii(_)));
        assert_eq!(ascii.find("The ReadME.md"), Some(4..10));
        assert_eq!(ascii.find("Ünï-README"), Some(6..12), "bytes, after non-ASCII text");
        assert_eq!(ascii.find("Read.me"), None);
        assert_eq!(ascii.find("read"), None, "a needle longer than the name");

        let caseless = m("ölfass", PatternKind::Substring);
        assert!(matches!(caseless, Matcher::Caseless(_)));
        let hay = "Das ÖLFASS leer";
        let r = caseless.find(hay).unwrap();
        assert_eq!(&hay[r.clone()], "ÖLFASS");
        assert_eq!(r, 4..11);
        assert_eq!(caseless.find("olfass"), None);

        let regex = m(r"\d+", PatternKind::Regex);
        assert_eq!(regex.find("ab123cd45"), Some(2..5));
        assert_eq!(regex.find("abc"), None);

        assert_eq!(m("*.rs", PatternKind::Glob).find("main.rs"), None, "a glob has no range");
        assert_eq!(Matcher::All.find("main.rs"), None);
    }

    #[test]
    fn compile_pattern_substring_uses_smart_case() {
        let lower = compile_pattern(Some("readme"), false, false, false).unwrap();
        assert!(lower.is_match("README.md"));
        let upper = compile_pattern(Some("README"), false, false, false).unwrap();
        assert!(upper.is_match("README.md"));
        assert!(!upper.is_match("readme.md"));
        assert!(compile_pattern(Some("README"), false, false, true).unwrap().is_match("readme.md"));
        assert!(compile_pattern(None, false, false, false).unwrap().is_match("anything"));
    }

    #[test]
    fn compile_pattern_auto_glob_keeps_brackets_literal() {
        let g = compile_pattern(Some("file[1]*.t?t"), false, false, false).unwrap();
        assert!(g.is_match("file[1]a.txt"));
        assert!(!g.is_match("file1a.txt"));
        let g = compile_pattern(Some("{a}*"), false, false, false).unwrap();
        assert!(g.is_match("{a}.dat"));
        assert!(!g.is_match("a.dat"));
    }

    #[test]
    fn compile_pattern_explicit_glob_and_regex() {
        let g = compile_pattern(Some("file[12].txt"), false, true, false).unwrap();
        assert!(g.is_match("file1.txt"), "a character class works with an explicit glob");
        assert!(!g.is_match("file[12].txt"));
        let r = compile_pattern(Some(r"^a.c$"), true, false, false).unwrap();
        assert!(r.is_match("abc"));
        assert!(!r.is_match("abcd"));
        let r = compile_pattern(Some("a*"), true, true, false).unwrap();
        assert!(matches!(r, Matcher::Regex(_)), "regex wins over glob");
        assert!(matches!(compile_pattern(Some("(x"), true, false, false), Err(FilterError::Regex { .. })));
        assert!(matches!(compile_pattern(Some("a[b"), false, true, false), Err(FilterError::Glob { .. })));
    }
}
