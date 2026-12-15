//! A small synchronous LSP client over stdio.
//!
//! Design notes:
//! * The writer and reader run on dedicated threads, so callers can issue
//!   requests from any thread (including `smol::unblock` inside GPUI).
//! * `request*` blocks the calling thread until the response arrives or the
//!   timeout expires. Never call it from the UI thread.
//! * Server-initiated requests (`workspace/configuration`,
//!   `client/registerCapability`, ...) are answered automatically with a
//!   generic response so servers such as `gopls` do not stall.

use std::{
    collections::{HashMap, VecDeque},
    io::{BufRead, BufReader, BufWriter, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU64, Ordering},
        mpsc::{self, Sender},
    },
    time::Duration,
};

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use url::Url;

use crate::error::{Error, Result};

use super::framing::{encode_message, read_message};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// How many recent stderr lines are kept for error reports.
const STDERR_KEEP: usize = 40;

/// A server-initiated request that the application must handle itself.
///
/// Today only `workspace/applyEdit` is queued: the reader thread must not block
/// on the UI, and the server expects a `{applied: ...}` reply through
/// [`LspClient::respond`].
#[derive(Debug, Clone)]
pub struct ServerRequest {
    pub id: i64,
    pub method: String,
    pub params: Value,
}

/// How the server wants document changes delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncKind {
    None,
    Full,
    Incremental,
}

impl SyncKind {
    fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::None,
            2 => Self::Incremental,
            _ => Self::Full,
        }
    }
}

/// One incremental `textDocument/didChange` entry.
///
/// Positions use the same convention as the rest of the client: zero-based
/// line and character offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextChange {
    pub start_line: u32,
    pub start_character: u32,
    pub end_line: u32,
    pub end_character: u32,
    pub text: String,
}

/// Handle to a running language server process.
#[derive(Clone)]
pub struct LspClient {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Diagnostics {
    documents: HashMap<String, Vec<Value>>,
    changed: bool,
}

struct Inner {
    child: Mutex<Child>,
    outbound: Sender<Vec<u8>>,
    pending: Arc<Mutex<HashMap<i64, Sender<Value>>>>,
    diagnostics: Arc<Mutex<Diagnostics>>,
    /// Last stderr lines, kept for attaching a reason to failed requests/crashes.
    stderr_recent: Arc<Mutex<VecDeque<String>>>,
    /// Stderr lines not yet drained into the application's `lsp.log`.
    stderr_pending: Arc<Mutex<VecDeque<String>>>,
    /// Server requests that need application handling (`workspace/applyEdit`).
    server_requests: Arc<Mutex<VecDeque<ServerRequest>>>,
    /// Incremented whenever the server asks the client to apply an edit.
    apply_generation: Arc<AtomicU64>,
    next_id: AtomicI64,
    alive: Arc<AtomicBool>,
    sync_kind: AtomicU8,
    formatting: AtomicBool,
}

impl LspClient {
    /// Spawn a language server process. `root` becomes its working directory.
    pub fn spawn(command: &str, args: &[String], root: &Path) -> Result<Self> {
        let mut command = Command::new(command);
        command.args(args).current_dir(root);
        Self::spawn_command(command)
    }

