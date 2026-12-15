//! Collecting AI context for the built-in model and OpenCode.
//!
//! The pure formatting/budgeting/ranking lives in `corvus_core::context`.
//! This module snapshots the UI state on the thread that owns the editors and
//! runs the blocking LSP `documentSymbol`/`workspace/symbol` requests and the
//! project search away from the UI thread (`smol::unblock`). LSP waits are
//! bounded with a short timeout and degrade to no symbols instead of hanging
//! the request.

use super::*;
use corvus_core::context::{self, OpenFile, Parts, Retrieval, Symbol};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::Duration,
};

const LSP_SYMBOL_TIMEOUT: Duration = Duration::from_millis(600);
/// Maximum items parsed from one workspace/symbol response.
const MAX_WORKSPACE_RESPONSE: usize = 500;
/// How many characters of the active buffer are scanned for keywords.
const KEYWORD_SAMPLE_CHARS: usize = 64 * 1024;

/// Project-relative path with `/` separators (falls back to the display path).
pub(super) fn relative_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Literal project search for retrieval and `@` suggestions.
#[derive(Clone)]
pub(super) struct SearchSource {
    root: PathBuf,
    index: Option<Arc<Vec<String>>>,
    wsl: Option<(String, String)>,
}

impl SearchSource {
    pub(super) fn new(
        root: &Path,
        map: Option<&crate::workspace::WslPathMap>,
        index: Option<Arc<Vec<String>>>,
    ) -> Self {
        let wsl = map.and_then(|map| map.unix_path(root).map(|unix| (map.distro.clone(), unix)));
        Self {
            root: root.to_path_buf(),
            index,
            wsl,
        }
    }

    pub(super) fn search(
        &self,
        query: &str,
        max_results: usize,
        whole_word: bool,
    ) -> Vec<Retrieval> {
        if query.trim().is_empty() || max_results == 0 {
            return Vec::new();
        }
        let opts = project_search::SearchOptions {
            case_sensitive: false,
            whole_word,
            max_results,
        };
        let hits = match &self.wsl {
            Some((distro, unix_root)) => {
                project_search::search_wsl(distro, unix_root, query, &opts)
            }
            None => match &self.index {
                Some(index) => project_search::search_local(&self.root, index, query, &opts),
                None => Vec::new(),
            },
        };
        hits.into_iter()
            .filter(|hit| !context::sensitive(Path::new(&hit.path)))
            .map(|hit| Retrieval {
                path: hit.path,
                line: hit.line,
                text: hit.text,
            })
            .collect()
    }
}

#[derive(Clone)]
enum DocumentSymbolSource {
    Lsp {
        client: Arc<LspClient>,
        uri: String,
        relative: String,
    },
    Php {
        engine: Arc<PhpEngine>,
        path: PathBuf,
        relative: String,
    },
}

/// Snapshot of the running LSP servers and embedded PHP engine used for
/// symbol queries.
#[derive(Clone)]
pub(super) struct SymbolSource {
    clients: Vec<Arc<LspClient>>,
    php: Option<Arc<PhpEngine>>,
    map: Option<crate::workspace::WslPathMap>,
    root: PathBuf,
    /// Active document source.
    document: Option<DocumentSymbolSource>,
}

impl SymbolSource {
    pub(super) fn from_app(app: &IdeApp) -> Self {
        let mut entries: Vec<(&Language, &Arc<LspClient>)> = app
            .clients
            .iter()
            .filter_map(|(language, slot)| match slot {
                ClientSlot::Ready { client, .. } => Some((language, client)),
                _ => None,
            })
            .collect();
        entries.sort_by_key(|(language, _)| language.language_id());
        let clients = entries
            .into_iter()
            .map(|(_, client)| client.clone())
            .collect();
        let php = app.php.as_ref().map(|php| php.engine.clone());
        let root = app.root.clone().unwrap_or_default();
        let document = app
            .buffers
            .iter()
            .find(|buffer| Some(buffer.id) == app.active)
            .and_then(|buffer| {
                if context::sensitive(&buffer.path) {
                    return None;
                }
                let relative = relative_path(&root, &buffer.path);
                if buffer.language == Language::Php {
                    let engine = app.php.as_ref()?.engine.clone();
                    return Some(DocumentSymbolSource::Php {
                        engine,
                        path: buffer.path.clone(),
                        relative,
                    });
                }
                if !buffer.opened || buffer.uri.is_empty() {
                    return None;
                }
                let ClientSlot::Ready { client, .. } = app.clients.get(&buffer.language)? else {
                    return None;
                };
                Some(DocumentSymbolSource::Lsp {
                    client: client.clone(),
                    uri: buffer.uri.clone(),
                    relative,
                })
            });
        Self {
            clients,
            php,
            map: app.path_map.clone(),
            root,
            document,
        }
    }

