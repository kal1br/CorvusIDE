//! Embedded PHP engine (tree-sitter based, no external PHP process or LSP).
//!
//! The public API mirrors LSP request shapes so `corvus-ide` can route PHP
//! providers to [`PhpEngine`] instead of a language server. All methods are
//! synchronous; callers may wrap them in `smol::unblock` in the GUI.

pub mod builtins;
pub mod cache;
pub mod composer;
pub mod extract;
pub mod features;
pub mod index;
pub mod line;
pub mod model;
pub mod resolve;
pub mod syntax;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use lsp_types::{
    CodeAction, CompletionItem, Diagnostic, DocumentSymbol, Hover, Location, Position, Range,
    SignatureHelp, SymbolInformation, WorkspaceEdit,
};

pub use cache::{CacheEntry, CacheFile};
pub use composer::ComposerMap;
pub use index::{FileFingerprint, LocalSource, MAX_FILE_BYTES, MemorySource, WorkspaceSource};
pub use line::LineIndex;
pub use model::{PhpDoc, TypeExpr};

use crate::php::cache::{CacheEntry as IndexCacheEntry, save_cache};
use crate::php::extract::extract;
use crate::php::index::{
    ProjectIndex, lazy_path_allowed, path_allowed, resolve_path, text_allowed,
};
use crate::php::model::{ExprRef, FileAnalysis, RefKind};
use crate::php::resolve::{last_segment, resolve_class_name_in_file};
use crate::php::syntax::{new_parser, parse_php};

/// Alias matching terminology used in other parts of the codebase.
pub use WorkspaceSource as FileSource;

pub(crate) struct OpenDoc {
    pub(crate) text: String,
    pub(crate) version: i32,
    pub(crate) line_index: LineIndex,
    pub(crate) analysis: Arc<FileAnalysis>,
}

pub(crate) struct Target {
    pub(crate) analysis: Arc<FileAnalysis>,
    pub(crate) text: String,
    pub(crate) line: LineIndex,
}

pub(crate) struct EngineState {
    pub(crate) index: ProjectIndex,
    pub(crate) docs: HashMap<PathBuf, OpenDoc>,
    pub(crate) root: PathBuf,
    pub(crate) source: Arc<dyn WorkspaceSource>,
    pub(crate) composer: ComposerMap,
    composer_loaded: bool,
    /// Monotonic sequence number for document/index mutations.
    touch_seq: u64,
    /// Last mutation sequence per path; used to preserve concurrent changes
    /// when a background [`PhpEngine::index`] swaps in its freshly built index.
    touched: HashMap<PathBuf, u64>,
}

impl EngineState {
    fn new(root: PathBuf, source: Arc<dyn WorkspaceSource>) -> Self {
        Self {
            index: ProjectIndex::default(),
            docs: HashMap::new(),
            root,
            source,
            composer: ComposerMap::default(),
            composer_loaded: false,
            touch_seq: 0,
            touched: HashMap::new(),
        }
    }

    fn record_touch(&mut self, path: &Path) {
        self.touch_seq = self.touch_seq.wrapping_add(1);
        let seq = self.touch_seq;
        self.touched.insert(path.to_path_buf(), seq);
    }

    fn load_candidate(&mut self, path: &Path) -> bool {
        if self.index.contains(path) || !lazy_path_allowed(&self.root, path) {
            return false;
        }
        let Some(text) = self.source.read(path) else {
            return false;
        };
        if !text_allowed(&text) {
            return false;
        }
        let Some((_, analysis)) = Self::parse_file(path, &text) else {
            return false;
        };
        self.index.upsert(path.to_path_buf(), analysis);
        self.index.ensure_lookup();
        true
    }

    pub(crate) fn ensure_type_loaded(&mut self, fqn: &str) -> bool {
        let fqn = fqn.trim_start_matches('\\');
        if fqn.is_empty() || self.index.find_type(fqn).is_some() {
            return self.index.find_type(fqn).is_some();
        }
        if self.composer.is_empty() {
            return false;
        }
        let candidates = self.composer.type_candidates(fqn);
        for path in candidates {
            if self.load_candidate(&path) && self.index.find_type(fqn).is_some() {
                return true;
            }
        }
        false
    }

