//! The rows that the user selected for a batch job, and the plan of that job.
//! The selection is keyed by the full path, not by row index: the rows move when the results
//! change or sort. It has no window and touches no file, so tests can drive it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use lsplus::filter::{entry_type, EntryType};
use lsplus::ntfs::meta::volume_serial_of_path;
use lsplus::ntfs::sys::file_op_supported;
use lsplus::ntfs::volume::strip_verbatim;
use lsplus::output::{human_size, Item};

use crate::restricted::{components, Restricted};

/// What the summary needs of a selected entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Member {
    attrs: u32,
    /// The size of a file. `None` for a folder, and for a file whose size is not loaded.
    size: Option<u64>,
}

impl Member {
    fn of(item: &Item) -> Self {
        Self { attrs: item.attrs, size: item.file_size() }
    }

    fn is_dir(&self) -> bool {
        entry_type(self.attrs) == EntryType::Dir
    }
}

#[derive(Debug, Default)]
pub struct Selection {
    /// Sorted by path, so that dialogs list the entries in a stable order.
    members: BTreeMap<String, Member>,
    /// The row where a Shift+click range starts.
    anchor: Option<usize>,
    /// "Select all" is in effect: each row that the worker sends later joins the selection.
    all: bool,
    /// Goes up with each change of the members, so that the summary text is built only then.
    revision: u64,
}

impl Selection {
    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    pub fn contains(&self, path: &str) -> bool {
        self.members.contains_key(path)
    }

    /// Drops all members and the anchor.
    pub fn clear(&mut self) {
        self.members.clear();
        self.anchor = None;
        self.all = false;
        self.revision += 1;
    }

    /// Ends "select all" and keeps the members.
    pub fn end_all(&mut self) {
        self.all = false;
    }

    /// A number that is different after each change of the members.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Starts "select all". The caller adds the rows that are loaded, and the later ones on arrival.
    pub fn begin_all(&mut self) {
        self.anchor = None;
        self.all = true;
    }

    /// `true` from "select all" until the next click or `clear`.
    pub fn is_all(&self) -> bool {
        self.all
    }

    /// The rows moved: a row index is no start for a range any more.
    pub fn forget_anchor(&mut self) {
        self.anchor = None;
    }

    pub fn len(&self) -> usize {
        self.members.len()
    }

    /// A plain click: the row becomes the only member, and the start of a range.
    pub fn select_only(&mut self, index: usize, item: &Item) {
        self.all = false;
        self.revision += 1;
        self.members.clear();
        self.add(item);
        self.anchor = Some(index);
    }

    /// The entry joins the selection.
    pub fn add(&mut self, item: &Item) {
        self.revision += 1;
        self.members.insert(item.path.clone(), Member::of(item));
    }

    /// A Ctrl+click: the row joins the selection, or leaves it. It becomes the start of a range.
    pub fn toggle(&mut self, index: usize, item: &Item) {
        self.all = false;
        self.revision += 1;
        if self.members.remove(&item.path).is_none() {
            self.members.insert(item.path.clone(), Member::of(item));
        }
        self.anchor = Some(index);
    }

    /// A Shift+click: the rows from the anchor to `index` become the selection. With `keep`
    /// (Ctrl is down) they join the members that are there. A row that is not loaded (`row`
    /// gives `None`) is skipped. Without an anchor, the range is only `index`.
    pub fn select_range<'a>(&mut self, index: usize, keep: bool, row: impl Fn(usize) -> Option<&'a Item>) {
        self.all = false;
        self.revision += 1;
        if !keep {
            self.members.clear();
        }
        let from = self.anchor.unwrap_or(index);
        for i in from.min(index)..=from.max(index) {
            if let Some(item) = row(i) {
                self.add(item);
            }
        }
        self.anchor.get_or_insert(index);
    }

    /// The path and the attributes of every member.
    pub fn entries(&self) -> Vec<(String, u32)> {
        self.members.iter().map(|(path, m)| (path.clone(), m.attrs)).collect()
    }

    /// How many members the list refuses for Move and Delete.
    pub fn restricted_count(&self, restricted: &Restricted) -> usize {
        self.members.keys().filter(|path| restricted.source_block(path).is_some()).count()
    }

    pub fn summary(&self) -> Summary {
        let mut summary = Summary { count: self.members.len(), ..Summary::default() };
        for member in self.members.values() {
            if member.is_dir() {
                summary.folders += 1;
                continue;
            }
            summary.files += 1;
            match member.size {
                Some(size) => summary.known_size += size,
                None => summary.unknown_sizes += 1,
            }
        }
        summary
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub count: usize,
    pub files: usize,
    pub folders: usize,
    /// The sum of the sizes that are loaded.
    pub known_size: u64,
    /// Files without a loaded size: the total is at least `known_size`.
    pub unknown_sizes: usize,
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

impl Summary {
    /// The text of the summary bar, for example "3 selected: 2 files, 1 folder, 4.0K".
    pub fn text(&self, restricted: usize) -> String {
        let mut text = format!(
            "{} selected: {}, {}",
            self.count,
            plural(self.files, "file", "files"),
            plural(self.folders, "folder", "folders")
        );
        if self.files > 0 {
            let at_least = if self.unknown_sizes > 0 { "at least " } else { "" };
            text.push_str(&format!(", {at_least}{}", human_size(self.known_size)));
        }
        if restricted > 0 {
            text.push_str(&format!(", {restricted} restricted"));
        }
        text
    }
}

/// The delete confirmation lists this many paths.
const PROMPT_PATHS: usize = 10;

/// What a batch job will act on, and what it leaves out.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub targets: Vec<PathBuf>,
    pub files: usize,
    pub folders: usize,
    pub restricted: usize,
    /// The path has U+FFFD: it shows a part of a name that is not valid Unicode.
    pub invalid_name: usize,
    /// `file_op_supported` refuses the path.
    pub unsupported: usize,
    /// Inside a folder that is a target: the folder already covers it.
    pub nested: usize,
}

