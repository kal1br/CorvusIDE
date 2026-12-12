//! `corvus-core` holds everything that does **not** depend on the GUI toolkit:
//!
//! * [`lsp`] — a small, dependency-light Language Server Protocol client over stdio.
//! * [`ai`] — a provider-agnostic interface for inline completion and chat
//!   (OpenAI-compatible APIs and native Ollama).
//! * [`project`] — language detection and language-server discovery.
//!
//! Keeping this crate GUI-free means it can be compiled and unit-tested on a
//! machine without X11/Wayland/GPU dependencies, and reused by the GPUI shell.

pub mod ai;
pub mod error;
pub mod lsp;
pub mod project;

pub use error::{Error, Result};
