//! Embedded PHP engine state for the IDE.
//!
//! PHP support is provided by `corvus_core::php::PhpEngine`: a tree-sitter
//! based engine running in-process, with no external language server and no
//! PHP child process. This module owns the engine for the current project,
//! picks the workspace source (local filesystem or the WSL agent) and keeps
//! the indexing status shown in the status bar.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use corvus_core::php::{LocalSource, PhpEngine, WorkspaceSource};
use gpui_kit::AppContext;
use lsp_types::{Diagnostic, Location, LocationLink, Uri};

use super::agent::Agent;
use super::{Buffer, Context, IdeApp, Language};
use crate::workspace::WslPathMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PhpIndexStatus {
    Indexing,
    Ready { files: usize },
    Error(String),
}

pub(super) struct PhpBackend {
    pub(super) engine: Arc<PhpEngine>,
    pub(super) status: PhpIndexStatus,
    /// Set when open-document diagnostics changed since the last problems
    /// panel refresh.
    pub(super) diagnostics_dirty: bool,
    /// Monotonic token used to ignore results from a superseded indexing run.
    pub(super) index_token: u64,
    /// Diagnostics of open PHP buffers, updated from `did_open`/`did_change`.
    /// Lets the UI refresh problems and editor markers without touching the
    /// engine lock or the workspace source.
    pub(super) open_diagnostics: HashMap<PathBuf, Vec<Diagnostic>>,
}

impl PhpBackend {
    pub(super) fn new(
        root: PathBuf,
        map: Option<&WslPathMap>,
        agent: Option<Agent>,
        cache_dir: Option<PathBuf>,
    ) -> Self {
        let wsl = match (map, agent, map.and_then(|map| map.unix_path(&root))) {
            (Some(map), Some(agent), Some(unix_root)) => Some(WslSource {
                map: map.clone(),
                unix_root,
                agent: Mutex::new(agent),
            }),
            _ => None,
        };
        let engine = match wsl {
            Some(source) => {
                let source: Arc<dyn WorkspaceSource> = Arc::new(source);
                Arc::new(PhpEngine::new(root, source))
            }
            None => {
                let source: Arc<dyn WorkspaceSource> = Arc::new(LocalSource::new());
                match cache_dir {
                    Some(dir) => Arc::new(PhpEngine::with_cache_dir(root, source, dir)),
                    None => Arc::new(PhpEngine::new(root, source)),
                }
            }
        };
        Self {
            engine,
            status: PhpIndexStatus::Indexing,
            diagnostics_dirty: true,
            index_token: 0,
            open_diagnostics: HashMap::new(),
        }
    }

    fn key(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.engine.root().join(path)
        }
    }

    /// Remember diagnostics returned by `did_open`/`did_change` for an open
    /// document.
    pub(super) fn note_open(&mut self, path: &Path, diagnostics: Vec<Diagnostic>) {
        self.open_diagnostics.insert(self.key(path), diagnostics);
        self.diagnostics_dirty = true;
    }

    pub(super) fn note_change(&mut self, path: &Path, diagnostics: Vec<Diagnostic>) {
        self.note_open(path, diagnostics);
    }

    pub(super) fn note_close(&mut self, path: &Path) {
        self.open_diagnostics.remove(&self.key(path));
        self.diagnostics_dirty = true;
    }

    /// Cached diagnostics for an open document. `None` means the buffer is
    /// not tracked (e.g. before `did_open` completed).
    pub(super) fn cached_diagnostics(&self, path: &Path) -> Option<&Vec<Diagnostic>> {
        self.open_diagnostics.get(&self.key(path))
    }

    pub(super) fn status_label(&self) -> String {
        match &self.status {
            PhpIndexStatus::Indexing => "PHP · индексация…".into(),
            PhpIndexStatus::Ready { files } => {
                format!("PHP · встроенный движок · {files} файлов")
            }
            PhpIndexStatus::Error(message) => {
                format!("PHP · ошибка: {}", super::lsp_short(message, 80))
            }
        }
    }
}

/// WSL workspace source backed by the workspace agent.
///
/// The engine and buffers use Windows UNC paths; this source translates them
/// to Linux paths for the agent and back for listed files.
struct WslSource {
    map: WslPathMap,
    unix_root: String,
    agent: Mutex<Agent>,
}

