//! Check-time validation of the native compilation path — the `--check-config`
//! counterpart of the native backend.
//!
//! Two checks, both mirroring the repo's tool-resolution convention:
//!
//! 1. **rustc** — `ISMA_RUSTC` wins, else `rustc` on `PATH`: exactly the
//!    resolution `lisma-backend-rust` performs at compile time (the JVM
//!    counterpart is `ISMA_JAVAC`). A native compile needs a Rust toolchain
//!    at compile time, exactly as a JVM compile needs a JDK.
//! 2. **ABI probe** — compiles an embedded model with `--target native` and
//!    loads the artifact, checking it exports `isma_abi_version == 1`. A
//!    compiler that predates `--target` silently ignores the flag and emits
//!    `.class` bytes; the artifact then fails to load, so a stale bundle is
//!    caught at check time instead of at the first native run.
//!
//! The probe is a check-time diagnostic, not a run-path failure: it reports
//! plain user-facing reasons (the caller prints them) instead of
//! [`ToolError`](crate::external::errors::ToolError)s.

use std::{env, path::PathBuf};

use crate::external::compiler::LismaCompilerCli;
use crate::external::dtos::{CompilationOutcome, SimulationBackend};
use crate::external::launcher::{CliLauncher, unique_id, work_dir};

/// The env var overriding the rustc executable — the compiler CLI's own
/// resolution: `ISMA_RUSTC` wins, else `rustc` on `PATH`.
pub const RUSTC_ENV: &str = "ISMA_RUSTC";

/// The embedded probe model: exponential decay — the smallest model that
/// exercises the full native path (front end, `lisma-backend-rust`, rustc,
/// the ABI exports).
const PROBE_SOURCE: &str = "const k = 0.5;\nx' = -k * x;\nx(t0) = 1;\n";

/// The Model ABI version the probe expects (the runner's contract —
/// `simulation-api`'s `abi::ABI_VERSION`).
const ABI_VERSION: u32 = 1;

/// Resolves the rustc executable: `ISMA_RUSTC` wins (returned as given — the
/// caller checks existence), else `rustc` on `PATH`. `None` when neither
/// provides it.
pub fn resolve_rustc() -> Option<PathBuf> {
    let configured = env::var_os(RUSTC_ENV)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty());
    if let Some(path) = configured {
        return Some(path);
    }
    find_on_path("rustc")
}

/// Scans `PATH` for an existing file named `name` (the `.exe` spelling too,
/// for Windows).
fn find_on_path(name: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    for dir in env::split_paths(&paths) {
        for candidate in [dir.join(name), dir.join(format!("{name}.exe"))] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Compiles the embedded probe model with `--target native` and loads the
/// artifact, checking it exports `isma_abi_version == 1`. `Err` carries a
/// user-facing reason.
pub fn probe_native_path(compiler: &CliLauncher) -> Result<(), String> {
    let cli = LismaCompilerCli::new(compiler.clone());
    let bytes = match cli.compile(PROBE_SOURCE, SimulationBackend::Native) {
        Ok(CompilationOutcome::Success { compiled_model }) => compiled_model,
        Ok(CompilationOutcome::Failed { errors }) => {
            let details: Vec<String> = errors
                .iter()
                .map(|error| format!("{}:{}:{}", error.row, error.column, error.message))
                .collect();
            return Err(format!(
                "the probe model did not compile: {}",
                details.join("; ")
            ));
        }
        Err(error) => return Err(format!("the native compile failed: {error}")),
    };

    let path = work_dir()
        .map_err(|error| format!("cannot create the work dir: {error}"))?
        .join(format!(
            "isma-abi-probe-{}.{}",
            unique_id(),
            std::env::consts::DLL_EXTENSION
        ));
    std::fs::write(&path, &bytes)
        .map_err(|error| format!("cannot write the probe artifact: {error}"))?;
    let outcome = probe_artifact(&path);
    let _ = std::fs::remove_file(&path);
    outcome
}

/// Loads the artifact and checks the ABI export.
fn probe_artifact(path: &std::path::Path) -> Result<(), String> {
    // SAFETY: the artifact was just compiled from the embedded probe source
    // by the configured toolchain; loading it is the point of the probe.
    let library = unsafe {
        libloading::Library::new(path).map_err(|error| {
            format!(
                "the compiled artifact is not a loadable library — the compiler \
                 likely predates --target and emitted a .class: {error}"
            )
        })?
    };
    let version = unsafe {
        let symbol: libloading::Symbol<unsafe extern "C" fn() -> u32> = library
            .get(b"isma_abi_version\0")
            .map_err(|_| "the artifact does not export isma_abi_version".to_string())?;
        symbol()
    };
    if version != ABI_VERSION {
        return Err(format!(
            "the artifact reports ABI version {version} (expected {ABI_VERSION})"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A compiler that rejects the probe model (exit 1 + diagnostics) fails
    /// the probe with the diagnostics.
    #[test]
    fn a_rejecting_compiler_fails_the_probe() {
        let launcher = CliLauncher::with_path(crate::test_support::write_script(
            "probe-reject",
            "compiler.sh",
            r#"
cat > /dev/null
printf '1:1:probe model rejected\n'
exit 1
"#,
        ));
        let error = probe_native_path(&launcher).unwrap_err();
        assert!(error.contains("probe model rejected"), "{error}");
    }

    /// A compiler predating `--target` silently emits `.class` bytes with
    /// exit 0; the artifact then fails to load — the stale-bundle case.
    #[test]
    fn a_non_library_artifact_fails_the_probe() {
        let launcher = CliLauncher::with_path(crate::test_support::write_script(
            "probe-class",
            "compiler.sh",
            r#"
cat > /dev/null
printf 'CAFEBABE'
exit 0
"#,
        ));
        let error = probe_native_path(&launcher).unwrap_err();
        assert!(error.contains("not a loadable library"), "{error}");
    }
}
