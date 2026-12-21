//! High-level facade for simulation operations (Kotlin
//! `SimulationServerFacade`).
//!
//! Drives the standalone LISMA compiler CLI and simulation runner CLI
//! directly. Model IDs are local paths of compiled model artifacts (`.class`
//! for the JVM backend, a platform shared library for the native one);
//! simulation IDs are local, starting at 1.
//!
//! The simulation backend ([`SimulationBackend`]) selects the compiler
//! target and the runner tool: the JVM backend is the frozen default; the
//! native backend compiles with `--target native` and runs the artifact
//! through `simulation-runner-native`. The two runners speak the identical
//! CLI and stdout protocol, so the streaming/progress/cancellation plumbing
//! is backend-agnostic.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::external::active::ActiveSimulation;
use crate::external::compiler::LismaCompilerCli;
use crate::external::dtos::{
    CachedSimulationResult, CompilationOutcome, CompileResult, RunSimulationParams,
    SimulationBackend, ValidationResult,
};
use crate::external::errors::ToolError;
use crate::external::launcher::{
    CliLauncher, RUNNER_NATIVE_ENV, ToolConfigError, unique_id, work_dir,
};
use crate::external::runner::{JVM_TOOL_NAME, NATIVE_TOOL_NAME, SimulationRunnerCli};
use crate::models::SimulationProgress;

/// Progress updates are coalesced: at most one per 100 ms or per 0.005 of
/// the normalized time span; the final time is always reported.
const MIN_PROGRESS_INTERVAL_NS: i64 = 100_000_000;
const MIN_PROGRESS_DELTA: f64 = 0.005;

#[derive(Clone)]
struct SimulationEntry {
    simulation: Arc<ActiveSimulation>,
    start_time: f64,
    end_time: f64,
}

#[derive(Clone)]
struct FacadeState {
    simulations: HashMap<u64, SimulationEntry>,
    model_files: Vec<PathBuf>,
    next_simulation_id: u64,
}

pub struct SimulationServerFacade {
    compiler: LismaCompilerCli,
    runner: SimulationRunnerCli,
    /// The native backend's runner; `None` when the tool is not configured
    /// (a native run then fails with a config error).
    runner_native: Option<SimulationRunnerCli>,
    gate: Mutex<FacadeState>,
}

impl SimulationServerFacade {
    pub fn new(
        compiler_launcher: CliLauncher,
        runner_launcher: CliLauncher,
        runner_native_launcher: Option<CliLauncher>,
    ) -> Self {
        Self {
            compiler: LismaCompilerCli::new(compiler_launcher),
            runner: SimulationRunnerCli::new(runner_launcher, JVM_TOOL_NAME),
            runner_native: runner_native_launcher
                .map(|launcher| SimulationRunnerCli::new(launcher, NATIVE_TOOL_NAME)),
            gate: Mutex::new(FacadeState {
                simulations: HashMap::new(),
                model_files: Vec::new(),
                next_simulation_id: 1,
            }),
        }
    }

    /// Compiles LISMA source for the given backend, caching the compiled
    /// model as an artifact file (`.class` for JVM, a platform shared
    /// library for native). A failed compilation returns diagnostics with an
    /// empty model ID.
    pub fn compile_model(
        &self,
        lisma_source_code: &str,
        backend: SimulationBackend,
    ) -> Result<CompileResult, ToolError> {
        match self.compiler.compile(lisma_source_code, backend)? {
            CompilationOutcome::Success { compiled_model } => {
                let artifact = work_dir()?.join(format!(
                    "isma-model-{}.{}",
                    unique_id(),
                    backend.artifact_extension()
                ));
                std::fs::write(&artifact, compiled_model)?;
                self.gate
                    .lock()
                    .expect("facade lock")
                    .model_files
                    .push(artifact.clone());
                Ok(CompileResult {
                    model_id: artifact.to_string_lossy().into_owned(),
                    errors: Vec::new(),
                })
            }
            CompilationOutcome::Failed { errors } => Ok(CompileResult {
                model_id: String::new(),
                errors,
            }),
        }
    }

    /// Validates LISMA source without producing a compiled model.
    pub fn validate_model(&self, lisma_source_code: &str) -> Result<ValidationResult, ToolError> {
        let errors = self.compiler.validate(lisma_source_code)?;
        Ok(ValidationResult { errors })
    }

