//! The settings file `%LOCALAPPDATA%\lsplus\gui.json`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::query::PatternMode;
use crate::restricted::{default_entries, default_trees, env_var, first_default_trees};

pub const DEFAULT_HOTKEY: &str = "Ctrl+Alt+Space";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// A drive root or a folder. `None` until the first start picks a drive.
    pub scope: Option<String>,
    pub mode: PatternMode,
    pub hotkey: String,
    /// Folders that Move and Delete refuse, with everything inside them. A missing key gives the
    /// system folders. An empty list means no such restriction.
    pub restricted_trees: Vec<String>,
    /// Entries that Move and Delete refuse, without what is inside them.
    pub restricted_entries: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            scope: None,
            mode: PatternMode::default(),
            hotkey: DEFAULT_HOTKEY.to_string(),
            restricted_trees: default_trees(env_var),
            restricted_entries: default_entries(env_var),
        }
    }
}

/// The result of reading the settings.
#[derive(Debug)]
pub struct Loaded {
    pub config: Config,
    /// Where `save` writes. `None` when `LOCALAPPDATA` is not set.
    pub path: Option<PathBuf>,
    /// Why the defaults are in use, when they are.
    pub message: Option<String>,
}

fn path_in(local_app_data: &Path) -> PathBuf {
    local_app_data.join("lsplus").join("gui.json")
}

/// The lock file of the running instance, next to the settings file.
pub fn lock_path() -> Option<PathBuf> {
    let dir = std::env::var_os("LOCALAPPDATA").filter(|d| !d.is_empty())?;
    Some(path_in(Path::new(&dir)).with_file_name("gui.lock"))
}

/// Reads the settings from `LOCALAPPDATA`.
pub fn open() -> Loaded {
    load_with(std::env::var_os("LOCALAPPDATA"))
}

fn load_with(local_app_data: Option<OsString>) -> Loaded {
    let Some(dir) = local_app_data.filter(|d| !d.is_empty()) else {
        return Loaded {
            config: Config::default(),
            path: None,
            message: Some("LOCALAPPDATA is not set: using the default settings and not saving them".into()),
        };
    };
    let path = path_in(Path::new(&dir));
    let (config, message) = match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(config) => (without_first_defaults(config, env_var), None),
            Err(e) => (Config::default(), Some(format!("Settings file is damaged ({e}): using the defaults"))),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            (Config::default(), Some("No settings file yet: using the defaults".into()))
        }
        Err(e) => (Config::default(), Some(format!("Cannot read the settings file ({e}): using the defaults"))),
    };
    Loaded { config, path: Some(path), message }
}

/// A file of the first version holds the old default folders, with Program Files. They become
/// the defaults of this version. A list that the user changed stays as it is.
fn without_first_defaults(mut config: Config, var: impl Fn(&str) -> Option<String> + Copy) -> Config {
    if config.restricted_trees == first_default_trees(var) {
        config.restricted_trees = default_trees(var);
    }
    config
}

