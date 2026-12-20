//! Adapter for the standalone LISMA compiler CLI (Kotlin
//! `cli/LismaCompilerCli.kt`).
//!
//! Protocol: LISMA source on stdin. Compile mode — exit 0 puts the compiled
//! artifact bytes on stdout (`.class` for the JVM backend, a Model-ABI-v1
//! cdylib with `--target native`), exit 1 puts `row:col:message` diagnostic
//! lines on stdout. Validate mode (`--validate`) — exit 0 is clean, exit 1
//! puts diagnostic lines on stdout (target-agnostic). Any other exit code is
//! a tool failure.

use std::{io::Write, process::Stdio};

use crate::external::dtos::{CompilationError, CompilationOutcome, SimulationBackend};
use crate::external::errors::{CliToolError, ToolError};
use crate::external::launcher::{CliLauncher, capture_pipe};

const TOOL_NAME: &str = "lisma-compiler-cli";

/// A finished compiler run: exit code plus fully drained stdout/stderr.
struct ToolRun {
    exit_code: i32,
    stdout: Vec<u8>,
    stderr: String,
}

pub(crate) struct LismaCompilerCli {
    launcher: CliLauncher,
}

impl LismaCompilerCli {
    pub fn new(launcher: CliLauncher) -> Self {
        Self { launcher }
    }

    /// Compiles LISMA source for the given backend. Returns the compiled
    /// model bytes or the diagnostics.
    ///
    /// The JVM backend keeps the frozen invocation: no `--target` argument
    /// at all, so the call is byte-identical to the historical contract (and
    /// a compiler predating `--target` still works on the default path).
    pub fn compile(
        &self,
        source: &str,
        backend: SimulationBackend,
    ) -> Result<CompilationOutcome, ToolError> {
        let extra_args = match backend {
            SimulationBackend::Jvm => Vec::new(),
            SimulationBackend::Native => vec!["--target".to_string(), backend.as_str().to_string()],
        };
        let run = self.run(&extra_args, source)?;
        Ok(match run.exit_code {
            0 => CompilationOutcome::Success {
                compiled_model: run.stdout,
            },
            1 => CompilationOutcome::Failed {
                errors: parse_error_lines(&run.stdout),
            },
            exit_code => return Err(CliToolError::new(TOOL_NAME, exit_code, run.stderr).into()),
        })
    }

    /// Validates LISMA source without producing a compiled model.
    pub fn validate(&self, source: &str) -> Result<Vec<CompilationError>, ToolError> {
        let run = self.run(&["--validate".to_string()], source)?;
        Ok(match run.exit_code {
            0 => Vec::new(),
            1 => parse_error_lines(&run.stdout),
            exit_code => return Err(CliToolError::new(TOOL_NAME, exit_code, run.stderr).into()),
        })
    }

    fn run(&self, extra_args: &[String], source: &str) -> Result<ToolRun, ToolError> {
        let mut command = self.launcher.command(extra_args);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = crate::external::launcher::spawn_with_retry(&mut command)?;

        // Drain stdout and stderr on threads before writing stdin so a chatty
        // tool cannot deadlock the pipes (mirrors the reference's futures).
        let stdout_handle = capture_pipe(child.stdout.take().expect("piped stdout"), |bytes| bytes);
        // Lossy, as the reference's `decodeToString()`.
        let stderr_handle = capture_pipe(child.stderr.take().expect("piped stderr"), |bytes| {
            String::from_utf8_lossy(&bytes).into_owned()
        });

        // Write the source, then close stdin by dropping the handle.
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(source.as_bytes())?;
        }

        let status = child.wait()?;
        let stdout = stdout_handle.join().unwrap_or_default();
        let stderr = stderr_handle.join().unwrap_or_default();
        Ok(ToolRun {
            exit_code: status.code().unwrap_or(-1),
            stdout,
            stderr: stderr.trim().to_string(),
        })
    }
}

/// Parses the compiler's stdout into diagnostics (Kotlin `parseErrorLines`).
fn parse_error_lines(stdout: &[u8]) -> Vec<CompilationError> {
    String::from_utf8_lossy(stdout)
        .split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(parse_error_line)
        .collect()
}

/// Parses a `<row>:<col>:<message>` diagnostic line. Row/col of -1 mean the
/// error has no source position (Kotlin `parseErrorLine`).
fn parse_error_line(line: &str) -> CompilationError {
    // `first <= 0` in the reference: no colon, or the line starts with one.
    let Some(first) = line.find(':').filter(|index| *index > 0) else {
        return CompilationError {
            row: -1,
            column: -1,
            message: line.to_string(),
        };
    };
    let row = parse_position(&line[..first]);
    let rest = &line[first + 1..];
    let Some(second) = rest.find(':').filter(|index| *index > 0) else {
        return CompilationError {
            row,
            column: -1,
            message: rest.to_string(),
        };
    };
    CompilationError {
        row,
        column: parse_position(&rest[..second]),
        message: rest[second + 1..].to_string(),
    }
}

