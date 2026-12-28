//! Paths that Move and Delete refuse, so that a harmful operation is not one click away.
//! The match works on the text of the path. It does not touch the file system.

/// The parts of a path in lower case, after the cleanup. `None` for an empty path.
pub fn components(path: &str) -> Option<Vec<String>> {
    let text = path.replace('/', "\\");
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    let (unc, rest) = match text.strip_prefix(r"\\") {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let mut parts: Vec<String> = rest.split('\\').filter(|p| !p.is_empty()).map(str::to_lowercase).collect();
    if parts.is_empty() {
        return None;
    }
    if unc {
        parts.insert(0, r"\\".to_string());
    }
    Some(parts)
}

/// `true` for `X:` as the only part.
fn is_drive_root(parts: &[String]) -> bool {
    matches!(parts, [only] if only.len() == 2 && only.ends_with(':') && only.as_bytes()[0].is_ascii_alphabetic())
}

/// The notices for the system folders that the defaults cannot protect: the variable is unset
/// or is not an absolute path.
pub fn default_notices(var: impl Fn(&str) -> Option<String>) -> Vec<String> {
    [("SystemRoot", "the Windows folder"), ("ProgramData", "ProgramData")]
        .into_iter()
        .filter(|(name, _)| !var(name).is_some_and(|v| std::path::Path::new(&v).is_absolute()))
        .map(|(name, what)| format!("{name} is not set or is not an absolute path: {what} is not protected"))
        .collect()
}

/// The folders of `restricted_trees` in `gui.json` for a missing key: the Windows folder and
/// `ProgramData`.
pub fn default_trees(var: impl Fn(&str) -> Option<String>) -> Vec<String> {
    trees_of(&["SystemRoot", "ProgramData"], var)
}

/// The defaults of the first version, with the Program Files folders. That version wrote them
/// to `gui.json`: a file that has exactly this list did not change the defaults.
pub fn first_default_trees(var: impl Fn(&str) -> Option<String>) -> Vec<String> {
    trees_of(&["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData"], var)
}

fn trees_of(names: &[&str], var: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let mut trees: Vec<String> = Vec::new();
    for &name in names {
        let Some(value) = var(name).filter(|v| !v.is_empty()) else {
            continue;
        };
        if !trees.iter().any(|t| components(t) == components(&value)) {
            trees.push(value);
        }
    }
    trees
}

/// The entries of `restricted_entries` in `gui.json` for a missing key: the folder of the users
/// and the profile of the user. Only the entries themselves are restricted, not what is inside.
pub fn default_entries(var: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let mut entries: Vec<String> = Vec::new();
    if let Some(drive) = var("SystemDrive").filter(|v| !v.is_empty()) {
        entries.push(format!(r"{}\Users", drive.trim_end_matches(['\\', '/'])));
    }
    if let Some(profile) = var("USERPROFILE").filter(|v| !v.is_empty()) {
        if !entries.iter().any(|e| components(e) == components(&profile)) {
            entries.push(profile);
        }
    }
    entries
}

/// The reading of the environment for the defaults.
pub fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

pub struct Restricted {
    /// A folder and everything inside it. The text is for messages.
    trees: Vec<(Vec<String>, String)>,
    /// Only the entry itself.
    entries: Vec<(Vec<String>, String)>,
}

impl Restricted {
    pub fn new(trees: &[String], entries: &[String]) -> Self {
        let read = |list: &[String]| list.iter().filter_map(|p| components(p).map(|c| (c, p.clone()))).collect();
        Self { trees: read(trees), entries: read(entries) }
    }

    /// The restricted path that stops Move and Delete of `path`, or `None` when it is free.
    pub fn source_block(&self, path: &str) -> Option<String> {
        let parts = components(path)?;
        if is_drive_root(&parts) {
            return Some(path.to_string());
        }
        let tree = self.trees.iter().find(|(tree, _)| parts.starts_with(tree)).map(|(_, text)| text);
        let entry = self.entries.iter().find(|(entry, _)| *entry == parts).map(|(_, text)| text);
        if let Some(text) = tree.or(entry) {
            return Some(text.clone());
        }
        // A folder that holds a restricted path would take it along.
        let inside = self.trees.iter().chain(&self.entries).find(|(restricted, _)| restricted.starts_with(&parts));
        inside.map(|(_, text)| format!("{text} (inside this folder)"))
    }

    /// The restricted tree that holds the destination folder `path`, or `None`. A drive root and
    /// a folder that is only an entry of the list are allowed as a destination.
    pub fn destination_block(&self, path: &str) -> Option<String> {
        let parts = components(path)?;
        self.trees.iter().find(|(tree, _)| parts.starts_with(tree)).map(|(_, text)| text.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> Restricted {
        Restricted::new(
            &[r"C:\Windows".into(), r"C:\Program Files".into(), r"C:\ProgramData".into()],
            &[r"C:\Users".into(), r"C:\Users\Admin".into()],
        )
    }

    #[test]
    fn a_tree_and_everything_inside_it_is_blocked() {
        let r = list();
        assert_eq!(r.source_block(r"C:\Windows").as_deref(), Some(r"C:\Windows"), "the tree itself");
        assert_eq!(r.source_block(r"C:\Windows\System32\cmd.exe").as_deref(), Some(r"C:\Windows"));
        assert!(r.source_block(r"C:\Program Files\App\a.dll").is_some());
    }

    #[test]
    fn a_sibling_with_the_same_prefix_is_not_blocked() {
        let r = list();
        assert!(r.source_block(r"C:\Windows.old").is_none());
        assert!(r.source_block(r"C:\WindowsApps\x.exe").is_none());
        assert!(r.source_block(r"C:\Program Files (x86)\x").is_none(), "not in this list");
        assert!(r.source_block(r"D:\Windows").is_none(), "another drive");
    }

    #[test]
    fn case_slashes_prefix_and_trailing_separator_do_not_matter() {
        let r = list();
        assert!(r.source_block(r"c:\WINDOWS\system32").is_some());
        assert!(r.source_block("C:/Windows/System32").is_some());
        assert!(r.source_block(r"\\?\C:\Windows\x").is_some());
        assert!(r.source_block(r"C:\Windows\").is_some());
        assert!(r.source_block(r"C:\Windows\\x").is_some(), "a double separator");
        let r = Restricted::new(&[r"c:/windows/".into()], &[]);
        assert!(r.source_block(r"C:\Windows\x").is_some(), "the list is normalized too");
    }

    #[test]
    fn a_drive_root_is_always_blocked_as_a_source() {
        let r = Restricted::new(&[], &[]);
        for root in [r"C:\", "C:", "d:/", r"\\?\E:\"] {
            assert!(r.source_block(root).is_some(), "{root}");
        }
        assert!(r.source_block(r"C:\data").is_none());
    }

    #[test]
    fn an_entry_is_blocked_but_not_what_is_inside_it() {
        let r = list();
        assert_eq!(r.source_block(r"C:\Users").as_deref(), Some(r"C:\Users"));
        assert!(r.source_block(r"c:\users\admin").is_some());
        assert!(r.source_block(r"C:\Users\Admin\notes.txt").is_none());
        assert!(r.source_block(r"C:\Users\Other").is_none());
        assert!(r.source_block(r"C:\Users\Administrator").is_none());
    }

    #[test]
    fn empty_lists_restrict_nothing_but_the_drive_root() {
        let r = Restricted::new(&[], &[]);
        assert!(r.source_block(r"C:\Windows\x").is_none());
        assert!(r.destination_block(r"C:\Windows").is_none());
        assert!(r.source_block("").is_none());
        let blank = Restricted::new(&["".into(), "  ".into()], &["".into()]);
        assert!(blank.source_block(r"C:\x").is_none(), "an empty item must not match everything");
    }

    #[test]
    fn a_destination_is_refused_only_inside_a_tree() {
        let r = list();
        assert!(r.destination_block(r"C:\Windows").is_some(), "the tree itself");
        assert!(r.destination_block(r"C:\Windows\Temp").is_some());
        assert!(r.destination_block(r"C:\").is_none(), "a drive root is allowed");
        assert!(r.destination_block(r"C:\Users").is_none(), "an entry is not a tree");
        assert!(r.destination_block(r"C:\Windows.old").is_none());
        assert!(r.destination_block(r"D:\Backup").is_none());
    }

    #[test]
    fn unc_paths_keep_their_server_and_share() {
        let r = Restricted::new(&[r"\\srv\share\sys".into()], &[]);
        assert!(r.source_block(r"\\srv\share\sys\a").is_some());
        assert!(r.source_block(r"\\srv\share\other").is_none());
        assert!(r.source_block(r"C:\srv\share\sys\a").is_none(), "not a UNC path");
    }

    fn vars(name: &str) -> Option<String> {
        match name {
            "SystemRoot" => Some(r"C:\Windows".into()),
            "ProgramFiles" => Some(r"C:\Program Files".into()),
            "ProgramW6432" => Some(r"c:\program files\".into()),
            "ProgramData" => Some(r"C:\ProgramData".into()),
            "SystemDrive" => Some("C:".into()),
            "USERPROFILE" => Some(r"C:\Users\Admin".into()),
            _ => None,
        }
    }

    #[test]
    fn a_folder_that_holds_a_restricted_tree_or_entry_is_blocked() {
        let r = Restricted::new(&[r"D:\Projetos\Keep".into()], &[r"E:\Home\Admin".into()]);
        for parent in [r"D:\Projetos", r"d:/projetos/", r"D:\Projetos\Keep"] {
            assert!(r.source_block(parent).unwrap().contains(r"D:\Projetos\Keep"), "{parent}");
        }
        let deep = Restricted::new(&[r"D:\a\b\c\Keep".into()], &[]);
        assert!(deep.source_block(r"D:\a").unwrap().contains(r"D:\a\b\c\Keep"), "a grandparent");
        assert!(r.source_block(r"E:\Home").unwrap().contains(r"E:\Home\Admin"), "the parent of an entry");
        for free in [r"D:\Projetos\Keep2", r"D:\Projetos\Kee", r"D:\Proj", r"D:\Other", r"E:\Hom"] {
            assert!(r.source_block(free).is_none(), "{free}");
        }
        assert!(r.destination_block(r"D:\Projetos").is_none(), "a Move into the parent stays allowed");
    }

    #[test]
    fn the_notices_name_each_unset_or_relative_system_variable() {
        assert!(default_notices(vars).is_empty());
        let notices = default_notices(|n| (n == "SystemRoot").then(|| r"C:\Windows".to_string()));
        assert_eq!(notices.len(), 1);
        assert!(notices[0].starts_with("ProgramData "));
        let relative = default_notices(|n| Some(if n == "ProgramData" { "ProgramData".into() } else { r"C:\x".to_string() }));
        assert_eq!(relative.len(), 1);
        assert!(relative[0].starts_with("ProgramData "));
        assert!(default_notices(|n| (n != "SystemRoot").then(|| r"C:\x".to_string()))[0].contains("Windows folder"));
    }

    #[test]
    fn the_defaults_skip_unset_variables_and_duplicates() {
        assert_eq!(default_trees(vars), [r"C:\Windows", r"C:\ProgramData"], "Program Files is not restricted");
        assert_eq!(first_default_trees(vars), [r"C:\Windows", r"C:\Program Files", r"C:\ProgramData"]);
        assert_eq!(default_entries(vars), [r"C:\Users", r"C:\Users\Admin"]);
        assert!(default_trees(|_| None).is_empty() && default_entries(|_| None).is_empty());
        assert_eq!(default_entries(|n| (n == "SystemDrive").then(|| r"D:\".to_string())), [r"D:\Users"]);
    }
}
