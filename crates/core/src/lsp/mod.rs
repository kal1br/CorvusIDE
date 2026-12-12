//! Minimal LSP client.
//!
//! This is intentionally *not* a full LSP implementation. It covers the slice
//! the spike needs: `initialize`, document sync, completion, hover, definition
//! and `publishDiagnostics`. It is enough to prove that a GPUI editor can be
//! driven by a real language server (`gopls`, `phpactor`).

mod client;
mod framing;

pub use client::{LspClient, SyncKind, TextChange};
pub use framing::{encode_message, read_message};