    pub(crate) fn ensure_function_loaded(&mut self, fqn: &str) -> bool {
        let fqn = fqn.trim_start_matches('\\');
        if fqn.is_empty() {
            return false;
        }
        if self.index.find_function(fqn).is_some() {
            return true;
        }
        if self.composer.is_empty() {
            return false;
        }
        let candidates = self.composer.type_candidates(fqn);
        for path in candidates {
            if self.load_candidate(&path) && self.index.find_function(fqn).is_some() {
                return true;
            }
        }
        let has_builtin = builtins::lookup_function(last_segment(fqn)).is_some();
        if !has_builtin || fqn.contains('\\') {
            let files = self.composer.file_candidates().to_vec();
            for path in files {
                if self.load_candidate(&path) && self.index.find_function(fqn).is_some() {
                    return true;
                }
            }
        }
        false
    }

    pub(crate) fn ensure_constant_loaded(&mut self, fqn: &str) -> bool {
        let fqn = fqn.trim_start_matches('\\');
        if fqn.is_empty() {
            return false;
        }
        if self.index.find_constant(fqn).is_some() {
            return true;
        }
        if self.composer.is_empty() {
            return false;
        }
        let candidates = self.composer.type_candidates(fqn);
        for path in candidates {
            if self.load_candidate(&path) && self.index.find_constant(fqn).is_some() {
                return true;
            }
        }
        let has_builtin = builtins::lookup_constant(last_segment(fqn)).is_some();
        if !has_builtin || fqn.contains('\\') {
            let files = self.composer.file_candidates().to_vec();
            for path in files {
                if self.load_candidate(&path) && self.index.find_constant(fqn).is_some() {
                    return true;
                }
            }
        }
        false
    }

    /// Lazily load Composer-mapped classes/functions/constants referenced by
    /// `file` before resolving a language feature at that file.
    pub(crate) fn preload_file_symbols(&mut self, file: &FileAnalysis) {
        if !self.composer_loaded {
            let composer_file = self.root.join("composer.json");
            if self.source.file_exists(&self.root, &composer_file) {
                self.composer = composer::build(&self.root, self.source.as_ref());
                self.composer_loaded = true;
            }
        }
        if self.composer.is_empty() {
            return;
        }
        let mut classes = Vec::new();
        let mut functions = Vec::new();
        let mut constants = Vec::new();
        for reference in &file.refs {
            match &reference.kind {
                RefKind::Class { fqn, .. } => classes.push(fqn.clone()),
                RefKind::Function { name, candidates } => {
                    if candidates.is_empty() {
                        functions.push(name.clone());
                    } else {
                        functions.extend(candidates.iter().cloned());
                    }
                }
                RefKind::Constant { name, candidates } => {
                    if candidates.is_empty() {
                        constants.push(name.clone());
                    } else {
                        constants.extend(candidates.iter().cloned());
                    }
                }
                RefKind::StaticMethod { class, .. }
                | RefKind::StaticProperty { class, .. }
                | RefKind::ClassConstant { class, .. } => classes.push(class.clone()),
                RefKind::Method { receiver, .. } | RefKind::Property { receiver, .. } => {
                    collect_expr_classes(file, receiver, 0, &mut classes);
                }
                _ => {}
            }
        }
        for scope in &file.scopes {
            for param in &scope.params {
                if let Some(raw) = param.display_type() {
                    collect_raw_type_classes(file, scope.namespace_block, raw, &mut classes);
                }
            }
        }
        for assignment in &file.assignments {
            if let Some(raw) = &assignment.explicit_type {
                let ns_block = file
                    .scope_by_id(assignment.scope_id)
                    .map(|scope| scope.namespace_block)
                    .unwrap_or(0);
                collect_raw_type_classes(file, ns_block, raw, &mut classes);
            }
        }
        for ty in &file.types {
            for member in &ty.members {
                for raw in [member.type_doc.as_deref(), member.type_native.as_deref()]
                    .into_iter()
                    .flatten()
                {
                    collect_raw_type_classes(file, member.namespace_block, raw, &mut classes);
                }
                for param in &member.params {
                    if let Some(raw) = param.display_type() {
                        collect_raw_type_classes(file, member.namespace_block, raw, &mut classes);
                    }
                }
            }
        }
        for function in &file.functions {
            for raw in [
                function.return_type_native.as_deref(),
                function.doc.returns.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                collect_raw_type_classes(file, function.namespace_block, raw, &mut classes);
            }
            for param in &function.params {
                if let Some(raw) = param.display_type() {
                    collect_raw_type_classes(file, function.namespace_block, raw, &mut classes);
                }
            }
        }
        classes.sort();
        classes.dedup();
        for fqn in classes {
            if !is_preload_primitive(&fqn) {
                self.ensure_type_loaded(&fqn);
            }
        }
        functions.sort();
        functions.dedup();
        for fqn in functions {
            self.ensure_function_loaded(&fqn);
        }
        constants.sort();
        constants.dedup();
        for fqn in constants {
            self.ensure_constant_loaded(&fqn);
        }
    }

