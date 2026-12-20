//! Machine-local configuration for local development and e2e debugging: the
//! Rust counterpart of the Avalonia reference's `appsettings.json` plus the
//! gitignored `appsettings.Local.json`.
//!
//! Sources, later winning: `isma.toml` (committed base), `isma.local.toml`
//! (machine paths), each from the working directory and the user config
//! directory, then `--config PATH`; finally the `config` crate's environment
//! source, so every key also has an environment variable — `ISMA_` plus the
//! key uppercased (`compiler` -> `ISMA_COMPILER`).

use std::path::{Path, PathBuf};

use config::{Config, Environment, File};
use isma_domain::external::{
    dtos::SimulationBackend,
    launcher::{
        COMPILER_ENV, CliLauncher, GRIN_ENV, LSP_ENV, RUNNER_ENV, RUNNER_NATIVE_ENV,
        ToolConfigError,
    },
    native_probe,
};
use serde::Deserialize;

/// The tool paths plus the backend selection. Blank values count as unset.
#[derive(Debug, Clone, Default, Deserialize)]
struct Settings {
    pub compiler: Option<String>,
    pub runner: Option<String>,
    /// The native simulation runner (the `native` backend's twin of
    /// `runner`); optional — only the native backend needs it.
    pub runner_native: Option<String>,
    pub grin: Option<String>,
    pub lsp: Option<String>,
    /// `jvm` (default) or `native`; parsed leniently in `simulation_backend`.
    pub simulation_backend: Option<String>,
}

/// The external tools the configuration resolves.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Tool {
    Compiler,
    Runner,
    RunnerNative,
    Grin,
    Lsp,
}

impl Tool {
    const ALL: [Self; 5] = [
        Self::Compiler,
        Self::Runner,
        Self::RunnerNative,
        Self::Grin,
        Self::Lsp,
    ];

    /// The config key and report name of the tool.
    fn name(self) -> &'static str {
        match self {
            Self::Compiler => "compiler",
            Self::Runner => "runner",
            Self::RunnerNative => "runner_native",
            Self::Grin => "grin",
            Self::Lsp => "lsp",
        }
    }

    /// The environment variable carrying the tool's path; exhaustive, so
    /// every tool has exactly one env var and none falls through silently.
    fn env_var(self) -> &'static str {
        match self {
            Self::Compiler => COMPILER_ENV,
            Self::Runner => RUNNER_ENV,
            Self::RunnerNative => RUNNER_NATIVE_ENV,
            Self::Grin => GRIN_ENV,
            Self::Lsp => LSP_ENV,
        }
    }

    /// The tool's configured value; blank handling stays in `resolve`.
    fn value(self, settings: &Settings) -> Option<&str> {
        match self {
            Self::Compiler => settings.compiler.as_deref(),
            Self::Runner => settings.runner.as_deref(),
            Self::RunnerNative => settings.runner_native.as_deref(),
            Self::Grin => settings.grin.as_deref(),
            Self::Lsp => settings.lsp.as_deref(),
        }
    }

    /// Whether a missing value only disables an optional feature: the
    /// native runner backs the `native` simulation backend (off by
    /// default, so an unset value is informational); every other tool is
    /// required. A configured-but-missing path always fails the report.
    fn optional(self) -> bool {
        matches!(self, Self::RunnerNative)
    }
}

/// Command-line arguments: files to open plus config overrides.
#[derive(Debug, Default)]
pub struct CliArgs {
    /// Paths to open on top of the session restore.
    pub files: Vec<PathBuf>,
    /// Explicit config file from `--config PATH` / `--config=PATH`.
    pub config: Option<PathBuf>,
    /// `--check-config` resolves tools and exits without opening a window.
    pub check_config: bool,
}

impl CliArgs {
    pub fn parse() -> Self {
        let mut args = Self::default();
        let mut iter = std::env::args_os().skip(1);
        while let Some(arg) = iter.next() {
            let text = arg.to_string_lossy().into_owned();
            match text.as_str() {
                "--config" => args.config = iter.next().map(PathBuf::from),
                "--check-config" => args.check_config = true,
                _ => {
                    if let Some(rest) = text.strip_prefix("--config=") {
                        args.config = Some(PathBuf::from(rest));
                    } else if text.starts_with("--") {
                        eprintln!("unknown flag: {text}");
                        std::process::exit(2);
                    } else {
                        args.files.push(PathBuf::from(arg));
                    }
                }
            }
        }
        args
    }
}

/// Resolved configuration.
#[derive(Debug, Clone, Default)]
pub struct LocalConfig {
    settings: Settings,
}

