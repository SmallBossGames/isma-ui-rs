//! High-level facade for simulation operations (Kotlin
//! `SimulationServerFacade`).
//!
//! Drives the standalone LISMA compiler CLI and simulation runner CLI
//! directly. Model IDs are local paths of compiled model artifacts (the
//! backend's artifact extension); simulation IDs are local, starting at 1.
//!
//! Backends are declarative ([`BackendSpec`](crate::external::backends::
//! BackendSpec)s in a [`BackendRegistry`]): each declares its compiler tool
//! (plus extra compiler arguments) and its runner tool. Declarations come
//! from config alone — the app ships none; the bundle build writes a base
//! `isma.toml` carrying the JVM/native pair, and `[[backend]]` entries
//! replace by id or append. All runners speak the identical CLI and stdout
//! protocol, so the streaming/progress/cancellation plumbing is
//! backend-agnostic.

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::external::active::ActiveSimulation;
use crate::external::backends::{BackendRegistry, BackendSpec};
use crate::external::compiler::LismaCompilerCli;
use crate::external::dtos::{
    CachedSimulationResult, CompilationOutcome, CompileResult, RunSimulationParams,
    ValidationResult,
};
use crate::external::errors::ToolError;
use crate::external::launcher::{CliLauncher, ToolConfigError, tool_env_var, unique_id, work_dir};
use crate::external::runner::SimulationRunnerCli;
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

/// The resolved CLI tools of one backend. A tool is `None` when its config
/// key does not resolve: use then fails with a config error naming the key.
pub(crate) struct BackendTools {
    compiler: Option<LismaCompilerCli>,
    runner: Option<SimulationRunnerCli>,
}

/// A config error for a tool key that did not resolve: the message names
/// the key and its `ISMA_`-prefixed environment variable.
fn unconfigured_tool(key: &str) -> ToolError {
    ToolError::Config(ToolConfigError::new(key, &tool_env_var(key)))
}

/// A config error for a registry with no declarations at all.
fn no_backends() -> ToolError {
    ToolError::Config(ToolConfigError::custom(
        "No simulation backend is declared. Add a [[backend]] entry to the config.",
    ))
}

pub struct SimulationServerFacade {
    /// The resolved tools by backend id.
    tools: BTreeMap<String, BackendTools>,
    /// The default backend's id (the first declaration): method listing
    /// and validation run there; `None` when no backend is declared.
    default_id: Option<String>,
    gate: Mutex<FacadeState>,
}

impl SimulationServerFacade {
    /// Builds the facade from the backend registry: every backend's
    /// compiler and runner tool resolves through `resolve` (the app's tool
    /// layer — `None` means unconfigured). Tool display names for error
    /// messages come from the resolved paths.
    pub fn from_registry(
        registry: &BackendRegistry,
        resolve: impl Fn(&str) -> Option<CliLauncher>,
    ) -> Self {
        let tools = registry
            .specs()
            .iter()
            .map(|spec| {
                let compiler = resolve(&spec.compiler_tool).map(|launcher| {
                    let name = launcher.display_name();
                    LismaCompilerCli::new(launcher, name)
                });
                let runner = resolve(&spec.runner_tool).map(|launcher| {
                    let name = launcher.display_name();
                    SimulationRunnerCli::new(launcher, name)
                });
                (spec.id.clone(), BackendTools { compiler, runner })
            })
            .collect();
        Self {
            tools,
            default_id: registry.default_spec().map(|spec| spec.id.clone()),
            gate: Mutex::new(FacadeState {
                simulations: HashMap::new(),
                model_files: Vec::new(),
                next_simulation_id: 1,
            }),
        }
    }

    /// The tools of a backend; an unknown backend id is a config error.
    fn tools_for(&self, spec: &BackendSpec) -> Result<&BackendTools, ToolError> {
        self.tools
            .get(&spec.id)
            .ok_or_else(|| unconfigured_tool(&spec.id))
    }

    /// The default backend's tools (method listing and validation), plus
    /// the backend id for error messages.
    fn default_tools(&self) -> Result<(&BackendTools, &str), ToolError> {
        let id = self.default_id.as_deref().ok_or_else(no_backends)?;
        let tools = self.tools.get(id).ok_or_else(|| unconfigured_tool(id))?;
        Ok((tools, id))
    }

