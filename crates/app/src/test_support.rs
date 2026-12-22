//! Test helpers shared across the app crate's unit tests: the backend
//! declarations the tests pass around. The app ships no declarations of its
//! own — backends come from config `[[backend]]` entries, and these mimic
//! the shape the bundle's base layer provides.

use isma_domain::external::backends::BackendSpec;

/// The JVM declaration: the shared compiler tool with `--target jvm`, a
/// `class` artifact, the JVM runner.
pub(crate) fn jvm_backend() -> BackendSpec {
    BackendSpec {
        id: "jvm".to_string(),
        display_name: "JVM".to_string(),
        compiler_tool: "compiler".to_string(),
        compiler_args: vec!["--target".to_string(), "jvm".to_string()],
        artifact_extension: "class".to_string(),
        runner_tool: "runner".to_string(),
        check: false,
    }
}

/// The native declaration: `--target native`, a platform shared-library
/// artifact, the native runner, opted in to the `--check-config` health
/// check (`check = true`).
pub(crate) fn native_backend() -> BackendSpec {
    BackendSpec {
        id: "native".to_string(),
        display_name: "Native".to_string(),
        compiler_tool: "compiler".to_string(),
        compiler_args: vec!["--target".to_string(), "native".to_string()],
        artifact_extension: std::env::consts::DLL_EXTENSION.to_string(),
        runner_tool: "runner_native".to_string(),
        check: true,
    }
}

/// Both test declarations in the order the bundle's base layer provides.
pub(crate) fn backends() -> Vec<BackendSpec> {
    vec![jvm_backend(), native_backend()]
}

/// The default backend for the shell/dialog tests: the JVM declaration.
pub(crate) fn default_backend() -> Option<BackendSpec> {
    Some(jvm_backend())
}
