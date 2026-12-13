//! Core simulation data models (Kotlin `ru.isma.next.domain.models`).

/// Progress of a running simulation, in model time units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SimulationProgress {
    pub start_time: f64,
    pub end_time: f64,
    pub current_time: f64,
}

/// Wall-clock metrics of one simulation run (Kotlin `MetricData`; the
/// reference stores milliseconds as `Long`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MetricData {
    pub start_time: i64,
    pub end_time: i64,
}

impl MetricData {
    /// Elapsed simulation time.
    pub fn simulation_time(&self) -> i64 {
        self.end_time - self.start_time
    }
}

/// One row of the error list (Kotlin `ErrorInfo`): the diagnostic position
/// plus the blueprint fragment the offending line belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorInfo {
    pub row: i32,
    pub position: i32,
    pub fragment_name: String,
    pub message: String,
}

/// Column header metadata of an ISMA binary result file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimulationMetadata {
    pub column_names: Vec<String>,
}

/// One integration step's result row (Kotlin `SimulationPoint`).
///
/// The reference kept the right-hand sides in an opaque `rhs[2]` array —
/// slot 0 the DE parts (the `f<i>` columns), slot 1 the AE parts (the `AE_`
/// columns); named fields here carry the same data. Note the reference's
/// `equals` compares `x`, `yForDe` and `rhs[1]` only; this port compares all
/// fields.
#[derive(Debug, Clone, PartialEq)]
pub struct SimulationPoint {
    /// TIME column (row position 0).
    pub x: f64,
    /// DE values followed by AE values (row positions `1..1+de_count+ae_count`).
    pub y_for_de: Vec<f64>,
    /// Right-hand sides of the differential equations (the `f<i>` columns).
    pub rhs_de: Vec<f64>,
    /// Right-hand sides of the algebraic equations (the `AE_` columns).
    pub rhs_ae: Vec<f64>,
}