impl Config {
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        }
        let text = serde_json::to_string_pretty(self).context("cannot encode the settings")?;
        std::fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lsplus-gui-config-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = temp_dir("round");
        let loaded = load_with(Some(dir.clone().into_os_string()));
        let path = loaded.path.clone().unwrap();
        assert_eq!(path, dir.join("lsplus").join("gui.json"));
        let config = Config {
            scope: Some(r"D:\Projetos".into()),
            mode: PatternMode::Regex,
            hotkey: "Ctrl+Shift+F".into(),
            restricted_trees: vec![r"D:\Keep".into()],
            restricted_entries: Vec::new(),
        };
        config.save(&path).unwrap();
        let again = load_with(Some(dir.clone().into_os_string()));
        assert_eq!(again.config, config);
        assert!(again.message.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_file_gives_the_defaults_and_a_message() {
        let dir = temp_dir("missing");
        let loaded = load_with(Some(dir.clone().into_os_string()));
        assert_eq!(loaded.config, Config::default());
        assert!(loaded.message.unwrap().contains("No settings file"));
        assert!(loaded.path.is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_damaged_file_gives_the_defaults_and_a_message() {
        for (name, text) in [("syntax", "{ not json"), ("type", r#"{"mode": 5}"#), ("mode", r#"{"mode": "fuzzy"}"#)] {
            let dir = temp_dir(name);
            let path = path_in(&dir);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            let loaded = load_with(Some(dir.clone().into_os_string()));
            assert_eq!(loaded.config, Config::default(), "{name}");
            assert!(loaded.message.unwrap().contains("damaged"), "{name}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_partial_file_keeps_its_values_and_defaults_the_rest() {
        let dir = temp_dir("partial");
        let path = path_in(&dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"scope": "C:\\"}"#).unwrap();
        let loaded = load_with(Some(dir.clone().into_os_string()));
        assert_eq!(loaded.config.scope.as_deref(), Some(r"C:\"));
        assert_eq!(loaded.config.hotkey, DEFAULT_HOTKEY);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn load_text(name: &str, text: &str) -> Config {
        let dir = temp_dir(name);
        let path = path_in(&dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        let loaded = load_with(Some(dir.clone().into_os_string()));
        assert!(loaded.message.is_none(), "{:?}", loaded.message);
        std::fs::remove_dir_all(dir).unwrap();
        loaded.config
    }

    #[test]
    fn missing_restricted_keys_give_the_defaults() {
        let config = load_text("restricted-missing", r#"{"scope": "C:\\"}"#);
        assert_eq!(config.restricted_trees, default_trees(env_var));
        assert_eq!(config.restricted_entries, default_entries(env_var));
        // An old file can set one key: the other one still gets its default.
        let config = load_text("restricted-one", r#"{"restricted_trees": ["D:\\Keep"]}"#);
        assert_eq!(config.restricted_trees, [r"D:\Keep"]);
        assert_eq!(config.restricted_entries, default_entries(env_var));
    }

    #[test]
    fn the_first_default_folders_become_the_new_defaults_and_a_changed_list_stays() {
        let var = |n: &str| match n {
            "SystemRoot" => Some(r"C:\Windows".to_string()),
            "ProgramFiles" => Some(r"C:\Program Files".to_string()),
            "ProgramData" => Some(r"C:\ProgramData".to_string()),
            _ => None,
        };
        let with = |trees: &[&str]| Config { restricted_trees: trees.iter().map(|t| t.to_string()).collect(), ..Config::default() };
        let old = without_first_defaults(with(&[r"C:\Windows", r"C:\Program Files", r"C:\ProgramData"]), var);
        assert_eq!(old.restricted_trees, [r"C:\Windows", r"C:\ProgramData"]);
        let changed = with(&[r"C:\Windows", r"C:\Program Files", r"C:\ProgramData", r"D:\Keep"]);
        assert_eq!(without_first_defaults(changed.clone(), var), changed);
        let only = with(&[r"C:\Program Files"]);
        assert_eq!(without_first_defaults(only.clone(), var), only);
    }

    #[test]
    fn empty_restricted_lists_stay_empty() {
        let config = load_text("restricted-empty", r#"{"restricted_trees": [], "restricted_entries": []}"#);
        assert!(config.restricted_trees.is_empty() && config.restricted_entries.is_empty());
    }

    #[test]
    fn no_local_app_data_gives_the_defaults_and_no_save_path() {
        for value in [None, Some(OsString::new())] {
            let loaded = load_with(value);
            assert_eq!(loaded.config, Config::default());
            assert!(loaded.path.is_none());
            assert!(loaded.message.unwrap().contains("LOCALAPPDATA"));
        }
    }

    #[test]
    fn saving_to_an_unwritable_path_is_an_error() {
        let dir = temp_dir("blocked");
        let file = dir.join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(Config::default().save(&file.join("sub").join("gui.json")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
