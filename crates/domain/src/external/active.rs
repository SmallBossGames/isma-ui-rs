//! A running simulation runner process (Kotlin `cli/ActiveSimulation.kt`).
//!
//! Reads the runner's stdout (the ISMA exchange binary format) on a
//! background thread, tees every byte into a result file and exposes the
//! TIME column and the cumulative row count of each streamed row for
//! progress tracking and live run observability.

use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    path::PathBuf,
    process::{Child, Stdio},
    sync::{
        Mutex,
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
};

use crate::external::dtos::CachedSimulationResult;
use crate::external::errors::{CliToolError, ToolError};
use crate::external::launcher::{CliLauncher, capture_pipe, terminate_child, unique_id, work_dir};

/// Buffer sizes mirroring the reference: bulk row reads plus a buffered sink
/// keep the pipe drained at full speed.
const SOURCE_BUFFER_SIZE: usize = 32 * 1024;
const SINK_BUFFER_SIZE: usize = 8 * 1024;

enum StreamEvent {
    /// A streamed row: its TIME value and the cumulative row count (the
    /// throughput signal for live run observability).
    Time(f64, u64),
    End,
    /// The result sink failed mid-run (e.g. a full filesystem): the stream
    /// cannot continue, and the failure must surface instead of freezing
    /// progress while the runner keeps computing.
    Failed(String),
}

/// A started runner process: streams its result to a cache file, reports
/// progress times, can be cancelled, and yields the finished result.
pub struct ActiveSimulation {
    tool_name: String,
    pid: u32,
    result_file: PathBuf,
    child: Mutex<Child>,
    stream: Mutex<Option<JoinHandle<()>>>,
    stderr: Mutex<Option<JoinHandle<String>>>,
    header: Mutex<Receiver<Vec<String>>>,
    times: Mutex<Receiver<StreamEvent>>,
    error: Mutex<Option<String>>,
}

impl ActiveSimulation {
    /// Launches the runner and starts streaming its result.
    pub fn start(
        launcher: &CliLauncher,
        tool_name: &str,
        args: &[String],
    ) -> Result<Self, ToolError> {
        let mut command = launcher.command(args);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = crate::external::launcher::spawn_with_retry(&mut command)?;
        let pid = child.id();

        let stdout = child.stdout.take().expect("piped stdout");
        // Lossy, as the reference's `decodeToString()`.
        let stderr_handle = capture_pipe(child.stderr.take().expect("piped stderr"), |bytes| {
            String::from_utf8_lossy(&bytes).into_owned()
        });

        let result_file = work_dir()?.join(format!("isma-simulation-{}.bin", unique_id()));
        let sink = File::create(&result_file)?;

        let (header_tx, header_rx) = mpsc::channel();
        let (times_tx, times_rx) = mpsc::channel();
        let stream_handle = thread::spawn(move || stream_result(stdout, sink, header_tx, times_tx));

        Ok(Self {
            tool_name: tool_name.to_string(),
            pid,
            result_file,
            child: Mutex::new(child),
            stream: Mutex::new(Some(stream_handle)),
            stderr: Mutex::new(Some(stderr_handle)),
            header: Mutex::new(header_rx),
            times: Mutex::new(times_rx),
            error: Mutex::new(None),
        })
    }

    /// Blocks until the next integration step is available: its TIME value
    /// and the cumulative row count. Returns `None` when the stream has
    /// ended (the run finished or was cancelled) — there is no
    /// exception-based completion.
    pub fn take_progress(&self) -> Option<(f64, u64)> {
        match self.times.lock().expect("times lock").recv() {
            Ok(StreamEvent::Time(time, rows)) => Some((time, rows)),
            Ok(StreamEvent::End) => None,
            Ok(StreamEvent::Failed(message)) => {
                *self.error.lock().expect("error lock") = Some(message);
                None
            }
            Err(_) => None,
        }
    }

    /// Blocks until the next TIME value of an integration step is available.
    /// Returns `None` when the stream has ended (the run finished or was
    /// cancelled) — there is no exception-based completion.
    pub fn take_time(&self) -> Option<f64> {
        self.take_progress().map(|(time, _)| time)
    }