    /// Spawn an already configured process.
    ///
    /// Used when the server is not a local executable: for example, a WSL
    /// project launches `wsl.exe` with a Linux working directory and execs
    /// `gopls`, so there is no Windows-side working directory.
    pub fn spawn_command(mut command: Command) -> Result<Self> {
        // The IDE is a GUI app; console children such as `wsl.exe` or `gopls`
        // must not open a terminal window on Windows.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| Error::Protocol("language server has no stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| Error::Protocol("language server has no stdout".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| Error::Protocol("language server has no stderr".into()))?;

        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();

        // Writer thread.
        std::thread::Builder::new()
            .name("lsp-writer".into())
            .spawn(move || {
                let mut writer = BufWriter::new(stdin);
                for bytes in out_rx {
                    if writer.write_all(&bytes).is_err() || writer.flush().is_err() {
                        break;
                    }
                }
            })?;

        let pending: Arc<Mutex<HashMap<i64, Sender<Value>>>> = Arc::new(Mutex::new(HashMap::new()));
        let diagnostics = Arc::new(Mutex::new(Diagnostics::default()));
        let stderr_recent = Arc::new(Mutex::new(VecDeque::new()));
        let stderr_pending = Arc::new(Mutex::new(VecDeque::new()));
        let server_requests = Arc::new(Mutex::new(VecDeque::new()));
        let apply_generation = Arc::new(AtomicU64::new(0));

        // Reader thread. It also needs the outbound channel to answer
        // server-initiated requests.
        let reader_pending = pending.clone();
        let reader_diagnostics = diagnostics.clone();
        let reader_outbound = out_tx.clone();
        let reader_requests = server_requests.clone();
        let reader_apply = apply_generation.clone();
        let alive = Arc::new(AtomicBool::new(true));
        let reader_alive = alive.clone();
        std::thread::Builder::new()
            .name("lsp-reader".into())
            .spawn(move || {
                reader_loop(
                    stdout,
                    reader_pending,
                    reader_diagnostics,
                    reader_outbound,
                    reader_requests,
                    reader_apply,
                    reader_alive,
                );
            })?;

        // Keep recent stderr lines for error reports and forward them so they
        // still show up in a terminal during development.
        let recent_stderr = stderr_recent.clone();
        let pending_stderr = stderr_pending.clone();
        std::thread::Builder::new()
            .name("lsp-stderr".into())
            .spawn(move || {
                for line in BufReader::new(stderr)
                    .lines()
                    .map_while(std::result::Result::ok)
                {
                    eprintln!("[lsp] {line}");
                    let line: String = line.chars().take(500).collect();
                    if let Ok(mut recent) = recent_stderr.lock() {
                        if recent.len() == STDERR_KEEP {
                            recent.pop_front();
                        }
                        recent.push_back(line.clone());
                    }
                    if let Ok(mut pending) = pending_stderr.lock() {
                        if pending.len() >= 200 {
                            pending.pop_front();
                        }
                        pending.push_back(line);
                    }
                }
            })?;

        Ok(Self {
            inner: Arc::new(Inner {
                child: Mutex::new(child),
                outbound: out_tx,
                pending,
                diagnostics,
                stderr_recent,
                stderr_pending,
                server_requests,
                apply_generation,
                next_id: AtomicI64::new(1),
                alive,
                formatting: AtomicBool::new(false),
                sync_kind: AtomicU8::new(SyncKind::Full as u8),
            }),
        })
    }

    /// Most recent stderr lines (oldest first), for failure reasons.
    pub fn stderr_tail(&self, max: usize) -> Vec<String> {
        let recent = self
            .inner
            .stderr_recent
            .lock()
            .expect("stderr mutex poisoned");
        let skip = recent.len().saturating_sub(max);
        recent.iter().skip(skip).cloned().collect()
    }

    /// Drain stderr lines not yet written to the application log.
    pub fn take_log_lines(&self) -> Vec<String> {
        let mut pending = self
            .inner
            .stderr_pending
            .lock()
            .expect("stderr mutex poisoned");
        std::mem::take(&mut *pending).into_iter().collect()
    }

    /// Server-initiated requests queued by the reader thread. The caller must
    /// answer each one with [`Self::respond`] (or [`Self::respond_error`]).
    pub fn take_server_requests(&self) -> Vec<ServerRequest> {
        let mut queue = self
            .inner
            .server_requests
            .lock()
            .expect("server requests mutex poisoned");
        std::mem::take(&mut *queue).into_iter().collect()
    }

    /// Send a response to a previously queued server request.
    pub fn respond(&self, id: i64, result: Value) -> Result<()> {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }

