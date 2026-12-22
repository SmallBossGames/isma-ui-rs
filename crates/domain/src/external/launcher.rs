//! CLI tool path resolution and process launch (Kotlin `cli/CliLauncher.kt`,
//! `cli/CliToolLaunchers.kt`, `cli/CliWorkDir.kt`).
//!
//! The reference resolves each tool path from an environment variable or a
//! JVM system property; this port resolves from the environment variable
//! only. The environment-versus-file precedence (`./isma.local.toml` and the
//! README's config layers) is the app's: see `crates/app/src/config.rs`.

use std::{
    fmt,
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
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

/// The grace period before hard-killing an unresponsive child, mirroring
/// the reference's `CliProcess` two-second grace.
pub(crate) const GRACEFUL_EXIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Best-effort signal delivery via the `kill` utility, as the reference does.
fn send_signal(pid: u32, signal: &str) {
    let _ = Command::new("kill")
        .arg(format!("-{signal}"))
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Terminates a child process: SIGTERM, a poll for the grace period, then a
/// hard kill as a fallback (Kotlin `CliProcess.terminate`). The reference's
/// hard kill is native (`destroyForcibly`); the `kill` utility is
/// best-effort only, so fall back to the native kill — a failed signal must
/// never strand the child.
pub(crate) fn terminate_child(child: &mut Child, pid: u32) {
    send_signal(pid, "TERM");
    let deadline = Instant::now() + GRACEFUL_EXIT_TIMEOUT;
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Drains a child pipe on a background thread so a chatty tool cannot
/// deadlock the parent, decoding the captured bytes with `decode`. The
/// handle yields the decoded value, or the type's default if the thread
/// panicked.
pub(crate) fn capture_pipe<R, T>(
    mut reader: R,
    decode: impl FnOnce(Vec<u8>) -> T + Send + 'static,
) -> JoinHandle<T>
where
    R: Read + Send + 'static,
    T: Send + 'static + Default,
{
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        decode(buf)
    })
}

/// The environment variable for any tool key: `ISMA_` plus the key
/// uppercased (`compiler` -> `ISMA_COMPILER`, `runner_wasm` ->
/// `ISMA_RUNNER_WASM`). The variable always wins over the file layers.
pub fn tool_env_var(key: &str) -> String {
    format!("ISMA_{}", key.to_ascii_uppercase())
}

/// A configured external CLI tool: a resolved path.
#[derive(Debug, Clone)]
pub struct CliLauncher {
    path: PathBuf,
}

/// A tool path (or a whole configuration aspect) could not be resolved.
#[derive(Debug)]
pub struct ToolConfigError {
    tool_name: String,
    env_var: String,
    message: Option<String>,
}

impl fmt::Display for ToolConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.message {
            Some(message) => f.write_str(message),
            None => write!(
                f,
                "Cannot resolve {} path. Set {} or the {} config key.",
                self.tool_name, self.env_var, self.tool_name
            ),
        }
    }
}

impl ToolConfigError {
    /// For callers that resolve from more than the environment alone.
    pub fn new(tool_name: &str, env_var: &str) -> Self {
        Self {
            tool_name: tool_name.to_string(),
            env_var: env_var.to_string(),
            message: None,
        }
    }

    /// For configuration problems that are not a single missing tool path
    /// (e.g. no backend declared at all): the message as-is.
    pub fn custom(message: impl Into<String>) -> Self {
        Self {
            tool_name: String::new(),
            env_var: String::new(),
            message: Some(message.into()),
        }
    }
}

impl std::error::Error for ToolConfigError {}

impl CliLauncher {
    /// Builds a launcher with an explicit path, e.g. from resolved config.
    pub fn with_path(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A human-readable tool name for error messages: the resolved file's
    /// name (`simulation-runner-native`), else the path as given.
    pub fn display_name(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.to_string_lossy().into_owned())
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
/// `CliWorkDir.root`). Compiled model artifacts (each backend's artifact
/// extension) and simulation results live here.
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
