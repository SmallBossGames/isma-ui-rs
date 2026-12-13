//! Application preferences: the `preferences.json` document in the working
//! directory (Kotlin `PreferencesProvider` and its models).

use std::path::Path;

use serde::{Deserialize, Serialize};

/// Window geometry and maximized state (Kotlin `WindowPreferencesModel`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WindowPreferences {
    pub height: f64,
    pub width: f64,
    pub is_maximized: bool,
    pub x: f64,
    pub y: f64,
}

/// The last opened project paths (Kotlin `DefaultFilesPreferencesModel`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DefaultFilesPreferences {
    pub last_opened_project_path: Vec<String>,
}

/// The full preferences document (Kotlin `PreferencesModel`). Field order
/// matches the reference's serialization.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Preferences {
    pub window_preferences: WindowPreferences,
    pub default_files_preferences_model: DefaultFilesPreferences,
}

impl Preferences {
    /// Loads from `path`; a missing, unreadable or corrupt file yields the
    /// defaults (Kotlin `PreferencesProvider.load`).
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Writes the compact JSON document (Kotlin `store`).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        std::fs::write(
            path,
            serde_json::to_string(self).expect("preferences are serializable"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_yields_defaults() {
        let dir = crate::test_support::temp_dir("preferences-missing");
        let preferences = Preferences::load(&dir.join("preferences.json"));
        assert_eq!(preferences, Preferences::default());
    }

    #[test]
    fn corrupt_file_yields_defaults() {
        let dir = crate::test_support::temp_dir("preferences-corrupt");
        let path = dir.join("preferences.json");
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(Preferences::load(&path), Preferences::default());
    }

    #[test]
    fn save_load_round_trip_matches_reference_shape() {
        let dir = crate::test_support::temp_dir("preferences-round-trip");
        let path = dir.join("preferences.json");
        let preferences = Preferences {
            window_preferences: WindowPreferences {
                height: 1462.5,
                width: 2652.0,
                is_maximized: true,
                x: 0.0,
                y: 0.0,
            },
            default_files_preferences_model: DefaultFilesPreferences {
                last_opened_project_path: vec!["/home/u/proj.iscm2".to_string()],
            },
        };
        preferences.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("{\"windowPreferences\":"));
        assert!(text.contains("\"isMaximized\":true"));
        assert!(text.contains("\"defaultFilesPreferencesModel\":{\"lastOpenedProjectPath\""));

        assert_eq!(Preferences::load(&path), preferences);
    }
}
