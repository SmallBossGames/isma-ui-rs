//! External tool integration (Kotlin module `external-services`): tool path
//! resolution, the LISMA compiler CLI adapter, the simulation runner CLI
//! adapter, the streaming run handle, the simulation facade and the
//! check-time native-path probe.
//!
//! Error handling is deliberately split: the CLI adapters report failures
//! through the typed [`errors::ToolError`], while the LSP layer is
//! best-effort and returns plain `io::Result`.

pub mod active;
pub mod compiler;
pub mod dtos;
pub mod errors;
pub mod facade;
pub mod launcher;
pub mod lsp;
pub mod lsp_manager;
pub mod lsp_transport;
pub mod native_probe;
pub mod runner;