    /// Send a JSON-RPC error response to a queued server request.
    pub fn respond_error(&self, id: i64, message: &str) -> Result<()> {
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32603, "message": message }
        }))
    }

    /// How many `workspace/applyEdit` requests the server has sent so far.
    pub fn apply_edit_generation(&self) -> u64 {
        self.inner.apply_generation.load(Ordering::SeqCst)
    }

    /// Invoke a server command (`workspace/executeCommand`).
    pub fn execute_command(&self, command: &str, arguments: Option<&[Value]>) -> Result<Value> {
        let params = match arguments {
            Some(arguments) => json!({ "command": command, "arguments": arguments }),
            None => json!({ "command": command }),
        };
        self.request_value("workspace/executeCommand", params)
    }

    /// Resolve a code action carrying `data` (`codeAction/resolve`).
    pub fn resolve_code_action(&self, action: &Value) -> Result<Value> {
        self.request_value("codeAction/resolve", action.clone())
    }

    /// `false` once the server's stdout has closed (the process exited or
    /// crashed). A client that is not alive must be replaced.
    pub fn is_alive(&self) -> bool {
        self.inner.alive.load(Ordering::SeqCst)
    }

    /// Document sync mode advertised by the server during `initialize`.
    pub fn sync_kind(&self) -> SyncKind {
        SyncKind::from_u8(self.inner.sync_kind.load(Ordering::SeqCst))
    }

    pub fn supports_incremental_sync(&self) -> bool {
        self.sync_kind() == SyncKind::Incremental
    }

    /// Run the `initialize` / `initialized` handshake and return the server
    /// capabilities.
    pub fn initialize(&self, root: &Path) -> Result<Value> {
        let root_uri = Url::from_file_path(root)
            .map_err(|_| Error::Protocol(format!("invalid root path: {}", root.display())))?
            .to_string();
        self.initialize_with_root_uri(&root_uri)
    }

    /// `initialize` with a pre-built `rootUri` (needed for remote workspaces,
    /// where the server sees a different path than the UI).
    pub fn initialize_with_root_uri(&self, root_uri: &str) -> Result<Value> {
        let params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "CorvusIDE", "version": env!("CARGO_PKG_VERSION") },
            "rootUri": root_uri,
            "workspaceFolders": [ { "uri": root_uri, "name": "root" } ],
            "capabilities": {
                "textDocument": {
                    "inlayHint": {"dynamicRegistration":false},
                    "codeAction": {
                        "codeActionLiteralSupport":{"codeActionKind":{"valueSet":["quickfix","refactor","source.organizeImports","source.fixAll"]}},
                        "dataSupport": true,
                        "resolveSupport": {"properties": ["edit", "command"]}
                    },
                    "synchronization": { "dynamicRegistration": false },
                    "completion": {
                        "completionItem": {
                            "snippetSupport": true,
                            "documentationFormat": ["markdown", "plaintext"]
                        }
                    },
                    "hover": { "contentFormat": ["markdown", "plaintext"] },
                    "definition": { "linkSupport": true },
                    "references": { "dynamicRegistration": false },
                    "formatting": { "dynamicRegistration": false },
                    "rename": { "dynamicRegistration": false },
                    "publishDiagnostics": { "relatedInformation": true }
                },
                "workspace": {
                    "workspaceFolders": true,
                    "applyEdit": true,
                    "workspaceEdit": {
                        "documentChanges": true,
                        "resourceOperations": ["create", "rename", "delete"],
                        "failureHandling": "abort"
                    },
                    "executeCommand": { "dynamicRegistration": false },
                    "configuration": true,
                    "didChangeConfiguration": { "dynamicRegistration": false }
                }
            }
        });

        let result = self.request_value("initialize", params)?;
        self.inner
            .sync_kind
            .store(sync_kind_from_capabilities(&result) as u8, Ordering::SeqCst);
        let formatting = &result["capabilities"]["documentFormattingProvider"];
        self.inner.formatting.store(
            formatting.is_object() || formatting.as_bool() == Some(true),
            Ordering::Relaxed,
        );
        self.notify("initialized", json!({}))?;
        if result["serverInfo"]["name"] == "gopls" {
            self.notify("workspace/didChangeConfiguration",json!({"settings":{"gopls":{"hints":{"assignVariableTypes":true,"rangeVariableTypes":true,"parameterNames":true}}}}))?;
        }
        Ok(result)
    }

    pub fn did_open(&self, uri: &str, language_id: &str, text: &str) -> Result<()> {
        self.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": language_id,
                    "version": 1,
                    "text": text
                }
            }),
        )
    }

    pub fn did_change(&self, uri: &str, version: i64, text: &str) -> Result<()> {
        self.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": uri, "version": version },
                "contentChanges": [ { "text": text } ]
            }),
        )
    }

    /// Send one or more ranged changes instead of the whole document.
    pub fn did_change_incremental(
        &self,
        uri: &str,
        version: i64,
        changes: &[TextChange],
    ) -> Result<()> {
        self.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": uri, "version": version },
                "contentChanges": content_changes(changes)
            }),
        )
    }

    pub fn did_save(&self, uri: &str) -> Result<()> {
        self.notify(
            "textDocument/didSave",
            json!({ "textDocument": { "uri": uri } }),
        )
    }

    pub fn did_close(&self, uri: &str) -> Result<()> {
        self.notify(
            "textDocument/didClose",
            json!({ "textDocument": { "uri": uri } }),
        )
    }

    pub fn completion(&self, uri: &str, line: u32, character: u32) -> Result<Value> {
        self.request_value(
            "textDocument/completion",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character },
                "context": { "triggerKind": 1 }
            }),
        )
    }

    pub fn hover(&self, uri: &str, line: u32, character: u32) -> Result<Value> {
        self.request_value(
            "textDocument/hover",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character }
            }),
        )
    }

    pub fn definition(&self, uri: &str, line: u32, character: u32) -> Result<Value> {
        self.request_value(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character }
            }),
        )
    }

    pub fn references(&self, uri: &str, line: u32, character: u32) -> Result<Value> {
        self.request_value(
            "textDocument/references",
            json!({
                "textDocument":{"uri":uri},"position":{"line":line,"character":character},
                "context":{"includeDeclaration":true}
            }),
        )
    }

    pub fn rename(&self, uri: &str, line: u32, character: u32, name: &str) -> Result<Value> {
        self.request_value("textDocument/rename",json!({
            "textDocument":{"uri":uri},"position":{"line":line,"character":character},"newName":name
        }))
    }

    pub fn supports_formatting(&self) -> bool {
        self.inner.formatting.load(Ordering::Relaxed)
    }

    pub fn formatting(&self, uri: &str, tab_size: usize, insert_spaces: bool) -> Result<Value> {
        self.request_value("textDocument/formatting",json!({
            "textDocument":{"uri":uri},"options":{"tabSize":tab_size,"insertSpaces":insert_spaces}
        }))
    }

    /// The UI polls this flag so an idle editor can receive diagnostics
    /// without serializing every document on every frame.
    pub fn take_diagnostics_update(&self) -> Option<HashMap<String, Vec<Value>>> {
        let mut store = self
            .inner
            .diagnostics
            .lock()
            .expect("diagnostics mutex poisoned");
        std::mem::take(&mut store.changed).then(|| store.documents.clone())
    }

    /// Latest diagnostics pushed by the server for `uri`.
    pub fn diagnostics(&self, uri: &str) -> Vec<Value> {
        self.inner
            .diagnostics
            .lock()
            .expect("diagnostics mutex poisoned")
            .documents
            .get(uri)
            .cloned()
            .unwrap_or_default()
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<()> {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        }))
    }

    pub fn request_value(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();

        self.inner
            .pending
            .lock()
            .expect("pending mutex poisoned")
            .insert(id, tx);

        let response = self
            .send(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params
            }))
            .and_then(|_| {
                rx.recv_timeout(REQUEST_TIMEOUT).map_err(|err| match err {
                    mpsc::RecvTimeoutError::Timeout => {
                        // Allow the existing bounded restart policy to replace
                        // a live process whose request loop stopped responding.
                        self.inner.alive.store(false, Ordering::SeqCst);
                        Error::Timeout(REQUEST_TIMEOUT)
                    }
                    mpsc::RecvTimeoutError::Disconnected => {
                        Error::Protocol("LSP server disconnected".into())
                    }
                })
            });
        let message = response.inspect_err(|_| {
            self.inner
                .pending
                .lock()
                .expect("pending mutex poisoned")
                .remove(&id);
        })?;
        if let Some(error) = message.get("error") {
            let detail = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown server error");
            return Err(Error::Protocol(format!("{method} failed: {detail}")));
        }

        Ok(message.get("result").cloned().unwrap_or(Value::Null))
    }

    pub fn request<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T> {
        let value = self.request_value(method, params)?;
        Ok(serde_json::from_value(value)?)
    }

    fn send(&self, body: Value) -> Result<()> {
        let bytes = serde_json::to_vec(&body)?;
        self.inner
            .outbound
            .send(encode_message(&bytes))
            .map_err(|err| Error::Protocol(err.to_string()))
    }
}

