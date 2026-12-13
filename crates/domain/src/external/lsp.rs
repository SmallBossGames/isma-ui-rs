//! The `isma-lsp` client (Kotlin `Lsp/LspClient.cs`): JSON-RPC 2.0 over a
//! stdio transport, used only for semantic tokens (server-driven
//! highlighting). The reference handles no LSP diagnostics; validation comes
//! from the compiler CLI.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use serde_json::{Value, json};

use super::lsp_transport::LspTransport;

/// The response window allowed for one request (the reference's ten seconds).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// One semantic token: 0-based line, 0-based start char, length, and the
/// legend token type name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub line: i32,
    pub start_char: i32,
    pub length: i32,
    pub token_type: String,
}

/// Any failure of the LSP session.
#[derive(Debug)]
pub enum LspError {
    Io(std::io::Error),
    Timeout,
    Response(String),
}

impl std::fmt::Display for LspError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "LSP IO error: {error}"),
            Self::Timeout => write!(f, "LSP request timed out"),
            Self::Response(message) => write!(f, "LSP server error: {message}"),
        }
    }
}

impl std::error::Error for LspError {}

impl From<std::io::Error> for LspError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

#[derive(Default)]
struct ClientState {
    opened: HashSet<String>,
    versions: HashMap<String, i32>,
    initialized: bool,
    legend: Vec<String>,
}

type Pending = Arc<Mutex<HashMap<i64, mpsc::Sender<Result<Value, String>>>>>;

/// A session with the language server: lazily initialized, one open document
/// lifecycle per id, semantic-token queries and best-effort shutdown.
pub struct LspClient {
    transport: Arc<dyn LspTransport>,
    pending: Pending,
    next_id: AtomicI64,
    state: Mutex<ClientState>,
    closed: Arc<AtomicBool>,
    /// Re-entry guard for [`LspClient::shutdown`] (`Drop` calls it too).
    shutting_down: AtomicBool,
    reader: Mutex<Option<JoinHandle<()>>>,
}

impl LspClient {
    /// Starts the session; the reader thread is joined by [`LspClient::shutdown`].
    pub fn new(transport: Arc<dyn LspTransport>) -> Self {
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let reader_transport = transport.clone();
        let reader_pending = pending.clone();
        let reader_closed = closed.clone();
        let reader =
            thread::spawn(move || reader_loop(&*reader_transport, reader_pending, reader_closed));
        Self {
            transport,
            pending,
            next_id: AtomicI64::new(1),
            state: Mutex::new(ClientState::default()),
            closed,
            shutting_down: AtomicBool::new(false),
            reader: Mutex::new(Some(reader)),
        }
    }

    /// Requests semantic tokens for `text`, opening or updating the document
    /// first (first query opens at version 1, later queries send the full
    /// text at an incremented version).
    pub fn semantic_tokens(&self, document_id: &str, text: &str) -> Result<Vec<Token>, LspError> {
        self.ensure_initialized()?;
        let uri = document_uri(document_id);
        {
            let mut state = self.state.lock().expect("state lock");
            if state.opened.insert(document_id.to_string()) {
                state.versions.insert(document_id.to_string(), 1);
                self.notify(
                    "textDocument/didOpen",
                    json!({"textDocument": {"uri": uri, "languageId": "lisma", "version": 1, "text": text}}),
                )?;
            } else {
                let version = state.versions.get(document_id).copied().unwrap_or(1) + 1;
                state.versions.insert(document_id.to_string(), version);
                self.notify(
                    "textDocument/didChange",
                    json!({"textDocument": {"uri": uri, "version": version}, "contentChanges": [{"text": text}]}),
                )?;
            }
        }
        let result = self.request(
            "textDocument/semanticTokens/full",
            json!({"textDocument": {"uri": uri}}),
        )?;
        let legend = self.state.lock().expect("state lock").legend.clone();
        let data = result
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(decode_tokens(&data, &legend))
    }

    /// Closes an open document once; later calls do nothing.
    pub fn close_document(&self, document_id: &str) {
        let mut state = self.state.lock().expect("state lock");
        if !state.opened.remove(document_id) {
            return;
        }
        state.versions.remove(document_id);
        drop(state);
        let _ = self.notify(
            "textDocument/didClose",
            json!({"textDocument": {"uri": document_uri(document_id)}}),
        );
    }

    /// Shuts the session down best-effort: `shutdown` + `exit` when the
    /// server was initialized, then close the transport and join the reader.
    /// Idempotent (the reference guards with a `closed` flag; `Drop` calls
    /// this too).
    pub fn shutdown(&self) {
        if self.shutting_down.swap(true, Ordering::AcqRel) {
            return;
        }
        if self.state.lock().expect("state lock").initialized {
            // The reference sends an empty object — the reference server
            // parses `params` with `jsonObject`, which throws on `null`.
            // `closed` must stay false until the response arrives: the
            // reader loop exits on `closed` and would never deliver it.
            let _ = self.request("shutdown", json!({}));
            let _ = self.notify("exit", json!({}));
        }
        self.closed.store(true, Ordering::Release);
        self.transport.close();
        if let Some(reader) = self.reader.lock().expect("reader lock").take() {
            let _ = reader.join();
        }
    }

