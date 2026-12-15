//! LSP over stdio for local and WSL projects.
//! Includes synchronization, diagnostics, completion, hover, definition,
//! references, rename and formatting. The editor validates and applies edits.

mod client;
mod framing;

pub use client::{LspClient, ServerRequest, SyncKind, TextChange};
pub use framing::{encode_message, read_message};