impl WslSource {
    fn agent(&self) -> std::sync::MutexGuard<'_, Agent> {
        self.agent
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl WorkspaceSource for WslSource {
    fn list_files(&self, root: &Path) -> Vec<PathBuf> {
        let unix_root = self
            .map
            .unix_path(root)
            .unwrap_or_else(|| self.unix_root.clone());
        let Some(entries) = self.agent().list_php_files() else {
            return Vec::new();
        };
        entries
            .into_iter()
            .filter_map(|relative| wsl_child_path(&self.map, &unix_root, &relative))
            .collect()
    }

    fn read(&self, path: &Path) -> Option<String> {
        let unix = self.map.unix_path(path)?;
        let relative = unix_relative(&self.unix_root, &unix)?;
        self.agent().read_relative(&relative)
    }
}

/// Join a Linux root and a relative slash-separated path.
pub(super) fn join_unix(root: &str, relative: &str) -> String {
    let root = root.trim_end_matches('/');
    let relative = relative.trim_start_matches('/');
    if root.is_empty() {
        format!("/{relative}")
    } else if relative.is_empty() {
        root.to_string()
    } else {
        format!("{root}/{relative}")
    }
}

/// Workspace-relative path for `path` below `root` (Linux paths inside WSL).
pub(super) fn unix_relative(root: &str, path: &str) -> Option<String> {
    let root = root.trim_end_matches('/');
    let root = if root.is_empty() { "/" } else { root };
    let relative = if root == "/" {
        path.strip_prefix('/')?
    } else {
        let rest = path.strip_prefix(root)?;
        rest.strip_prefix('/')?
    };
    if relative.is_empty()
        || relative
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return None;
    }
    Some(relative.to_string())
}

/// Map an agent-listed relative file to the UNC path used by the UI/engine.
pub(super) fn wsl_child_path(map: &WslPathMap, unix_root: &str, relative: &str) -> Option<PathBuf> {
    if relative.is_empty()
        || relative.starts_with('/')
        || relative
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return None;
    }
    Some(map.windows_path(&join_unix(unix_root, relative)))
}

/// Translate a URI produced by the engine into the URI the UI understands.
///
/// For local projects the URI is already a normal `file://` URI. For WSL the
/// engine stores UNC paths, which usually produce a `file://wsl.localhost/...`
/// URI directly; a plain Linux `file:///home/...` URI is mapped through
/// `WslPathMap` as well.
pub(crate) fn ui_uri(map: &Option<WslPathMap>, uri: Uri) -> Uri {
    let Some(map) = map else {
        return uri;
    };
    if map.path_from_uri(uri.as_str()).is_some() {
        return uri;
    }
    map.windows_uri(uri.as_str())
        .and_then(|value| value.parse().ok())
        .unwrap_or(uri)
}

/// Convert an engine location into the `LocationLink` shape used by the editor.
pub(crate) fn definition_link(map: &Option<WslPathMap>, location: Location) -> LocationLink {
    LocationLink {
        target_uri: ui_uri(map, location.uri),
        target_range: location.range,
        target_selection_range: location.range,
        origin_selection_range: None,
    }
}

impl IdeApp {
    /// Return the shared server for `language`, starting it in the background
    /// on first use. `None` means "not ready yet" (or failed); the providers
    /// are attached later by [`Self::on_client_ready`].
    pub(super) fn ensure_php_backend(&mut self, cx: &mut Context<Self>) -> Option<Arc<PhpEngine>> {
        if self.php.is_none() {
            let root = self.root.clone()?;
            let cache_dir = super::session::config_dir().map(|dir| dir.join("php-index"));
            let backend =
                PhpBackend::new(root, self.path_map.as_ref(), self.agent.clone(), cache_dir);
            self.php = Some(backend);
            self.start_php_index(cx);
        }
        self.php.as_ref().map(|php| php.engine.clone())
    }

