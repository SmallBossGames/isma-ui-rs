//! External tool integration (Kotlin module `external-services`): tool path
//! resolution, the LISMA compiler CLI adapter, the simulation runner CLI
//! adapter, the streaming run handle and the simulation facade.

pub mod active;
pub mod compiler;
pub mod dtos;
pub mod facade;
pub mod launcher;
pub mod lsp;
pub mod lsp_manager;
pub mod lsp_transport;
pub mod runner;

use std::{fmt, io};

/// A CLI tool failed outside its documented contract: an unexpected exit
/// code or a launch failure (Kotlin `CliToolException`).
#[derive(Debug)]
pub struct CliToolError {
    tool_name: String,
    exit_code: i32,
    stderr: String,
}

impl CliToolError {
    pub fn new(tool_name: impl Into<String>, exit_code: i32, stderr: impl Into<String>) -> Self {
        Self {
            tool_name: tool_name.into(),
            exit_code,
            stderr: stderr.into(),
        }
    }

    pub fn tool_name(&self) -> &str {
        &self.tool_name
    }

    pub fn exit_code(&self) -> i32 {
        self.exit_code
    }

    pub fn stderr(&self) -> &str {
        &self.stderr
    }
}

impl fmt::Display for CliToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} exited with code {}: {}",
            self.tool_name, self.exit_code, self.stderr
        )
    }
}

impl std::error::Error for CliToolError {}

/// Any failure of the external-tool layer.
#[derive(Debug)]
pub enum ToolError {
    Io(io::Error),
    Cli(CliToolError),
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "external tool IO error: {error}"),
            Self::Cli(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ToolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Cli(error) => Some(error),
        }
    }
}

impl From<io::Error> for ToolError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<CliToolError> for ToolError {
    fn from(value: CliToolError) -> Self {
        Self::Cli(value)
    }
}
