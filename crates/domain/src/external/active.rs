//! A running simulation runner process (Kotlin `cli/ActiveSimulation.kt`).
//!
//! Reads the runner's stdout (the ISMA exchange binary format) on a
//! background thread, tees every byte into a result file and exposes the
//! TIME column of each streamed row for progress tracking.

use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Mutex,
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::external::dtos::CachedSimulationResult;
use crate::external::launcher::{CliLauncher, unique_id, work_dir};
use crate::external::{CliToolError, ToolError};

/// Buffer sizes mirroring the reference: bulk row reads plus a buffered sink
/// keep the pipe drained at full speed.
const SOURCE_BUFFER_SIZE: usize = 32 * 1024;
const SINK_BUFFER_SIZE: usize = 8 * 1024;
const GRACEFUL_EXIT_TIMEOUT: Duration = Duration::from_secs(2);

enum StreamEvent {
    Time(f64),
    End,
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
        let mut stderr = child.stderr.take().expect("piped stderr");
        let stderr_handle = thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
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
        })
    }

    /// Blocks until the next TIME value of an integration step is available.
    /// Returns `None` when the stream has ended (the run finished or was
    /// cancelled) — there is no exception-based completion.
    pub fn take_time(&self) -> Option<f64> {
        match self.times.lock().expect("times lock").recv() {
            Ok(StreamEvent::Time(time)) => Some(time),
            Ok(StreamEvent::End) | Err(_) => None,
        }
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
    pub fn cancel(&self) {
        send_signal(self.pid, "TERM");
        let deadline = Instant::now() + GRACEFUL_EXIT_TIMEOUT;
        while Instant::now() < deadline {
            if matches!(
                self.child.lock().expect("child lock").try_wait(),
                Ok(Some(_))
            ) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        send_signal(self.pid, "KILL");
    }
}

/// Best-effort signal delivery via the `kill` utility, as the reference does.
pub(crate) fn send_signal(pid: u32, signal: &str) {
    let _ = Command::new("kill")
        .arg(format!("-{signal}"))
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Tees the runner's stdout into the result file while parsing rows; sends
/// each row's TIME value for progress tracking. Any stream error simply ends
/// the stream (the reference logs and ends).
fn stream_result(
    source: impl Read,
    sink: File,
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
        loop {
            if !read_exact_tee(&mut input, &mut sink, &mut row)? {
                break; // clean end of stream, or a truncated partial row
            }
            let time = f64::from_be_bytes(row[..8].try_into().expect("8 bytes"));
            if times_tx.send(StreamEvent::Time(time)).is_err() {
                break; // the handle is gone
            }
        }
        Ok(())
    })();
    let _ = outcome;
    let _ = times_tx.send(StreamEvent::End);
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