    /// Waits for the run to finish and returns the result. Fails when the
    /// run failed; the partial result file is removed, as in the reference.
    pub fn get_result(&self) -> Result<CachedSimulationResult, ToolError> {
        let exit_code = {
            let mut child = self.child.lock().expect("child lock");
            child.wait()?.code().unwrap_or(-1)
        };
        // Wait for the stdout stream to drain so the result file is complete.
        if let Some(handle) = self.stream.lock().expect("stream lock").take() {
            let _ = handle.join();
        }
        let stderr = self
            .stderr
            .lock()
            .expect("stderr lock")
            .take()
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default();

        // A broken sink means the result file is truncated even when the
        // runner exited cleanly: fail instead of handing out a partial file.
        if let Some(message) = self.error.lock().expect("error lock").take() {
            let _ = std::fs::remove_file(&self.result_file);
            return Err(io::Error::other(message).into());
        }
        if exit_code != 0 {
            let _ = std::fs::remove_file(&self.result_file);
            return Err(CliToolError::new(&self.tool_name, exit_code, stderr.trim()).into());
        }
        let column_names = self
            .header
            .lock()
            .expect("header lock")
            .try_recv()
            .unwrap_or_default();
        Ok(CachedSimulationResult {
            file: self.result_file.clone(),
            column_names,
        })
    }

    /// Cancels the run: graceful termination of the runner (SIGTERM, two
    /// seconds grace), hard kill as a fallback (Kotlin `CliProcess.terminate`).
    /// A run that already finished — or whose process `get_result` already
    /// reaped — is left alone; the reference guards with `isAlive` first.
    pub fn cancel(&self) {
        {
            let mut child = self.child.lock().expect("child lock");
            // `Ok(Some(_))`: exited on its own. `Err`: already reaped — the
            // pid may belong to another process by now, never signal it.
            if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                return;
            }
        }
        let mut child = self.child.lock().expect("child lock");
        terminate_child(&mut child, self.pid);
    }
}

/// Tees the runner's stdout into the result file while parsing rows; sends
/// each row's TIME value and the cumulative row count for progress tracking.
/// A sink failure ends the stream with [`StreamEvent::Failed`] so the run
/// fails honestly instead of freezing progress over a truncated result.
fn stream_result<W: Write>(
    source: impl Read,
    sink: W,
    header_tx: Sender<Vec<String>>,
    times_tx: Sender<StreamEvent>,
) {
    let mut input = BufReader::with_capacity(SOURCE_BUFFER_SIZE, source);
    let mut sink = BufWriter::with_capacity(SINK_BUFFER_SIZE, sink);
    let outcome = (|| -> io::Result<()> {
        let column_count = read_u16_tee(&mut input, &mut sink)?;
        let mut names = Vec::with_capacity(column_count as usize);
        for _ in 0..column_count {
            let len = read_u16_tee(&mut input, &mut sink)?;
            let mut buf = vec![0u8; len as usize];
            read_exact_tee(&mut input, &mut sink, &mut buf)?;
            names.push(String::from_utf8_lossy(&buf).into_owned());
        }
        // The runner emits TIME as the first column: both references read the
        // first double of every row (`rowView.getDouble(0)`, the leading
        // `ReadDoubleBE`) — no header lookup, a name mismatch must not
        // silently stop progress reporting.
        let _ = header_tx.send(names);
        if column_count == 0 {
            // No columns: the reference's row loop would index out of bounds
            // and end the stream; mirror the effective outcome.
            return Ok(());
        }

        // Read whole rows: the runner emits one row per integration step, and
        // writing each 8-byte double straight to the file back-pressures the
        // pipe and stalls the runner.
        let mut row = vec![0u8; column_count as usize * 8];
        let mut rows = 0u64;
        loop {
            if !read_exact_tee(&mut input, &mut sink, &mut row)? {
                break; // clean end of stream, or a truncated partial row
            }
            rows += 1;
            let time = f64::from_be_bytes(row[..8].try_into().expect("8 bytes"));
            if times_tx.send(StreamEvent::Time(time, rows)).is_err() {
                break; // the handle is gone
            }
        }
        Ok(())
    })();
    match &outcome {
        Ok(()) => {
            let _ = times_tx.send(StreamEvent::End);
        }
        // A source EOF is the runner finishing (or exiting without writing):
        // benign here, the exit code decides the outcome. Only sink write
        // failures mean the result cannot be trusted.
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            let _ = times_tx.send(StreamEvent::End);
        }
        Err(error) => {
            let _ = times_tx.send(StreamEvent::Failed(error.to_string()));
        }
    }
    let _ = sink.flush();
}

