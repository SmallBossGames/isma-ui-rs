//! Simulation backend declarations: the UI core knows no concrete backend,
//! only specs.
//!
//! A backend pairs a compiler tool (plus extra arguments) with a runner
//! tool and declares the artifact extension they produce. The UI core
//! ships no declarations of its own: backends come from config
//! `[[backend]]` entries, merged by id (replace or append) across the
//! config layers — the first declaration is the default backend. (The
//! bundle build writes a base `isma.toml` carrying the JVM/native pair.)
//! Both tools are ordinary tool config keys, resolved through the
//! app's config layers with the `ISMA_`-prefixed env always winning — a
//! declared backend names its own tools (`compiler_mylang` →
//! `ISMA_COMPILER_MYLING`).
//!
//! The process boundary is the plugin seam: a backend is a pair of CLIs
//! honoring the compile/run contracts, so any compiler+runner combination
//! plugs in declaratively, with no UI code changes.

use std::fmt;

use serde::{Deserialize, Serialize};

/// One simulation backend: a compiler tool (plus extra arguments) and a
/// runner tool, plus the artifact extension they produce.
///
/// Both tools are config keys resolved like every tool: the `ISMA_`-prefixed
/// env variable always wins over the file layers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendSpec {
    /// Stable identifier (lowercase): the `simulation_backend` config value
    /// and the stored preference.
    pub id: String,
    /// Label for the settings select; empty falls back to `id`.
    #[serde(default)]
    pub display_name: String,
    /// Config key of the compiler tool; `compiler` (the shared LISMA
    /// compiler CLI) by default.
    #[serde(default = "default_compiler_tool")]
    pub compiler_tool: String,
    /// Extra arguments appended to every compiler invocation for this
    /// backend (e.g. `["--target", "native"]`); empty passes no extra
    /// arguments.
    #[serde(default)]
    pub compiler_args: Vec<String>,
    /// Compiled-model artifact extension, without the dot (`class`, or the
    /// platform shared-library extension for cdylib backends).
    pub artifact_extension: String,
    /// Config key of the runner tool (e.g. `runner`, `runner_native`).
    pub runner_tool: String,
    /// Opt in to the `--check-config` health check: runs the backend's
    /// compiler tool with `--check` prepended to `compiler_args` — the
    /// compiler self-reports its toolchain health. Default `false`.
    #[serde(default)]
    pub check: bool,
}

fn default_compiler_tool() -> String {
    "compiler".to_string()
}

impl BackendSpec {
    /// The label shown in the UI: `display_name`, else `id`.
    pub fn label(&self) -> &str {
        if self.display_name.is_empty() {
            &self.id
        } else {
            &self.display_name
        }
    }
}

impl fmt::Display for BackendSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.id)
    }
}

/// The ordered backends the app offers: declarations merged in order.
#[derive(Debug, Clone)]
pub struct BackendRegistry {
    specs: Vec<BackendSpec>,
}

impl BackendRegistry {
    /// An empty registry; declarations merge in via `with_declared`.
    pub fn new() -> Self {
        Self { specs: Vec::new() }
    }

    /// Merges declarations: an entry whose id matches an existing one
    /// replaces it in place, a new id appends. Entries are assumed
    /// validated (the config layer skips blank and duplicate ids).
    pub fn with_declared(mut self, declared: impl IntoIterator<Item = BackendSpec>) -> Self {
        for spec in declared {
            match self
                .specs
                .iter_mut()
                .position(|existing| existing.id == spec.id)
            {
                Some(index) => self.specs[index] = spec,
                None => self.specs.push(spec),
            }
        }
        self
    }

    pub fn specs(&self) -> &[BackendSpec] {
        &self.specs
    }

    pub fn get(&self, id: &str) -> Option<&BackendSpec> {
        self.specs.iter().find(|spec| spec.id == id)
    }

