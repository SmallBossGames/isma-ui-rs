//! LSP stdio transport (Kotlin `Lsp/ProcessLspTransport.cs`): JSON-RPC 2.0
//! messages with `Content-Length` framing over a child process's stdio.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

#[cfg(test)]
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Condvar},
};

#[cfg(test)]
use serde_json::{Value, json};

use super::active::send_signal;

/// The grace period before hard-killing an unresponsive server, mirroring
/// the reference's `CliProcess` two-second grace.
const GRACEFUL_EXIT_TIMEOUT: Duration = Duration::from_secs(2);

/// A bidirectional JSON-RPC message stream. One reader and one writer side
/// per transport; implementations must be safe to share across threads.
pub trait LspTransport: Send + Sync {
    /// Writes one framed message.
    fn send(&self, message: &str) -> io::Result<()>;

    /// Reads the next framed message; `None` at end of stream.
    fn read_next(&self) -> io::Result<Option<String>>;

    /// Closes the stream and terminates the backing process, if any.
    fn close(&self);
}

/// Speaks LSP to a child process (the `isma-lsp` script) over its stdio.
pub struct ProcessTransport {
    stdin: Mutex<Option<ChildStdin>>,
    reader: Mutex<BufReader<ChildStdout>>,
    child: Mutex<Option<Child>>,
    pid: u32,
}

impl ProcessTransport {
    /// Starts the server and wires its stdio; the child's stderr is drained
    /// to the process log, as in the reference.
    pub fn spawn(program: &Path) -> io::Result<Self> {
        let mut command = Command::new(program);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = crate::external::launcher::spawn_with_retry(&mut command)?;
        let pid = child.id();
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "child stdin unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "child stdout unavailable"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "child stderr unavailable"))?;
        thread::spawn(move || {
            let mut stderr = stderr;
            let mut buffer = [0u8; 4096];
            loop {
                match stderr.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        eprint!("[isma-lsp] {}", String::from_utf8_lossy(&buffer[..count]))
                    }
                }
            }
        });
        Ok(Self {
            stdin: Mutex::new(Some(stdin)),
            reader: Mutex::new(BufReader::new(stdout)),
            child: Mutex::new(Some(child)),
            pid,
        })
    }
}

impl LspTransport for ProcessTransport {
    fn send(&self, message: &str) -> io::Result<()> {
        let mut stdin = self.stdin.lock().expect("stdin lock");
        match stdin.as_mut() {
            Some(stdin) => {
                write!(
                    stdin,
                    "Content-Length: {}\r\n\r\n{}",
                    message.len(),
                    message
                )?;
                stdin.flush()
            }
            None => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "transport closed",
            )),
        }
    }

    fn read_next(&self) -> io::Result<Option<String>> {
        let mut reader = self.reader.lock().expect("reader lock");
        let mut content_length = None;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 {
                return Ok(None);
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some(value) = trimmed.strip_prefix("Content-Length:") {
                content_length = value.trim().parse::<usize>().ok();
            }
        }
        // A missing Content-Length is a malformed header; a zero length is a
        // valid empty message (the reference returns it as an empty string).
        let Some(content_length) = content_length else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed header: no Content-Length",
            ));
        };
        let mut buffer = vec![0u8; content_length];
        reader.read_exact(&mut buffer)?;
        Ok(Some(String::from_utf8_lossy(&buffer).into_owned()))
    }

    fn close(&self) {
        // Dropping stdin signals end-of-stream to the server; then SIGTERM
        // with a grace period and a hard kill, as the reference's process
        // handling.
        drop(self.stdin.lock().expect("stdin lock").take());
        let mut child = self.child.lock().expect("child lock");
        let Some(child) = child.as_mut() else {
            return;
        };
        send_signal(self.pid, "TERM");
        let deadline = Instant::now() + GRACEFUL_EXIT_TIMEOUT;
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// An in-memory transport for tests: canned responses are emitted when the
/// matching request arrives, so responses can never race the request that
/// will ask for them.
#[cfg(test)]
pub struct FakeTransport {
    inner: Arc<Mutex<FakeState>>,
    cvar: Arc<Condvar>,
}

#[cfg(test)]
#[derive(Default)]
struct FakeState {
    incoming: VecDeque<String>,
    sent: Vec<String>,
    stubs: HashMap<String, Value>,
    stubbed_errors: HashMap<String, String>,
    closed: bool,
}

#[cfg(test)]
impl FakeTransport {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(Mutex::new(FakeState::default())),
            cvar: Arc::new(Condvar::new()),
        })
    }

    /// Answers any request of `method` with `result`.
    pub fn stub(&self, method: &str, result: Value) {
        self.inner
            .lock()
            .expect("fake lock")
            .stubs
            .insert(method.to_string(), result);
    }

    /// Answers any request of `method` with a JSON-RPC error.
    pub fn stub_error(&self, method: &str, message: &str) {
        self.inner
            .lock()
            .expect("fake lock")
            .stubbed_errors
            .insert(method.to_string(), message.to_string());
    }

    pub fn sent_snapshot(&self) -> Vec<String> {
        self.inner.lock().expect("fake lock").sent.clone()
    }

    pub fn is_closed(&self) -> bool {
        self.inner.lock().expect("fake lock").closed
    }
}

#[cfg(test)]
impl LspTransport for FakeTransport {
    fn send(&self, message: &str) -> io::Result<()> {
        let mut state = self.inner.lock().expect("fake lock");
        state.sent.push(message.to_string());
        if let Ok(parsed) = serde_json::from_str::<Value>(message) {
            let request = (
                parsed.get("id").and_then(Value::as_i64),
                parsed.get("method").and_then(Value::as_str),
            );
            if let (Some(id), Some(method)) = request {
                let response = if let Some(error) = state.stubbed_errors.get(method) {
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -1, "message": error}})
                } else if let Some(result) = state.stubs.get(method) {
                    json!({"jsonrpc": "2.0", "id": id, "result": result})
                } else {
                    json!({"jsonrpc": "2.0", "id": id, "result": null})
                };
                state.incoming.push_back(response.to_string());
                self.cvar.notify_one();
            }
        }
        Ok(())
    }

    fn read_next(&self) -> io::Result<Option<String>> {
        let mut state = self.inner.lock().expect("fake lock");
        loop {
            if let Some(message) = state.incoming.pop_front() {
                return Ok(Some(message));
            }
            if state.closed {
                return Ok(None);
            }
            state = self.cvar.wait(state).expect("fake wait");
        }
    }

    fn close(&self) {
        let mut state = self.inner.lock().expect("fake lock");
        state.closed = true;
        self.cvar.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake server that frames two messages — an empty one first — then
    /// stays alive until killed (`exec` so the kill hits the server itself).
    #[test]
    fn reads_framed_messages_including_a_zero_length_body() {
        let script = crate::test_support::write_script(
            "lsp-transport",
            "server.sh",
            r#"
printf 'Content-Length: 0\r\n\r\nContent-Length: 5\r\n\r\nhello'
exec sleep 30
"#,
        );
        let transport = ProcessTransport::spawn(&script).unwrap();
        assert_eq!(transport.read_next().unwrap().as_deref(), Some(""));
        assert_eq!(transport.read_next().unwrap().as_deref(), Some("hello"));
        transport.close();
    }
}
