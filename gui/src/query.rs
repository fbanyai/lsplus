//! The filter state of the UI and its conversion to a `lsplus` `Filter`.

use std::fmt;

use lsplus::filter::{compile_pattern, parse_exts, parse_time, EntryType, Filter, FilterError, SizeFilter};
use serde::{Deserialize, Serialize};

/// How the search text is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PatternMode {
    #[default]
    Substring,
    Glob,
    Regex,
}

impl PatternMode {
    pub const ALL: [(PatternMode, &'static str); 3] =
        [(Self::Substring, "substring"), (Self::Glob, "glob"), (Self::Regex, "regex")];
}

/// What the user set in the search field and the filter chips. A text filter that is `Some`
/// shows as a chip. An empty chip value means that the filter is not set yet.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QueryState {
    pub text: String,
    pub mode: PatternMode,
    pub entry_type: Option<EntryType>,
    pub ext: Option<String>,
    pub size: Option<String>,
    pub newer: Option<String>,
    pub older: Option<String>,
    pub hidden: bool,
    pub full_path: bool,
}

/// The first value that does not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryError {
    pub field: &'static str,
    pub message: String,
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

/// The trimmed value of a chip, or `None` when it is unset or empty.
fn value(chip: &Option<String>) -> Option<&str> {
    chip.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

fn fail(field: &'static str, e: FilterError) -> QueryError {
    QueryError { field, message: e.to_string() }
}

impl QueryState {
    /// `true` when nothing narrows the search: no text and no chip with a value.
    pub fn is_idle(&self) -> bool {
        self.text.is_empty()
            && self.entry_type.is_none()
            && value(&self.ext).is_none()
            && value(&self.size).is_none()
            && value(&self.newer).is_none()
            && value(&self.older).is_none()
    }

    /// Builds the filter for a recursive search below the scope. `now` is a FILETIME.
    pub fn to_filter(&self, now: i64) -> Result<Filter, QueryError> {
        let pattern = Some(self.text.as_str()).filter(|t| !t.is_empty());
        let matcher = compile_pattern(pattern, self.mode == PatternMode::Regex, self.mode == PatternMode::Glob, false)
            .map_err(|e| fail("pattern", e))?;
        let exts = value(&self.ext)
            .map(|v| parse_exts(&v.split(',').map(str::to_string).collect::<Vec<_>>()))
            .unwrap_or_default();
        let size = value(&self.size).map(SizeFilter::parse).transpose().map_err(|e| fail("size", e))?;
        let newer = value(&self.newer).map(|v| parse_time(v, now)).transpose().map_err(|e| fail("newer", e))?;
        let older = value(&self.older).map(|v| parse_time(v, now)).transpose().map_err(|e| fail("older", e))?;
        Ok(Filter {
            matcher,
            full_path: self.full_path,
            types: self.entry_type.into_iter().collect(),
            exts,
            size,
            newer,
            older,
            include_hidden: self.hidden,
            max_depth: u32::MAX,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsplus::filter::TICKS_PER_SECOND;

    const NOW: i64 = 133_000_000_000_000_000;

    fn query(text: &str) -> QueryState {
        QueryState { text: text.to_string(), ..QueryState::default() }
    }

    #[test]
    fn text_becomes_a_recursive_substring_filter() {
        let f = query("report").to_filter(NOW).unwrap();
        assert_eq!(f.max_depth, u32::MAX);
        assert!(f.matcher.is_match("Annual_REPORT.pdf"), "smart case ignores case");
        assert!(!f.matcher.is_match("summary.pdf"));
        assert!(f.types.is_empty() && f.exts.is_empty() && f.size.is_none());
        assert!(!f.include_hidden && !f.full_path);
    }

    #[test]
    fn modes_change_how_the_text_is_read() {
        let glob = QueryState { mode: PatternMode::Glob, ..query("r*.pdf") }.to_filter(NOW).unwrap();
        assert!(glob.matcher.is_match("report.pdf") && !glob.matcher.is_match("my_report.txt"));
        let regex = QueryState { mode: PatternMode::Regex, ..query(r"^\d+\.log$") }.to_filter(NOW).unwrap();
        assert!(regex.matcher.is_match("2026.log") && !regex.matcher.is_match("a2026.log"));
        let sub = query("a.b").to_filter(NOW).unwrap();
        assert!(sub.matcher.is_match("xa.by") && !sub.matcher.is_match("xaqby"), "the dot is a literal");
    }

    #[test]
    fn a_bad_regex_or_glob_is_a_pattern_error() {
        let err = QueryState { mode: PatternMode::Regex, ..query("(") }.to_filter(NOW).unwrap_err();
        assert_eq!(err.field, "pattern");
        assert!(err.to_string().starts_with("pattern: invalid regex"));
        let err = QueryState { mode: PatternMode::Glob, ..query("[") }.to_filter(NOW).unwrap_err();
        assert_eq!(err.field, "pattern");
    }

    #[test]
    fn type_hidden_and_full_path_pass_through() {
        let q = QueryState { entry_type: Some(EntryType::Link), hidden: true, full_path: true, ..query("") };
        let f = q.to_filter(NOW).unwrap();
        assert_eq!(f.types, [EntryType::Link]);
        assert!(f.include_hidden && f.full_path);
    }

    #[test]
    fn extensions_are_split_and_cleaned() {
        let q = QueryState { ext: Some(" pdf, .XLSX ,,".into()), ..query("") };
        assert_eq!(q.to_filter(NOW).unwrap().exts, ["pdf", "XLSX"]);
        let empty = QueryState { ext: Some("  ".into()), ..query("") };
        assert!(empty.to_filter(NOW).unwrap().exts.is_empty());
    }

    #[test]
    fn size_parses_and_rejects_bad_text() {
        let ok = QueryState { size: Some("+10M".into()), ..query("") }.to_filter(NOW).unwrap();
        assert_eq!(ok.size, Some(SizeFilter::AtLeast(10 << 20)));
        let ok = QueryState { size: Some("-1G".into()), ..query("") }.to_filter(NOW).unwrap();
        assert_eq!(ok.size, Some(SizeFilter::AtMost(1 << 30)));
        for bad in ["10M", "+", "+10X", "big"] {
            let err = QueryState { size: Some(bad.into()), ..query("") }.to_filter(NOW).unwrap_err();
            assert_eq!(err.field, "size", "{bad}");
            assert!(err.message.contains("invalid size"), "{bad}");
        }
    }

    #[test]
    fn newer_and_older_parse_relative_times_and_reject_bad_text() {
        let q = QueryState { newer: Some("7d".into()), older: Some("2h".into()), ..query("") };
        let f = q.to_filter(NOW).unwrap();
        assert_eq!(f.newer, Some(NOW - 7 * 86_400 * TICKS_PER_SECOND));
        assert_eq!(f.older, Some(NOW - 2 * 3_600 * TICKS_PER_SECOND));
        let err = QueryState { newer: Some("soon".into()), ..query("") }.to_filter(NOW).unwrap_err();
        assert_eq!(err.field, "newer");
        let err = QueryState { older: Some("7".into()), ..query("") }.to_filter(NOW).unwrap_err();
        assert_eq!(err.field, "older");
        assert!(err.message.contains("invalid time"));
    }

    #[test]
    fn an_empty_chip_is_not_a_filter_and_not_an_error() {
        let q = QueryState {
            ext: Some(String::new()),
            size: Some(" ".into()),
            newer: Some(String::new()),
            older: Some(String::new()),
            ..query("")
        };
        let f = q.to_filter(NOW).unwrap();
        assert!(f.size.is_none() && f.newer.is_none() && f.older.is_none() && f.exts.is_empty());
        assert!(q.is_idle());
    }

    #[test]
    fn idle_means_no_text_and_no_narrowing_chip() {
        assert!(QueryState::default().is_idle());
        assert!(QueryState { hidden: true, full_path: true, ..QueryState::default() }.is_idle());
        assert!(!query("a").is_idle());
        assert!(!QueryState { entry_type: Some(EntryType::Dir), ..QueryState::default() }.is_idle());
        assert!(!QueryState { size: Some("+1K".into()), ..QueryState::default() }.is_idle());
    }
}