    fn read_text(root: &Path, source: &Arc<dyn WorkspaceSource>, path: &Path) -> Option<String> {
        let resolved = resolve_path(root, path);
        let text = source.read(&resolved)?;
        if !text_allowed(&text) {
            return None;
        }
        Some(text)
    }

    fn parse_file(path: &Path, text: &str) -> Option<(LineIndex, Arc<FileAnalysis>)> {
        let mut parser = new_parser();
        let tree = parse_php(&mut parser, text)?;
        let line = LineIndex::new(text);
        let analysis = Arc::new(extract(path.to_path_buf(), text, &tree, &line));
        Some((line, analysis))
    }
}

fn collect_type_names(expr: &TypeExpr, out: &mut Vec<String>) {
    match expr {
        TypeExpr::Named { name, args } => {
            out.push(name.clone());
            for arg in args {
                collect_type_names(arg, out);
            }
        }
        TypeExpr::Union(parts) | TypeExpr::Intersection(parts) => {
            for part in parts {
                collect_type_names(part, out);
            }
        }
        TypeExpr::Nullable(inner) => collect_type_names(inner, out),
        TypeExpr::Raw(_) => {}
    }
}

fn is_preload_primitive(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "self"
            | "static"
            | "parent"
            | "$this"
            | "int"
            | "integer"
            | "float"
            | "double"
            | "string"
            | "bool"
            | "boolean"
            | "array"
            | "object"
            | "mixed"
            | "void"
            | "never"
            | "null"
            | "false"
            | "true"
            | "callable"
            | "iterable"
            | "resource"
            | "scalar"
            | "numeric"
            | "list"
            | "class-string"
            | "non-empty-string"
            | "non-empty-array"
            | "positive-int"
            | "negative-int"
            | "int-mask"
            | "key-of"
            | "value-of"
            | "callable-string"
            | "numeric-string"
            | "literal-string"
    )
}

fn collect_raw_type_classes(
    file: &FileAnalysis,
    namespace_block: usize,
    raw: &str,
    out: &mut Vec<String>,
) {
    let expr = TypeExpr::parse(raw);
    let mut names = Vec::new();
    collect_type_names(&expr, &mut names);
    for name in names {
        if name.is_empty() || is_preload_primitive(&name) {
            continue;
        }
        out.push(resolve_class_name_in_file(file, namespace_block, &name));
    }
}

fn collect_expr_classes(
    file: &FileAnalysis,
    receiver: &ExprRef,
    depth: usize,
    out: &mut Vec<String>,
) {
    if depth > 8 {
        return;
    }
    match receiver {
        ExprRef::New { class } | ExprRef::StaticClass { class } => out.push(class.clone()),
        ExprRef::Variable { name, scope_id } => {
            let Some(scope) = file.scope_by_id(*scope_id) else {
                return;
            };
            if let Some(param) = scope.params.iter().find(|param| &param.name == name) {
                if let Some(raw) = param.display_type() {
                    collect_raw_type_classes(file, scope.namespace_block, raw, out);
                }
            }
            for assignment in &file.assignments {
                if assignment.scope_id != *scope_id || &assignment.name != name {
                    continue;
                }
                if let Some(raw) = &assignment.explicit_type {
                    collect_raw_type_classes(file, scope.namespace_block, raw, out);
                }
                collect_expr_classes(file, &assignment.rhs, depth + 1, out);
            }
        }
        ExprRef::MethodCall { receiver, .. }
        | ExprRef::PropertyAccess { receiver, .. }
        | ExprRef::ElementOf(receiver) => collect_expr_classes(file, receiver, depth + 1, out),
        _ => {}
    }
}