    pub(super) fn has_clients(&self) -> bool {
        !self.clients.is_empty() || self.php.is_some() || self.document.is_some()
    }

    pub(super) fn collect_document(&self, limit: usize) -> Vec<Symbol> {
        match &self.document {
            Some(DocumentSymbolSource::Php {
                engine,
                path,
                relative,
            }) => {
                let mut symbols = Vec::new();
                for symbol in engine.document_symbols(path) {
                    collect_document_symbol(&symbol, relative, &mut symbols, limit);
                    if symbols.len() >= limit {
                        break;
                    }
                }
                symbols
            }
            Some(DocumentSymbolSource::Lsp {
                client,
                uri,
                relative,
            }) => {
                let params = serde_json::json!({"textDocument":{"uri": uri}});
                let Some(value) = request_with_timeout(
                    client.clone(),
                    "textDocument/documentSymbol",
                    params,
                    LSP_SYMBOL_TIMEOUT,
                ) else {
                    return Vec::new();
                };
                let mut symbols = Vec::new();
                for item in value.as_array().into_iter().flatten() {
                    collect_symbol(
                        item,
                        &self.root,
                        &self.map,
                        Some(relative.as_str()),
                        &mut symbols,
                        limit,
                    );
                    if symbols.len() >= limit {
                        break;
                    }
                }
                symbols
            }
            None => Vec::new(),
        }
    }

    pub(super) fn collect_workspace(&self, query: &str, limit: usize) -> Vec<Symbol> {
        let mut symbols = Vec::new();
        for client in self.clients.iter().take(2) {
            if symbols.len() >= limit {
                break;
            }
            let params = serde_json::json!({"query": query});
            let Some(value) = request_with_timeout(
                client.clone(),
                "workspace/symbol",
                params,
                LSP_SYMBOL_TIMEOUT,
            ) else {
                continue;
            };
            for item in value
                .as_array()
                .into_iter()
                .flatten()
                .take(MAX_WORKSPACE_RESPONSE)
            {
                collect_symbol(item, &self.root, &self.map, None, &mut symbols, limit);
                if symbols.len() >= limit {
                    break;
                }
            }
        }
        if let Some(engine) = &self.php {
            for item in engine
                .workspace_symbols(query)
                .into_iter()
                .take(MAX_WORKSPACE_RESPONSE)
            {
                if symbols.len() >= limit {
                    break;
                }
                let Some(file) = target_path(&self.map, &item.location.uri) else {
                    continue;
                };
                if context::sensitive(&file) {
                    continue;
                }
                let path = relative_path(&self.root, &file);
                if context::sensitive(Path::new(&path)) {
                    continue;
                }
                let name = item.name.trim();
                if name.is_empty() {
                    continue;
                }
                symbols.push(Symbol {
                    name: name.to_string(),
                    kind: symbol_kind_name(item.kind).to_string(),
                    path,
                    line: item.location.range.start.line.saturating_add(1),
                });
            }
        }
        symbols
    }
}

fn symbol_kind_name(kind: lsp_types::SymbolKind) -> &'static str {
    use lsp_types::SymbolKind as K;
    if kind == K::FILE {
        "File"
    } else if kind == K::MODULE {
        "Module"
    } else if kind == K::NAMESPACE {
        "Namespace"
    } else if kind == K::PACKAGE {
        "Package"
    } else if kind == K::CLASS {
        "Class"
    } else if kind == K::METHOD {
        "Method"
    } else if kind == K::PROPERTY {
        "Property"
    } else if kind == K::FIELD {
        "Field"
    } else if kind == K::CONSTRUCTOR {
        "Constructor"
    } else if kind == K::ENUM {
        "Enum"
    } else if kind == K::INTERFACE {
        "Interface"
    } else if kind == K::FUNCTION {
        "Function"
    } else if kind == K::VARIABLE {
        "Variable"
    } else if kind == K::CONSTANT {
        "Constant"
    } else if kind == K::ENUM_MEMBER {
        "EnumMember"
    } else if kind == K::STRUCT {
        "Struct"
    } else if kind == K::TYPE_PARAMETER {
        "TypeParameter"
    } else {
        "Symbol"
    }
}

