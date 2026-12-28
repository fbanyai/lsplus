//! Command-line interface.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use clap::{ArgGroup, Parser, ValueEnum};

use crate::filter::{EntryType, SizeFilter};
use crate::output::SortKey;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ColorChoice {
    Auto,
    Always,
    Never,
}

/// Fast ls/find for Windows. With elevation, it reads the NTFS MFT directly.
#[derive(Debug, Parser)]
#[command(
    name = "lsplus",
    version,
    group(ArgGroup::new("format").args(["long", "one_per_line", "json", "csv", "print0"])),
    after_help = "With one argument, an existing directory is the PATH; anything else is the PATTERN.\n\
                  A value such as C:\\*.log is the PATH C:\\ and the PATTERN *.log (not with --regex or --full-path).\n\
                  Recursive searches read the MFT when the process is elevated; otherwise they walk directories.\n\
                  Exit codes: 0 = matches found, 1 = no matches, 2 = error."
)]
pub struct Cli {
    /// Directory to list or search [default: current directory]
    #[arg(value_name = "PATH")]
    pub path: Option<OsString>,

    /// Pattern to match on the name (substring; smart case)
    #[arg(value_name = "PATTERN")]
    pub pattern: Option<String>,

    /// Read PATTERN as a glob (for example *.rs). A PATTERN with * or ? is a glob without this flag
    #[arg(short = 'g', long, conflicts_with = "regex")]
    pub glob: bool,

    /// Read PATTERN as a regular expression
    #[arg(short = 'e', long)]
    pub regex: bool,

    /// Ignore case (default: smart case, which ignores case unless PATTERN has an upper-case letter)
    #[arg(short = 'i', long)]
    pub ignore_case: bool,

    /// Match PATTERN on the full path, not only on the name
    #[arg(short = 'p', long)]
    pub full_path: bool,

    /// Search all subdirectories
    #[arg(short = 'r', long)]
    pub recursive: bool,

    /// Maximum depth below PATH (1 = direct children); implies --recursive
    #[arg(long, value_name = "N")]
    pub max_depth: Option<u32>,

    /// Entry type: f (file), d (directory), l (reparse point); repeat or separate with commas
    #[arg(short = 't', long = "type", value_name = "TYPE", value_enum, value_delimiter = ',')]
    pub types: Vec<EntryType>,

    /// File extensions, comma-separated (for example rs,toml)
    #[arg(long, value_name = "EXTS", value_delimiter = ',')]
    pub ext: Vec<String>,

    /// File size: +N at least, -N at most; units B, K, M, G, T (for example +10M, -1G)
    #[arg(long, value_name = "SIZE", allow_hyphen_values = true, value_parser = SizeFilter::parse)]
    pub size: Option<SizeFilter>,

    /// Changed after TIME: a duration (30m, 12h, 7d, 2w) or a local date (YYYY-MM-DD)
    #[arg(long, value_name = "TIME")]
    pub newer: Option<String>,

    /// Changed before TIME: a duration (30m, 12h, 7d, 2w) or a local date (YYYY-MM-DD)
    #[arg(long, value_name = "TIME")]
    pub older: Option<String>,

    /// Include hidden and system entries
    #[arg(short = 'a', long)]
    pub all: bool,

    /// Long format: attributes, size, last-write time, path
    #[arg(short = 'l', long)]
    pub long: bool,

    /// One entry per line (the default format)
    #[arg(short = '1')]
    pub one_per_line: bool,

    /// NDJSON: one JSON object per line
    #[arg(long)]
    pub json: bool,

    /// CSV with a header line
    #[arg(long)]
    pub csv: bool,

    /// Separate paths with NUL, not newline
    #[arg(short = '0', long = "print0")]
    pub print0: bool,

    /// When to use colors
    #[arg(long, value_enum, value_name = "WHEN", default_value_t = ColorChoice::Auto)]
    pub color: ColorChoice,

