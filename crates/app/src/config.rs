//! User settings, stored as TOML in the OS config directory.

use std::path::{Path, PathBuf};

use bluesnap_platform::{Native, Platform};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Global shortcut that starts a capture, e.g. "Ctrl+Alt+A" or "Ctrl+Cmd+A".
    pub hotkey: String,
    /// Global shortcut that opens a new clean Editor window, e.g. "Ctrl+Alt+E" or "Ctrl+Cmd+E".
    /// Empty string disables the global shortcut.
    pub editor_hotkey: String,
    /// Folder the save dialog opens in. Defaults to the Pictures folder.
    pub save_dir: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey: Native::DEFAULT_HOTKEY.to_string(),
            editor_hotkey: Native::DEFAULT_EDITOR_HOTKEY.to_string(),
            save_dir: None,
        }
    }
}

impl Config {
    pub fn path() -> Option<PathBuf> {
        Some(dirs::config_dir()?.join("bluesnap").join("config.toml"))
    }

    /// Reads the config file, creating a commented default one on first run.
    /// Problems are logged and fall back to defaults so the app always starts.
    pub fn load() -> Self {
        let Some(path) = Self::path() else { return Self::default() };
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|e| {
                log::error!("invalid config {}: {e}", path.display());
                Self::default()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| {
                    std::fs::write(&path, Self::default_file())
                });
                match written {
                    Ok(()) => log::info!("wrote default config to {}", path.display()),
                    Err(e) => log::warn!("could not write {}: {e}", path.display()),
                }
                Self::default()
            }
            Err(e) => {
                log::error!("could not read {}: {e}", path.display());
                Self::default()
            }
        }
    }

    /// Update the two form fields while retaining comments and unrelated TOML keys.
    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path().ok_or_else(|| anyhow::anyhow!("No config directory available"))?;
        let source = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default_file(),
            Err(e) => return Err(e.into()),
        };
        let text = self.update_document(&source)?;
        bluesnap_core::atomic_file::write(&path, text.as_bytes())?;
        Ok(())
    }

    fn update_document(&self, source: &str) -> anyhow::Result<String> {
        let mut doc: toml_edit::DocumentMut = source.parse()?;
        if doc.get("hotkey").and_then(toml_edit::Item::as_str) != Some(&self.hotkey) {
            doc["hotkey"] = toml_edit::value(&self.hotkey);
        }
        if doc.get("editor_hotkey").and_then(toml_edit::Item::as_str) != Some(&self.editor_hotkey) {
            doc["editor_hotkey"] = toml_edit::value(&self.editor_hotkey);
        }
        if let Some(dir) = &self.save_dir {
            doc["save_dir"] = toml_edit::value(dir.to_str().ok_or_else(|| anyhow::anyhow!("Invalid folder path"))?);
        } else {
            doc.remove("save_dir");
        }
        Ok(doc.to_string())
    }

    fn default_file() -> String {
        format!(
            "# bluesnap settings. Restart bluesnap after editing.\n\
             \n\
             # Global shortcut that starts a capture. Modifiers: Ctrl, Alt (Option), Shift,\n\
             # Cmd (Super/Win). Keys: A-Z, 0-9, F1-F24, PrintScreen, ...\n\
             hotkey = \"{}\"\n\
             \n\
             # Global shortcut that opens a new clean editor window (set to \"\" to disable).\n\
             editor_hotkey = \"{}\"\n\
             \n\
             # Folder the save dialog starts in (defaults to your Pictures folder).\n\
             # save_dir = \"/path/to/folder\"\n",
            Native::DEFAULT_HOTKEY,
            Native::DEFAULT_EDITOR_HOTKEY,
        )
    }

    pub fn save_dir(&self) -> PathBuf {
        self.save_dir
            .as_deref()
            .map(expand_tilde)
            .or_else(dirs::picture_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."))
    }
}

fn expand_tilde(path: &Path) -> PathBuf {
    expand_tilde_with_home(path, dirs::home_dir().as_deref())
}

fn expand_tilde_with_home(path: &Path, home: Option<&Path>) -> PathBuf {
    let Some(home) = home else {
        return path.to_path_buf();
    };
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };
    if raw == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return if rest.is_empty() { home.to_path_buf() } else { home.join(rest) };
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_file_parses_to_defaults() {
        let parsed: Config = toml::from_str(&Config::default_file()).unwrap();
        assert_eq!(parsed.hotkey, Native::DEFAULT_HOTKEY);
        assert_eq!(parsed.editor_hotkey, Native::DEFAULT_EDITOR_HOTKEY);
        assert!(parsed.save_dir.is_none());
    }

    #[test]
    fn general_settings_round_trip_with_unrelated_keys_and_folder_reset() {
        let mut config = Config {
            hotkey: "Alt+F9".into(),
            editor_hotkey: "Ctrl+Alt+N".into(),
            save_dir: Some("my pictures".into()),
        };
        let updated = config.update_document("# custom settings\nother = 42\n").unwrap();
        assert!(updated.contains("# custom settings\nother = 42"));
        let parsed: Config = toml::from_str(&updated).unwrap();
        assert_eq!(parsed.hotkey, config.hotkey);
        assert_eq!(parsed.editor_hotkey, config.editor_hotkey);
        assert_eq!(parsed.save_dir, config.save_dir);
        config.save_dir = None;
        config.editor_hotkey.clear();
        let updated = config.update_document(&updated).unwrap();
        assert!(!updated.contains("save_dir"));
        let parsed2: Config = toml::from_str(&updated).unwrap();
        assert_eq!(parsed2.editor_hotkey, "");
        assert!(config.update_document("invalid = [").is_err());
    }

    #[test]
    fn save_dir_expands_leading_tilde() {
        let home = Path::new("/home/alice");
        assert_eq!(expand_tilde_with_home(Path::new("~"), Some(home)), home);
        assert_eq!(expand_tilde_with_home(Path::new("~/"), Some(home)), home);
        assert_eq!(expand_tilde_with_home(Path::new("~/Pictures/"), Some(home)), home.join("Pictures/"));
        assert_eq!(expand_tilde_with_home(Path::new("~\\Screenshots"), Some(home)), home.join("Screenshots"));
        assert_eq!(expand_tilde_with_home(Path::new("~bob/Pictures"), Some(home)), Path::new("~bob/Pictures"));
        assert_eq!(expand_tilde_with_home(Path::new("/tmp/shots"), Some(home)), Path::new("/tmp/shots"));
    }

    #[test]
    fn default_hotkey_is_valid() {
        assert!(Native::DEFAULT_HOTKEY.parse::<global_hotkey::hotkey::HotKey>().is_ok());
        assert!(Native::DEFAULT_EDITOR_HOTKEY.parse::<global_hotkey::hotkey::HotKey>().is_ok());
    }
}