    /// Starts a simulation run and returns its local simulation ID. The
    /// run's backend selects the runner tool; the native one must be
    /// configured (the same config-error class as any missing tool).
    pub fn run_simulation(&self, params: &RunSimulationParams) -> Result<u64, ToolError> {
        let runner = match params.backend {
            SimulationBackend::Jvm => &self.runner,
            SimulationBackend::Native => self.runner_native.as_ref().ok_or_else(|| {
                ToolError::Config(ToolConfigError::new("runner_native", RUNNER_NATIVE_ENV))
            })?,
        };
        let simulation = Arc::new(runner.start(params)?);
        let mut state = self.gate.lock().expect("facade lock");
        let id = state.next_simulation_id;
        state.next_simulation_id += 1;
        state.simulations.insert(
            id,
            SimulationEntry {
                simulation,
                start_time: params.start_time,
                end_time: params.end_time,
            },
        );
        Ok(id)
    }

    /// Blocks until the simulation stream ends, invoking `on_progress` with
    /// coalesced updates — at most one per [`MIN_PROGRESS_INTERVAL_NS`] or
    /// [`MIN_PROGRESS_DELTA`] of the time span. The runner emits one row per
    /// integration step, and reporting every row would flood the UI. Each
    /// update carries the current model time and the cumulative row count.
    /// The final time is always reported. Intended to run on a background
    /// thread; the caller owns the thread.
    pub fn monitor_simulation<F>(&self, simulation_id: u64, mut on_progress: F)
    where
        F: FnMut(SimulationProgress),
    {
        let entry = self.get_entry(simulation_id);
        let span = entry.end_time - entry.start_time;
        if span <= 0.0 {
            return;
        }
        let simulation = entry.simulation;

        let mut last_yielded_time: Option<f64> = None;
        let mut last_yielded_normalized: Option<f64> = None;
        let mut last_yielded_at = i64::MIN;
        let mut pending = 0.0;
        let mut has_pending = false;

        // Blocking pull from the runner stream — stream completion surfaces
        // as the end of the stream, never as an exception.
        let mut pending_rows = 0u64;
        while let Some((time, rows)) = simulation.take_progress() {
            pending = time;
            pending_rows = rows;
            has_pending = true;
            let normalized = (pending - entry.start_time) / span;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos() as i64)
                .unwrap_or_default();
            let due = last_yielded_normalized.is_none()
                || (normalized - last_yielded_normalized.expect("set")).abs() >= MIN_PROGRESS_DELTA
                || now - last_yielded_at >= MIN_PROGRESS_INTERVAL_NS;
            if !due {
                continue;
            }
            last_yielded_time = Some(pending);
            last_yielded_normalized = Some(normalized);
            last_yielded_at = now;
            on_progress(SimulationProgress {
                start_time: entry.start_time,
                end_time: entry.end_time,
                current_time: pending,
                rows_streamed: pending_rows,
            });
        }

        if has_pending && last_yielded_time != Some(pending) {
            // The final step was coalesced away — report it so progress
            // reaches the end.
            on_progress(SimulationProgress {
                start_time: entry.start_time,
                end_time: entry.end_time,
                current_time: pending,
                rows_streamed: pending_rows,
            });
        }
    }

    /// Waits for the run to finish and caches its result.
    pub fn download_result_to_cache(
        &self,
        simulation_id: u64,
    ) -> Result<CachedSimulationResult, ToolError> {
        self.get_entry(simulation_id).simulation.get_result()
    }

    /// Cancels a running simulation.
    pub fn cancel_simulation(&self, simulation_id: u64) {
        self.get_entry(simulation_id).simulation.cancel();
    }

    /// Lists the integration methods bundled with the runner.
    pub fn get_simulation_methods(&self) -> Result<Vec<String>, ToolError> {
        self.runner.get_methods()
    }

    /// Cancels all running simulations and deletes the cached model files.
    /// Result cache files are kept (they back completed tasks).
    pub fn shutdown(&self) {
        let (entries, files) = {
            let mut state = self.gate.lock().expect("facade lock");
            let entries: Vec<Arc<ActiveSimulation>> = state
                .simulations
                .drain()
                .map(|(_, entry)| entry.simulation)
                .collect();
            let files = std::mem::take(&mut state.model_files);
            (entries, files)
        };
        for simulation in &entries {
            simulation.cancel();
        }
        for file in &files {
            let _ = std::fs::remove_file(file);
        }
    }

    fn get_entry(&self, simulation_id: u64) -> SimulationEntry {
        self.gate
            .lock()
            .expect("facade lock")
            .simulations
            .get(&simulation_id)
            .cloned()
            .unwrap_or_else(|| panic!("Unknown simulation id: {simulation_id}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external::dtos::CompilationError;

    const COMPILER_BODY: &str = r#"
printf '%s\n' "$@" >> "__ARGSLOG__"
src=$(cat)
case "$src" in
  *BADSRC*)
    if [ "$1" = "--validate" ]; then printf '3:5:bad source\n'; exit 1; fi
    printf '3:5:bad source\n'
    exit 1
    ;;
  *)
    if [ "$1" = "--validate" ]; then exit 0; fi
    case "$*" in
      *"--target native"*) printf 'NATIVELIB' ;;
      *) printf 'CLASSFILE' ;;
    esac
    exit 0
    ;;