/// Reads exactly `buf`, teeing it into `sink`. `Ok(false)` marks the end of
/// stream — a clean boundary or a truncated partial read (the reference
/// discards the partial row on `EOFException`).
fn read_exact_tee(
    input: &mut impl Read,
    sink: &mut impl Write,
    buf: &mut [u8],
) -> io::Result<bool> {
    match input.read_exact(buf) {
        Ok(()) => {
            sink.write_all(buf)?;
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error),
    }
}

fn read_u16_tee(input: &mut impl Read, sink: &mut impl Write) -> io::Result<u16> {
    let mut buf = [0u8; 2];
    if !read_exact_tee(input, sink, &mut buf)? {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
    }
    Ok(u16::from_be_bytes(buf))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external::launcher::CliLauncher;
    use std::time::{Duration, Instant};

    /// One column (TIME), one row at time 0.5, clean exit.
    fn one_row_payload() -> Vec<u8> {
        let mut bytes = vec![0u8, 1, 0, 4];
        bytes.extend_from_slice(b"TIME");
        bytes.extend_from_slice(&0.5f64.to_be_bytes());
        bytes
    }

    #[test]
    fn streams_rows_and_reports_the_result() {
        let dir = crate::test_support::temp_dir("active-stream");
        let payload = dir.join("payload.bin");
        std::fs::write(&payload, one_row_payload()).unwrap();
        let script = crate::test_support::write_script(
            "active-stream",
            "runner.sh",
            &format!("cat '{}'", payload.display()),
        );
        let launcher = CliLauncher::with_path(script);
        let simulation = ActiveSimulation::start(&launcher, "simulation-runner-cli", &[]).unwrap();

        assert_eq!(simulation.take_time(), Some(0.5));
        assert_eq!(simulation.take_time(), None); // end of stream

        let result = simulation.get_result().unwrap();
        assert_eq!(result.column_names, ["TIME"]);
        assert_eq!(std::fs::read(&result.file).unwrap(), one_row_payload());
    }

    /// A sink that rejects every write (a full filesystem): the stream ends
    /// with a failure event, not a clean end.
    #[test]
    fn a_failing_sink_ends_the_stream_with_a_failure() {
        struct FailingSink;
        impl Write for FailingSink {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(
                    io::ErrorKind::StorageFull,
                    "No space left on device",
                ))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        // More rows than the sink buffer holds, so the stream must write
        // through to the (failing) sink mid-run.
        let mut bytes = vec![0u8, 1, 0, 4];
        bytes.extend_from_slice(b"TIME");
        for row in 0..2000 {
            bytes.extend_from_slice(&(row as f64).to_be_bytes());
        }
        let (header_tx, _header_rx) = mpsc::channel();
        let (times_tx, times_rx) = mpsc::channel();
        let stream = thread::spawn(move || {
            stream_result(
                std::io::Cursor::new(bytes),
                FailingSink,
                header_tx,
                times_tx,
            )
        });
        stream.join().unwrap();

        let mut saw_failure = false;
        while let Ok(event) = times_rx.recv() {
            if matches!(event, StreamEvent::Failed(message) if message.contains("No space left")) {
                saw_failure = true;
                break;
            }
        }
        assert!(
            saw_failure,
            "a failing sink must end the stream with a failure event"
        );
    }

    /// The runner's contract: TIME is the first column, so progress reads the
    /// first double of every row and ignores the rest.
    #[test]
    fn reports_time_from_the_first_column() {
        let dir = crate::test_support::temp_dir("active-stream-first-column");
        let payload = dir.join("payload.bin");
        let mut bytes = vec![0u8, 2];
        bytes.extend_from_slice(&[0u8, 4]);
        bytes.extend_from_slice(b"TIME");
        bytes.extend_from_slice(&[0u8, 5]);
        bytes.extend_from_slice(b"VALUE");
        bytes.extend_from_slice(&1.25f64.to_be_bytes());
        bytes.extend_from_slice(&9.0f64.to_be_bytes());
        std::fs::write(&payload, bytes).unwrap();
        let script = crate::test_support::write_script(
            "active-stream-first-column",
            "runner.sh",
            &format!("cat '{}'", payload.display()),
        );
        let launcher = CliLauncher::with_path(script);
        let simulation = ActiveSimulation::start(&launcher, "simulation-runner-cli", &[]).unwrap();

        assert_eq!(simulation.take_time(), Some(1.25));
        assert_eq!(simulation.take_time(), None);
    }

    /// The row counter is cumulative: every step reports its index, so the
    /// UI can show rows/s throughput while the run streams.
    #[test]
    fn reports_cumulative_row_counts() {
        let dir = crate::test_support::temp_dir("active-row-count");
        let payload = dir.join("payload.bin");
        let mut bytes = vec![0u8, 1, 0, 4];
        bytes.extend_from_slice(b"TIME");
        for time in [0.5f64, 1.0, 1.5] {
            bytes.extend_from_slice(&time.to_be_bytes());
        }
        std::fs::write(&payload, bytes).unwrap();
        let script = crate::test_support::write_script(
            "active-row-count",
            "runner.sh",
            &format!("cat '{}'", payload.display()),
        );
        let launcher = CliLauncher::with_path(script);
        let simulation = ActiveSimulation::start(&launcher, "simulation-runner-cli", &[]).unwrap();

        assert_eq!(simulation.take_progress(), Some((0.5, 1)));
        assert_eq!(simulation.take_progress(), Some((1.0, 2)));
        assert_eq!(simulation.take_progress(), Some((1.5, 3)));
        assert_eq!(simulation.take_progress(), None);
        // take_time stays the time-only view of the same (now drained) stream.
        assert_eq!(simulation.take_time(), None);
    }

    #[test]
    fn cancel_after_the_run_finished_returns_immediately() {
        let dir = crate::test_support::temp_dir("active-cancel-done");
        let payload = dir.join("payload.bin");
        std::fs::write(&payload, one_row_payload()).unwrap();
        let script = crate::test_support::write_script(
            "active-cancel-done",
            "runner.sh",
            &format!("cat '{}'", payload.display()),
        );
        let launcher = CliLauncher::with_path(script);
        let simulation = ActiveSimulation::start(&launcher, "simulation-runner-cli", &[]).unwrap();
        simulation.get_result().unwrap(); // the process exited and was reaped

        // The reference checks `isAlive` before signalling: a finished run
        // must not spin the two-second grace period, and a reaped process
        // must not be sent SIGKILL on a possibly recycled pid.
        let started = Instant::now();
        simulation.cancel();
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn cancel_terminates_a_running_simulation() {
        // `exec` keeps the runner a single process (as the real CLI is): a
        // plain `sleep 30` would orphan a pipe-holding child that keeps the
        // result stream open after the runner itself is terminated.
        let script = crate::test_support::write_script(
            "active-cancel-running",
            "runner.sh",
            "exec sleep 30\n",
        );
        let launcher = CliLauncher::with_path(script);
        let simulation = ActiveSimulation::start(&launcher, "simulation-runner-cli", &[]).unwrap();

        let started = Instant::now();
        simulation.cancel();
        // SIGTERM ends the process promptly — no hard-kill fallback needed.
        assert!(started.elapsed() < Duration::from_secs(5));
        // The terminated run is a failure: no result, and its file is removed.
        let result_file = simulation.result_file.clone();
        assert!(simulation.get_result().is_err());
        assert!(!result_file.exists());
    }
}
