//! Data transfer types for the external CLI tools (Kotlin
//! `ru.isma.next.external.dtos`).

use std::path::PathBuf;

use crate::external::backends::BackendSpec;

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
    /// The backend the model was compiled for: its compiler args produced
    /// the artifact, its runner tool runs it.
    pub backend: BackendSpec,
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