/// Embedded PHP language engine.
pub struct PhpEngine {
    root: PathBuf,
    source: Arc<dyn WorkspaceSource>,
    state: Mutex<EngineState>,
    /// Optional directory for the persistent JSON index cache. `None` for
    /// `new`/`local`/`in_memory`, which never touch the disk cache.
    cache_dir: Option<PathBuf>,
    /// Serializes workspace scans so two index runs cannot race each other's
    /// mutation snapshots. Never held while document methods need `state`.
    index_lock: Mutex<()>,
}

impl PhpEngine {
    pub fn new(root: impl AsRef<Path>, source: Arc<dyn WorkspaceSource>) -> Self {
        let root = absolute_path(root.as_ref());
        let state = EngineState::new(root.clone(), source.clone());
        Self {
            root,
            source,
            state: Mutex::new(state),
            cache_dir: None,
            index_lock: Mutex::new(()),
        }
    }

    /// Like [`PhpEngine::new`] but persists the file index in `cache_dir`.
    pub fn with_cache_dir(
        root: impl AsRef<Path>,
        source: Arc<dyn WorkspaceSource>,
        cache_dir: impl AsRef<Path>,
    ) -> Self {
        let mut engine = Self::new(root, source);
        engine.cache_dir = Some(absolute_path(cache_dir.as_ref()));
        engine
    }

    pub fn local(root: impl AsRef<Path>) -> Self {
        Self::new(root, Arc::new(LocalSource::new()))
    }

    /// Path of the persistent cache file, when this engine was created with a
    /// cache directory.
    pub fn cache_path(&self) -> Option<PathBuf> {
        self.cache_dir
            .as_ref()
            .map(|dir| cache::cache_path(dir, &self.root))
    }

    /// Convenience constructor for tests/virtual workspaces; returns the
    /// shared in-memory source so files can be inserted or removed.
    pub fn in_memory(root: impl AsRef<Path>) -> (Self, Arc<MemorySource>) {
        let source = Arc::new(MemorySource::new());
        (
            Self::new(root, source.clone() as Arc<dyn WorkspaceSource>),
            source,
        )
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn source(&self) -> &Arc<dyn WorkspaceSource> {
        &self.source
    }

    fn state(&self) -> std::sync::MutexGuard<'_, EngineState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn normalized(&self, path: &Path) -> PathBuf {
        resolve_path(&self.root, path)
    }

    /// Resolve the target for a request without holding `state` during source
    /// I/O or parsing. Open documents are served from memory.
    fn prepare_target_outside(&self, path: &Path) -> Option<Target> {
        enum Snapshot {
            Doc(Target),
            Indexed(Arc<FileAnalysis>),
            Missing,
        }
        let path = self.normalized(path);
        let snapshot = {
            let state = self.state();
            if let Some(doc) = state.docs.get(&path) {
                Snapshot::Doc(Target {
                    analysis: doc.analysis.clone(),
                    text: doc.text.clone(),
                    line: doc.line_index.clone(),
                })
            } else if let Some(analysis) = state.index.get(&path) {
                Snapshot::Indexed(analysis.clone())
            } else {
                Snapshot::Missing
            }
        };
        match snapshot {
            Snapshot::Doc(target) => Some(target),
            Snapshot::Indexed(analysis) => {
                let text =
                    EngineState::read_text(&self.root, &self.source, &path).unwrap_or_default();
                let line = LineIndex::new(&text);
                Some(Target {
                    analysis,
                    text,
                    line,
                })
            }
            Snapshot::Missing => {
                if !path_allowed(&self.root, &path) && !lazy_path_allowed(&self.root, &path) {
                    return None;
                }
                let text = EngineState::read_text(&self.root, &self.source, &path)?;
                let (line, analysis) = EngineState::parse_file(&path, &text)?;
                {
                    let mut state = self.state();
                    if !state.docs.contains_key(&path) && !state.index.contains(&path) {
                        state.index.upsert(path.clone(), analysis.clone());
                        state.record_touch(&path);
                    }
                }
                Some(Target {
                    analysis,
                    text,
                    line,
                })
            }
        }
    }

    // ------------------------------------------------------------------
    // Document lifecycle & indexing
    // ------------------------------------------------------------------

