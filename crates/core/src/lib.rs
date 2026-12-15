//! `corvus-core` holds everything that does **not** depend on the GUI toolkit:
//!
//! * [`lsp`] — a small, dependency-light Language Server Protocol client over stdio.
//! * [`ai`] — a provider-agnostic interface for inline completion and chat
//!   (OpenAI-compatible APIs and native Ollama).
//! * [`project`] — language detection and language-server discovery.
//! * [`source_index`] — a fuzzy index of project files for quick open.
//! * [`project_search`] — literal search across the files of a project.
//! * [`context`] — budgeted AI context assembly (open buffers, symbols,
//!   retrieval hits) and sensitive-file filtering.
//!
//! Keeping this crate GUI-free means it can be compiled and unit-tested on a
//! machine without X11/Wayland/GPU dependencies, and reused by the GPUI shell.

pub mod ai;
pub mod context;
pub mod error;
pub mod lsp;
pub mod php;
pub mod project;
pub mod project_search;
pub mod source_index;

pub use error::{Error, Result};
