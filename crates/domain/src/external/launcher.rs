//! CLI tool path resolution and process launch (Kotlin `cli/CliLauncher.kt`,
//! `cli/CliToolLaunchers.kt`, `cli/CliWorkDir.kt`).
//!
//! The reference resolves each tool path from an environment variable or a
//! JVM system property; this port resolves from the environment variable
//! only (the bundle's `run-ui.sh` sets all four variables).

use std::{
    fmt,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Linux `ETXTBSY`: exec of a freshly written file can report "Text file
/// busy" while the write is still settling (seen under parallel test load).
const ETXTBSY: i32 = 26;

/// Spawns `command`, retrying once after a short pause when the kernel
/// reports `ETXTBSY`. Any other error is returned unchanged.
pub fn spawn_with_retry(command: &mut Command) -> std::io::Result<Child> {
    match command.spawn() {
        Err(error) if error.raw_os_error() == Some(ETXTBSY) => {
            thread::sleep(Duration::from_millis(50));
            command.spawn()
        }
        other => other,
    }
}

/// The environment variables the reference apps resolve tool paths from.
pub const COMPILER_ENV: &str = "ISMA_COMPILER_CLI";
pub const RUNNER_ENV: &str = "ISMA_RUNNER_CLI";
pub const GRIN_ENV: &str = "ISMA_GRIN_SCRIPT";
pub const LSP_ENV: &str = "ISMA_LSP_SCRIPT";

/// A configured external CLI tool: a resolved path plus its identity.
#[derive(Debug, Clone)]
pub struct CliLauncher {
    tool_name: String,
    path: PathBuf,
}

/// The tool path could not be resolved from the environment.
#[derive(Debug)]
pub struct ToolConfigError {
    tool_name: String,
    env_var: String,
}

impl fmt::Display for ToolConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Cannot resolve {} path. Set the {} environment variable.",
            self.tool_name, self.env_var
        )
    }
}

impl std::error::Error for ToolConfigError {}

impl CliLauncher {
    /// Resolves the tool path from `env_var`; blank or missing is an error.
    pub fn resolve(tool_name: &str, env_var: &str) -> Result<Self, ToolConfigError> {
        let value = std::env::var(env_var)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ToolConfigError {
                tool_name: tool_name.to_string(),
                env_var: env_var.to_string(),
            })?;
        Ok(Self::with_path(tool_name, value))
    }

    /// Builds a launcher with an explicit path (tests; the reference only
    /// resolves from the environment/system property).
    pub fn with_path(tool_name: &str, path: impl Into<PathBuf>) -> Self {
        Self {
            tool_name: tool_name.to_string(),
            path: path.into(),
        }
    }

    pub fn compiler() -> Result<Self, ToolConfigError> {
        Self::resolve("lisma-compiler-cli", COMPILER_ENV)
    }

    pub fn runner() -> Result<Self, ToolConfigError> {
        Self::resolve("simulation-runner-cli", RUNNER_ENV)
    }

    pub fn grin() -> Result<Self, ToolConfigError> {
        Self::resolve("grin", GRIN_ENV)
    }

    pub fn lsp() -> Result<Self, ToolConfigError> {
        Self::resolve("isma-lsp", LSP_ENV)
    }

    pub fn tool_name(&self) -> &str {
        &self.tool_name
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A command for this tool with the given arguments; stdio is the
    /// caller's choice.
    pub fn command(&self, args: &[String]) -> Command {
        let mut command = Command::new(&self.path);
        command.args(args);
        command
    }
}

/// The shared work directory for tool artifacts: `<tmp>/isma-ui` (Kotlin
/// `CliWorkDir.root`). Compiled `.class` models and simulation results live
/// here.
pub fn work_dir() -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join("isma-ui");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// A process-unique artifact suffix: the nanosecond clock plus a per-process
/// counter. The reference uses UUIDs; uniqueness is all that matters here.
pub fn unique_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}-{:x}", COUNTER.fetch_add(1, Ordering::Relaxed))
}
