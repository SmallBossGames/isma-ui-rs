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
use isma_domain::external::launcher::{
    COMPILER_ENV, CliLauncher, GRIN_ENV, LSP_ENV, RUNNER_ENV, ToolConfigError,
};
use serde::Deserialize;

/// The four tool paths. Blank values count as unset.
#[derive(Debug, Clone, Default, Deserialize)]
struct Settings {
    pub compiler: Option<String>,
    pub runner: Option<String>,
    pub grin: Option<String>,
    pub lsp: Option<String>,
}

/// The four external tools the configuration resolves.
#[derive(Debug, Clone, Copy)]
enum Tool {
    Compiler,
    Runner,
    Grin,
    Lsp,
}

impl Tool {
    const ALL: [Self; 4] = [Self::Compiler, Self::Runner, Self::Grin, Self::Lsp];

    /// The config key and report name of the tool.
    fn name(self) -> &'static str {
        match self {
            Self::Compiler => "compiler",
            Self::Runner => "runner",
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
            Self::Grin => GRIN_ENV,
            Self::Lsp => LSP_ENV,
        }
    }

    /// The tool's configured value; blank handling stays in `resolve`.
    fn value(self, settings: &Settings) -> Option<&str> {
        match self {
            Self::Compiler => settings.compiler.as_deref(),
            Self::Runner => settings.runner.as_deref(),
            Self::Grin => settings.grin.as_deref(),
            Self::Lsp => settings.lsp.as_deref(),
        }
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

    pub fn grin(&self) -> Result<CliLauncher, ToolConfigError> {
        resolve(Tool::Grin, self.settings.grin.as_deref())
    }

    pub fn lsp(&self) -> Result<CliLauncher, ToolConfigError> {
        resolve(Tool::Lsp, self.settings.lsp.as_deref())
    }

    /// `(tool, path, exists)` rows for `--check-config`.
    fn report(&self) -> [(Tool, PathBuf, bool); 4] {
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
/// every tool resolves to an existing path, 1 otherwise.
pub fn print_report(config: &LocalConfig) -> i32 {
    let mut missing = false;
    for (tool, path, exists) in config.report() {
        let name = tool.name();
        if path.to_string_lossy().is_empty() {
            println!(
                "{name}: MISSING (set the {name} key or {ENV});",
                ENV = tool.env_var()
            );
            missing = true;
        } else if exists {
            println!("{name}: {}", path.display());
        } else {
            println!("{name}: {} NOT FOUND", path.display());
            missing = true;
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
            "compiler = \"/opt/bin/lisma-compiler-cli\"\ngrin = \"\"\n",
        )
        .unwrap();
        let config = LocalConfig::load(Some(&path));
        assert_eq!(
            config.settings.compiler.as_deref(),
            Some("/opt/bin/lisma-compiler-cli")
        );
        assert!(config.grin().is_err(), "blank counts as unset");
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