fn collect_document_symbol(
    symbol: &lsp_types::DocumentSymbol,
    path: &str,
    out: &mut Vec<Symbol>,
    limit: usize,
) {
    if out.len() >= limit {
        return;
    }
    let name = symbol.name.trim();
    if !name.is_empty() {
        out.push(Symbol {
            name: name.to_string(),
            kind: symbol_kind_name(symbol.kind).to_string(),
            path: path.to_string(),
            line: symbol.selection_range.start.line.saturating_add(1),
        });
    }
    if let Some(children) = &symbol.children {
        for child in children {
            collect_document_symbol(child, path, out, limit);
            if out.len() >= limit {
                break;
            }
        }
    }
}

fn request_with_timeout(
    client: Arc<LspClient>,
    method: &'static str,
    params: serde_json::Value,
    timeout: Duration,
) -> Option<serde_json::Value> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let result = client.request_value(method, params);
        let _ = sender.send(result.ok());
    });
    receiver.recv_timeout(timeout).ok().flatten()
}

fn collect_symbol(
    item: &serde_json::Value,
    root: &Path,
    map: &Option<crate::workspace::WslPathMap>,
    default_path: Option<&str>,
    out: &mut Vec<Symbol>,
    limit: usize,
) {
    if out.len() >= limit {
        return;
    }
    let Some(name) = item["name"]
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    else {
        return;
    };
    let kind = context::symbol_kind_name(item["kind"].as_u64().unwrap_or(0));
    let (path, line) = if let Some(location) = item.get("location").filter(|v| v.is_object()) {
        let Some(uri) = location["uri"]
            .as_str()
            .and_then(|uri| uri.parse::<lsp_types::Uri>().ok())
        else {
            return;
        };
        let Some(file) = target_path(map, &uri) else {
            return;
        };
        if context::sensitive(&file) {
            return;
        }
        let line = location["range"]["start"]["line"]
            .as_u64()
            .unwrap_or(0)
            .saturating_add(1) as u32;
        (relative_path(root, &file), line)
    } else {
        let Some(default_path) = default_path else {
            return;
        };
        let line = item["selectionRange"]["start"]["line"]
            .as_u64()
            .or_else(|| item["range"]["start"]["line"].as_u64())
            .unwrap_or(0)
            .saturating_add(1) as u32;
        (default_path.to_string(), line)
    };
    if context::sensitive(Path::new(&path)) {
        return;
    }
    out.push(Symbol {
        name: name.to_string(),
        kind: kind.to_string(),
        path,
        line,
    });
    if let Some(children) = item["children"].as_array() {
        for child in children {
            collect_symbol(child, root, map, default_path, out, limit);
            if out.len() >= limit {
                break;
            }
        }
    }
}

/// Everything needed to collect one context block away from the UI thread.
#[derive(Clone)]
pub(super) struct Request {
    pub(super) parts: Parts,
    pub(super) keywords: Vec<String>,
    pub(super) budget: usize,
    pub(super) symbols: Option<SymbolSource>,
    pub(super) search: Option<SearchSource>,
    pub(super) retrieval_terms: usize,
    pub(super) retrieval_limit: usize,
}

impl Request {
    pub(super) fn collect(mut self) -> Parts {
        if let Some(symbols) = &self.symbols {
            if self.parts.document_symbols.is_empty() {
                self.parts.document_symbols = symbols.collect_document(context::MAX_SYMBOLS);
            }
            if self.parts.workspace_symbols.is_empty() {
                for term in self.keywords.iter().take(2) {
                    let found = symbols.collect_workspace(term, context::MAX_SYMBOLS);
                    if !found.is_empty() {
                        self.parts.workspace_symbols = found;
                        break;
                    }
                }
            }
        }
        if let Some(search) = &self.search {
            let mut hits = Vec::new();
            for term in self.keywords.iter().take(self.retrieval_terms) {
                hits.extend(search.search(term, self.retrieval_limit, true));
            }
            let active = self.parts.active.as_ref().map(|file| file.path.as_str());
            let open: Vec<String> = self
                .parts
                .others
                .iter()
                .map(|file| file.path.clone())
                .collect();
            self.parts.retrieval = context::rank_retrieval(hits, active, &open);
        }
        self.parts
    }