    /// Open (or create) an in-memory document and return syntax diagnostics.
    pub fn did_open(&self, path: &Path, text: &str) -> Vec<Diagnostic> {
        let path = self.normalized(path);
        let Some((line_index, analysis)) = EngineState::parse_file(&path, text) else {
            return Vec::new();
        };
        let diagnostics = analysis.diagnostics.clone();
        let mut state = self.state();
        let version = state
            .docs
            .get(&path)
            .map(|doc| doc.version + 1)
            .unwrap_or(1);
        state.index.upsert(path.clone(), analysis.clone());
        state.docs.insert(
            path.clone(),
            OpenDoc {
                text: text.to_string(),
                version,
                line_index,
                analysis,
            },
        );
        state.record_touch(&path);
        diagnostics
    }

    /// Full-document change notification; re-parses only this file and
    /// updates its index entry. Returns fresh diagnostics.
    pub fn did_change(&self, path: &Path, text: &str) -> Vec<Diagnostic> {
        let path = self.normalized(path);
        let Some((line_index, analysis)) = EngineState::parse_file(&path, text) else {
            return Vec::new();
        };
        let diagnostics = analysis.diagnostics.clone();
        let mut state = self.state();
        let version = state
            .docs
            .get(&path)
            .map(|doc| doc.version + 1)
            .unwrap_or(1);
        state.index.upsert(path.clone(), analysis.clone());
        state.docs.insert(
            path.clone(),
            OpenDoc {
                text: text.to_string(),
                version,
                line_index,
                analysis,
            },
        );
        state.record_touch(&path);
        diagnostics
    }

    /// Close a document and refresh its index entry from the source (or drop
    /// it when the file no longer exists).
    pub fn did_close(&self, path: &Path) {
        let token = self.did_close_begin(path);
        self.did_close_finish(path, token);
    }

    /// First phase of [`PhpEngine::did_close`]: drop the in-memory document
    /// immediately without touching the workspace source. Returns a token that
    /// must be passed to [`PhpEngine::did_close_finish`]. This lets the GUI do
    /// the short state removal on the UI thread and the potentially slow disk
    /// refresh in the background.
    pub fn did_close_begin(&self, path: &Path) -> u64 {
        let path = self.normalized(path);
        let mut state = self.state();
        state.docs.remove(&path);
        state.index.remove(&path);
        state.record_touch(&path);
        state.touch_seq
    }

    /// Second phase of [`PhpEngine::did_close`]: read/parse the file outside
    /// the state lock and install it only if the document was not reopened or
    /// touched again in the meantime.
    pub fn did_close_finish(&self, path: &Path, token: u64) {
        let path = self.normalized(path);
        let root = self.root.clone();
        let source = self.source.clone();
        let parsed = EngineState::read_text(&root, &source, &path)
            .and_then(|text| EngineState::parse_file(&path, &text));
        let mut state = self.state();
        if !state.docs.contains_key(&path) && state.touched.get(&path) == Some(&token) {
            match parsed {
                Some((_, analysis)) => {
                    state.index.upsert(path.clone(), analysis);
                }
                None => {
                    state.index.remove(&path);
                }
            }
            state.record_touch(&path);
            state.index.ensure_lookup();
        }
    }

    /// Alias for [`PhpEngine::did_open`].
    pub fn open_document(&self, path: &Path, text: &str) -> Vec<Diagnostic> {
        self.did_open(path, text)
    }

    /// Alias for [`PhpEngine::did_change`].
    pub fn change_document(&self, path: &Path, text: &str) -> Vec<Diagnostic> {
        self.did_change(path, text)
    }

    /// Alias for [`PhpEngine::did_close`].
    pub fn close_document(&self, path: &Path) {
        self.did_close(path)
    }

    /// Diagnostics for a document (open or indexed); returns an empty list if
    /// the file is unavailable.
    pub fn diagnostics(&self, path: &Path) -> Vec<Diagnostic> {
        let path = self.normalized(path);
        let cached = {
            let state = self.state();
            state
                .docs
                .get(&path)
                .map(|doc| doc.analysis.diagnostics.clone())
        };
        if let Some(diagnostics) = cached {
            return diagnostics;
        }
        self.prepare_target_outside(&path)
            .map(|target| target.analysis.diagnostics.clone())
            .unwrap_or_default()
    }