impl Plan {
    /// Builds the plan from `(path, attributes)` pairs.
    pub fn build(entries: &[(String, u32)], restricted: &Restricted) -> Plan {
        let mut plan = Plan::default();
        let mut kept: Vec<(&str, u32)> = Vec::new();
        for (path, attrs) in entries {
            if restricted.source_block(path).is_some() {
                plan.restricted += 1;
            } else if path.contains(char::REPLACEMENT_CHARACTER) {
                plan.invalid_name += 1;
            } else if file_op_supported(std::path::Path::new(path)).is_err() {
                plan.unsupported += 1;
            } else {
                kept.push((path, *attrs));
            }
        }
        let folders: Vec<Vec<String>> =
            kept.iter().filter(|(_, attrs)| entry_type(*attrs) == EntryType::Dir).filter_map(|(path, _)| components(path)).collect();
        for (path, attrs) in kept {
            let parts = components(path).unwrap_or_default();
            if folders.iter().any(|folder| parts.len() > folder.len() && parts.starts_with(folder)) {
                plan.nested += 1;
                continue;
            }
            if entry_type(attrs) == EntryType::Dir {
                plan.folders += 1;
            } else {
                plan.files += 1;
            }
            plan.targets.push(PathBuf::from(path));
        }
        plan
    }

    /// The skipped entries by reason, for example "3 restricted, 1 unsupported name". `None` when
    /// nothing was skipped.
    pub fn skipped_text(&self) -> Option<String> {
        let reasons = [
            (self.restricted, "restricted"),
            (self.invalid_name, "name that is not valid Unicode"),
            (self.unsupported, "unsupported name"),
            (self.nested, "inside a selected folder"),
        ];
        let parts: Vec<String> = reasons.iter().filter(|(count, _)| *count > 0).map(|(count, why)| format!("{count} {why}")).collect();
        (!parts.is_empty()).then(|| parts.join(", "))
    }

    /// The text for the confirmation of a delete: the counts, the first paths and the skips.
    pub fn delete_prompt(&self) -> String {
        let counts = match (self.files, self.folders) {
            (files, 0) => plural(files, "file", "files"),
            (0, folders) => plural(folders, "folder", "folders"),
            (files, folders) => format!("{} and {}", plural(files, "file", "files"), plural(folders, "folder", "folders")),
        };
        let mut text = format!("Move {counts} to the Recycle Bin?");
        if self.folders > 0 {
            text.push_str("\nFolders go with all their contents.");
        }
        text.push('\n');
        for path in self.targets.iter().take(PROMPT_PATHS) {
            text.push_str(&format!("\n{}", path.display()));
        }
        if self.targets.len() > PROMPT_PATHS {
            text.push_str(&format!("\nand {} more", self.targets.len() - PROMPT_PATHS));
        }
        if let Some(skipped) = self.skipped_text() {
            text.push_str(&format!("\n\nSkipped: {skipped}"));
        }
        text
    }