esac
"#;

    const RUNNER_BODY: &str = r#"
printf '%s\n' "$@" >> "__ARGSLOG__"
if [ "$1" = "--list-methods" ]; then printf 'euler\nrk2\n'; exit 0; fi
if [ "${10}" = "failme" ]; then echo "simulation-runner: boom" >&2; exit 1; fi
cat "__PAYLOAD__"
"#;

    /// The fake tools' argument logs (one per invocation, one argument per
    /// line).
    struct FakeLogs {
        compiler: PathBuf,
        runner: PathBuf,
        runner_native: PathBuf,
    }

    /// Three columns (TIME, DE_x, f0), two rows (times 0.0 and 1.0).
    fn binary_payload() -> Vec<u8> {
        let mut bytes = vec![0u8, 3];
        for name in ["TIME", "DE_x", "f0"] {
            bytes.push(0);
            bytes.push(name.len() as u8);
            bytes.extend_from_slice(name.as_bytes());
        }
        for row in [[0.0f64, 1.0, 2.0], [1.0, 3.0, 4.0]] {
            for value in row {
                bytes.extend_from_slice(&value.to_be_bytes());
            }
        }
        bytes
    }

    fn fake_facade(tag: &str, with_native_runner: bool) -> (SimulationServerFacade, FakeLogs) {
        let dir = crate::test_support::temp_dir(tag);
        let payload = dir.join("payload.bin");
        std::fs::write(&payload, binary_payload()).unwrap();

        let compiler_log = dir.join("compiler-args.log");
        let compiler_body = COMPILER_BODY.replace("__ARGSLOG__", compiler_log.to_str().unwrap());
        let compiler = crate::test_support::write_script(
            format!("{tag}-compiler"),
            "compiler.sh",
            &compiler_body,
        );

        let runner_log = dir.join("runner-args.log");
        let runner_body = RUNNER_BODY
            .replace("__PAYLOAD__", payload.to_str().unwrap())
            .replace("__ARGSLOG__", runner_log.to_str().unwrap());
        let runner =
            crate::test_support::write_script(format!("{tag}-runner"), "runner.sh", &runner_body);

        let runner_native_log = dir.join("runner-native-args.log");
        let runner_native_body = RUNNER_BODY
            .replace("__PAYLOAD__", payload.to_str().unwrap())
            .replace("__ARGSLOG__", runner_native_log.to_str().unwrap());
        let runner_native = crate::test_support::write_script(
            format!("{tag}-runner-native"),
            "runner.sh",
            &runner_native_body,
        );

        (
            SimulationServerFacade::new(
                CliLauncher::with_path(compiler),
                CliLauncher::with_path(runner),
                with_native_runner.then(|| CliLauncher::with_path(runner_native)),
            ),
            FakeLogs {
                compiler: compiler_log,
                runner: runner_log,
                runner_native: runner_native_log,
            },
        )
    }

    fn run_params(method: &str, model_id: &str, backend: SimulationBackend) -> RunSimulationParams {
        RunSimulationParams {
            start_time: 0.0,
            end_time: 1.0,
            initial_step: 0.5,
            method_name: method.to_string(),
            accuracy: 0.1,
            is_accuracy_in_use: false,
            is_stability_control_in_use: false,
            backend,
            compiled_model_id: model_id.to_string(),
            event_detection_gamma: None,
            event_detection_low_border: None,
        }
    }

    #[test]
    fn compile_model_caches_an_artifact_per_backend() {
        let (facade, logs) = fake_facade("facade-compile", true);
        let result = facade
            .compile_model("good lisma", SimulationBackend::Jvm)
            .unwrap();
        assert!(result.model_id.ends_with(".class"));
        assert!(result.errors.is_empty());
        assert_eq!(std::fs::read(&result.model_id).unwrap(), b"CLASSFILE");

        let native = facade
            .compile_model("good lisma", SimulationBackend::Native)
            .unwrap();
        assert!(
            native
                .model_id
                .ends_with(&format!(".{}", std::env::consts::DLL_EXTENSION))
        );
        assert_eq!(std::fs::read(&native.model_id).unwrap(), b"NATIVELIB");

        let failed = facade
            .compile_model("BADSRC", SimulationBackend::Jvm)
            .unwrap();
        assert_eq!(failed.model_id, "");
        assert_eq!(
            failed.errors,
            vec![CompilationError {
                row: 3,
                column: 5,
                message: "bad source".into()
            }]
        );

        // The JVM invocations carry no `--target` (the frozen default); the
        // native one exactly `--target native`.
        let logged_text = std::fs::read_to_string(&logs.compiler).unwrap();
        let logged: Vec<&str> = logged_text.lines().collect();
        assert_eq!(logged, vec!["", "--target", "native", ""]);
    }

    #[test]
    fn run_monitor_and_download() {
        let (facade, logs) = fake_facade("facade-run", true);
        let compiled = facade
            .compile_model("good lisma", SimulationBackend::Jvm)
            .unwrap();
        let id = facade
            .run_simulation(&run_params(
                "euler",
                &compiled.model_id,
                SimulationBackend::Jvm,
            ))
            .unwrap();

        let mut times = Vec::new();
        let mut rows = Vec::new();
        facade.monitor_simulation(id, |progress| {
            times.push(progress.current_time);
            rows.push(progress.rows_streamed);
        });
        assert_eq!(times, vec![0.0, 1.0]);
        // The two-row payload reports its cumulative row counts.
        assert_eq!(rows, vec![1, 2]);

        let result = facade.download_result_to_cache(id).unwrap();
        assert_eq!(result.column_names, ["TIME", "DE_x", "f0"]);
        assert_eq!(std::fs::read(&result.file).unwrap(), binary_payload());

        // The JVM runner received the documented argument sequence; the
        // native runner was not touched.
        let logged = std::fs::read_to_string(&logs.runner).unwrap();
        let args: Vec<&str> = logged.lines().collect();
        assert_eq!(
            args,
            vec![
                "--model",
                compiled.model_id.as_str(),
                "--start",
                "0",
                "--end",
                "1",
                "--step",
                "0.5",
                "--method",
                "euler"
            ]
        );
        assert!(!logs.runner_native.exists());
    }

    #[test]
    fn run_dispatches_to_the_runner_of_the_backend() {
        let (facade, logs) = fake_facade("facade-dispatch", true);
        let compiled = facade
            .compile_model("good lisma", SimulationBackend::Native)
            .unwrap();

        for backend in [SimulationBackend::Jvm, SimulationBackend::Native] {
            let id = facade
                .run_simulation(&run_params("euler", &compiled.model_id, backend))
                .unwrap();
            // Drain the stream so the child is reaped.
            facade.monitor_simulation(id, |_| {});
            facade.download_result_to_cache(id).unwrap();
        }

        // Both runners received the identical argument sequence — the
        // protocol plumbing is backend-agnostic.
        let expected = format!(
            "--model\n{}\n--start\n0\n--end\n1\n--step\n0.5\n--method\neuler\n",
            compiled.model_id
        );
        assert_eq!(std::fs::read_to_string(&logs.runner).unwrap(), expected);
        assert_eq!(
            std::fs::read_to_string(&logs.runner_native).unwrap(),
            expected
        );
    }

    #[test]
    fn native_run_without_the_native_runner_is_a_config_error() {
        let (facade, _logs) = fake_facade("facade-native-missing", false);
        let compiled = facade
            .compile_model("good lisma", SimulationBackend::Jvm)
            .unwrap();
        match facade
            .run_simulation(&run_params(
                "euler",
                &compiled.model_id,
                SimulationBackend::Native,
            ))
            .unwrap_err()
        {
            ToolError::Config(error) => {
                let message = error.to_string();
                assert!(message.contains("ISMA_RUNNER_NATIVE"), "{message}");
                assert!(message.contains("runner_native"), "{message}");
            }
            other => panic!("expected a config error, got {other}"),
        }
    }

    #[test]
    fn failed_run_removes_the_result_file() {
        let (facade, _logs) = fake_facade("facade-fail", true);
        let id = facade
            .run_simulation(&run_params("failme", "model.class", SimulationBackend::Jvm))
            .unwrap();
        // The failed run streams no rows; monitoring ends immediately.
        facade.monitor_simulation(id, |_| {});
        match facade.download_result_to_cache(id).unwrap_err() {
            ToolError::Cli(error) => {
                assert_eq!(error.exit_code(), 1);
                assert_eq!(error.stderr(), "simulation-runner: boom");
            }
            other => panic!("expected a CLI failure, got {other}"),
        }
    }

    #[test]
    fn methods_and_shutdown() {
        let (facade, _logs) = fake_facade("facade-shutdown", true);
        assert_eq!(facade.get_simulation_methods().unwrap(), ["euler", "rk2"]);

        let compiled = facade
            .compile_model("good lisma", SimulationBackend::Jvm)
            .unwrap();
        let model_path = PathBuf::from(&compiled.model_id);
        assert!(model_path.exists());
        facade.shutdown();
        assert!(!model_path.exists());
    }
}