fn parse_position(value: &str) -> i32 {
    value.parse().unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_error_line_cases() {
        assert_eq!(
            parse_error_line("5:10:msg"),
            CompilationError {
                row: 5,
                column: 10,
                message: "msg".into()
            }
        );
        assert_eq!(
            parse_error_line("5:msg"),
            CompilationError {
                row: 5,
                column: -1,
                message: "msg".into()
            }
        );
        assert_eq!(
            parse_error_line(":msg"),
            CompilationError {
                row: -1,
                column: -1,
                message: ":msg".into()
            }
        );
        assert_eq!(
            parse_error_line("msg"),
            CompilationError {
                row: -1,
                column: -1,
                message: "msg".into()
            }
        );
        assert_eq!(
            parse_error_line("-1:-1:no position"),
            CompilationError {
                row: -1,
                column: -1,
                message: "no position".into()
            }
        );
        assert_eq!(
            parse_error_line("a:b:msg"),
            CompilationError {
                row: -1,
                column: -1,
                message: "msg".into()
            }
        );
        // The message keeps everything after the second colon.
        assert_eq!(
            parse_error_line("5:10:a:b"),
            CompilationError {
                row: 5,
                column: 10,
                message: "a:b".into()
            }
        );
    }

    const COMPILER_SCRIPT: &str = r#"
src=$(cat)
case "$src" in
  *BADSRC*)
    if [ "$1" = "--validate" ]; then printf '3:5:bad source\n'; exit 1; fi
    printf '3:5:bad source\n-1:-1:no position\n'
    exit 1
    ;;
  *)
    if [ "$1" = "--validate" ]; then exit 0; fi
    printf 'CLASSFILE'
    exit 0
    ;;
esac
"#;

    #[test]
    fn compile_and_validate_against_fake_cli() {
        let launcher = CliLauncher::with_path(crate::test_support::write_script(
            "compiler-basic",
            "compiler.sh",
            COMPILER_SCRIPT,
        ));
        let cli = LismaCompilerCli::new(launcher);

        match cli.compile("good lisma", SimulationBackend::Jvm).unwrap() {
            CompilationOutcome::Success { compiled_model } => {
                assert_eq!(compiled_model, b"CLASSFILE")
            }
            other => panic!("expected success, got {other:?}"),
        }
        match cli.compile("BADSRC here", SimulationBackend::Jvm).unwrap() {
            CompilationOutcome::Failed { errors } => assert_eq!(
                errors,
                vec![
                    CompilationError {
                        row: 3,
                        column: 5,
                        message: "bad source".into()
                    },
                    CompilationError {
                        row: -1,
                        column: -1,
                        message: "no position".into()
                    },
                ]
            ),
            other => panic!("expected failure, got {other:?}"),
        }

        assert!(cli.validate("good lisma").unwrap().is_empty());
        assert_eq!(
            cli.validate("BADSRC here").unwrap(),
            vec![CompilationError {
                row: 3,
                column: 5,
                message: "bad source".into()
            }]
        );
    }

    #[test]
    fn unexpected_exit_code_is_a_tool_failure() {
        let launcher = CliLauncher::with_path(crate::test_support::write_script(
            "compiler-fail",
            "compiler.sh",
            r#"
cat > /dev/null
echo "compiler crashed" >&2
exit 2
"#,
        ));
        let cli = LismaCompilerCli::new(launcher);
        match cli.compile("whatever", SimulationBackend::Jvm).unwrap_err() {
            ToolError::Cli(error) => {
                assert_eq!(error.exit_code(), 2);
                assert_eq!(error.stderr(), "compiler crashed");
                assert_eq!(error.tool_name(), TOOL_NAME);
            }
            other => panic!("expected a CLI failure, got {other}"),
        }
    }

    /// The native backend appends `--target native`; the JVM backend keeps
    /// the frozen invocation with no `--target` argument at all.
    #[test]
    fn compile_passes_the_target_flag_per_backend() {
        let dir = crate::test_support::temp_dir("compiler-target");
        let log = dir.join("args.log");
        let launcher_path = crate::test_support::write_script(
            "compiler-target",
            "compiler.sh",
            &format!(
                r#"
printf '%s\n' "$@" >> "{}"
cat > /dev/null
printf 'BYTES'
"#,
                log.display()
            ),
        );
        let cli = LismaCompilerCli::new(CliLauncher::with_path(launcher_path));

        cli.compile("good lisma", SimulationBackend::Jvm).unwrap();
        cli.compile("good lisma", SimulationBackend::Native)
            .unwrap();

        let logged_text = std::fs::read_to_string(&log).unwrap();
        let logged: Vec<&str> = logged_text.lines().collect();
        // The JVM invocation logs no arguments (frozen default); the native
        // one logs exactly `--target native`.
        assert_eq!(logged, vec!["", "--target", "native"]);
    }
}
