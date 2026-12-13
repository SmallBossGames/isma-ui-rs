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
        resolve("compiler", &self.settings.compiler, COMPILER_ENV)
    }

    pub fn runner(&self) -> Result<CliLauncher, ToolConfigError> {
        resolve("runner", &self.settings.runner, RUNNER_ENV)
    }

    pub fn grin(&self) -> Result<CliLauncher, ToolConfigError> {
        resolve("grin", &self.settings.grin, GRIN_ENV)
    }

    pub fn lsp(&self) -> Result<CliLauncher, ToolConfigError> {
        resolve("lsp", &self.settings.lsp, LSP_ENV)
    }

    /// `(tool, path, exists)` rows for `--check-config`.
    fn report(&self) -> [(&'static str, PathBuf, bool); 4] {
        let rows = [
            ("compiler", self.settings.compiler.as_deref()),
            ("runner", self.settings.runner.as_deref()),
            ("grin", self.settings.grin.as_deref()),
            ("lsp", self.settings.lsp.as_deref()),
        ];
        rows.map(|(tool, value)| {
            let value = value.unwrap_or_default();
            let path = PathBuf::from(value);
            let exists = !value.is_empty() && path.exists();
            (tool, path, exists)
        })
    }
}

/// Source files in precedence order: base then local override, each from the
/// working directory and the user config directory, explicit path last.
fn config_files(explicit: Option<&Path>) -> Vec<PathBuf> {
    let user = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    let mut files = vec![
        PathBuf::from("isma.toml"),
        PathBuf::from("isma.local.toml"),
        user.join("isma-ui-rs").join("isma.toml"),
        user.join("isma-ui-rs").join("isma.local.toml"),
    ];
    if let Some(path) = explicit {
        files.push(path.to_path_buf());
    }
    files.retain(|file| file.exists());
    files
}

fn resolve(
    tool: &'static str,
    value: &Option<String>,
    env_var: &'static str,
) -> Result<CliLauncher, ToolConfigError> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| CliLauncher::with_path(tool, value.to_owned()))
        .ok_or_else(|| ToolConfigError::new(tool, env_var))
}

/// Prints the resolution report; returns the process exit code: 0 when
/// every tool resolves to an existing path, 1 otherwise.
pub fn print_report(config: &LocalConfig) -> i32 {
    let mut missing = false;
    for (tool, path, exists) in config.report() {
        if path.to_string_lossy().is_empty() {
            println!(
                "{tool}: MISSING (set the {tool} key or {ENV});",
                ENV = env_of(tool)
            );
            missing = true;
        } else if exists {
            println!("{tool}: {}", path.display());
        } else {
            println!("{tool}: {} NOT FOUND", path.display());
            missing = true;
        }
    }
    i32::from(missing)
}

fn env_of(tool: &str) -> &'static str {
    match tool {
        "compiler" => COMPILER_ENV,
        "runner" => RUNNER_ENV,
        "grin" => GRIN_ENV,
        _ => LSP_ENV,
    }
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