/// `textDocumentSync` may be a bare number or an options object.
fn sync_kind_from_capabilities(capabilities: &Value) -> SyncKind {
    let Some(sync) = capabilities
        .get("capabilities")
        .and_then(|capabilities| capabilities.get("textDocumentSync"))
    else {
        return SyncKind::Full;
    };
    let change = sync
        .as_u64()
        .or_else(|| sync.get("change").and_then(Value::as_u64));
    match change {
        Some(0) => SyncKind::None,
        Some(2) => SyncKind::Incremental,
        _ => SyncKind::Full,
    }
}

fn content_changes(changes: &[TextChange]) -> Vec<Value> {
    changes
        .iter()
        .map(|change| {
            json!({
                "range": {
                    "start": {
                        "line": change.start_line,
                        "character": change.start_character
                    },
                    "end": {
                        "line": change.end_line,
                        "character": change.end_character
                    }
                },
                "text": change.text
            })
        })
        .collect()
}

fn reader_loop(
    stdout: impl std::io::Read,
    pending: Arc<Mutex<HashMap<i64, Sender<Value>>>>,
    diagnostics: Arc<Mutex<Diagnostics>>,
    outbound: Sender<Vec<u8>>,
    server_requests: Arc<Mutex<VecDeque<ServerRequest>>>,
    apply_generation: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,
) {
    let mut reader = BufReader::new(stdout);

    while let Ok(Some(bytes)) = read_message(&mut reader) {
        let Ok(message) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };

        // Responses have an id and no method.
        if let Some(id) = message.get("id").and_then(Value::as_i64)
            && message.get("method").is_none()
        {
            if let Some(tx) = pending.lock().expect("pending mutex poisoned").remove(&id) {
                let _ = tx.send(message);
            }
            continue;
        }

        if let Some(id) = message.get("id").and_then(Value::as_i64) {
            let method = message
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if method == "workspace/applyEdit" {
                // Application edits must go through `edits::prepare` and the
                // UI buffers, so queue the request instead of answering here.
                apply_generation.fetch_add(1, Ordering::SeqCst);
                let request = ServerRequest {
                    id,
                    method,
                    params: message.get("params").cloned().unwrap_or(Value::Null),
                };
                if let Ok(mut queue) = server_requests.lock() {
                    if queue.len() >= 64 {
                        queue.pop_front();
                    }
                    queue.push_back(request);
                }
                continue;
            }
            // Server-initiated request: answer generically.
            let result = answer_server_request(&message);
            let reply = json!({ "jsonrpc": "2.0", "id": id, "result": result });
            if let Ok(bytes) = serde_json::to_vec(&reply) {
                let _ = outbound.send(encode_message(&bytes));
            }
            continue;
        }

        // Notifications.
        if message.get("method").and_then(Value::as_str) == Some("textDocument/publishDiagnostics")
            && let Some(params) = message.get("params")
            && let Some(uri) = params.get("uri").and_then(Value::as_str)
        {
            let list = params
                .get("diagnostics")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut store = diagnostics.lock().expect("diagnostics mutex poisoned");
            if list.is_empty() {
                store.documents.remove(uri);
            } else {
                store.documents.insert(uri.to_string(), list);
            }
            store.changed = true;
        }
    }

    alive.store(false, Ordering::SeqCst);
    // Wake up any blocked requesters.
    pending.lock().expect("pending mutex poisoned").clear();
}