    pub(super) fn render(self) -> String {
        let budget = self.budget;
        let parts = self.collect();
        context::render(&parts, budget)
    }
}

/// One editor buffer snapshotted on the UI thread before context collection.
struct OpenBufferSnapshot {
    id: u64,
    path: PathBuf,
    text: String,
    saved: bool,
    selection: std::ops::Range<usize>,
    cursor: usize,
}

fn focus_range(selection: std::ops::Range<usize>, cursor: usize) -> std::ops::Range<usize> {
    if selection.is_empty() {
        cursor..cursor
    } else {
        selection
    }
}

/// Build the active/other open-file parts from raw snapshots, skipping
/// sensitive paths and applying the per-file and open-file limits.
fn snapshot_open_files(
    root: &Path,
    active_id: Option<u64>,
    buffers: impl IntoIterator<Item = OpenBufferSnapshot>,
) -> (Option<OpenFile>, Vec<OpenFile>, String) {
    let mut active = None;
    let mut others = Vec::new();
    let mut active_sample = String::new();
    for buffer in buffers {
        if context::sensitive(&buffer.path) {
            continue;
        }
        let path = relative_path(root, &buffer.path);
        if Some(buffer.id) == active_id {
            active_sample = buffer.text.chars().take(KEYWORD_SAMPLE_CHARS).collect();
            active = Some(OpenFile {
                path,
                text: buffer.text,
                saved: buffer.saved,
                focus: Some(focus_range(buffer.selection, buffer.cursor)),
            });
        } else {
            if others.len() >= context::MAX_OPEN_FILES {
                continue;
            }
            // Other buffers only need a bounded prefix; avoid copying a huge
            // file through the UI thread just to truncate it later.
            let text: String = buffer
                .text
                .chars()
                .take(context::MAX_OTHER_FILE_CHARS + 64)
                .collect();
            others.push(OpenFile {
                path,
                text,
                saved: buffer.saved,
                focus: None,
            });
        }
    }
    (active, others, active_sample)
}

