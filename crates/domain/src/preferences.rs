//! Application preferences: the `preferences.json` document (Kotlin
//! `PreferencesProvider` and its models). The app stores it in its XDG user
//! config directory (`~/.config/isma-ui-rs/`, see the app's `config.rs`);
//! the domain owns only the document's shape and its load/save.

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
/// matches the reference's serialization; the simulation backend is this
/// port's addition (the references have no native backend) and serializes
/// last as `simulationBackend`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Preferences {
    pub window_preferences: WindowPreferences,
    /// The JSON key is pinned explicitly so the wire shape cannot drift
    /// with struct-level renames; the round-trip test pins it.
    #[serde(rename = "defaultFilesPreferencesModel")]
    pub default_files_preferences_model: DefaultFilesPreferences,
    /// The simulation backend chosen in the settings panel: a backend id
    /// (any registered backend, e.g. `jvm`/`native` or a declared one);
    /// `None` when never set (the config layers and the `jvm` default
    /// apply). Plain strings keep old preference files loadable.
    pub simulation_backend: Option<String>,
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

    /// Writes the compact JSON document (Kotlin `store`). The `expect` is
    /// infallible by construction: every field is a JSON-representable
    /// value (finite window geometry, booleans, strings, the backend
    /// enum's two literals), so serialization cannot fail.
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
            simulation_backend: Some("native".to_string()),
        };
        preferences.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("{\"windowPreferences\":"));
        assert!(text.contains("\"isMaximized\":true"));
        assert!(text.contains("\"defaultFilesPreferencesModel\":{\"lastOpenedProjectPath\""));
        // The backend key follows the camelCase convention and the lowercase
        // value convention of the config layer / CLI.
        assert!(text.contains("\"simulationBackend\":\"native\""));

        assert_eq!(Preferences::load(&path), preferences);
    }

    /// A preferences file written before the backend existed (no key) loads
    /// with `None`, leaving the config layers and the default in charge.
    #[test]
    fn legacy_file_without_backend_loads_none() {
        let dir = crate::test_support::temp_dir("preferences-legacy");
        let path = dir.join("preferences.json");
        std::fs::write(
            &path,
            "{\"windowPreferences\":{\"height\":1.0},\"defaultFilesPreferencesModel\":{}}",
        )
        .unwrap();
        let preferences = Preferences::load(&path);
        assert_eq!(preferences.simulation_backend, None);
        assert_eq!(preferences.window_preferences.height, 1.0);
    }
}
