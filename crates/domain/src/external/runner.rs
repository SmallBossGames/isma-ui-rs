//! Adapter for the standalone simulation runner CLI (Kotlin
//! `cli/SimulationRunnerCli.kt`).
//!
//! Protocol: `--model <class> --start --end --step --method` plus optional
//! accuracy/stability/event-detection flags. The runner streams the result to
//! stdout in the ISMA exchange binary format, one row per integration step;
//! exit 0 is success, exit 1 is failure (`simulation-runner: <message>` on
//! stderr). `--list-methods` prints the bundled integration method names,
//! one per line.

use std::{io::Read, process::Stdio, thread};

use crate::external::active::ActiveSimulation;
use crate::external::dtos::RunSimulationParams;
use crate::external::launcher::CliLauncher;
use crate::external::{CliToolError, ToolError};

const TOOL_NAME: &str = "simulation-runner-cli";

pub struct SimulationRunnerCli {
    launcher: CliLauncher,
}

impl SimulationRunnerCli {
    pub fn new(launcher: CliLauncher) -> Self {
        Self { launcher }
    }

    /// Starts a simulation run and returns a handle to the running process.
    pub fn start(&self, params: &RunSimulationParams) -> Result<ActiveSimulation, ToolError> {
        ActiveSimulation::start(&self.launcher, TOOL_NAME, &build_arguments(params))
    }

    /// Lists the integration methods bundled with the runner.
    pub fn get_methods(&self) -> Result<Vec<String>, ToolError> {
        let mut command = self.launcher.command(&["--list-methods".to_string()]);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = crate::external::launcher::spawn_with_retry(&mut command)?;

        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        // Lossy, as the reference's `decodeToString()`.
        let stdout_handle = thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stdout.read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).into_owned()
        });
        let stderr_handle = thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stderr.read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).into_owned()
        });

        let status = child.wait()?;
        let stdout = stdout_handle.join().unwrap_or_default();
        let stderr = stderr_handle.join().unwrap_or_default();
        if !status.success() {
            return Err(
                CliToolError::new(TOOL_NAME, status.code().unwrap_or(-1), stderr.trim()).into(),
            );
        }
        Ok(stdout
            .split('\n')
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(String::from)
            .collect())
    }
}

/// Builds the runner command-line arguments for a simulation run (Kotlin
/// `buildArguments`).
pub fn build_arguments(params: &RunSimulationParams) -> Vec<String> {
    let mut args = vec![
        "--model".to_string(),
        params.compiled_model_id.clone(),
        "--start".to_string(),
        format_number(params.start_time),
        "--end".to_string(),
        format_number(params.end_time),
        "--step".to_string(),
        format_number(params.initial_step),
        "--method".to_string(),
        params.method_name.clone(),
    ];
    if params.is_accuracy_in_use {
        args.push("--accuracy".to_string());
        args.push(format_number(params.accuracy));
        args.push("--accuracy-enabled".to_string());
    }
    if params.is_stability_control_in_use {
        args.push("--stability-enabled".to_string());
    }
    if let (Some(gamma), Some(low_border)) = (
        params.event_detection_gamma,
        params.event_detection_low_border,
    ) {
        args.push("--gamma".to_string());
        args.push(format_number(gamma));
        args.push("--low-border".to_string());
        args.push(format_number(low_border));
    }
    args
}

/// Formats a double for the command line. The reference uses Kotlin's
/// `Double.toString` (e.g. `10.0`); Rust's display (`10`) parses identically
/// in the JVM runner. Non-finite values are not producible from the UI's
/// number inputs.
fn format_number(value: f64) -> String {
    value.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> RunSimulationParams {
        RunSimulationParams {
            start_time: 0.0,
            end_time: 10.0,
            initial_step: 0.1,
            method_name: "euler".to_string(),
            accuracy: 0.1,
            is_accuracy_in_use: false,
            is_stability_control_in_use: false,
            compiled_model_id: "/tmp/isma-model.class".to_string(),
            event_detection_gamma: None,
            event_detection_low_border: None,
        }
    }

    #[test]
    fn base_arguments() {
        assert_eq!(
            build_arguments(&params()),
            vec![
                "--model",
                "/tmp/isma-model.class",
                "--start",
                "0",
                "--end",
                "10",
                "--step",
                "0.1",
                "--method",
                "euler"
            ]
        );
    }

    #[test]
    fn optional_flags_in_reference_order() {
        let mut params = params();
        params.is_accuracy_in_use = true;
        params.is_stability_control_in_use = true;
        params.event_detection_gamma = Some(0.8);
        params.event_detection_low_border = Some(0.001);
        assert_eq!(
            build_arguments(&params),
            vec![
                "--model",
                "/tmp/isma-model.class",
                "--start",
                "0",
                "--end",
                "10",
                "--step",
                "0.1",
                "--method",
                "euler",
                "--accuracy",
                "0.1",
                "--accuracy-enabled",
                "--stability-enabled",
                "--gamma",
                "0.8",
                "--low-border",
                "0.001"
            ]
        );
    }

    #[test]
    fn event_flags_require_both_values() {
        let mut params = params();
        params.event_detection_gamma = Some(0.8);
        // low_border missing: no event-detection flags (reference behavior).
        assert_eq!(build_arguments(&params).len(), 10);
    }
}
