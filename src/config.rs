//! Persistent GUI settings: last brightness and whether to restore it.
//!
//! Stored as JSON in `%APPDATA%\brightctl\config.json`. A missing or corrupt
//! file falls back to the default configuration, so a broken config can never
//! keep the GUI from starting.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// User-editable GUI settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// Last committed brightness percent (0..=100), if any was ever saved.
    pub brightness: Option<u8>,
    /// Apply `brightness` when the GUI starts.
    #[serde(default = "default_restore_on_start")]
    pub restore_on_start: bool,
    /// UI language: None/"ru" → Russian, "en" → English, unknown → Russian.
    #[serde(default)]
    pub language: Option<String>,
    /// Night mode: gamma-based warm filter, applied while true.
    #[serde(default)]
    pub night_mode: bool,
    /// Night mode filter strength, 0..=100 (0 = no tint).
    #[serde(default = "default_night_strength")]
    pub night_strength: u8,
}

fn default_restore_on_start() -> bool {
    true
}

fn default_night_strength() -> u8 {
    40
}

impl Default for Config {
    fn default() -> Self {
        Self {
            brightness: None,
            restore_on_start: default_restore_on_start(),
            language: None,
            night_mode: false,
            night_strength: default_night_strength(),
        }
    }
}

impl Config {
    /// Load from the default location; missing or corrupt files yield the
    /// default configuration.
    pub fn load() -> Self {
        Self::load_from(&config_path())
    }

    /// Save to the default location, creating parent directories as needed.
    pub fn save(&self) -> Result<(), String> {
        self.save_to(&config_path())
    }

    /// Load from an explicit path (used by tests and callers with their own
    /// storage policy).
    fn load_from(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Save to an explicit path (used by tests and callers with their own
    /// storage policy).
    fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("не удалось создать папку конфига: {e}"))?;
        }
        let data = serde_json::to_string_pretty(self)
            .map_err(|e| format!("не удалось сериализовать конфиг: {e}"))?;
        std::fs::write(path, data)
            .map_err(|e| format!("не удалось записать конфиг: {e}"))
    }
}

/// Default config file location: `%APPDATA%\brightctl\config.json`.
///
/// Falls back to the system temp directory when `%APPDATA%` is not set.
fn config_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("brightctl").join("config.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unique temp path so parallel test runs never collide.
    fn temp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "brightctl-test-config-{}-{tag}.json",
            std::process::id()
        ))
    }

    #[test]
    fn roundtrip_preserves_fields() {
        let path = temp_path("roundtrip");
        let cfg = Config {
            brightness: Some(73),
            restore_on_start: false,
            language: Some("en".to_owned()),
            night_mode: true,
            night_strength: 55,
        };
        cfg.save_to(&path).expect("save");
        let loaded = Config::load_from(&path);
        assert_eq!(loaded, cfg);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missing_file_yields_default() {
        let path = temp_path("missing-does-not-exist");
        let _ = std::fs::remove_file(&path);
        assert_eq!(Config::load_from(&path), Config::default());
        assert!(Config::default().restore_on_start);
        assert_eq!(Config::default().brightness, None);
        assert_eq!(Config::default().language, None);
        assert!(!Config::default().night_mode);
        assert_eq!(Config::default().night_strength, 40);
    }

    #[test]
    fn corrupt_file_yields_default() {
        let path = temp_path("corrupt");
        std::fs::write(&path, "{ not json ]").expect("write garbage");
        assert_eq!(Config::load_from(&path), Config::default());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missing_restore_field_defaults_to_true() {
        let path = temp_path("partial");
        std::fs::write(&path, r#"{ "brightness": 42 }"#).expect("write partial");
        let loaded = Config::load_from(&path);
        assert_eq!(loaded.brightness, Some(42));
        assert!(loaded.restore_on_start);
        let _ = std::fs::remove_file(&path);
    }

    /// A config written by an older build has no language/night fields;
    /// loading it must yield the new-field defaults, not an error.
    #[test]
    fn legacy_config_gets_new_field_defaults() {
        let path = temp_path("legacy");
        std::fs::write(
            &path,
            r#"{ "brightness": 55, "restore_on_start": true }"#,
        )
        .expect("write legacy config");
        let loaded = Config::load_from(&path);
        assert_eq!(loaded.brightness, Some(55));
        assert!(loaded.restore_on_start);
        assert_eq!(loaded.language, None); // None → Russian
        assert!(!loaded.night_mode);
        assert_eq!(loaded.night_strength, 40);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn save_creates_missing_directories() {
        let base = std::env::temp_dir().join(format!("brightctl-test-dirs-{}", std::process::id()));
        let path = base.join("nested").join("cfg.json");
        Config::default().save_to(&path).expect("save into new dir");
        assert!(path.is_file());
        let _ = std::fs::remove_dir_all(&base);
    }
}