fn answer_server_request(message: &Value) -> Value {
    match message.get("method").and_then(Value::as_str) {
        // The client must return one configuration object per requested item.
        Some("workspace/configuration") => {
            let count = message
                .get("params")
                .and_then(|p| p.get("items"))
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            Value::Array((0..count).map(|_| json!({})).collect())
        }
        // Registration / progress / unknown requests: acknowledge with null.
        _ => Value::Null,
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Ask the server to exit before killing the transport. Long-lived
        // servers may not exit on EOF, and killing `wsl.exe` on Windows does
        // not propagate to the Linux process inside the distribution.
        let shutdown = json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "shutdown",
            "params": null
        })
        .to_string();
        let _ = self.outbound.send(encode_message(shutdown.as_bytes()));
        let _ = self
            .outbound
            .send(encode_message(br#"{"jsonrpc":"2.0","method":"exit"}"#));
        std::thread::sleep(Duration::from_millis(50));

        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_incremental_changes_as_lsp_ranges() {
        let changes = content_changes(&[TextChange {
            start_line: 3,
            start_character: 4,
            end_line: 3,
            end_character: 7,
            text: "new".to_string(),
        }]);

        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0]["range"]["start"]["line"], 3);
        assert_eq!(changes[0]["range"]["start"]["character"], 4);
        assert_eq!(changes[0]["range"]["end"]["character"], 7);
        assert_eq!(changes[0]["text"], "new");
    }

    #[test]
    fn reads_sync_kind_from_capabilities() {
        assert_eq!(
            sync_kind_from_capabilities(&json!({
                "capabilities": { "textDocumentSync": 2 }
            })),
            SyncKind::Incremental
        );
        assert_eq!(
            sync_kind_from_capabilities(&json!({
                "capabilities": { "textDocumentSync": { "change": 1 } }
            })),
            SyncKind::Full
        );
        assert_eq!(
            sync_kind_from_capabilities(&json!({ "capabilities": {} })),
            SyncKind::Full
        );
    }
}