    /// The message after the job, for example "Deleted 12 entries. Skipped: 3 restricted".
    pub fn done_text(&self, verb: &str) -> String {
        let mut text = format!("{verb} {}.", plural(self.targets.len(), "entry", "entries"));
        if let Some(skipped) = self.skipped_text() {
            text.push_str(&format!(" Skipped: {skipped}"));
        }
        text
    }

    /// The message for a job that failed. A batch can be half done, and the error names only one
    /// path, so the text says that.
    pub fn failed_text(&self, error: &str) -> String {
        if self.targets.len() > 1 {
            format!("The job of {} entries stopped with an error. Some entries may already be done. {error}", self.targets.len())
        } else {
            error.to_string()
        }
    }

    /// The real folder of `dest` for a Move. A link is followed, so that the checks see where the
    /// files go. The `Err` text says why the folder is refused.
    pub fn resolve_destination(&self, dest: &Path, restricted: &Restricted) -> Result<PathBuf, String> {
        // First the folder as the user picked it, against the targets as the search shows them.
        if let Some(problem) = self.destination_problem(&dest.to_string_lossy(), restricted) {
            return Err(problem);
        }
        let real = real_path(dest).map_err(|e| format!("Cannot resolve the destination {}: {e}", dest.display()))?;
        if let Some(problem) = self.destination_problem(&real, restricted) {
            return Err(problem);
        }
        // A mapped drive, a `subst` drive or a link gives a target a different text from the
        // real destination. So the real folder of each target is compared too.
        let parts = components(&real).ok_or_else(|| format!("Cannot use the destination {}", dest.display()))?;
        let serial = |path: &str| volume_serial_of_path(Path::new(path)).map_err(|e| e.to_string());
        for target in &self.targets {
            let real_target = real_path(target).map_err(|e| format!("Cannot resolve the entry {}: {e}", target.display()))?;
            if components(&real_target).is_some_and(|t| parts.starts_with(&t)) {
                return Err("The destination is one of the entries to move, or inside one".to_string());
            }
            if same_volume_by_another_root(&real, &real_target, &serial)? {
                return Err(format!(
                    "The destination and {} are on the same disk through different paths (for example a network share of a local folder). \
                     Use the same drive or share for both, or move the entry in Explorer.",
                    target.display()
                ));
            }
        }
        Ok(PathBuf::from(real))
    }

    /// Why `dest` is no destination for Move, or `None` when it is allowed. A restricted tree,
    /// and a target or the inside of a target, are refused.
    pub fn destination_problem(&self, dest: &str, restricted: &Restricted) -> Option<String> {
        if let Some(tree) = restricted.destination_block(dest) {
            return Some(format!("The destination is restricted: {tree}"));
        }
        let parts = components(dest)?;
        let covered = self.targets.iter().any(|t| components(&t.to_string_lossy()).is_some_and(|target| parts.starts_with(&target)));
        covered.then(|| "The destination is one of the entries to move, or inside one".to_string())
    }
}

/// A resolved path without its verbatim prefix: `\\?\C:\x` gives `C:\x`, and `\\?\UNC\srv\share`
/// gives `\\srv\share`. The shell does not read the prefix, so a network folder needs this form.
fn plain_path(path: &str) -> String {
    match path.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => strip_verbatim(path).to_string(),
    }
}

/// The drive or the share of a plain path, in lower case: `c:` or `\\srv\share`.
fn path_root(path: &str) -> Option<String> {
    match Path::new(path).components().next() {
        Some(std::path::Component::Prefix(prefix)) => Some(prefix.as_os_str().to_string_lossy().to_lowercase()),
        _ => None,
    }
}

/// `true` when two real paths have different roots but are on one volume. Windows does not
/// resolve a network share to its local disk, so the path texts cannot show then if `dest` is
/// inside `target`. With the same root, the text compare is sufficient and no volume is read.
fn same_volume_by_another_root(dest: &str, target: &str, serial: &dyn Fn(&str) -> Result<u32, String>) -> Result<bool, String> {
    if path_root(dest).is_some_and(|root| Some(root) == path_root(target)) {
        return Ok(false);
    }
    Ok(serial(dest)? == serial(target)?)
}