    /// Scan the workspace source and rebuild the project index. Returns the
    /// number of indexed PHP files.
    pub fn index(&self) -> usize {
        let _index_guard = self
            .index_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let base_seq = {
            let state = self.state();
            state.touch_seq
        };
        let composer_map = composer::build(&self.root, self.source.as_ref());
        let mut files = self.source.list_files(&self.root);
        for file in &mut files {
            if !file.is_absolute() {
                *file = self.root.join(&*file);
            }
        }
        files.sort();
        files.dedup();
        let cached: HashMap<PathBuf, IndexCacheEntry> = self
            .cache_dir
            .as_ref()
            .and_then(|dir| cache::load_cache(dir, &self.root))
            .map(|file| {
                file.entries
                    .into_iter()
                    .map(|entry| (entry.path.clone(), entry))
                    .collect()
            })
            .unwrap_or_default();
        let mut cache_entries: Vec<IndexCacheEntry> = Vec::new();
        let mut new_index = ProjectIndex::default();
        for file in files {
            if !path_allowed(&self.root, &file) {
                continue;
            }
            let fingerprint = if self.cache_dir.is_some() {
                self.source.fingerprint(&file)
            } else {
                None
            };
            if let Some(fingerprint) = fingerprint {
                if let Some(entry) = cached.get(&file) {
                    if entry.fingerprint == fingerprint {
                        let analysis = Arc::new(entry.analysis.clone());
                        new_index.upsert(file.clone(), analysis);
                        cache_entries.push(IndexCacheEntry {
                            path: file,
                            fingerprint,
                            analysis: entry.analysis.clone(),
                        });
                        continue;
                    }
                }
            }
            let Some(text) = self.source.read(&file) else {
                continue;
            };
            if !text_allowed(&text) {
                continue;
            }
            if let Some((_, analysis)) = EngineState::parse_file(&file, &text) {
                if let Some(fingerprint) = fingerprint {
                    cache_entries.push(IndexCacheEntry {
                        path: file.clone(),
                        fingerprint,
                        analysis: (*analysis).clone(),
                    });
                }
                new_index.upsert(file, analysis);
            }
        }
        if let Some(dir) = &self.cache_dir {
            let _ = save_cache(dir, &self.root, cache_entries);
        }
        let mut state = self.state();
        // Re-apply mutations that raced with the scan so opened/changed/
        // removed files are not lost when the new index is swapped in.
        let touched: Vec<PathBuf> = state
            .touched
            .iter()
            .filter(|(_, seq)| **seq > base_seq)
            .map(|(path, _)| path.clone())
            .collect();
        for path in touched {
            if let Some(doc) = state.docs.get(&path) {
                new_index.upsert(path.clone(), doc.analysis.clone());
            } else if let Some(analysis) = state.index.get(&path) {
                new_index.upsert(path.clone(), analysis.clone());
            } else {
                new_index.remove(&path);
            }
        }
        // Open documents always win over the disk version.
        for (path, doc) in &state.docs {
            new_index.upsert(path.clone(), doc.analysis.clone());
        }
        new_index.ensure_lookup();
        let count = new_index.len();
        state.index = new_index;
        state.composer = composer_map;
        state.composer_loaded = true;
        state.touched.clear();
        count
    }

    /// Alias for [`PhpEngine::index`].
    pub fn index_workspace(&self) -> usize {
        self.index()
    }

    /// Parse and index an explicit file from the source.
    pub fn index_file(&self, path: &Path) -> bool {
        let path = self.normalized(path);
        {
            let state = self.state();
            if !path_allowed(&self.root, &path)
                && !lazy_path_allowed(&self.root, &path)
                && !state.docs.contains_key(&path)
            {
                return false;
            }
        }
        let Some(text) = EngineState::read_text(&self.root, &self.source, &path) else {
            return false;
        };
        let Some((line_index, analysis)) = EngineState::parse_file(&path, &text) else {
            return false;
        };
        let mut state = self.state();
        if state.docs.contains_key(&path) {
            let version = state.docs.get(&path).map(|d| d.version + 1).unwrap_or(1);
            state.index.upsert(path.clone(), analysis.clone());
            state.docs.insert(
                path.clone(),
                OpenDoc {
                    text,
                    version,
                    line_index,
                    analysis,
                },
            );
        } else {
            state.index.upsert(path.clone(), analysis);
        }
        state.record_touch(&path);
        true
    }

    /// Insert or update a file directly from text (incremental index update).
    pub fn upsert_file(&self, path: &Path, text: &str) -> Vec<Diagnostic> {
        self.did_change(path, text)
    }