    fn ensure_initialized(&self) -> Result<(), LspError> {
        let mut state = self.state.lock().expect("state lock");
        if state.initialized {
            return Ok(());
        }
        let result = self.request(
            "initialize",
            json!({
                "processId": null,
                "rootUri": null,
                "capabilities": {},
                "clientInfo": {"name": "isma-ui", "version": "1.0"}
            }),
        )?;
        state.legend = result
            .pointer("/capabilities/semanticTokensProvider/legend/tokenTypes")
            .and_then(Value::as_array)
            .map(|types| {
                types
                    .iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        let _ = self.notify("initialized", json!({}));
        state.initialized = true;
        Ok(())
    }

    fn request(&self, method: &str, params: Value) -> Result<Value, LspError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::channel();
        self.pending
            .lock()
            .expect("pending lock")
            .insert(id, sender);
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if let Err(error) = self.transport.send(&message.to_string()) {
            self.pending.lock().expect("pending lock").remove(&id);
            return Err(error.into());
        }
        match receiver.recv_timeout(REQUEST_TIMEOUT) {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(LspError::Response(error)),
            Err(_) => {
                self.pending.lock().expect("pending lock").remove(&id);
                Err(LspError::Timeout)
            }
        }
    }

    fn notify(&self, method: &str, params: Value) -> std::io::Result<()> {
        let message = json!({"jsonrpc": "2.0", "method": method, "params": params});
        self.transport.send(&message.to_string())
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn document_uri(document_id: &str) -> String {
    format!("file:///isma/{document_id}.lisma")
}

/// Decodes the relative token stream against the server legend: five integers
/// per token (line delta, char delta, length, token type, token modifiers).
/// Within one line the char delta is relative to the previous token's start;
/// on a new line it is absolute (the reference resets `start` there).
fn decode_tokens(data: &[Value], legend: &[String]) -> Vec<Token> {
    let mut tokens = Vec::with_capacity(data.len() / 5);
    let mut line: i32 = 0;
    let mut start_char: i32 = 0;
    for chunk in data.chunks(5) {
        if chunk.len() < 5 {
            break;
        }
        let delta_line = chunk[0].as_i64().unwrap_or_default() as i32;
        let delta_start = chunk[1].as_i64().unwrap_or_default() as i32;
        line += delta_line;
        start_char = if delta_line == 0 {
            start_char + delta_start
        } else {
            delta_start
        };
        let length = chunk[2].as_i64().unwrap_or_default() as i32;
        let token_type = usize::try_from(chunk[3].as_i64().unwrap_or_default())
            .ok()
            .and_then(|index| legend.get(index))
            .cloned()
            .unwrap_or_else(|| "unknown".to_string());
        tokens.push(Token {
            line,
            start_char,
            length,
            token_type,
        });
    }
    tokens
}

fn reader_loop(transport: &dyn LspTransport, pending: Pending, closed: Arc<AtomicBool>) {
    while !closed.load(Ordering::Acquire) {
        let message = match transport.read_next() {
            Ok(Some(message)) => message,
            _ => break,
        };
        let parsed = match serde_json::from_str::<Value>(&message) {
            Ok(parsed) => parsed,
            Err(_) => continue,
        };
        let Some(id) = parsed.get("id").and_then(Value::as_i64) else {
            continue;
        };
        let sender = pending.lock().expect("pending lock").remove(&id);
        let Some(sender) = sender else {
            continue;
        };
        let result = match parsed.get("error") {
            Some(error) => Err(error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error")
                .to_string()),
            None => Ok(parsed.get("result").cloned().unwrap_or(Value::Null)),
        };
        let _ = sender.send(result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external::lsp_transport::FakeTransport;

    fn stubbed_client() -> (Arc<FakeTransport>, LspClient) {
        let fake = FakeTransport::new();
        fake.stub(
            "initialize",
            json!({"capabilities": {"semanticTokensProvider": {"legend": {"tokenTypes": ["keyword", "comment"]}}}}),
        );
        fake.stub(
            "textDocument/semanticTokens/full",
            json!({"data": [0, 5, 4, 0, 0, 0, 10, 7, 1, 0]}),
        );
        let client = LspClient::new(fake.clone());
        (fake, client)
    }

    #[test]
    fn initialize_handshake_and_token_decoding() {
        let (fake, client) = stubbed_client();
        let tokens = client.semantic_tokens("doc1", "state Main { }").unwrap();
        assert_eq!(
            tokens,
            vec![
                Token {
                    line: 0,
                    start_char: 5,
                    length: 4,
                    token_type: "keyword".to_string(),
                },
                Token {
                    line: 0,
                    start_char: 15,
                    length: 7,
                    token_type: "comment".to_string(),
                },
            ]
        );
        let sent = fake.sent_snapshot();
        assert_eq!(sent.len(), 4);
        assert!(sent[0].contains("\"initialize\""));
        assert!(sent[1].contains("\"initialized\""));
        assert!(sent[2].contains("textDocument/didOpen"));
        assert!(sent[2].contains("file:///isma/doc1.lisma"));
        assert!(sent[2].contains("\"version\":1"));
        assert!(sent[3].contains("textDocument/semanticTokens/full"));
    }

    #[test]
    fn edits_send_did_change_with_increasing_version() {
        let (fake, client) = stubbed_client();
        client.semantic_tokens("doc", "one").unwrap();
        client.semantic_tokens("doc", "two").unwrap();
        let change = fake
            .sent_snapshot()
            .into_iter()
            .find(|message| message.contains("didChange"))
            .expect("didChange sent");
        assert!(change.contains("\"version\":2"));
        assert!(change.contains("\"two\""));
    }

    #[test]
    fn close_document_sends_did_close_once() {
        let (fake, client) = stubbed_client();
        client.semantic_tokens("doc", "x").unwrap();
        client.close_document("doc");
        client.close_document("doc");
        let closes = fake
            .sent_snapshot()
            .into_iter()
            .filter(|message| message.contains("didClose"))
            .count();
        assert_eq!(closes, 1);
    }

    #[test]
    fn shutdown_sends_shutdown_and_exit() {
        let (fake, client) = stubbed_client();
        client.semantic_tokens("doc", "x").unwrap();
        client.shutdown();
        let sent = fake.sent_snapshot();
        assert!(sent.iter().any(|message| message.contains("\"shutdown\"")));
        assert!(sent.iter().any(|message| message.contains("\"exit\"")));
        assert!(fake.is_closed());
    }

    #[test]
    fn shutdown_without_initialize_skips_requests() {
        let fake = FakeTransport::new();
        let client = LspClient::new(fake.clone());
        client.shutdown();
        assert!(
            !fake
                .sent_snapshot()
                .iter()
                .any(|message| message.contains("shutdown"))
        );
        assert!(fake.is_closed());
    }

    #[test]
    fn error_responses_surface() {
        let fake = FakeTransport::new();
        fake.stub_error("initialize", "boom");
        let client = LspClient::new(fake.clone());
        match client.semantic_tokens("doc", "x") {
            Err(LspError::Response(message)) => assert_eq!(message, "boom"),
            other => panic!("expected error response, got {other:?}"),
        }
    }

    #[test]
    fn multi_line_tokens_reset_the_start_character() {
        // "kw\ncomment": the second token sits on line 1 at absolute column 3
        // — the reference resets `start` when the line delta is non-zero.
        let fake = FakeTransport::new();
        fake.stub(
            "initialize",
            json!({"capabilities": {"semanticTokensProvider": {"legend": {"tokenTypes": ["keyword", "comment"]}}}}),
        );
        fake.stub(
            "textDocument/semanticTokens/full",
            json!({"data": [0, 2, 2, 0, 0, 1, 3, 7, 1, 0]}),
        );
        let client = LspClient::new(fake);
        let tokens = client.semantic_tokens("doc", "kw\ncomment").unwrap();
        assert_eq!(
            tokens,
            vec![
                Token {
                    line: 0,
                    start_char: 2,
                    length: 2,
                    token_type: "keyword".to_string(),
                },
                Token {
                    line: 1,
                    start_char: 3,
                    length: 7,
                    token_type: "comment".to_string(),
                },
            ]
        );
    }

    #[test]
    fn out_of_range_token_type_falls_back_to_unknown() {
        let fake = FakeTransport::new();
        fake.stub(
            "initialize",
            json!({"capabilities": {"semanticTokensProvider": {"legend": {"tokenTypes": ["keyword"]}}}}),
        );
        fake.stub(
            "textDocument/semanticTokens/full",
            json!({"data": [0, 0, 3, 9, 0]}),
        );
        let client = LspClient::new(fake);
        let tokens = client.semantic_tokens("doc", "abc").unwrap();
        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].token_type, "unknown");
    }

    #[test]
    fn lifecycle_messages_carry_object_params() {
        // The reference server parses `params` with kotlinx `jsonObject`,
        // which throws on `null` — the reference client always sends `{}`
        // for `initialized`, `shutdown` and `exit`.
        let (fake, client) = stubbed_client();
        client.semantic_tokens("doc", "x").unwrap();
        client.shutdown();
        let sent = fake.sent_snapshot();
        for method in ["initialized", "shutdown", "exit"] {
            let message = sent
                .iter()
                .find(|message| message.contains(&format!("\"{method}\"")))
                .unwrap_or_else(|| panic!("no {method} message in {sent:?}"));
            let parsed: serde_json::Value = serde_json::from_str(message).unwrap();
            assert_eq!(
                parsed.get("params"),
                Some(&json!({})),
                "{method} must carry an empty-object params, got {message}"
            );
        }
        // A second shutdown is a no-op (the reference guards with `closed`).
        client.shutdown();
        assert_eq!(
            sent.iter()
                .filter(|message| message.contains("\"exit\""))
                .count(),
            fake.sent_snapshot()
                .iter()
                .filter(|message| message.contains("\"exit\""))
                .count()
        );
    }
}
