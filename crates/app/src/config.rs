//! Machine-local configuration for local development and e2e debugging: the
//! Rust counterpart of the Avalonia reference's `appsettings.json` plus the
//! gitignored `appsettings.Local.json`.
//!
//! Sources, later winning: `isma.toml` (committed base), `isma.local.toml`
//! (machine paths), each from the working directory and the user config
//! directory, then `--config PATH`; finally the `config` crate's environment
//! source, so every key also has an environment variable — `ISMA_` plus the
//! key uppercased (`compiler` -> `ISMA_COMPILER`).

use std::{
    path::{Path, PathBuf},
    process::Stdio,
};

use config::{Config, Environment, File};
use isma_domain::external::{
    backends::{BackendRegistry, BackendSpec},
    launcher::{CliLauncher, ToolConfigError, spawn_with_retry, tool_env_var},
};
use serde::Deserialize;

/// The tool paths plus the backend selection. Blank values count as unset.
#[derive(Debug, Clone, Default, Deserialize)]
struct Settings {
    pub compiler: Option<String>,
    pub runner: Option<String>,
    /// The native simulation runner; optional — only backends whose
    /// declaration names it need it.
    pub runner_native: Option<String>,
    pub grin: Option<String>,
    pub lsp: Option<String>,
    /// The selected backend id (any registered backend); the caller matches
    /// it against the registry.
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

