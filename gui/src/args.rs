//! The start arguments: `lsplus-gui [PATH] [PATTERN]`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// What the command line asks for.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StartArgs {
    /// The scope for this run. It is not saved.
    pub path: Option<PathBuf>,
    /// The text for the search field.
    pub pattern: Option<String>,
    /// Why an argument was not used.
    pub error: Option<String>,
}

/// Reads the arguments after the program name. With one argument, an existing directory is the
/// PATH and any other value is the PATTERN, as in the CLI. With two, the first must be a directory.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> StartArgs {
    let args: Vec<OsString> = args.into_iter().collect();
    let mut out = StartArgs::default();
    let split;
    let (path, pattern) = match args.as_slice() {
        [] => return out,
        [one] if Path::new(one).is_dir() => (Some(one), None),
        // `C:\*.log` is the directory `C:\` and the pattern `*.log`.
        [one] => match lsplus::cli::split_dir_pattern(one) {
            Some((dir, name)) => {
                split = (dir.into_os_string(), name);
                (Some(&split.0), Some(&split.1))
            }
            None => (None, Some(one)),
        },
        [path, pattern] => (Some(path), Some(pattern)),
        _ => {
            out.error = Some("Too many arguments: use lsplus-gui [PATH] [PATTERN]".into());
            return out;
        }
    };
    if let Some(path) = path {
        if Path::new(path).is_dir() {
            // The absolute form, so that the scope, the display and an elevated restart agree.
            match std::path::absolute(path) {
                Ok(absolute) => out.path = Some(absolute),
                Err(e) => out.error = Some(format!("Cannot read the path {}: {e}", Path::new(path).display())),
            }
        } else {
            out.error = Some(format!("{} is not a directory: using the saved scope", Path::new(path).display()));
        }
    }
    if let Some(pattern) = pattern {
        match pattern.to_str() {
            Some(text) => out.pattern = Some(text.to_string()),
            None => out.error = Some("The pattern is not valid Unicode".into()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> StartArgs {
        parse(args.iter().map(OsString::from))
    }

    fn dir() -> String {
        std::env::temp_dir().to_string_lossy().into_owned()
    }

    #[test]
    fn no_argument_changes_nothing() {
        assert_eq!(run(&[]), StartArgs::default());
    }

    #[test]
    fn one_existing_directory_is_the_path() {
        let d = dir();
        let a = run(&[&d]);
        assert_eq!(a.path, Some(std::path::absolute(&d).unwrap()));
        assert!(a.pattern.is_none() && a.error.is_none());
    }

    #[test]
    fn a_relative_path_becomes_absolute_without_a_verbatim_prefix() {
        let a = run(&[".", "needle"]);
        let path = a.path.unwrap();
        assert!(path.is_absolute());
        assert!(!path.to_string_lossy().starts_with(r"\\?\"), "no verbatim prefix: {}", path.display());
        assert_eq!(path, std::env::current_dir().unwrap());
    }

    #[test]
    fn one_other_value_is_the_pattern() {
        let a = run(&["report*.pdf"]);
        assert_eq!(a.pattern.as_deref(), Some("report*.pdf"));
        assert!(a.path.is_none() && a.error.is_none());
    }

    #[test]
    fn one_value_with_a_directory_part_is_path_and_pattern() {
        let d = dir();
        let a = run(&[&format!(r"{}\*.log", d.trim_end_matches('\\'))]);
        assert_eq!(a.path, Some(std::path::absolute(&d).unwrap()));
        assert_eq!(a.pattern.as_deref(), Some("*.log"));
        assert!(a.error.is_none());
    }

    #[test]
    fn two_values_are_path_then_pattern() {
        let d = dir();
        let a = run(&[&d, "needle"]);
        assert_eq!(a.path, Some(std::path::absolute(&d).unwrap()));
        assert_eq!(a.pattern.as_deref(), Some("needle"));
        assert!(a.error.is_none());
    }

    #[test]
    fn a_path_that_does_not_exist_is_an_error_and_the_pattern_stays() {
        let a = run(&["Z:\\no\\such\\folder", "needle"]);
        assert!(a.path.is_none());
        assert_eq!(a.pattern.as_deref(), Some("needle"));
        assert!(a.error.unwrap().contains("is not a directory"));
    }

    #[test]
    fn a_file_is_not_a_directory() {
        let file = std::env::temp_dir().join(format!("lsplus-gui-args-{}.txt", std::process::id()));
        std::fs::write(&file, "x").unwrap();
        let a = run(&[file.to_str().unwrap(), "needle"]);
        assert!(a.path.is_none() && a.error.is_some());
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn three_values_are_an_error() {
        let a = run(&["a", "b", "c"]);
        assert!(a.path.is_none() && a.pattern.is_none());
        assert!(a.error.unwrap().contains("Too many"));
    }
}