    /// Human-readable sizes (1.5K, 20M)
    #[arg(short = 'H', long = "human-readable")]
    pub human: bool,

    /// Sort the results (ascending); without it, results stream in enumeration order
    #[arg(long, value_enum, value_name = "KEY")]
    pub sort: Option<SortKey>,

    /// Reverse the order
    #[arg(long)]
    pub reverse: bool,

    /// Print at most N results
    #[arg(long, value_name = "N")]
    pub limit: Option<u64>,

    /// Print only the number of matches
    #[arg(long)]
    pub count: bool,

    /// Print the engine, counts, time per phase and peak memory on stderr
    #[arg(long)]
    pub stats: bool,

    /// Fail when the MFT cannot be read, not fall back to a directory walk
    #[arg(long)]
    pub require_mft: bool,

    /// Keep the index in %LOCALAPPDATA%\lsplus and update it from the USN journal
    #[arg(long)]
    pub cache: bool,

    /// Open the GUI (lsplus-gui.exe from the folder of lsplus.exe) with PATH and PATTERN; other options are not used
    #[arg(long)]
    pub gui: bool,
}

/// Splits one argument such as `C:\*.log` into an existing directory and a name pattern.
/// Returns `None` when the argument has no directory part or that part is not a directory.
pub fn split_dir_pattern(arg: &OsStr) -> Option<(PathBuf, OsString)> {
    let path = Path::new(arg);
    let dir = path.parent().filter(|d| d.is_dir())?;
    Some((dir.to_path_buf(), path.file_name()?.to_os_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_a_directory_from_a_name_pattern() {
        let dir = std::env::temp_dir();
        for sep in ['\\', '/'] {
            let arg = OsString::from(format!("{}{sep}*.log", dir.to_string_lossy().trim_end_matches('\\')));
            let (d, pattern) = split_dir_pattern(&arg).unwrap();
            assert_eq!(pattern.to_str(), Some("*.log"));
            assert_eq!(std::fs::canonicalize(d).unwrap(), std::fs::canonicalize(&dir).unwrap());
        }
        assert_eq!(split_dir_pattern(OsStr::new(r"C:\*.log")), Some((PathBuf::from(r"C:\"), "*.log".into())));
        assert_eq!(split_dir_pattern(OsStr::new("*.log")), None, "no directory part");
        assert_eq!(split_dir_pattern(OsStr::new(r"Z:\no\such\folder\*.log")), None, "the directory does not exist");
    }

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("lsplus").chain(args.iter().copied()))
    }

    #[test]
    fn parses_short_flags_and_values() {
        let cli = parse(&["-r", "-t", "f,d", "--ext", "rs,toml", "--size", "-1G", "-H", "-1", "C:\\", "foo"]).unwrap();
        assert!(cli.recursive && cli.human && cli.one_per_line);
        assert_eq!(cli.types, [EntryType::File, EntryType::Dir]);
        assert_eq!(cli.ext, ["rs", "toml"]);
        assert_eq!(cli.size, Some(SizeFilter::AtMost(1 << 30)));
        assert_eq!(cli.path, Some("C:\\".into()));
        assert_eq!(cli.pattern.as_deref(), Some("foo"));
    }

    #[test]
    fn rejects_conflicts_and_bad_values() {
        assert!(parse(&["--json", "--csv"]).is_err());
        assert!(parse(&["-l", "-0"]).is_err());
        assert!(parse(&["-g", "-e", "x"]).is_err());
        assert!(parse(&["--size", "10M"]).is_err());
        assert!(parse(&["-t", "x"]).is_err());
        assert!(parse(&["--sort", "color"]).is_err());
        assert!(parse(&["a", "b", "c"]).is_err());
    }

    #[test]
    fn long_type_names_are_aliases() {
        let cli = parse(&["-t", "file", "--type", "link"]).unwrap();
        assert_eq!(cli.types, [EntryType::File, EntryType::Link]);
    }
}