impl IdeApp {
    /// Snapshot open buffers and keywords on the UI thread. Blocking LSP and
    /// search work happens when [`Request::collect`]/[`Request::render`] is
    /// called inside `smol::unblock`.
    pub(super) fn context_request(
        &self,
        cx: &mut Context<Self>,
        instruction: &str,
        selection: Option<&str>,
    ) -> Request {
        let budget = context::configured_budget();
        let Some(root) = self.root.clone() else {
            return Request {
                parts: Parts::default(),
                keywords: Vec::new(),
                budget,
                symbols: None,
                search: None,
                retrieval_terms: 3,
                retrieval_limit: 10,
            };
        };

        let mut snapshots = Vec::new();
        let mut other_count = 0usize;
        for buffer in &self.buffers {
            if context::sensitive(&buffer.path) {
                continue;
            }
            let is_active = Some(buffer.id) == self.active;
            if !is_active && other_count >= context::MAX_OPEN_FILES {
                continue;
            }
            let state = buffer.editor.read(cx);
            let text = if is_active {
                state.text().to_string()
            } else {
                other_count += 1;
                // Other buffers only need a bounded prefix; avoid copying a
                // huge file through the UI thread just to truncate it later.
                state
                    .text()
                    .chars()
                    .take(context::MAX_OTHER_FILE_CHARS + 64)
                    .collect()
            };
            snapshots.push(OpenBufferSnapshot {
                id: buffer.id,
                path: buffer.path.clone(),
                text,
                saved: !buffer.dirty,
                selection: state.selected_range(),
                cursor: state.cursor(),
            });
        }
        let (active, others, active_sample) = snapshot_open_files(&root, self.active, snapshots);
        let keywords =
            context::extract_keywords(instruction, selection.unwrap_or(""), &active_sample);
        let symbols = {
            let source = SymbolSource::from_app(self);
            source.has_clients().then_some(source)
        };
        let search = Some(SearchSource::new(
            &root,
            self.path_map.as_ref(),
            self.index.clone(),
        ));
        Request {
            parts: Parts {
                active,
                others,
                ..Default::default()
            },
            keywords,
            budget,
            symbols,
            search,
            retrieval_terms: 3,
            retrieval_limit: 10,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "corvus-app-context-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[::core::prelude::v1::test]
    fn search_source_filters_sensitive_files() {
        let root = temp_root("search");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/main.go"), "func Needle() {}\n").unwrap();
        fs::write(root.join(".env"), "Needle=1\n").unwrap();
        let index = Arc::new(vec!["src/main.go".into(), ".env".into()]);
        let source = SearchSource::new(&root, None, Some(index));
        let hits = source.search("Needle", 10, false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "src/main.go");
        assert_eq!(hits[0].line, 1);
        assert!(source.search("  ", 10, false).is_empty());
        fs::remove_dir_all(root).ok();
    }

    #[::core::prelude::v1::test]
    fn parses_document_and_workspace_symbols_and_skips_sensitive() {
        let root = temp_root("symbols");
        let file = root.join("src/main.go");
        let uri = url::Url::from_file_path(&file).unwrap().to_string();
        let secret = root.join(".env");
        let secret_uri = url::Url::from_file_path(&secret).unwrap().to_string();
        let value = serde_json::json!([
            {
                "name": "Service",
                "kind": 5,
                "selectionRange": {"start": {"line": 2}},
                "children": [
                    {"name": "run", "kind": 6, "selectionRange": {"start": {"line": 5}}}
                ]
            },
            {
                "name": "Thing",
                "kind": 12,
                "location": {"uri": uri, "range": {"start": {"line": 9}}}
            },
            {
                "name": "Secret",
                "kind": 12,
                "location": {"uri": secret_uri, "range": {"start": {"line": 0}}}
            }
        ]);
        let mut out = Vec::new();
        for item in value.as_array().unwrap() {
            collect_symbol(item, &root, &None, Some("src/main.go"), &mut out, 10);
        }
        assert_eq!(
            out,
            vec![
                Symbol {
                    name: "Service".into(),
                    kind: "Class".into(),
                    path: "src/main.go".into(),
                    line: 3,
                },
                Symbol {
                    name: "run".into(),
                    kind: "Method".into(),
                    path: "src/main.go".into(),
                    line: 6,
                },
                Symbol {
                    name: "Thing".into(),
                    kind: "Function".into(),
                    path: "src/main.go".into(),
                    line: 10,
                },
            ]
        );
        fs::remove_dir_all(root).ok();
    }

    #[::core::prelude::v1::test]
    fn relative_path_uses_forward_slashes() {
        let root = Path::new("/project");
        assert_eq!(
            relative_path(root, Path::new("/project/src/main.go")),
            "src/main.go"
        );
        assert_eq!(relative_path(root, root), "");
    }

    #[::core::prelude::v1::test]
    fn open_file_snapshots_respect_selection_sensitive_and_limits() {
        let root = temp_root("snapshot");
        let mut buffers = vec![
            OpenBufferSnapshot {
                id: 1,
                path: root.join("src/main.go"),
                text: "active body".into(),
                saved: false,
                selection: 2..5,
                cursor: 9,
            },
            OpenBufferSnapshot {
                id: 2,
                path: root.join("src/other.go"),
                text: "x".repeat(context::MAX_OTHER_FILE_CHARS + 500),
                saved: true,
                selection: 0..0,
                cursor: 0,
            },
            OpenBufferSnapshot {
                id: 3,
                path: root.join(".env"),
                text: "SECRET".into(),
                saved: true,
                selection: 0..0,
                cursor: 0,
            },
        ];
        for i in 0..context::MAX_OPEN_FILES + 2 {
            buffers.push(OpenBufferSnapshot {
                id: 10 + i as u64,
                path: root.join(format!("src/extra{i}.go")),
                text: "extra".into(),
                saved: true,
                selection: 0..0,
                cursor: 0,
            });
        }
        let (active, others, sample) = snapshot_open_files(&root, Some(1), buffers);
        let active = active.expect("active buffer");
        assert_eq!(active.path, "src/main.go");
        assert_eq!(active.text, "active body");
        assert!(!active.saved);
        assert_eq!(active.focus, Some(2..5));
        assert_eq!(sample, "active body");
        assert_eq!(others.len(), context::MAX_OPEN_FILES);
        assert_eq!(others[0].path, "src/other.go");
        assert_eq!(
            others[0].text.chars().count(),
            context::MAX_OTHER_FILE_CHARS + 64
        );
        assert!(others.iter().all(|file| file.path != ".env"));
        assert!(others.iter().skip(1).all(|file| file.text == "extra"));
        fs::remove_dir_all(root).ok();
    }

    #[::core::prelude::v1::test]
    fn active_snapshot_keeps_full_text_and_bounds_keyword_sample() {
        let root = temp_root("sample");
        let text = "a".repeat(KEYWORD_SAMPLE_CHARS + 50);
        let (active, others, sample) = snapshot_open_files(
            &root,
            Some(7),
            [OpenBufferSnapshot {
                id: 7,
                path: root.join("long.go"),
                text: text.clone(),
                saved: true,
                selection: 4..4,
                cursor: 6,
            }],
        );
        let active = active.expect("active");
        assert_eq!(active.text.chars().count(), text.chars().count());
        assert_eq!(active.focus, Some(6..6));
        assert_eq!(sample.chars().count(), KEYWORD_SAMPLE_CHARS);
        assert!(others.is_empty());
        fs::remove_dir_all(root).ok();
    }

    #[::core::prelude::v1::test]
    fn symbol_collection_stops_at_limit_and_skips_sensitive_files() {
        let root = temp_root("symbol-limit");
        let children: Vec<_> = (0..5)
            .map(|i| {
                serde_json::json!({
                    "name": format!("child{i}"),
                    "kind": 12,
                    "selectionRange": {"start": {"line": i}}
                })
            })
            .collect();
        let item = serde_json::json!({
            "name": "Root",
            "kind": 5,
            "selectionRange": {"start": {"line": 0}},
            "children": children
        });
        let mut out = Vec::new();
        collect_symbol(&item, &root, &None, Some("src/main.go"), &mut out, 3);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].name, "Root");
        assert_eq!(out[2].name, "child1");
        let mut secret = Vec::new();
        collect_symbol(&item, &root, &None, Some(".env"), &mut secret, 10);
        assert!(secret.is_empty());
        fs::remove_dir_all(root).ok();
    }