    /// The default backend's spec: the first declaration. `None` when no
    /// backend is declared.
    pub fn default_spec(&self) -> Option<&BackendSpec> {
        self.specs.first()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two declarations in the shape the bundle's base layer provides:
    /// the JVM chain and the native chain.
    fn declarations() -> Vec<BackendSpec> {
        vec![
            BackendSpec {
                id: "jvm".to_string(),
                display_name: "JVM".to_string(),
                compiler_tool: "compiler".to_string(),
                compiler_args: vec!["--target".to_string(), "jvm".to_string()],
                artifact_extension: "class".to_string(),
                runner_tool: "runner".to_string(),
                check: false,
            },
            BackendSpec {
                id: "native".to_string(),
                display_name: "Native".to_string(),
                compiler_tool: "compiler".to_string(),
                compiler_args: vec!["--target".to_string(), "native".to_string()],
                artifact_extension: std::env::consts::DLL_EXTENSION.to_string(),
                runner_tool: "runner_native".to_string(),
                check: true,
            },
        ]
    }

    /// Declarations merge in order; the first is the default backend.
    #[test]
    fn declarations_merge_in_order() {
        let registry = BackendRegistry::new().with_declared(declarations());
        assert_eq!(registry.specs().len(), 2);
        assert_eq!(
            registry.default_spec().map(|spec| spec.id.as_str()),
            Some("jvm")
        );
        let jvm = registry.get("jvm").expect("jvm declaration");
        assert_eq!(jvm.compiler_tool, "compiler");
        assert_eq!(jvm.compiler_args, ["--target", "jvm"]);
        assert_eq!(jvm.artifact_extension, "class");
        assert_eq!(jvm.runner_tool, "runner");
        assert!(!jvm.check);
        let native = registry.get("native").expect("native declaration");
        assert_eq!(native.compiler_args, ["--target", "native"]);
        assert_eq!(native.artifact_extension, std::env::consts::DLL_EXTENSION);
        assert_eq!(native.runner_tool, "runner_native");
        assert!(native.check);
    }

    /// An empty registry has no default backend.
    #[test]
    fn empty_registry_has_no_default() {
        assert!(BackendRegistry::new().default_spec().is_none());
    }

    /// A declared entry replaces the declaration with the same id in place
    /// and appends new ids; the default stays the first declaration.
    #[test]
    fn declared_entries_replace_by_id_and_append() {
        let native_override = BackendSpec {
            id: "native".into(),
            display_name: "Native (custom)".into(),
            compiler_tool: "compiler_custom".into(),
            compiler_args: vec!["--target".into(), "native".into()],
            artifact_extension: "so".into(),
            runner_tool: "runner_native_custom".into(),
            check: false,
        };
        let mylang = BackendSpec {
            id: "mylang".into(),
            display_name: String::new(),
            compiler_tool: "compiler".into(),
            compiler_args: vec!["--target".into(), "mylang".into()],
            artifact_extension: "mylang".into(),
            runner_tool: "runner_mylang".into(),
            check: false,
        };
        let registry = BackendRegistry::new()
            .with_declared(declarations())
            .with_declared(vec![native_override, mylang]);
        assert_eq!(registry.specs().len(), 3);
        assert_eq!(registry.get("jvm").unwrap().id, "jvm");
        let native = registry.get("native").unwrap();
        assert_eq!(native.display_name, "Native (custom)");
        assert_eq!(native.compiler_tool, "compiler_custom");
        assert_eq!(native.runner_tool, "runner_native_custom");
        // The replacing entry carries its own check flag.
        assert!(!native.check);
        let mylang = registry.get("mylang").unwrap();
        // An empty display name falls back to the id.
        assert_eq!(mylang.label(), "mylang");
        assert_eq!(
            registry.default_spec().map(|spec| spec.id.as_str()),
            Some("jvm")
        );
    }

    /// A declared spec deserializes with the serde defaults: the shared
    /// compiler tool, no extra arguments, no check opt-in.
    #[test]
    fn spec_serde_defaults() {
        let spec: BackendSpec =
            serde_json::from_str(r#"{"id":"x","artifact_extension":"x","runner_tool":"rx"}"#)
                .unwrap();
        assert_eq!(spec.compiler_tool, "compiler");
        assert!(spec.compiler_args.is_empty());
        assert!(!spec.check);
        assert!(spec.display_name.is_empty());
        assert_eq!(spec.label(), "x");
    }
}