impl LocalConfig {
    /// Builds the source chain and deserializes it. Missing files are
    /// skipped; a broken one is reported and ignored.
    pub fn load(explicit: Option<&Path>) -> Self {
        if let Some(path) = explicit.filter(|path| !path.exists()) {
            eprintln!("config file not found: {}", path.display());
        }
        let mut builder = Config::builder();
        for file in config_files(explicit) {
            builder = builder.add_source(File::from(file).required(false));
        }
        let config = builder
            .add_source(Environment::with_prefix("ISMA"))
            .build()
            .map_err(|error| eprintln!("ignoring configuration: {error}"))
            .ok();
        let settings = config
            .and_then(|config| config.try_deserialize().ok())
            .unwrap_or_default();
        Self { settings }
    }

    pub fn compiler(&self) -> Result<CliLauncher, ToolConfigError> {
        resolve(Tool::Compiler, self.settings.compiler.as_deref())
    }

    pub fn runner(&self) -> Result<CliLauncher, ToolConfigError> {
        resolve(Tool::Runner, self.settings.runner.as_deref())
    }

    /// The native simulation runner; optional — the caller degrades the
    /// `native` backend when it does not resolve.
    pub fn runner_native(&self) -> Result<CliLauncher, ToolConfigError> {
        resolve(Tool::RunnerNative, self.settings.runner_native.as_deref())
    }

    pub fn grin(&self) -> Result<CliLauncher, ToolConfigError> {
        resolve(Tool::Grin, self.settings.grin.as_deref())
    }

    pub fn lsp(&self) -> Result<CliLauncher, ToolConfigError> {
        resolve(Tool::Lsp, self.settings.lsp.as_deref())
    }

    /// The configured simulation backend. Unset (or blank) yields `None` so
    /// the caller can fall through to the stored preference and the `jvm`
    /// default; an explicit invalid value warns and degrades to `jvm` —
    /// config problems never panic.
    pub fn simulation_backend(&self) -> Option<SimulationBackend> {
        let value = self
            .settings
            .simulation_backend
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())?;
        match value.to_ascii_lowercase().as_str() {
            "jvm" => Some(SimulationBackend::Jvm),
            "native" => Some(SimulationBackend::Native),
            other => {
                eprintln!(
                    "ignoring invalid simulation_backend value '{other}' (expected: jvm, native); using jvm"
                );
                Some(SimulationBackend::Jvm)
            }
        }
    }

    /// `(tool, path, exists)` rows for `--check-config`.
    fn report(&self) -> [(Tool, PathBuf, bool); 5] {
        Tool::ALL.map(|tool| {
            let value = tool.value(&self.settings).unwrap_or_default();
            let path = PathBuf::from(value);
            let exists = !value.is_empty() && path.exists();
            (tool, path, exists)
        })
    }
}

/// The user config directory: `$XDG_CONFIG_HOME/isma-ui-rs`, else
/// `~/.config/isma-ui-rs`, else `./isma-ui-rs`. The Avalonia reference keeps
/// `~/.config/isma/preferences.json`; this app writes its own directory so
/// the two never clobber each other.
fn user_config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("isma-ui-rs")
}

/// The preferences file: session restore state (open paths, window bounds).
pub fn preferences_path() -> PathBuf {
    user_config_dir().join("preferences.json")
}

/// Source files in precedence order: base then local override, each from the
/// working directory and the user config directory, explicit path last.
fn config_files(explicit: Option<&Path>) -> Vec<PathBuf> {
    let user = user_config_dir();
    let mut files = vec![
        PathBuf::from("isma.toml"),
        PathBuf::from("isma.local.toml"),
        user.join("isma.toml"),
        user.join("isma.local.toml"),
    ];
    if let Some(path) = explicit {
        files.push(path.to_path_buf());
    }
    files.retain(|file| file.exists());
    files
}

fn resolve(tool: Tool, value: Option<&str>) -> Result<CliLauncher, ToolConfigError> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| CliLauncher::with_path(value.to_owned()))
        .ok_or_else(|| ToolConfigError::new(tool.name(), tool.env_var()))
}