    #[::core::prelude::v1::test]
    fn request_collect_ranks_retrieval_and_render_respects_budget() {
        let root = temp_root("request");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/main.go"), "func Needle() {}\n").unwrap();
        fs::write(root.join("src/other.go"), "// Needle here\n").unwrap();
        fs::write(root.join(".env"), "Needle=1\n").unwrap();
        let index = Arc::new(vec![
            "src/other.go".into(),
            "src/main.go".into(),
            ".env".into(),
        ]);
        let parts = Parts {
            active: Some(OpenFile {
                path: "src/main.go".into(),
                text: "func Needle() {}\n".into(),
                saved: true,
                focus: Some(0..0),
            }),
            others: vec![OpenFile {
                path: "src/other.go".into(),
                text: "// Needle here\n".into(),
                saved: true,
                focus: None,
            }],
            ..Default::default()
        };
        let request = Request {
            parts,
            keywords: vec!["Needle".into()],
            budget: context::DEFAULT_BUDGET_CHARS,
            symbols: None,
            search: Some(SearchSource::new(&root, None, Some(index))),
            retrieval_terms: 3,
            retrieval_limit: 10,
        };
        let collected = request.collect();
        let paths: Vec<_> = collected
            .retrieval
            .iter()
            .map(|hit| hit.path.as_str())
            .collect();
        assert_eq!(paths, vec!["src/main.go", "src/other.go"]);
        let rendered = Request {
            parts: collected,
            keywords: vec!["Needle".into()],
            budget: 4000,
            symbols: None,
            search: None,
            retrieval_terms: 3,
            retrieval_limit: 10,
        }
        .render();
        assert!(rendered.contains("src/main.go"));
        assert!(rendered.contains("Needle"));
        assert!(rendered.chars().count() <= 4000);
        fs::remove_dir_all(root).ok();
    }
}