    /// Compiles LISMA source for the given backend, caching the compiled
    /// model as an artifact file under the backend's artifact extension. A
    /// failed compilation returns diagnostics with an empty model ID.
    pub fn compile_model(
        &self,
        lisma_source_code: &str,
        backend: &BackendSpec,
    ) -> Result<CompileResult, ToolError> {
        let compiler = self
            .tools_for(backend)?
            .compiler
            .as_ref()
            .ok_or_else(|| unconfigured_tool(&backend.compiler_tool))?;
        match compiler.compile(lisma_source_code, &backend.compiler_args)? {
            CompilationOutcome::Success { compiled_model } => {
                let artifact = work_dir()?.join(format!(
                    "isma-model-{}.{}",
                    unique_id(),
                    &backend.artifact_extension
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

    /// Validates LISMA source without producing a compiled model (the
    /// default backend's compiler — validation is target-agnostic).
    pub fn validate_model(&self, lisma_source_code: &str) -> Result<ValidationResult, ToolError> {
        let (tools, default_id) = self.default_tools()?;
        let compiler = tools
            .compiler
            .as_ref()
            .ok_or_else(|| unconfigured_tool(default_id))?;
        let errors = compiler.validate(lisma_source_code)?;
        Ok(ValidationResult { errors })
    }

    /// Starts a simulation run and returns its local simulation ID. The
    /// run's backend selects its runner tool; an unconfigured one fails
    /// with a config error naming the tool key.
    pub fn run_simulation(&self, params: &RunSimulationParams) -> Result<u64, ToolError> {
        let runner = self
            .tools_for(&params.backend)?
            .runner
            .as_ref()
            .ok_or_else(|| unconfigured_tool(&params.backend.runner_tool))?;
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
        let (tools, default_id) = self.default_tools()?;
        let runner = tools
            .runner
            .as_ref()
            .ok_or_else(|| unconfigured_tool(default_id))?;
        runner.get_methods()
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

        let registry = fixture_registry();
        (
            SimulationServerFacade::from_registry(&registry, |key| match key {
                "compiler" => Some(CliLauncher::with_path(compiler.clone())),
                "runner" => Some(CliLauncher::with_path(runner.clone())),
                "runner_native" if with_native_runner => {
                    Some(CliLauncher::with_path(runner_native.clone()))
                }
                _ => None,
            }),
            FakeLogs {
                compiler: compiler_log,
                runner: runner_log,
                runner_native: runner_native_log,
            },
        )
    }

    fn run_params(method: &str, model_id: &str, backend: &BackendSpec) -> RunSimulationParams {
        RunSimulationParams {
            start_time: 0.0,
            end_time: 1.0,
            initial_step: 0.5,
            method_name: method.to_string(),
            accuracy: 0.1,
            is_accuracy_in_use: false,
            is_stability_control_in_use: false,
            backend: backend.clone(),
            compiled_model_id: model_id.to_string(),
            event_detection_gamma: None,
            event_detection_low_border: None,
        }
    }

    /// The test declarations: the JVM and native chains the config layers
    /// provide (the app itself ships none).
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

    /// The declarations as a registry: the standard test fixture.
    fn fixture_registry() -> BackendRegistry {
        BackendRegistry::new().with_declared(declarations())
    }

    /// A declaration by id.
    fn spec(id: &str) -> BackendSpec {
        fixture_registry().get(id).expect("declaration").clone()
    }

    #[test]
    fn compile_model_caches_an_artifact_per_backend() {
        let (facade, logs) = fake_facade("facade-compile", true);
        let result = facade.compile_model("good lisma", &spec("jvm")).unwrap();
        assert!(result.model_id.ends_with(".class"));
        assert!(result.errors.is_empty());
        assert_eq!(std::fs::read(&result.model_id).unwrap(), b"CLASSFILE");

        let native = facade.compile_model("good lisma", &spec("native")).unwrap();
        assert!(
            native
                .model_id
                .ends_with(&format!(".{}", std::env::consts::DLL_EXTENSION))
        );
        assert_eq!(std::fs::read(&native.model_id).unwrap(), b"NATIVELIB");

        let failed = facade.compile_model("BADSRC", &spec("jvm")).unwrap();
        assert_eq!(failed.model_id, "");
        assert_eq!(
            failed.errors,
            vec![CompilationError {
                row: 3,
                column: 5,
                message: "bad source".into()
            }]
        );

        // Every invocation carries the backend's explicit `--target`: the
        // JVM compiles (the good one and the failed one) with `--target
        // jvm`, the native one with `--target native`.
        let logged_text = std::fs::read_to_string(&logs.compiler).unwrap();
        let logged: Vec<&str> = logged_text.lines().collect();
        assert_eq!(
            logged,
            vec!["--target", "jvm", "--target", "native", "--target", "jvm"]
        );
    }

    #[test]
    fn run_monitor_and_download() {
        let (facade, logs) = fake_facade("facade-run", true);
        let compiled = facade.compile_model("good lisma", &spec("jvm")).unwrap();
        let id = facade
            .run_simulation(&run_params("euler", &compiled.model_id, &spec("jvm")))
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
        let compiled = facade.compile_model("good lisma", &spec("native")).unwrap();

        for backend in [&spec("jvm"), &spec("native")] {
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
        let compiled = facade.compile_model("good lisma", &spec("jvm")).unwrap();
        match facade
            .run_simulation(&run_params("euler", &compiled.model_id, &spec("native")))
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
            .run_simulation(&run_params("failme", "model.class", &spec("jvm")))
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

        let compiled = facade.compile_model("good lisma", &spec("jvm")).unwrap();
        let model_path = PathBuf::from(&compiled.model_id);
        assert!(model_path.exists());
        facade.shutdown();
        assert!(!model_path.exists());
    }

    /// A config-declared backend routes compile and run to its own tools,
    /// passing the declared compiler arguments; the fixture's tools are
    /// never touched.
    #[test]
    fn declared_backends_route_to_their_own_tools() {
        let dir = crate::test_support::temp_dir("facade-declared");
        let payload = dir.join("payload.bin");
        std::fs::write(&payload, binary_payload()).unwrap();

        let compiler_log = dir.join("declared-compiler.log");
        let compiler = crate::test_support::write_script(
            "facade-declared-compiler",
            "compiler.sh",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" >> {}\ncat > /dev/null\nprintf 'DECLAREDARTIFACT'\n",
                compiler_log.to_str().unwrap()
            ),
        );
        let runner_log = dir.join("declared-runner.log");
        let runner_body = RUNNER_BODY
            .replace("__PAYLOAD__", payload.to_str().unwrap())
            .replace("__ARGSLOG__", runner_log.to_str().unwrap());
        let runner =
            crate::test_support::write_script("facade-declared-runner", "runner.sh", &runner_body);

        let mylang = BackendSpec {
            id: "mylang".into(),
            display_name: "MyLang".into(),
            compiler_tool: "compiler_mylang".into(),
            compiler_args: vec!["--target".into(), "mylang".into()],
            artifact_extension: "mylang".into(),
            runner_tool: "runner_mylang".into(),
            check: false,
        };
        let registry = fixture_registry().with_declared(vec![mylang]);
        let facade = SimulationServerFacade::from_registry(&registry, |key| match key {
            "compiler_mylang" => Some(CliLauncher::with_path(compiler.clone())),
            "runner_mylang" => Some(CliLauncher::with_path(runner.clone())),
            _ => None,
        });

        // Compile with the declared backend: the artifact carries the
        // declared extension and bytes.
        let compiled = facade
            .compile_model("good lisma", registry.get("mylang").unwrap())
            .unwrap();
        assert!(compiled.model_id.ends_with(".mylang"));
        assert_eq!(
            std::fs::read(&compiled.model_id).unwrap(),
            b"DECLAREDARTIFACT"
        );

        // Run: the declared runner receives the artifact.
        let id = facade
            .run_simulation(&run_params(
                "euler",
                &compiled.model_id,
                registry.get("mylang").unwrap(),
            ))
            .unwrap();
        facade.monitor_simulation(id, |_| {});
        let result = facade.download_result_to_cache(id).unwrap();
        assert_eq!(result.column_names, ["TIME", "DE_x", "f0"]);

        // The declared compiler log shows the declared args; the fixture's
        // tools were never resolved (their logs don't exist).
        let logged_text = std::fs::read_to_string(&compiler_log).unwrap();
        let logged: Vec<&str> = logged_text.lines().collect();
        assert!(
            logged.contains(&"--target") && logged.contains(&"mylang"),
            "{logged:?}"
        );
        assert!(!dir.join("compiler-args.log").exists());
        assert!(!dir.join("runner-args.log").exists());
    }
}