    /// The environment variable carrying the tool's path: `ISMA_` plus the
    /// key uppercased — the same rule every tool key follows, declared
    /// backends' tools included.
    fn env_var(self) -> String {
        tool_env_var(self.name())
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

/// The `[[backend]]` declarations of one config layer.
#[derive(Debug, Clone, Default, Deserialize)]
struct BackendLayer {
    #[serde(default)]
    backend: Vec<BackendSpec>,
}

/// Resolved configuration.
#[derive(Debug, Clone, Default)]
pub struct LocalConfig {
    settings: Settings,
    /// The source chain `load` merged, for resolving arbitrary tool keys —
    /// a declared backend names its own tools (`compiler_mylang` →
    /// `ISMA_COMPILER_MYLING`).
    files: Vec<PathBuf>,
    /// The `[[backend]]` declarations of every layer, in layer order.
    declared: Vec<BackendSpec>,
}

impl LocalConfig {
    /// Builds the source chain and deserializes it. Missing files are
    /// skipped; a broken one is reported and ignored.
    pub fn load(explicit: Option<&Path>) -> Self {
        if let Some(path) = explicit.filter(|path| !path.exists()) {
            eprintln!("config file not found: {}", path.display());
        }
        let files = config_files(explicit);
        let mut builder = Config::builder();
        for file in &files {
            builder = builder.add_source(File::from(file.clone()).required(false));
        }
        let config = builder
            .add_source(Environment::with_prefix("ISMA"))
            .build()
            .map_err(|error| eprintln!("ignoring configuration: {error}"))
            .ok();
        let settings = config
            .and_then(|config| config.try_deserialize().ok())
            .unwrap_or_default();
        let declared = declarations(&files);
        Self {
            settings,
            files,
            declared,
        }
    }

    pub fn grin(&self) -> Result<CliLauncher, ToolConfigError> {
        resolve(Tool::Grin, self.settings.grin.as_deref())
    }

    pub fn lsp(&self) -> Result<CliLauncher, ToolConfigError> {
        resolve(Tool::Lsp, self.settings.lsp.as_deref())
    }

    /// Resolves any tool key through the config layers and the `ISMA_` env
    /// (always winning): a declared backend names its own tools
    /// (`compiler_mylang` → `ISMA_COMPILER_MYLING`). Blank counts as unset.
    pub fn tool(&self, key: &str) -> Result<CliLauncher, ToolConfigError> {
        let mut builder = Config::builder();
        for file in &self.files {
            builder = builder.add_source(File::from(file.clone()).required(false));
        }
        let configured = builder
            .add_source(Environment::with_prefix("ISMA"))
            .build()
            .ok()
            .and_then(|config| config.get_string(key).ok());
        let value = configured
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        value
            .map(|value| CliLauncher::with_path(value.to_owned()))
            .ok_or_else(|| ToolConfigError::new(key, &tool_env_var(key)))
    }

    /// The backend registry: the config declarations merged in layer order
    /// (an entry replaces by id or appends). The app ships none of its own.
    pub fn backends(&self) -> BackendRegistry {
        BackendRegistry::new().with_declared(self.declared.clone())
    }

    /// The configured simulation backend id (lowercased). Unset (or blank)
    /// yields `None` so the caller can fall through to the stored preference
    /// and the default backend; matching the id against the registry — and
    /// warning on an unknown id — is the caller's job, so config problems
    /// never panic.
    pub fn simulation_backend(&self) -> Option<String> {
        self.settings
            .simulation_backend
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_ascii_lowercase())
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

/// Collects the `[[backend]]` declarations of every layer in order. The
/// config crate replaces whole arrays across sources, so merging per layer
/// keeps the declared promise: a later layer replaces an id or appends, and
/// declaring one backend in a local file does not drop the base layer's
/// others.
fn declarations(files: &[PathBuf]) -> Vec<BackendSpec> {
    let mut declared = Vec::new();
    for file in files {
        let layer = Config::builder()
            .add_source(File::from(file.clone()).required(false))
            .build()
            .ok()
            .and_then(|config| config.try_deserialize::<BackendLayer>().ok());
        if let Some(layer) = layer {
            declared.extend(layer.backend);
        }
    }
    declared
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
        .ok_or_else(|| ToolConfigError::new(tool.name(), &tool.env_var()))
}

/// Prints the resolution report; returns the process exit code: 0 when
/// every required tool resolves to an existing path, 1 otherwise. The
/// native runner is optional (only backends whose declaration names it need
/// it) but fails the report when configured and missing; at least one
/// backend declaration is required (the app ships none); backends declaring
/// `check = true` run their compiler's `--check` health check, which
/// self-reports the toolchain's health.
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

    // Declared backends' tools: every tool key a spec names that the fixed
    // rows above do not cover. Configured-but-missing fails like any tool;
    // unset is informational (a backend is only needed when selected).
    let core = ["compiler", "runner", "runner_native", "grin", "lsp"];
    for spec in config.backends().specs() {
        for key in [&spec.compiler_tool, &spec.runner_tool] {
            if core.contains(&key.as_str()) {
                continue;
            }
            let value = match config.tool(key) {
                Ok(launcher) => launcher.path().to_string_lossy().into_owned(),
                Err(_) => String::new(),
            };
            if value.trim().is_empty() {
                println!(
                    "{key}: not set (optional — only the backends that declare it need it; set the {key} key or {ENV})",
                    ENV = tool_env_var(key)
                );
            } else if Path::new(&value).exists() {
                println!("{key}: {}", Path::new(&value).display());
            } else {
                println!("{key}: {} NOT FOUND", Path::new(&value).display());
                missing = true;
            }
        }
    }

    // At least one backend declaration is required: the app ships none, so
    // without declarations nothing can compile or run.
    if config.backends().specs().is_empty() {
        println!(
            "backends: none declared — add a [[backend]] entry to the config (the bundle ships one)"
        );
        missing = true;
    }

    // Backends opt in to the health check with `check = true`: the check
    // runs the backend's compiler tool with `--check` prepended to its
    // compiler args — the compiler compiles its own embedded probe model
    // and self-reports the toolchain's health, so the UI holds no
    // backend-specific check knowledge. An unresolvable compiler is
    // already reported by the tool rows above.
    for spec in config.backends().specs() {
        if !spec.check {
            continue;
        }
        let launcher = match config.tool(&spec.compiler_tool) {
            Ok(launcher) if launcher.path().exists() => launcher,
            _ => continue,
        };
        let mut args = vec!["--check".to_string()];
        args.extend(spec.compiler_args.iter().cloned());
        let mut command = launcher.command(&args);
        // The tool's verdict travels on stdout; stderr stays inherited so a
        // chatty tool cannot fill a pipe no one reads.
        command.stdout(Stdio::piped());
        let output = spawn_with_retry(&mut command).and_then(|child| child.wait_with_output());
        match output {
            Ok(output) if output.status.success() => {
                println!("backend '{}': healthy", spec.id);
            }
            Ok(output) => {
                let reason = String::from_utf8_lossy(&output.stdout);
                let reason = reason.trim();
                let reason = if reason.is_empty() {
                    format!("exit code {}", output.status.code().unwrap_or(-1))
                } else {
                    reason.to_string()
                };
                println!("backend '{}': UNHEALTHY: {reason}", spec.id);
                missing = true;
            }
            Err(error) => {
                println!("backend '{}': UNHEALTHY: {error}", spec.id);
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
        assert!(config.tool("grin").is_err(), "blank counts as unset");
        assert_eq!(
            config.tool("runner_native").unwrap().path(),
            Path::new("/opt/bin/simulation-runner-native")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The backend key yields a lowercased id; unset and blank fall through
    /// to `None`; an unknown id stays as-is for the caller to match against
    /// the registry.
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

        assert_eq!(parse("native"), Some("native".to_string()));
        assert_eq!(parse("jvm"), Some("jvm".to_string()));
        assert_eq!(parse("NATIVE"), Some("native".to_string()));
        assert_eq!(parse("native "), Some("native".to_string()));
        assert_eq!(parse(""), None, "blank counts as unset");
        assert_eq!(
            parse("quantum"),
            Some("quantum".to_string()),
            "an unknown id stays as-is; the caller matches it against the registry"
        );

        // No key at all: unset.
        let path = dir.join("empty.toml");
        std::fs::write(&path, "compiler = \"x\"\n").unwrap();
        let config = LocalConfig::load(Some(&path));
        assert_eq!(config.simulation_backend(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `[[backend]]` declarations append (or replace by id) and their tool
    /// keys resolve like any other tool key.
    #[test]
    fn declared_backends_and_their_tools() {
        let dir = std::env::temp_dir().join(format!("isma-config-declared-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("isma.toml");
        std::fs::write(
            &path,
            "compiler = \"/bin/true\"\n\
             compiler_mylang = \"/bin/mylang-compiler\"\n\
             runner_mylang = \"/bin/mylang-runner\"\n\
             \n\
             [[backend]]\n\
             id = \"mylang\"\n\
             display_name = \"MyLang\"\n\
             compiler_tool = \"compiler_mylang\"\n\
             compiler_args = [\"--target\", \"mylang\"]\n\
             artifact_extension = \"mylang\"\n\
             runner_tool = \"runner_mylang\"\n\
             check = true\n",
        )
        .unwrap();
        let config = LocalConfig::load(Some(&path));
        let registry = config.backends();
        assert_eq!(
            registry.specs().len(),
            1,
            "the declaration alone — the app ships none"
        );
        let mylang = registry.get("mylang").expect("declared backend");
        assert_eq!(mylang.label(), "MyLang");
        assert_eq!(mylang.compiler_args, ["--target", "mylang"]);
        assert!(mylang.check, "the declaration opts in to the check");
        assert_eq!(
            config.tool("compiler_mylang").unwrap().path(),
            Path::new("/bin/mylang-compiler")
        );
        assert!(config.tool("compiler_missing_key").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Declarations merge across layers in order: a later layer replaces an
    /// id or appends, and a local file declaring one backend does not drop
    /// the base layer's others (the config crate would replace whole
    /// arrays).
    #[test]
    fn declarations_merge_across_layers() {
        let dir = std::env::temp_dir().join(format!("isma-config-merge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("base.toml");
        std::fs::write(
            &base,
            "[[backend]]\nid = \"jvm\"\nartifact_extension = \"class\"\nrunner_tool = \"runner\"\n\n\
             [[backend]]\nid = \"native\"\nartifact_extension = \"so\"\nrunner_tool = \"runner_native\"\n",
        )
        .unwrap();
        let local = dir.join("local.toml");
        std::fs::write(
            &local,
            "[[backend]]\nid = \"native\"\nartifact_extension = \"so\"\nrunner_tool = \"runner_custom\"\n\n\
             [[backend]]\nid = \"mylang\"\nartifact_extension = \"mylang\"\nrunner_tool = \"runner_mylang\"\n",
        )
        .unwrap();
        // Raw per-layer concatenation: the base layer's two plus the local
        // layer's two.
        let declared = declarations(&[base.clone(), local.clone()]);
        assert_eq!(declared.len(), 4);
        // The registry merge replaces `native` by id and appends `mylang`.
        let registry = BackendRegistry::new().with_declared(declared);
        assert_eq!(registry.specs().len(), 3);
        assert_eq!(registry.get("jvm").unwrap().id, "jvm");
        assert_eq!(registry.get("native").unwrap().runner_tool, "runner_custom");
        assert_eq!(registry.get("mylang").unwrap().id, "mylang");
        assert_eq!(
            registry.default_spec().map(|spec| spec.id.as_str()),
            Some("jvm")
        );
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
        assert!(config.tool("compiler").is_err());
    }
}
