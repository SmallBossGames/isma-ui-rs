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

/// Environment variable for each config key: `ISMA_` plus the key uppercased
/// (`compiler` -> `ISMA_COMPILER`). The variable always wins over the file.
pub const COMPILER_ENV: &str = "ISMA_COMPILER";
pub const RUNNER_ENV: &str = "ISMA_RUNNER";
pub const GRIN_ENV: &str = "ISMA_GRIN";
pub const LSP_ENV: &str = "ISMA_LSP";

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
            "Cannot resolve {} path. Set {} or the {} config key.",
            self.tool_name, self.env_var, self.tool_name
        )
    }
}

impl ToolConfigError {
    /// For callers that resolve from more than the environment alone.
    pub fn new(tool_name: &str, env_var: &str) -> Self {
        Self {
            tool_name: tool_name.to_string(),
            env_var: env_var.to_string(),
        }
    }
}

impl std::error::Error for ToolConfigError {}

impl CliLauncher {
    /// Builds a launcher with an explicit path, e.g. from resolved config.
    pub fn with_path(tool_name: &str, path: impl Into<PathBuf>) -> Self {
        Self {
            tool_name: tool_name.to_string(),
            path: path.into(),
        }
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

/// Deletes work-dir entries older than the cutoff and returns how many went.
/// The work dir holds per-run artifacts (compiled class files, streamed
/// results) that no UI can reach once a session ends; left alone they grow by
/// hundreds of megabytes per session and fill a tmpfs `/tmp`, which breaks
/// every later run with a mid-stream write failure.
pub fn prune_work_dir(older_than: Duration) -> usize {
    let Ok(dir) = work_dir() else {
        return 0;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let cutoff = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|now| now.as_secs().saturating_sub(older_than.as_secs()))
        .unwrap_or_default();
    let mut removed = 0;
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|when| when.duration_since(UNIX_EPOCH).ok())
            .is_some_and(|age| age.as_secs() < cutoff);
        // Directories are never removed: remove_file fails on them.
        if stale && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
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