    /// Remove a file from the index and open documents.
    pub fn remove_file(&self, path: &Path) {
        let path = self.normalized(path);
        let mut state = self.state();
        state.docs.remove(&path);
        state.index.remove(&path);
        state.record_touch(&path);
    }

    /// Alias for [`PhpEngine::upsert_file`].
    pub fn upsert(&self, path: &Path, text: &str) -> Vec<Diagnostic> {
        self.upsert_file(path, text)
    }

    /// Alias for [`PhpEngine::remove_file`].
    pub fn remove(&self, path: &Path) {
        self.remove_file(path)
    }

    pub fn indexed_file_count(&self) -> usize {
        let state = self.state();
        state.index.len()
    }

    // ------------------------------------------------------------------
    // Language features
    // ------------------------------------------------------------------

    pub fn completion(
        &self,
        path: &Path,
        position: Position,
        trigger: Option<&str>,
    ) -> Vec<CompletionItem> {
        let path = self.normalized(path);
        let Some(target) = self.prepare_target_outside(&path) else {
            return Vec::new();
        };
        let mut state = self.state();
        features::completion(&mut state, target, &path, position, trigger)
    }

    pub fn hover(&self, path: &Path, position: Position) -> Option<Hover> {
        let path = self.normalized(path);
        let target = self.prepare_target_outside(&path)?;
        let mut state = self.state();
        features::hover(&mut state, target, &path, position)
    }

    pub fn definition(&self, path: &Path, position: Position) -> Option<Location> {
        let path = self.normalized(path);
        let target = self.prepare_target_outside(&path)?;
        let mut state = self.state();
        features::definition(&mut state, target, &path, position)
    }

    pub fn references(
        &self,
        path: &Path,
        position: Position,
        include_declaration: bool,
    ) -> Vec<Location> {
        let path = self.normalized(path);
        let Some(target) = self.prepare_target_outside(&path) else {
            return Vec::new();
        };
        let mut state = self.state();
        features::references(&mut state, target, &path, position, include_declaration)
    }

    /// Incoming call sites for a function or method declaration.
    pub fn callers(&self, path: &Path, position: Position) -> Vec<Location> {
        let path = self.normalized(path);
        let Some(target) = self.prepare_target_outside(&path) else {
            return Vec::new();
        };
        let mut state = self.state();
        features::callers(&mut state, target, &path, position)
    }

    pub fn rename(
        &self,
        path: &Path,
        position: Position,
        new_name: &str,
    ) -> crate::Result<WorkspaceEdit> {
        let path = self.normalized(path);
        let target = self
            .prepare_target_outside(&path)
            .ok_or_else(|| crate::Error::Other("file is not available".to_string()))?;
        let mut state = self.state();
        features::rename(&mut state, target, &path, position, new_name)
    }

    pub fn document_symbols(&self, path: &Path) -> Vec<DocumentSymbol> {
        let path = self.normalized(path);
        let Some(target) = self.prepare_target_outside(&path) else {
            return Vec::new();
        };
        let mut state = self.state();
        features::document_symbols(&mut state, target, &path)
    }

    pub fn workspace_symbols(&self, query: &str) -> Vec<SymbolInformation> {
        let mut state = self.state();
        features::workspace_symbols(&mut state, query)
    }

    pub fn signature_help(&self, path: &Path, position: Position) -> Option<SignatureHelp> {
        let path = self.normalized(path);
        let target = self.prepare_target_outside(&path)?;
        let mut state = self.state();
        features::signature_help(&mut state, target, &path, position)
    }

    pub fn code_actions(
        &self,
        path: &Path,
        range: Range,
        diagnostics: &[Diagnostic],
    ) -> Vec<CodeAction> {
        let path = self.normalized(path);
        let Some(target) = self.prepare_target_outside(&path) else {
            return Vec::new();
        };
        let mut state = self.state();
        features::code_actions(&mut state, target, &path, range, diagnostics)
    }
}

fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

pub fn path_to_uri(path: &Path) -> lsp_types::Uri {
    url::Url::from_file_path(path)
        .ok()
        .and_then(|url| url.as_str().parse::<lsp_types::Uri>().ok())
        .unwrap_or_else(|| {
            format!("file://{}", path.to_string_lossy())
                .parse()
                .expect("fallback file URI parses")
        })
}