/// Prints the resolution report; returns the process exit code: 0 when
/// every required tool resolves to an existing path, 1 otherwise. The
/// native runner is optional (only the `native` backend needs it) but fails
/// the report when configured and missing; rustc and the ABI probe validate
/// the native compilation path whenever they can run.
pub fn print_report(config: &LocalConfig) -> i32 {
    let report = config.report();
    let mut missing = false;
    for (tool, path, exists) in &report {
        let name = tool.name();
        if path.to_string_lossy().is_empty() {
            if tool.optional() {
                println!(
                    "{name}: not set (optional — only the native backend needs it; set the {name} key or {ENV})",
                    ENV = tool.env_var()
                );
            } else {
                println!(
                    "{name}: MISSING (set the {name} key or {ENV});",
                    ENV = tool.env_var()
                );
                missing = true;
            }
        } else if *exists {
            println!("{name}: {}", path.display());
        } else {
            println!("{name}: {} NOT FOUND", path.display());
            missing = true;
        }
    }

    // rustc: `ISMA_RUSTC` wins, else `rustc` on PATH — the compiler's own
    // resolution. A configured rustc must exist; an absent one only
    // disables the native backend (the default backend needs no toolchain).
    let rustc = native_probe::resolve_rustc();
    let rustc_ok = match &rustc {
        Some(path) if path.exists() => {
            println!("rustc: {}", path.display());
            true
        }
        Some(path) => {
            println!("rustc: {} NOT FOUND", path.display());
            missing = true;
            false
        }
        None => {
            println!(
                "rustc: not found (needed only by the native backend; set {ENV} or install the Rust toolchain)",
                ENV = native_probe::RUSTC_ENV
            );
            false
        }
    };

    // The ABI probe catches a compiler predating `--target` (it silently
    // emits `.class`); it needs a resolvable compiler and rustc — either
    // gap is already explained by the lines above.
    let compiler_resolved = report
        .iter()
        .find(|(tool, _, _)| *tool == Tool::Compiler)
        .is_some_and(|(_, path, exists)| *exists && !path.to_string_lossy().is_empty());
    if compiler_resolved && rustc_ok {
        let compiler_path = report
            .iter()
            .find(|(tool, _, _)| *tool == Tool::Compiler)
            .map(|(_, path, _)| path.clone())
            .expect("compiler row present");
        match native_probe::probe_native_path(&CliLauncher::with_path(compiler_path)) {
            Ok(()) => println!("native ABI probe: OK (artifact exports isma_abi_version = 1)"),
            Err(reason) => {
                println!("native ABI probe: FAILED ({reason})");
                missing = true;
            }
        }
    }

    i32::from(missing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_keys() {
        let dir = std::env::temp_dir().join(format!("isma-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("isma.toml");
        std::fs::write(
            &path,
            "compiler = \"/opt/bin/lisma-compiler-cli\"\ngrin = \"\"\nrunner_native = \"/opt/bin/simulation-runner-native\"\n",
        )
        .unwrap();
        let config = LocalConfig::load(Some(&path));
        assert_eq!(
            config.settings.compiler.as_deref(),
            Some("/opt/bin/lisma-compiler-cli")
        );
        assert!(config.grin().is_err(), "blank counts as unset");
        assert!(config.runner_native().is_ok_and(
            |launcher| launcher.path() == Path::new("/opt/bin/simulation-runner-native")
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The backend key parses `jvm`/`native` (case-insensitive); unset and
    /// blank fall through to `None`; an invalid value warns and degrades to
    /// the `jvm` default.
    #[test]
    fn simulation_backend_parses_leniently() {
        let dir = std::env::temp_dir().join(format!("isma-config-backend-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let parse = |value: &str| {
            let path = dir.join("isma.toml");
            std::fs::write(&path, format!("simulation_backend = \"{value}\"\n")).unwrap();
            let config = LocalConfig::load(Some(&path));
            let backend = config.simulation_backend();
            std::fs::remove_file(&path).unwrap();
            backend
        };

        assert_eq!(parse("native"), Some(SimulationBackend::Native));
        assert_eq!(parse("jvm"), Some(SimulationBackend::Jvm));
        assert_eq!(parse("NATIVE"), Some(SimulationBackend::Native));
        assert_eq!(parse("native "), Some(SimulationBackend::Native));
        assert_eq!(parse(""), None, "blank counts as unset");
        assert_eq!(
            parse("quantum"),
            Some(SimulationBackend::Jvm),
            "invalid degrades to the default"
        );

        // No key at all: unset.
        let path = dir.join("empty.toml");
        std::fs::write(&path, "compiler = \"x\"\n").unwrap();
        let config = LocalConfig::load(Some(&path));
        assert_eq!(config.simulation_backend(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn explicit_layer_wins_over_discovered_files() {
        let dir = std::env::temp_dir().join(format!("isma-config-layer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("isma.local.toml");
        std::fs::write(&local, "compiler = \"/local/cli\"\n").unwrap();
        // The repository root also ships isma.toml/isma.local.toml; the
        // explicit layer joins last and must win over them.
        let config = LocalConfig::load(Some(&local));
        assert_eq!(config.settings.compiler.as_deref(), Some("/local/cli"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_explicit_file_warns_and_does_not_hijack() {
        let config = LocalConfig::load(Some(Path::new("/nonexistent/isma.toml")));
        assert!(config.compiler().is_err());
    }
}