/// The real path of `path`, with links and drive mappings followed, in the plain form.
fn real_path(path: &Path) -> std::io::Result<String> {
    Ok(plain_path(&std::fs::canonicalize(path)?.to_string_lossy()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_destination_inside_a_target_is_refused_also_through_a_different_path_text() {
        let base = std::env::temp_dir().join(format!("lsplus-gui-alias-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (real, alias) = (base.join("real"), base.join("alias"));
        std::fs::create_dir_all(real.join(r"proj\sub")).unwrap();
        std::fs::create_dir_all(real.join("other")).unwrap();
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&alias).arg(&real).output().unwrap();
        assert!(made.status.success(), "{made:?}");
        let r = Restricted::new(&[], &[]);

        // The target has the alias text, as a mapped drive gives it. The destination has the real text.
        let plan = Plan { targets: vec![alias.join("proj")], ..Plan::default() };
        assert!(plan.destination_problem(&real.join(r"proj\sub").to_string_lossy(), &r).is_none(), "the text check misses it");
        assert!(plan.resolve_destination(&real.join(r"proj\sub"), &r).unwrap_err().contains("inside one"));
        assert!(plan.resolve_destination(&real.join("proj"), &r).unwrap_err().contains("inside one"), "the target itself");
        assert!(plan.resolve_destination(&real.join("other"), &r).is_ok(), "a sibling is allowed");

        // The reverse: the target has the real text and the destination has the alias text.
        let plan = Plan { targets: vec![real.join("proj")], ..Plan::default() };
        assert!(plan.resolve_destination(&alias.join(r"proj\sub"), &r).unwrap_err().contains("inside one"));

        // A target that cannot be resolved refuses the move.
        let plan = Plan { targets: vec![real.join("gone")], ..Plan::default() };
        assert!(plan.resolve_destination(&real.join("other"), &r).unwrap_err().contains("Cannot resolve the entry"));

        std::fs::remove_dir(&alias).unwrap();
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn one_volume_through_two_roots_is_found_by_its_serial() {
        let serial = |path: &str| -> Result<u32, String> {
            match path {
                p if p.starts_with(r"D:\") || p.starts_with(r"\\thispc\data") => Ok(7),
                p if p.starts_with(r"E:\") || p.starts_with(r"\\nas\") => Ok(9),
                _ => Err(format!("no volume for {p}", p = path)),
            }
        };
        let no_read = |path: &str| -> Result<u32, String> { panic!("the same root needs no volume read: {path}") };
        // A share of a local folder: the target is above the root of the share.
        assert_eq!(same_volume_by_another_root(r"\\thispc\data\x", r"D:\stuff", &serial), Ok(true));
        assert_eq!(same_volume_by_another_root(r"D:\data\proj\sub", r"\\thispc\data\proj", &serial), Ok(true), "the reverse");
        assert_eq!(same_volume_by_another_root(r"\\nas\b\x", r"\\nas\a\proj", &serial), Ok(true), "two shares of one volume");
        assert_eq!(same_volume_by_another_root(r"E:\backup", r"D:\data\proj", &serial), Ok(false), "two volumes");
        assert_eq!(same_volume_by_another_root(r"\\nas\a\x", r"D:\data\proj", &serial), Ok(false));
        assert_eq!(same_volume_by_another_root(r"D:\backup", r"d:\data\proj", &no_read), Ok(false), "one drive, any case");
        assert_eq!(same_volume_by_another_root(r"\\NAS\a\x", r"\\nas\A\proj", &no_read), Ok(false), "one share, any case");
        assert!(same_volume_by_another_root(r"Q:\x", r"D:\data", &serial).is_err(), "an unknown volume is an error");
        assert!(same_volume_by_another_root(r"D:\x", r"Q:\data", &serial).is_err());
    }

    /// Needs the administrative share of the temp drive (`\\localhost\C$`). Without it, the
    /// share cannot be read and the move is refused for that reason: both results refuse.
    #[test]
    fn a_destination_on_a_share_of_the_same_disk_is_refused() {
        let base = std::env::temp_dir().join(format!("lsplus-gui-share-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join(r"proj\sub")).unwrap();
        let local = real_path(&base).unwrap();
        let (drive, rest) = local.split_at(1);
        let share = PathBuf::from(format!(r"\\localhost\{drive}${}", rest.strip_prefix(':').unwrap()));
        let r = Restricted::new(&[], &[]);
        let plan = Plan { targets: vec![base.join("proj")], ..Plan::default() };
        let refused = plan.resolve_destination(&share.join(r"proj\sub"), &r).unwrap_err();
        if share.is_dir() {
            assert!(refused.contains("same disk through different paths"), "{refused}");
        } else {
            assert!(refused.contains("Cannot resolve the destination"), "{refused}");
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_resolved_path_loses_its_verbatim_prefix() {
        assert_eq!(plain_path(r"\\?\C:\data\x"), r"C:\data\x");
        assert_eq!(plain_path(r"\\?\UNC\srv\share\Backup"), r"\\srv\share\Backup", "a network folder");
        assert_eq!(plain_path(r"\\srv\share"), r"\\srv\share");
        assert_eq!(plain_path(r"D:\x"), r"D:\x");
        // The shell accepts the plain network form and refuses the verbatim one.
        assert!(lsplus::ntfs::sys::file_op_supported(Path::new(&plain_path(r"\\?\UNC\srv\share\Backup"))).is_ok());
        assert!(lsplus::ntfs::sys::file_op_supported(Path::new(r"\\?\UNC\srv\share\Backup")).is_err());
    }

    use lsplus::index::attr;
    use lsplus::ntfs::meta::FileMeta;

    use super::*;

    fn file(path: &str, size: Option<u64>) -> Item {
        Item::new(path.to_string(), attr::ARCHIVE, size.map(|size| FileMeta { size, mtime: 1 }))
    }

    fn dir(path: &str) -> Item {
        Item::new(path.to_string(), attr::DIRECTORY, None)
    }

    fn rows() -> Vec<Option<Item>> {
        vec![Some(file(r"C:\d\a.txt", Some(10))), Some(file(r"C:\d\b.txt", Some(20))), None, Some(dir(r"C:\d\sub")), Some(file(r"C:\d\e.txt", None))]
    }

    fn paths(s: &Selection) -> Vec<String> {
        s.entries().into_iter().map(|(p, _)| p).collect()
    }

    #[test]
    fn a_ctrl_click_toggles_a_row_by_path() {
        let rows = rows();
        let mut s = Selection::default();
        let a = rows[0].as_ref().unwrap();
        s.toggle(0, a);
        assert!(s.contains(r"C:\d\a.txt") && !s.is_empty());
        s.toggle(0, a);
        assert!(!s.contains(r"C:\d\a.txt") && s.is_empty(), "the second click removes it");
        // The same path at another row index is the same member.
        s.toggle(0, a);
        s.toggle(7, a);
        assert!(s.is_empty());
    }

    #[test]
    fn a_plain_click_leaves_only_that_row() {
        let rows = rows();
        let get = |i: usize| rows.get(i).and_then(Option::as_ref);
        let mut s = Selection::default();
        s.toggle(0, rows[0].as_ref().unwrap());
        s.toggle(1, rows[1].as_ref().unwrap());
        s.select_only(3, rows[3].as_ref().unwrap());
        assert_eq!((paths(&s), s.len()), (vec![r"C:\d\sub".to_string()], 1));
        s.select_only(3, rows[3].as_ref().unwrap());
        assert_eq!(s.len(), 1, "a second click (a double-click) keeps the row");
        // The row is the start of the next range.
        s.select_range(4, false, get);
        assert_eq!(paths(&s), [r"C:\d\e.txt", r"C:\d\sub"]);
    }

    #[test]
    fn a_range_adds_the_loaded_rows_and_skips_the_row_that_is_not_loaded() {
        let rows = rows();
        let get = |i: usize| rows.get(i).and_then(Option::as_ref);
        let mut s = Selection::default();
        s.toggle(0, rows[0].as_ref().unwrap());
        s.select_range(4, false, get);
        assert_eq!(paths(&s), [r"C:\d\a.txt", r"C:\d\b.txt", r"C:\d\e.txt", r"C:\d\sub"], "row 2 is not loaded");
        // A range upwards works too.
        let mut up = Selection::default();
        up.toggle(4, rows[4].as_ref().unwrap());
        up.select_range(1, false, get);
        assert_eq!(paths(&up), [r"C:\d\b.txt", r"C:\d\e.txt", r"C:\d\sub"]);
        // A new range from the same anchor replaces the old one. With `keep`, it adds.
        up.select_range(3, false, get);
        assert_eq!(paths(&up), [r"C:\d\e.txt", r"C:\d\sub"]);
        up.select_range(0, true, get);
        assert_eq!(up.len(), 4);
    }

    #[test]
    fn a_range_without_an_anchor_selects_the_clicked_row_only() {
        let rows = rows();
        let get = |i: usize| rows.get(i).and_then(Option::as_ref);
        let mut s = Selection::default();
        s.select_range(1, false, get);
        assert_eq!(paths(&s), [r"C:\d\b.txt"]);
        let mut forgot = Selection::default();
        forgot.toggle(0, rows[0].as_ref().unwrap());
        forgot.forget_anchor();
        forgot.select_range(1, true, get);
        assert_eq!(paths(&forgot), [r"C:\d\a.txt", r"C:\d\b.txt"], "the old member stays, no range");
    }

    #[test]
    fn select_all_ends_with_the_next_click_or_clear() {
        let rows = rows();
        let a = rows[0].as_ref().unwrap();
        let get = |i: usize| rows.get(i).and_then(Option::as_ref);
        let mut s = Selection::default();
        s.toggle(0, a);
        s.begin_all();
        s.add(rows[1].as_ref().unwrap());
        assert!(s.is_all() && s.len() == 2, "the members stay and new ones join");
        s.select_range(3, true, get);
        assert!(!s.is_all() && s.len() == 3, "begin_all drops the anchor: the range is one row");
        for end in 0..4 {
            s.begin_all();
            match end {
                0 => s.toggle(0, a),
                1 => s.select_only(0, a),
                2 => s.select_range(0, true, get),
                _ => s.clear(),
            }
            assert!(!s.is_all(), "case {end}");
        }
    }

    #[test]
    fn each_change_of_the_members_gives_a_new_revision() {
        let rows = rows();
        let a = rows[0].as_ref().unwrap();
        let get = |i: usize| rows.get(i).and_then(Option::as_ref);
        let mut s = Selection::default();
        let mut seen = vec![s.revision()];
        let mut step = |s: &mut Selection, change: &dyn Fn(&mut Selection)| {
            change(s);
            assert!(!seen.contains(&s.revision()));
            seen.push(s.revision());
        };
        step(&mut s, &|s| s.toggle(0, a));
        step(&mut s, &|s| s.toggle(0, a));
        step(&mut s, &|s| s.select_only(0, a));
        step(&mut s, &|s| s.add(rows[1].as_ref().unwrap()));
        step(&mut s, &|s| s.select_range(4, false, get));
        step(&mut s, &|s| s.clear());
        let before = s.revision();
        s.begin_all();
        s.end_all();
        s.forget_anchor();
        assert_eq!(s.revision(), before, "no member changed");
    }

    #[test]
    fn clear_drops_the_members_and_the_anchor() {
        let rows = rows();
        let get = |i: usize| rows.get(i).and_then(Option::as_ref);
        let mut s = Selection::default();
        s.toggle(0, rows[0].as_ref().unwrap());
        s.clear();
        assert!(s.is_empty());
        s.select_range(1, false, get);
        assert_eq!(paths(&s), [r"C:\d\b.txt"], "no range from the old anchor");
    }

    #[test]
    fn the_summary_counts_files_folders_and_sizes() {
        let rows = rows();
        let mut s = Selection::default();
        for (i, row) in rows.iter().enumerate() {
            if let Some(item) = row {
                if i != 4 {
                    s.toggle(i, item);
                }
            }
        }
        let summary = s.summary();
        assert_eq!(summary, Summary { count: 3, files: 2, folders: 1, known_size: 30, unknown_sizes: 0 });
        assert_eq!(summary.text(0), "3 selected: 2 files, 1 folder, 30B");
        assert_eq!(summary.text(2), "3 selected: 2 files, 1 folder, 30B, 2 restricted");
    }

    #[test]
    fn an_unknown_size_makes_the_total_at_least() {
        let rows = rows();
        let mut s = Selection::default();
        s.toggle(0, rows[0].as_ref().unwrap());
        s.toggle(4, rows[4].as_ref().unwrap());
        let summary = s.summary();
        assert_eq!((summary.known_size, summary.unknown_sizes), (10, 1));
        assert_eq!(summary.text(0), "2 selected: 2 files, 0 folders, at least 10B");
    }

    #[test]
    fn folders_have_no_size_and_the_text_says_one_file_and_one_folder() {
        let mut s = Selection::default();
        s.toggle(0, &dir(r"C:\x"));
        assert_eq!(s.summary().text(0), "1 selected: 0 files, 1 folder", "no size for folders only");
        s.toggle(1, &file(r"C:\y.txt", Some(2048)));
        assert_eq!(s.summary().text(0), "2 selected: 1 file, 1 folder, 2.0K");
    }

    #[test]
    fn the_restricted_count_uses_the_list() {
        let list = Restricted::new(&[r"C:\Windows".into()], &[]);
        let mut s = Selection::default();
        s.toggle(0, &file(r"C:\Windows\a.dll", Some(1)));
        s.toggle(1, &file(r"C:\Windows.old\a.dll", Some(1)));
        assert_eq!(s.restricted_count(&list), 1);
    }

    fn entry(path: &str, attrs: u32) -> (String, u32) {
        (path.to_string(), attrs)
    }

    fn list() -> Restricted {
        Restricted::new(&[r"C:\Windows".into()], &[r"C:\Users".into()])
    }

    #[test]
    fn the_plan_keeps_plain_entries_and_counts_files_and_folders() {
        let plan = Plan::build(&[entry(r"C:\d\a.txt", 0), entry(r"C:\d\sub", attr::DIRECTORY)], &list());
        assert_eq!(plan.targets, [PathBuf::from(r"C:\d\a.txt"), PathBuf::from(r"C:\d\sub")]);
        assert_eq!((plan.files, plan.folders), (1, 1));
        assert_eq!(plan.skipped_text(), None);
    }

    #[test]
    fn the_plan_skips_restricted_entries() {
        let plan = Plan::build(&[entry(r"C:\Windows\x.dll", 0), entry(r"C:\Users", attr::DIRECTORY), entry(r"C:\ok.txt", 0)], &list());
        assert_eq!(plan.targets, [PathBuf::from(r"C:\ok.txt")]);
        assert_eq!(plan.restricted, 2);
        assert_eq!(plan.skipped_text().as_deref(), Some("2 restricted"));
    }

    #[test]
    fn the_plan_skips_names_that_are_not_valid_unicode_and_unsupported_names() {
        let lossy = "C:\\d\\\u{FFFD}x.txt";
        let plan = Plan::build(&[entry(lossy, 0), entry(r"C:\d\dot.", 0), entry(r"relative.txt", 0), entry(r"C:\d\ok.txt", 0)], &list());
        assert_eq!(plan.targets, [PathBuf::from(r"C:\d\ok.txt")]);
        assert_eq!((plan.invalid_name, plan.unsupported), (1, 2));
        assert_eq!(plan.skipped_text().as_deref(), Some("1 name that is not valid Unicode, 2 unsupported name"));
    }

    #[test]
    fn the_plan_skips_an_entry_inside_a_selected_folder() {
        let plan = Plan::build(
            &[
                entry(r"C:\a", attr::DIRECTORY),
                entry(r"C:\a\b\c.txt", 0),
                entry(r"C:\A\b", attr::DIRECTORY),
                entry(r"C:\ab.txt", 0),
                entry(r"C:\a2", attr::DIRECTORY),
            ],
            &list(),
        );
        assert_eq!(plan.targets, [PathBuf::from(r"C:\a"), PathBuf::from(r"C:\ab.txt"), PathBuf::from(r"C:\a2")]);
        assert_eq!(plan.nested, 2, "also with another case");
        assert_eq!((plan.files, plan.folders), (1, 2));
    }

    #[test]
    fn a_name_that_starts_like_a_selected_folder_is_not_nested() {
        let plan = Plan::build(&[entry(r"C:\a\b", attr::DIRECTORY), entry(r"C:\a\bc", 0), entry(r"C:\a\bc\d", attr::DIRECTORY)], &list());
        assert_eq!(plan.nested, 0);
        assert_eq!(plan.targets.len(), 3);
    }

    #[test]
    fn a_skipped_folder_does_not_cover_its_content() {
        // The folder is skipped, so it covers nothing. Its file is skipped for its own reason.
        let plan = Plan::build(&[entry(r"C:\d\dot.", attr::DIRECTORY), entry(r"C:\d\dot.\x.txt", 0)], &list());
        assert!(plan.targets.is_empty());
        assert_eq!((plan.unsupported, plan.nested), (2, 0));
    }

    #[test]
    fn a_link_to_a_folder_does_not_cover_what_is_under_its_path() {
        let link = attr::DIRECTORY | attr::REPARSE_POINT;
        let plan = Plan::build(&[entry(r"C:\l", link), entry(r"C:\l\x.txt", 0)], &list());
        assert_eq!(plan.nested, 0, "the link moves, not what it points to");
        assert_eq!((plan.files, plan.folders), (2, 0));
    }

    #[test]
    fn a_plan_with_every_entry_skipped_has_no_target() {
        let plan = Plan::build(&[entry(r"C:\Windows", attr::DIRECTORY), entry(r"C:\Users", attr::DIRECTORY)], &list());
        assert!(plan.targets.is_empty());
        assert_eq!(plan.skipped_text().as_deref(), Some("2 restricted"));
        assert!(Plan::build(&[], &list()).targets.is_empty());
    }

    #[test]
    fn a_destination_cannot_be_restricted_a_target_or_inside_a_target() {
        let r = list();
        let plan = Plan::build(&[entry(r"C:\a\b", attr::DIRECTORY), entry(r"C:\a\f.txt", 0)], &r);
        assert!(plan.destination_problem(r"C:\Windows\Temp", &r).unwrap().contains("restricted"));
        assert!(plan.destination_problem(r"C:\a\b", &r).is_some(), "a target");
        assert!(plan.destination_problem(r"c:\A\B\deep", &r).is_some(), "inside a target");
        assert!(plan.destination_problem(r"C:\a\bc", &r).is_none(), "a sibling with the same prefix");
        assert!(plan.destination_problem(r"C:\a", &r).is_none(), "the parent is allowed");
        assert!(plan.destination_problem(r"C:\", &r).is_none(), "a drive root is allowed");
        assert!(plan.destination_problem(r"D:\Backup", &r).is_none());
    }

    #[test]
    fn the_plan_skips_a_folder_that_holds_a_restricted_tree() {
        let r = Restricted::new(&[r"D:\Projetos\Keep".into()], &[]);
        let plan = Plan::build(&[entry(r"D:\Projetos", attr::DIRECTORY), entry(r"D:\Projetos\Keep2", attr::DIRECTORY)], &r);
        assert_eq!(plan.targets, [PathBuf::from(r"D:\Projetos\Keep2")]);
        assert_eq!(plan.restricted, 1);
    }

    #[test]
    fn a_batch_error_says_that_some_entries_may_be_done() {
        let one = Plan::build(&[entry(r"C:\a", 0)], &list());
        assert_eq!(one.failed_text("access is denied"), "access is denied");
        let many = Plan::build(&[entry(r"C:\a", 0), entry(r"C:\b", 0)], &list());
        let text = many.failed_text("access is denied");
        assert!(text.contains("2 entries") && text.contains("may already be done") && text.ends_with("access is denied"), "{text}");
    }

    #[test]
    fn a_link_destination_is_checked_by_its_real_folder() {
        let base = std::env::temp_dir().join(format!("lsplus-gui-dest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (keep, free, link) = (base.join("keep"), base.join("free"), base.join("link"));
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::create_dir_all(&free).unwrap();
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&keep).output().unwrap();
        assert!(made.status.success(), "{made:?}");
        let keep_real = strip_verbatim(&std::fs::canonicalize(&keep).unwrap().to_string_lossy()).to_string();
        let r = Restricted::new(&[keep_real], &[]);
        let source = base.join("f.txt");
        std::fs::write(&source, "x").unwrap();
        let plan = Plan::build(&[entry(&source.to_string_lossy(), 0)], &r);
        assert_eq!(plan.targets, std::slice::from_ref(&source));
        assert!(plan.destination_problem(&link.to_string_lossy(), &r).is_none(), "the text check misses the link");
        assert!(plan.resolve_destination(&link, &r).unwrap_err().contains("restricted"));
        let real = plan.resolve_destination(&free, &r).unwrap();
        assert!(!real.to_string_lossy().starts_with(r"\\?\"), "{real:?}");
        assert!(plan.resolve_destination(&base.join("missing"), &r).unwrap_err().contains("Cannot resolve"));
        let _ = std::fs::remove_dir(&link);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn the_delete_prompt_counts_lists_ten_paths_and_names_the_skips() {
        let mut entries: Vec<(String, u32)> = (0..12).map(|i| entry(&format!(r"C:\d\f{i:02}.txt"), 0)).collect();
        entries.push(entry(r"C:\d\sub", attr::DIRECTORY));
        entries.push(entry(r"C:\Windows\x.dll", 0));
        let prompt = Plan::build(&entries, &list()).delete_prompt();
        assert!(prompt.starts_with("Move 12 files and 1 folder to the Recycle Bin?"), "{prompt}");
        assert!(prompt.contains("with all their contents"));
        assert_eq!(prompt.matches(".txt").count(), 10, "ten paths");
        assert!(prompt.contains("and 3 more") && prompt.ends_with("Skipped: 1 restricted"), "{prompt}");
        let one = Plan::build(&[entry(r"C:\d\a.txt", 0)], &list()).delete_prompt();
        assert!(one.starts_with("Move 1 file to the Recycle Bin?") && !one.contains("contents") && !one.contains("more"), "{one}");
    }

    #[test]
    fn the_result_text_gives_the_count_and_the_skips() {
        let entries = [entry(r"C:\a.txt", 0), entry(r"C:\Windows\x", 0), entry(r"C:\Users", 0), entry(r"C:\d\dot.", 0)];
        let plan = Plan::build(&entries, &list());
        assert_eq!(plan.done_text("Deleted"), "Deleted 1 entry. Skipped: 2 restricted, 1 unsupported name");
        let plain = Plan::build(&[entry(r"C:\a", 0), entry(r"C:\b", 0)], &list());
        assert_eq!(plain.done_text("Moved"), "Moved 2 entries.");
    }
}
