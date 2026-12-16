//! ISMA domain: project model, language model, simulation results and the
//! data contracts for external tools (compiler CLI, simulation runner, LSP;
//! GrIn appears only as tool-path constants). Pure core — no UI dependencies.
//!
//! Ported from the reference apps (`isma-ui-javafx` modules `domain`,
//! `external-services`, and `isma-jvm-lib/exchange-format`).

#[cfg(test)]
mod test_support;

pub mod blueprint;
pub mod exchange;
pub mod external;
pub mod lisma_text;
pub mod models;
pub mod preferences;
pub mod project;
pub mod simulation_parameters;
