//! Project file conventions (Kotlin `constants/FileExtensions.kt` and
//! `services/project/ProjectFileService`).

use std::path::Path;

pub const LEGACY_EXTENSION: &str = "im";
pub const TEXT_EXTENSION: &str = "im2";
pub const BLUEPRINT_EXTENSION: &str = "iscm2";
pub const SIMULATION_PARAMETERS_FILE: &str = "*.params.json";
pub const SIMULATION_RESULTS_FILE: &str = "*.csv";
pub const APPLICATION_PREFERENCES_FILE: &str = "preferences.json";

/// The reference's rejection message for legacy `*.im` projects.
pub const LEGACY_PROJECT_MESSAGE: &str =
    "Legacy .im files are no longer supported. Please convert to .isma format first.";

/// The project file kind by extension.
///
/// The reference matches extensions by substring (a quirk of
/// `"*.im".contains(extension)`, which even classifies a `.m` file as
/// legacy); this port matches exactly — the file pickers only offer the
/// three known kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectKind {
    /// Legacy `*.im` — rejected with [`LEGACY_PROJECT_MESSAGE`].
    Legacy,
    /// Plain LISMA text `*.im2`.
    Text,
    /// Blueprint statechart `*.iscm2`.
    Blueprint,
}

pub fn detect_kind(path: &Path) -> Option<ProjectKind> {
    match path.extension().and_then(|extension| extension.to_str()) {
        Some(LEGACY_EXTENSION) => Some(ProjectKind::Legacy),
        Some(TEXT_EXTENSION) => Some(ProjectKind::Text),
        Some(BLUEPRINT_EXTENSION) => Some(ProjectKind::Blueprint),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_known_extensions() {
        assert_eq!(detect_kind(Path::new("model.im2")), Some(ProjectKind::Text));
        assert_eq!(
            detect_kind(Path::new("model.iscm2")),
            Some(ProjectKind::Blueprint)
        );
        assert_eq!(
            detect_kind(Path::new("model.im")),
            Some(ProjectKind::Legacy)
        );
        assert_eq!(detect_kind(Path::new("model.csv")), None);
        assert_eq!(detect_kind(Path::new("model")), None);
    }
}
