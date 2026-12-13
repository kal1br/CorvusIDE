//! End-to-end test of `LspClient` against a tiny mock server.
//!
//! The mock is a Python script (stdin/stdout, LSP framing). If `python3` is not
//! available the test is skipped, so it stays portable.

use std::{fs, path::PathBuf, thread, time::Duration};

use corvus_core::lsp::LspClient;
use corvus_core::project::find_in_path;

const MOCK_SERVER: &str = r#"
import sys, json

def read_msg():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        key, _, value = line.decode().partition(":")
        headers[key.strip().lower()] = value.strip()
    length = int(headers.get("content-length", "0"))
    return json.loads(sys.stdin.buffer.read(length))

def write_msg(obj):
    body = json.dumps(obj).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        write_msg({"jsonrpc": "2.0", "id": mid, "result": {"capabilities": {"completionProvider": {}}}})
    elif method == "initialized":
        pass
    elif method == "textDocument/didOpen":
        uri = msg["params"]["textDocument"]["uri"]
        write_msg({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
                   "params": {"uri": uri, "diagnostics": [
                       {"range": {"start": {"line": 0, "character": 0},
                                  "end": {"line": 0, "character": 1}},
                        "severity": 1, "message": "mock error"}]}})
    elif method == "textDocument/didClose":
        write_msg({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
                   "params": {"uri": msg["params"]["textDocument"]["uri"], "diagnostics": []}})
    elif method == "textDocument/completion":
        write_msg({"jsonrpc": "2.0", "id": mid, "result": [{"label": "Greet", "kind": 3}]})
    elif mid is not None:
        write_msg({"jsonrpc": "2.0", "id": mid, "result": None})
"#;

fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ide-lsp-mock-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn handshake_diagnostics_and_completion() {
    if find_in_path("python3").is_none() {
        eprintln!("skipping: python3 not found");
        return;
    }

    let root = temp_dir();
    let client = LspClient::spawn(
        "python3",
        &["-u".to_string(), "-c".to_string(), MOCK_SERVER.to_string()],
        &root,
    )
    .expect("spawn mock server");

    let capabilities = client.initialize(&root).expect("initialize");
    assert!(capabilities.get("capabilities").is_some());

    let uri = "file:///tmp/mock/main.go";
    client
        .did_open(uri, "go", "package main\n")
        .expect("didOpen");

    // Diagnostics arrive as a notification; give the reader thread a moment.
    let mut diagnostics = Vec::new();
    for _ in 0..200 {
        diagnostics = client.diagnostics(uri);
        if !diagnostics.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        diagnostics.len(),
        1,
        "expected one diagnostics notification"
    );

    assert_eq!(client.take_diagnostics_update().unwrap()[uri], diagnostics);
    assert!(client.take_diagnostics_update().is_none());
    client.did_close(uri).unwrap();
    // A round trip ensures the reader processed the empty notification first.
    let completion = client.completion(uri, 0, 0).expect("completion");
    assert_eq!(completion.as_array().map(Vec::len), Some(1));
    assert_eq!(completion[0]["label"], "Greet");
    assert!(client.take_diagnostics_update().unwrap().is_empty());

    fs::remove_dir_all(&root).ok();
}