    fn start_php_index(&mut self, cx: &mut Context<Self>) {
        let Some(php) = self.php.as_mut() else {
            return;
        };
        php.index_token = php.index_token.wrapping_add(1);
        let token = php.index_token;
        php.status = PhpIndexStatus::Indexing;
        php.diagnostics_dirty = true;
        let engine = php.engine.clone();
        let generation = self.project_generation;
        let task = cx.background_spawn(async move {
            smol::unblock(move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.index()))
                    .map_err(|_| "ошибка индексации PHP".to_string())
            })
            .await
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                if generation != this.project_generation {
                    return;
                }
                let Some(php) = this.php.as_mut() else {
                    return;
                };
                if php.index_token != token {
                    return;
                }
                php.status = match result {
                    Ok(files) => PhpIndexStatus::Ready { files },
                    Err(message) => PhpIndexStatus::Error(message.clone()),
                };
                if let PhpIndexStatus::Error(message) = &php.status {
                    this.intelligence
                        .lsp_errors
                        .insert(Language::Php, message.clone());
                } else {
                    this.intelligence.lsp_errors.remove(&Language::Php);
                }
                this.refresh_status();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn restart_php(&mut self, cx: &mut Context<Self>) {
        if self.root.is_none() {
            self.status = "Сначала откройте проект".into();
            cx.notify();
            return;
        }
        self.clear_problems(Language::Php);
        self.intelligence.lsp_errors.remove(&Language::Php);
        if self.php.is_none() {
            let _ = self.ensure_php_backend(cx);
        }
        let engine = self.php.as_ref().map(|php| php.engine.clone());
        if let Some(engine) = &engine {
            let mut docs = Vec::new();
            for index in 0..self.buffers.len() {
                if self.buffers[index].language != Language::Php {
                    continue;
                }
                let path = self.buffers[index].path.clone();
                let text = self.buffers[index].editor.read(cx).text().to_string();
                docs.push((path, text));
                self.buffers[index].opened = true;
            }
            if let Some(php) = &mut self.php {
                php.open_diagnostics.clear();
                php.diagnostics_dirty = true;
            }
            if !docs.is_empty() {
                let engine_bg = engine.clone();
                let engine_check = engine_bg.clone();
                let generation = self.project_generation;
                let task = cx.background_spawn(async move {
                    smol::unblock(move || {
                        docs.into_iter()
                            .map(|(path, text)| {
                                let diagnostics = engine_bg.did_open(&path, &text);
                                (path, diagnostics)
                            })
                            .collect::<Vec<_>>()
                    })
                    .await
                });
                cx.spawn(async move |this, cx| {
                    let results = task.await;
                    this.update(cx, |this, cx| {
                        if generation != this.project_generation {
                            return;
                        }
                        let Some(php) = this.php.as_mut() else {
                            return;
                        };
                        if !Arc::ptr_eq(&php.engine, &engine_check) {
                            return;
                        }
                        for (path, diagnostics) in results {
                            php.note_open(&path, diagnostics);
                        }
                        this.sync_diagnostics(cx);
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
        }
        self.start_php_index(cx);
        self.refresh_status();
        cx.notify();
    }

    /// Finish PHP document closes in the background; the document itself was
    /// already removed from engine state synchronously.
    pub(super) fn finish_php_close(&self, closes: Vec<(PathBuf, u64)>, cx: &mut Context<Self>) {
        let Some(engine) = self.php.as_ref().map(|php| php.engine.clone()) else {
            return;
        };
        if closes.is_empty() {
            return;
        }
        let task = cx.background_spawn(async move {
            smol::unblock(move || {
                for (path, token) in closes {
                    engine.did_close_finish(&path, token);
                }
            })
            .await
        });
        cx.spawn(async move |_, _| {
            let _ = task.await;
        })
        .detach();
    }

    /// Update the embedded PHP index after a file-system operation.
    pub(super) fn php_file_op(
        &mut self,
        removed: Option<&Path>,
        added: Option<&Path>,
        cx: &mut Context<Self>,
    ) {
        let Some(php) = &self.php else {
            return;
        };
        let engine = php.engine.clone();
        if let Some(path) = removed {
            engine.remove_file(path);
        }
        if let Some(php) = &mut self.php {
            php.diagnostics_dirty = true;
        }
        if let Some(path) = added.map(Path::to_path_buf)
            && !self.buffers.iter().any(|buffer| buffer.path == path)
        {
            let task = cx.background_spawn(async move {
                smol::unblock(move || engine.index_file(&path)).await
            });
            cx.spawn(async move |_, _| {
                let _ = task.await;
            })
            .detach();
        }
    }

    pub(super) fn attach_php_providers(
        &self,
        buffer: &Buffer,
        engine: Arc<PhpEngine>,
        cx: &mut Context<Self>,
    ) {
        let path = buffer.path.clone();
        self.attach_backend_providers(buffer, crate::providers::Backend::Php { engine, path }, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use corvus_core::php::LineIndex;
    use lsp_types::{Position, Range};
    use std::collections::HashMap;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "corvus-php-backend-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn pos_after(text: &str, needle: &str) -> Position {
        let index = text.find(needle).expect("needle") + needle.len();
        LineIndex::new(text).offset_to_position(text, index)
    }

    #[test]
    fn local_engine_indexes_queries_and_renames_without_external_server() {
        let root = temp_root("local");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/User.php"),
            "<?php\nnamespace App;\nclass User {\n    public function greet(): string { return 'hi'; }\n}\n",
        )
        .unwrap();
        let service = "<?php\nnamespace App;\nfunction run(): void {\n    $u = new User();\n    $u->greet();\n}\n";
        std::fs::write(root.join("src/Service.php"), service).unwrap();

        let backend = PhpBackend::new(root.clone(), None, None, None);
        assert_eq!(backend.engine.index(), 2);

        let service_path = root.join("src/Service.php");
        let diagnostics = backend.engine.did_open(&service_path, service);
        assert!(diagnostics.is_empty());

        let pos = pos_after(service, "$u->gr");
        let completion = backend.engine.completion(&service_path, pos, None);
        assert!(completion.iter().any(|item| item.label == "greet"));
        assert!(
            backend
                .engine
                .hover(&service_path, pos_after(service, "$u->greet"))
                .is_some()
        );
        let definition = backend
            .engine
            .definition(
                &service_path,
                LineIndex::new(service)
                    .offset_to_position(service, service.find("User()").unwrap()),
            )
            .expect("definition");
        let link = definition_link(&None, definition);
        assert!(link.target_uri.as_str().ends_with("/src/User.php"));

        let function_pos = LineIndex::new(service)
            .offset_to_position(service, service.find("function run").unwrap() + 9);
        let edit = backend
            .engine
            .rename(&service_path, function_pos, "execute")
            .expect("rename");
        let snapshots = HashMap::new();
        let prepared =
            crate::app::edits::prepare_workspace(&root, &None, edit, snapshots, None).unwrap();
        assert_eq!(prepared.changes.len(), 1);
        assert!(prepared.changes[0].after.contains("function execute"));

        let broken = "<?php\nfunction broken( {\n";
        let diagnostics = backend.engine.did_change(&service_path, broken);
        assert!(
            diagnostics
                .iter()
                .any(|d| d.severity == Some(lsp_types::DiagnosticSeverity::ERROR))
        );

        backend.engine.did_close(&service_path);
        assert!(backend.engine.diagnostics(&service_path).is_empty());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn local_backend_persists_index_cache_between_runs() {
        let root = temp_root("persist");
        let cache_dir = temp_root("persist-cache");
        std::fs::write(
            root.join("User.php"),
            "<?php\nnamespace App;\nclass User {}\n",
        )
        .unwrap();
        let first = PhpBackend::new(root.clone(), None, None, Some(cache_dir.clone()));
        assert_eq!(first.engine.index(), 1);
        let cache_file = first.engine.cache_path().expect("cache path");
        assert!(cache_file.starts_with(&cache_dir));
        assert!(cache_file.is_file());

        let second = PhpBackend::new(root.clone(), None, None, Some(cache_dir.clone()));
        assert_eq!(second.engine.index(), 1);
        assert!(
            second
                .engine
                .workspace_symbols("User")
                .iter()
                .any(|symbol| symbol.name == "User")
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn wsl_paths_map_between_unix_and_unc_and_reject_escapes() {
        let root = Path::new(r"\\wsl.localhost\Ubuntu\home\vova\project");
        let map = WslPathMap::from_unc(root).expect("WSL root");
        let unix_root = map.unix_path(root).unwrap();
        assert_eq!(unix_root, "/home/vova/project");
        assert_eq!(
            join_unix(&unix_root, "src/App.php"),
            "/home/vova/project/src/App.php"
        );
        assert_eq!(
            unix_relative(&unix_root, "/home/vova/project/src/App.php").as_deref(),
            Some("src/App.php")
        );
        assert_eq!(
            unix_relative(&unix_root, "/home/vova/project2/src/App.php"),
            None
        );
        assert_eq!(
            unix_relative(&unix_root, "/home/vova/project/../x.php"),
            None
        );
        assert_eq!(
            wsl_child_path(&map, &unix_root, "src/App.php"),
            Some(map.windows_path("/home/vova/project/src/App.php"))
        );
        assert!(wsl_child_path(&map, &unix_root, "../escape.php").is_none());
        assert!(wsl_child_path(&map, &unix_root, "/abs.php").is_none());
    }

    struct CountingSource {
        inner: corvus_core::php::MemorySource,
        reads: std::sync::atomic::AtomicUsize,
    }

    impl CountingSource {
        fn new() -> Self {
            Self {
                inner: corvus_core::php::MemorySource::new(),
                reads: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn reads(&self) -> usize {
            self.reads.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl WorkspaceSource for CountingSource {
        fn list_files(&self, root: &Path) -> Vec<PathBuf> {
            self.inner.list_files(root)
        }

        fn read(&self, path: &Path) -> Option<String> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.read(path)
        }
    }

    #[test]
    fn cached_open_diagnostics_do_not_read_source() {
        let root = temp_root("cache");
        let source = Arc::new(CountingSource::new());
        source.inner.insert(
            root.join("App.php"),
            "<?php\nfunction ok(): int { return 1; }\n",
        );
        let engine = Arc::new(PhpEngine::new(
            &root,
            source.clone() as Arc<dyn WorkspaceSource>,
        ));
        let mut backend = PhpBackend {
            engine,
            status: PhpIndexStatus::Ready { files: 0 },
            diagnostics_dirty: false,
            index_token: 0,
            open_diagnostics: HashMap::new(),
        };
        let path = root.join("App.php");
        let diagnostics = backend
            .engine
            .did_open(&path, "<?php\nfunction broken( {\n");
        backend.note_open(&path, diagnostics);
        let reads = source.reads();
        let cached = backend
            .cached_diagnostics(&path)
            .cloned()
            .expect("open diagnostics cached");
        assert!(
            cached
                .iter()
                .any(|d| d.severity == Some(lsp_types::DiagnosticSeverity::ERROR))
        );
        assert_eq!(source.reads(), reads);
        backend.note_close(&path);
        assert!(backend.cached_diagnostics(&path).is_none());
        assert_eq!(source.reads(), reads);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn engine_uri_is_translated_to_ui_uri() {
        let root = Path::new(r"\\wsl.localhost\Ubuntu\home\vova\project");
        let map = WslPathMap::from_unc(root).expect("WSL root");
        let linux: Uri = "file:///home/vova/project/src/App.php".parse().unwrap();
        let mapped = ui_uri(&Some(map.clone()), linux);
        assert_eq!(
            mapped.as_str(),
            "file://wsl.localhost/Ubuntu/home/vova/project/src/App.php"
        );
        let unc: Uri = "file://wsl.localhost/Ubuntu/home/vova/project/src/App.php"
            .parse()
            .unwrap();
        assert_eq!(ui_uri(&Some(map), unc.clone()), unc);
        let local: Uri = "file:///tmp/App.php".parse().unwrap();
        assert_eq!(ui_uri(&None, local.clone()), local);
        let location = Location::new(
            "file:///home/vova/project/src/App.php".parse().unwrap(),
            Range::new(Position::new(1, 0), Position::new(1, 4)),
        );
        let link = definition_link(&Some(WslPathMap::from_unc(root).unwrap()), location);
        assert!(link.target_uri.as_str().contains("wsl.localhost/Ubuntu"));
    }
}
