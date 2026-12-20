//! Data transfer types for the external CLI tools (Kotlin
//! `ru.isma.next.external.dtos`).

use std::{fmt, path::PathBuf};

use serde::{Deserialize, Serialize};

/// The simulation backend that renders and runs a compiled model — the
/// user-selectable dual-backend switch of the native-runner initiative.
///
/// The JVM backend is the frozen default: a `.class` artifact run by the
/// JVM runner. The native backend emits a Model-ABI-v1 cdylib
/// (`lisma-compiler-cli --target native`) run by `simulation-runner-native`,
/// which speaks the identical runner CLI and stdout protocol. Artifacts are
/// not interchangeable across backends: switching recompiles the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SimulationBackend {
    /// The frozen default: `.class` artifact, JVM runner.
    #[default]
    Jvm,
    /// Model-ABI-v1 cdylib artifact, native runner.
    Native,
}

impl SimulationBackend {
    /// The value the config layer and the compiler CLI use: `jvm`/`native`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Jvm => "jvm",
            Self::Native => "native",
        }
    }

    /// The extension of this backend's compiled-model artifacts: `class`
    /// for the JVM backend, the platform shared-library extension
    /// (`so`/`dylib`/`dll`) for the native cdylib.
    pub fn artifact_extension(self) -> &'static str {
        match self {
            Self::Jvm => "class",
            Self::Native => std::env::consts::DLL_EXTENSION,
        }
    }
}

impl fmt::Display for SimulationBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One compiler diagnostic (Kotlin `CompilationErrorDto`). Row/col of -1
/// mean the error has no source position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompilationError {
    pub row: i32,
    pub column: i32,
    pub message: String,
}

/// The outcome of a LISMA compilation: either the compiled model bytes
/// (success) or the diagnostics (failure).
#[derive(Debug, Clone, PartialEq)]
pub enum CompilationOutcome {
    Success { compiled_model: Vec<u8> },
    Failed { errors: Vec<CompilationError> },
}

/// Parameters of one simulation run (Kotlin `RunSimulationParams`).
#[derive(Debug, Clone, PartialEq)]
pub struct RunSimulationParams {
    pub start_time: f64,
    pub end_time: f64,
    pub initial_step: f64,
    pub method_name: String,
    pub accuracy: f64,
    pub is_accuracy_in_use: bool,
    pub is_stability_control_in_use: bool,
    /// The backend the model was compiled for; selects the runner tool.
    pub backend: SimulationBackend,
    pub compiled_model_id: String,
    pub event_detection_gamma: Option<f64>,
    pub event_detection_low_border: Option<f64>,
}

/// A simulation result cached on disk with its column names (Kotlin
/// `CachedSimulationResult`).
#[derive(Debug, Clone, PartialEq)]
pub struct CachedSimulationResult {
    pub file: PathBuf,
    pub column_names: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompileResult {
    /// Local path of the compiled model artifact (`.class` for the JVM
    /// backend, a platform shared library for the native one); the
    /// empty-string sentinel means the compilation failed and only
    /// [`Self::errors`] carries the outcome.
    pub model_id: String,
    pub errors: Vec<CompilationError>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ValidationResult {
    pub errors: Vec<CompilationError>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The backend's wire values and artifact naming: the serde form is the
    /// lowercase config/CLI spelling, the default is the frozen JVM backend.
    #[test]
    fn backend_values_round_trip() {
        assert_eq!(
            serde_json::to_string(&SimulationBackend::Jvm).unwrap(),
            "\"jvm\""
        );
        assert_eq!(
            serde_json::to_string(&SimulationBackend::Native).unwrap(),
            "\"native\""
        );
        assert_eq!(
            serde_json::from_str::<SimulationBackend>("\"native\"").unwrap(),
            SimulationBackend::Native
        );
        assert_eq!(
            serde_json::from_str::<SimulationBackend>("\"jvm\"").unwrap(),
            SimulationBackend::Jvm
        );
        assert_eq!(SimulationBackend::default(), SimulationBackend::Jvm);
        assert_eq!(SimulationBackend::Native.to_string(), "native");
        assert_eq!(SimulationBackend::Jvm.artifact_extension(), "class");
        assert_eq!(
            SimulationBackend::Native.artifact_extension(),
            std::env::consts::DLL_EXTENSION
        );
    }
}
