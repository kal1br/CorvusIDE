//! The GPUI application view: a project sidebar, an editor pane wired to a
//! language server and, optionally, an AI model.
//!
//! Every open file lives in its own [`Buffer`] with its own `EditorState`. That
//! keeps undo history, diagnostics and the LSP document version per file, and
//! switching tabs does not restart the language server: at most one server
//! process runs per language for the whole project.

use std::{
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use corvus_core::{
    ai::{AiConfig, LanguageModel, build_model},
    lsp::{LspClient, SyncKind, TextChange},
    project::{self, Language},
};
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{
    ActiveTheme, Icon, Sizable, TitleBar,
    button::{Button, ButtonVariants},
    h_flex,
    highlighter::{Diagnostic, DiagnosticSeverity},
    input::{
        Editor, EditorState, InputEvent, Position, Rope, RopeExt, ShowDocumentHandler, TabSize,
    },
    label::Label,
    list::ListItem,
    menu::AppMenuBar,
    status_bar::StatusBar,
    tree::{Tree, TreeEvent, TreeState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::languages::highlighter_for;
use crate::terminal::{HEADER_HEIGHT, PANEL_HEIGHT, TerminalLaunch, TerminalState};
use crate::workspace::{self, WslDistro};

actions!(
    ide,
    [
        OpenProject,
        SaveFile,
        CloseTab,
        NextTab,
        PrevTab,
        ToggleTerminal
    ]
);

/// One open file. The editor entity owns the document text and undo history;
/// the rest is the per-file session state needed by the language server.
struct Buffer {
    id: u64,
    path: PathBuf,
    /// URI as the language server sees it (Linux path for WSL projects).
    uri: String,
    language: Language,
    editor: Entity<EditorState>,
    version: i64,
    dirty: bool,
    /// Text last written to disk (or loaded on open). `dirty` is derived from
    /// it so programmatic editor updates and undo back to the saved state do
    /// not leave a false "unsaved" marker.
    saved_text: String,
    /// Text as the language server last saw it. Used to build a ranged
    /// `didChange` from the previous and current snapshots.
    synced_text: String,
    /// The file could not be read (binary, permission error, ...). The buffer
    /// is editable, but saving is refused so a placeholder never overwrites it.
    read_only: bool,
    /// `textDocument/didOpen` has been sent for this buffer.
    opened: bool,
    diagnostics: u64,
    _subscription: Subscription,
}

/// A language server process shared by every buffer of one language.
enum ClientSlot {
    Starting {
        label: String,
        attempt: u64,
    },
    Ready {
        client: Arc<LspClient>,
        label: String,
    },
    Failed(String),
}

/// Everything needed to launch a server away from the UI thread.
enum ClientLaunch {
    Wsl {
        map: workspace::WslPathMap,
        unix_root: String,
        language: Language,
    },
    Local {
        root: PathBuf,
        language: Language,
    },
    Failed(String),
}

/// How many automatic restarts a crashed server gets before it is left off.
const MAX_CLIENT_RESTARTS: u32 = 2;

pub struct IdeApp {
    menu_bar: Entity<AppMenuBar>,
    tree: Entity<TreeState>,
    root: Option<PathBuf>,
    expanded: HashSet<PathBuf>,
    path_map: Option<workspace::WslPathMap>,
    buffers: Vec<Buffer>,
    active: Option<u64>,
    next_buffer_id: u64,
    clients: HashMap<Language, ClientSlot>,
    client_restarts: HashMap<Language, u32>,
    next_client_attempt: u64,
    project_generation: u64,
    model: Option<Arc<dyn LanguageModel>>,
    status: String,
    wsl: Option<Vec<WslDistro>>,
    wsl_loading: bool,
    terminal: Option<Entity<TerminalState>>,
    terminal_visible: bool,
    _subscriptions: Vec<Subscription>,
}

impl IdeApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (root, file) = initial_target();

        let tree = cx.new(|cx| TreeState::new(cx));
        let menu_bar = AppMenuBar::new(cx);

        let model: Option<Arc<dyn LanguageModel>> = if ai_enabled() {
            let model: Box<dyn LanguageModel> = build_model(&AiConfig::from_env());
            Some(Arc::from(model))
        } else {
            None
        };

        let tree_subscription = cx.subscribe(&tree, |this, _tree, event: &TreeEvent, cx| {
            match event {
                TreeEvent::Expanded(id) => {
                    if let Some((true, path)) = workspace::parse_entry_id(id) {
                        this.expanded.insert(path);
                    }
                }
                TreeEvent::Collapsed(id) => {
                    if let Some((true, path)) = workspace::parse_entry_id(id) {
                        this.expanded.remove(&path);
                    }
                }
            }
            // The event is emitted while `TreeState` is being updated, so the
            // rebuild has to wait until that update has finished.
            let this = cx.weak_entity();
            cx.defer(move |cx| {
                this.update(cx, |this, cx| this.rebuild_tree(cx)).ok();
            });
        });

        let mut app = Self {
            menu_bar,
            tree,
            root: None,
            expanded: HashSet::new(),
            path_map: None,
            buffers: Vec::new(),
            active: None,
            next_buffer_id: 0,
            clients: HashMap::new(),
            client_restarts: HashMap::new(),
            next_client_attempt: 0,
            project_generation: 0,
            model,
            status: "Проект не открыт".to_string(),
            wsl: None,
            wsl_loading: false,
            terminal: None,
            terminal_visible: false,
            _subscriptions: vec![tree_subscription],
        };

        if let Some(root) = root {
            app.open_project(root, file, window, cx);
        }

        // Do not lose unsaved edits when the window is closed. If a save
        // fails, keep the window open so the error in the status bar is seen.
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |_window, cx| {
            this.update(cx, |this, cx| this.save_all_dirty(cx))
                .unwrap_or(true)
        });

        app
    }

    fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Открыть папку проекта".into()),
        });

        let this = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let Ok(Ok(Some(paths))) = receiver.await else {
                    return;
                };
                let Some(path) = paths.into_iter().next() else {
                    return;
                };
                cx.update(|window, cx| {
                    this.update(cx, |this, cx| this.open_project(path, None, window, cx))
                        .ok();
                })
                .ok();
            })
            .detach();
    }

    /// Discover WSL distributions in the background, then render one button per
    /// distribution.
    fn load_wsl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wsl.is_some() || self.wsl_loading {
            return;
        }
        self.wsl_loading = true;
        cx.notify();

        let task = cx.background_spawn(async { workspace::discover_wsl() });
        let this = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let distros = task.await;
                cx.update(|_, cx| {
                    this.update(cx, |this, cx| {
                        this.wsl = Some(distros);
                        this.wsl_loading = false;
                        cx.notify();
                    })
                    .ok();
                })
                .ok();
            })
            .detach();
    }

    fn open_project(
        &mut self,
        root: PathBuf,
        preferred: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Changing the project drops every buffer: persist unsaved edits first
        // instead of silently losing them.
        if !self.save_all_dirty(cx) {
            return;
        }

        let root = workspace::normalize_root(root);
        self.close_all_buffers(cx);
        self.clients.clear();
        self.client_restarts.clear();
        // A running shell keeps the old project's working directory.
        self.terminal = None;
        // Background starts from the previous project must not install their
        // servers into this one.
        self.project_generation += 1;
        // Must be set before `rebuild_tree`: the tree reads `self.root`.
        self.root = Some(root.clone());
        self.path_map = workspace::WslPathMap::from_unc(&root);
        self.expanded.clear();
        self.expanded.insert(root.clone());
        self.rebuild_tree(cx);

        // The CLI may pass a path relative to the original working directory;
        // make it absolute so it matches the paths produced by the tree.
        let preferred = preferred.map(workspace::normalize_root);
        let file = preferred.filter(|path| path.is_file()).or_else(|| {
            if workspace::is_wsl_unc(&root) {
                // Reading a WSL tree over 9P is slow: only look at the project
                // root and its immediate subdirectories.
                find_source_file(&root, 1)
            } else {
                find_source_file(&root, 4)
            }
        });

        if let Some(file) = file {
            self.open_file(file, window, cx);
        } else {
            self.active = None;
            self.refresh_status();
            cx.notify();
        }

        // Reopen the terminal in the new project if it was visible.
        if self.terminal_visible {
            self.ensure_terminal(cx);
        }
    }

    /// The terminal entity for this project, started on first use.
    fn ensure_terminal(&mut self, cx: &mut Context<Self>) -> Option<Entity<TerminalState>> {
        if self.terminal.is_none() {
            let root = self.root.clone()?;
            let launch = TerminalLaunch::for_project(&root, self.path_map.as_ref());
            self.terminal = Some(cx.new(|cx| TerminalState::new(launch, cx)));
        }
        self.terminal.clone()
    }

    fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.root.is_none() {
            self.status = "Сначала откройте проект".to_string();
            cx.notify();
            return;
        }

        self.terminal_visible = !self.terminal_visible;
        if self.terminal_visible {
            if let Some(terminal) = self.ensure_terminal(cx) {
                terminal.update(cx, |terminal, cx| terminal.focus(window, cx));
            }
        } else if let Some(editor) = self.active_editor() {
            focus_editor(&editor, window, cx);
        }
        cx.notify();
    }

    fn close_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminal_visible {
            self.toggle_terminal(window, cx);
        }
    }

    fn clear_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(terminal) = &self.terminal {
            terminal.update(cx, |terminal, cx| {
                terminal.clear(cx);
                terminal.focus(window, cx);
            });
        }
    }

    fn restart_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(terminal) = self.ensure_terminal(cx) {
            terminal.update(cx, |terminal, cx| {
                terminal.restart(cx);
                terminal.focus(window, cx);
            });
        }
    }

    fn active_editor(&self) -> Option<Entity<EditorState>> {
        let id = self.active?;
        self.buffers
            .iter()
            .find(|buffer| buffer.id == id)
            .map(|buffer| buffer.editor.clone())
    }

    fn rebuild_tree(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let items = workspace::visible_items(&root, &self.expanded);
        self.tree.update(cx, |tree, cx| tree.set_items(items, cx));
        cx.notify();
    }

    fn open_file(&mut self, file: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        // Already open: just activate it, keeping unsaved edits.
        if let Some(id) = self
            .buffers
            .iter()
            .find(|buffer| buffer.path == file)
            .map(|buffer| buffer.id)
        {
            self.activate_buffer(id, window, cx);
            return;
        }

        let language = Language::from_path(&file);
        let (text, read_error) = match fs::read_to_string(&file) {
            Ok(text) => (text, None),
            Err(err) => (
                String::new(),
                Some(format!("Не удалось прочитать {}: {err}", file.display())),
            ),
        };
        let uri = self.uri_for(&file);
        let read_only = read_error.is_some();
        let client = if uri.is_empty() || !language.has_language_server() {
            None
        } else {
            self.ensure_client(language, cx)
        };

        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(highlighter_for(language).name().to_string())
                .line_number(true)
                .indent_guides(true)
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                })
                .soft_wrap(false)
                .default_value(text.clone())
                .placeholder("Начните печатать")
        });

        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let subscription = cx.subscribe(&editor, move |this, _editor, _: &InputEvent, cx| {
            this.on_edit(id, cx);
        });

        let mut opened = false;
        if let Some(client) = &client {
            match client.did_open(&uri, language.language_id(), &text) {
                Ok(()) => opened = true,
                Err(err) => eprintln!("[corvus] didOpen failed: {err}"),
            }
        }

        let buffer = Buffer {
            id,
            path: file.clone(),
            uri,
            language,
            editor: editor.clone(),
            version: 1,
            dirty: false,
            saved_text: text.clone(),
            synced_text: text.clone(),
            read_only,
            opened,
            diagnostics: 0,
            _subscription: subscription,
        };
        if let Some(client) = client {
            self.attach_providers(&buffer, client, cx);
        }
        self.buffers.push(buffer);
        self.active = Some(id);
        self.refresh_status();
        if let Some(err) = read_error {
            self.status = err;
        }
        focus_editor(&editor, window, cx);
        cx.notify();
    }

    fn uri_for(&self, file: &Path) -> String {
        if let Some(map) = &self.path_map {
            map.unix_path(file)
                .map(|unix| map.unix_uri(&unix))
                .unwrap_or_default()
        } else {
            url::Url::from_file_path(file)
                .map(|url| url.to_string())
                .unwrap_or_else(|_| format!("file://{}", file.display()))
        }
    }

    /// Return the shared server for `language`, starting it in the background
    /// on first use. `None` means "not ready yet" (or failed); the providers
    /// are attached later by [`Self::on_client_ready`].
    fn ensure_client(
        &mut self,
        language: Language,
        cx: &mut Context<Self>,
    ) -> Option<Arc<LspClient>> {
        match self.clients.get(&language) {
            Some(ClientSlot::Ready { client, .. }) => Some(client.clone()),
            Some(ClientSlot::Starting { .. } | ClientSlot::Failed(_)) => None,
            None => {
                self.start_client(language, cx);
                None
            }
        }
    }

    fn client_launch(&self, language: Language) -> ClientLaunch {
        let Some(root) = self.root.clone() else {
            return ClientLaunch::Failed("проект не открыт".to_string());
        };
        if let Some(map) = self.path_map.clone() {
            // The server runs inside WSL, so it needs Linux paths and URIs.
            let Some(unix_root) = map.unix_path(&root) else {
                return ClientLaunch::Failed("WSL: не удалось сопоставить путь".to_string());
            };
            ClientLaunch::Wsl {
                map,
                unix_root,
                language,
            }
        } else {
            ClientLaunch::Local { root, language }
        }
    }

    fn start_client(&mut self, language: Language, cx: &mut Context<Self>) {
        if matches!(
            self.clients.get(&language),
            Some(ClientSlot::Starting { .. } | ClientSlot::Ready { .. })
        ) {
            return;
        }

        let launch = self.client_launch(language);
        let attempt = self.next_client_attempt;
        self.next_client_attempt += 1;
        let generation = self.project_generation;
        self.clients.insert(
            language,
            ClientSlot::Starting {
                label: "запускается…".to_string(),
                attempt,
            },
        );

        let task =
            cx.background_spawn(async move { smol::unblock(move || launch_client(launch)).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.on_client_ready(language, attempt, generation, result, cx);
            })
            .ok();
        })
        .detach();
    }

    fn on_client_ready(
        &mut self,
        language: Language,
        attempt: u64,
        generation: u64,
        result: std::result::Result<(Arc<LspClient>, String), String>,
        cx: &mut Context<Self>,
    ) {
        // A project switch or a newer attempt supersedes this result.
        if generation != self.project_generation {
            return;
        }
        match self.clients.get(&language) {
            Some(ClientSlot::Starting {
                attempt: current, ..
            }) if *current == attempt => {}
            _ => return,
        }

        match result {
            Ok((client, label)) => {
                self.clients
                    .insert(language, ClientSlot::Ready { client, label });
                self.sync_language_buffers(language, cx);
            }
            Err(label) => {
                self.clients.insert(language, ClientSlot::Failed(label));
            }
        }
        self.refresh_status();
        cx.notify();
    }

    /// Open every buffer of `language` in the freshly started server and attach
    /// the editor providers. Buffers edited while the server was starting get
    /// their current text through `didOpen`.
    fn sync_language_buffers(&mut self, language: Language, cx: &mut Context<Self>) {
        let Some(ClientSlot::Ready { client, .. }) = self.clients.get(&language) else {
            return;
        };
        let client = client.clone();

        for index in 0..self.buffers.len() {
            if self.buffers[index].language != language {
                continue;
            }

            if !self.buffers[index].opened {
                let uri = self.buffers[index].uri.clone();
                if uri.is_empty() {
                    continue;
                }
                let text = self.buffers[index].editor.read(cx).text().to_string();
                match client.did_open(&uri, language.language_id(), &text) {
                    Ok(()) => {
                        self.buffers[index].opened = true;
                        self.buffers[index].version = 1;
                        self.buffers[index].synced_text = text;
                    }
                    Err(err) => {
                        eprintln!("[corvus] didOpen failed: {err}");
                        continue;
                    }
                }
            }

            let buffer = &self.buffers[index];
            self.attach_providers(buffer, client.clone(), cx);
        }
    }

    fn detach_providers(&mut self, language: Language, cx: &mut Context<Self>) {
        for index in 0..self.buffers.len() {
            if self.buffers[index].language != language {
                continue;
            }
            self.buffers[index].diagnostics = 0;
            self.buffers[index].editor.update(cx, |state, cx| {
                let lsp = state.lsp_mut();
                lsp.completion_provider = None;
                lsp.hover_provider = None;
                lsp.definition_provider = None;
                lsp.show_document = None;
                if let Some(set) = state.diagnostics_mut() {
                    set.clear();
                }
                state.refresh(cx);
                cx.notify();
            });
        }
    }

    /// Replace servers whose reader thread has ended. A couple of automatic
    /// restarts cover transient crashes; a server that keeps dying is left off
    /// and shown as failed in the status bar.
    fn reap_dead_clients(&mut self, cx: &mut Context<Self>) {
        let dead: Vec<Language> = self
            .clients
            .iter()
            .filter_map(|(language, slot)| match slot {
                ClientSlot::Ready { client, .. } if !client.is_alive() => Some(*language),
                _ => None,
            })
            .collect();

        for language in &dead {
            let language = *language;
            self.clients.remove(&language);
            self.detach_providers(language, cx);
            for index in 0..self.buffers.len() {
                if self.buffers[index].language == language {
                    self.buffers[index].opened = false;
                }
            }

            // No tabs of this language are open: start a fresh server lazily
            // the next time one is opened instead of restarting now.
            if !self
                .buffers
                .iter()
                .any(|buffer| buffer.language == language)
            {
                continue;
            }

            let restarts = self.client_restarts.entry(language).or_insert(0);
            if *restarts >= MAX_CLIENT_RESTARTS {
                self.clients.insert(
                    language,
                    ClientSlot::Failed(format!("{} (падает)", workspace::server_name(language))),
                );
            } else {
                *restarts += 1;
                self.start_client(language, cx);
            }
        }

        if !dead.is_empty() {
            self.refresh_status();
            cx.notify();
        }
    }

    fn attach_providers(&self, buffer: &Buffer, client: Arc<LspClient>, cx: &mut Context<Self>) {
        let providers = Rc::new(crate::providers::LspProviders {
            client,
            uri: buffer.uri.clone(),
            language_id: buffer.language.language_id().to_string(),
            model: self.model.clone(),
            path_map: self.path_map.clone(),
        });

        // Follow LSP locations across files: open (or reuse) a tab and place
        // the cursor on the target symbol instead of jumping inside the
        // current document.
        let this = cx.weak_entity();
        let path_map = self.path_map.clone();
        let show_document: ShowDocumentHandler = Rc::new(move |params, window, cx| {
            let Some(path) = target_path(&path_map, &params.uri) else {
                return false;
            };
            let selection = params.selection;
            this.update(cx, |this, cx| {
                this.open_file_at(path, selection, window, cx);
            })
            .is_ok()
        });

        buffer.editor.update(cx, |state, cx| {
            let lsp = state.lsp_mut();
            lsp.completion_provider = Some(providers.clone());
            lsp.hover_provider = Some(providers.clone());
            lsp.definition_provider = Some(providers);
            lsp.show_document = Some(show_document);
            // Providers attached after the first paint need an explicit
            // refresh; otherwise they only become active after the next edit.
            state.refresh(cx);
        });
    }

    fn open_file_at(
        &mut self,
        path: PathBuf,
        selection: Option<lsp_types::Range>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_file(path, window, cx);
        let Some(range) = selection else {
            return;
        };
        let Some(id) = self.active else {
            return;
        };
        let Some(editor) = self
            .buffers
            .iter()
            .find(|buffer| buffer.id == id)
            .map(|buffer| buffer.editor.clone())
        else {
            return;
        };
        editor.update(cx, |state, cx| {
            let text = state.text().clone();
            let position = lsp_position_to_char(&text, &range.start);
            state.set_cursor_position(position, window, cx);
        });
    }

    fn activate_buffer(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self
            .buffers
            .iter()
            .find(|buffer| buffer.id == id)
            .map(|buffer| buffer.editor.clone())
        else {
            return;
        };

        self.active = Some(id);
        self.refresh_status();
        focus_editor(&editor, window, cx);
        cx.notify();
    }

    fn close_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.active {
            self.close_buffer(id, window, cx);
        }
    }

    fn cycle_tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self
            .active
            .and_then(|id| self.buffers.iter().position(|buffer| buffer.id == id))
        else {
            return;
        };
        if self.buffers.len() < 2 {
            return;
        }
        let len = self.buffers.len() as isize;
        let next = (current as isize + step).rem_euclid(len) as usize;
        let id = self.buffers[next].id;
        self.activate_buffer(id, window, cx);
    }

    fn close_buffer(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.buffers.iter().position(|buffer| buffer.id == id) else {
            return;
        };

        // Never drop unsaved text. If saving fails, the tab stays open. A
        // buffer whose file could not be read has nothing to write back, so it
        // may be closed without a save.
        if self.buffers[index].dirty && !self.buffers[index].read_only && !self.save_buffer(id, cx)
        {
            return;
        }

        if self.buffers[index].opened
            && let Some(ClientSlot::Ready { client, .. }) =
                self.clients.get(&self.buffers[index].language)
        {
            let _ = client.did_close(&self.buffers[index].uri);
        }

        self.buffers.remove(index);
        if self.active != Some(id) {
            self.refresh_status();
            cx.notify();
            return;
        }

        let next = if self.buffers.is_empty() {
            None
        } else {
            Some(self.buffers[index.min(self.buffers.len() - 1)].id)
        };
        self.active = next;
        match next {
            Some(next) => self.activate_buffer(next, window, cx),
            None => {
                self.refresh_status();
                cx.notify();
            }
        }
    }

    fn close_all_buffers(&mut self, _cx: &mut Context<Self>) {
        let buffers = std::mem::take(&mut self.buffers);
        for buffer in buffers {
            if buffer.opened
                && let Some(ClientSlot::Ready { client, .. }) = self.clients.get(&buffer.language)
            {
                let _ = client.did_close(&buffer.uri);
            }
            drop(buffer._subscription);
        }
        self.active = None;
    }

    fn save_active(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.active else {
            self.status = "Нечего сохранять: файл не открыт".to_string();
            cx.notify();
            return;
        };
        self.save_buffer(id, cx);
    }

    fn save_all_dirty(&mut self, cx: &mut Context<Self>) -> bool {
        let ids: Vec<u64> = self
            .buffers
            .iter()
            .filter(|buffer| buffer.dirty && !buffer.read_only)
            .map(|buffer| buffer.id)
            .collect();
        ids.into_iter().all(|id| self.save_buffer(id, cx))
    }

    fn save_buffer(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.buffers.iter().position(|buffer| buffer.id == id) else {
            return false;
        };
        let (path, language, uri, opened, read_only, text) = {
            let buffer = &self.buffers[index];
            (
                buffer.path.clone(),
                buffer.language,
                buffer.uri.clone(),
                buffer.opened,
                buffer.read_only,
                buffer.editor.read(cx).text().to_string(),
            )
        };

        if read_only {
            self.status = format!("Нельзя сохранить {}: файл не был прочитан", path.display());
            cx.notify();
            return false;
        }

        match write_atomic(&path, &text) {
            Ok(()) => {
                self.buffers[index].dirty = false;
                self.buffers[index].saved_text = text;
                if opened
                    && let Some(ClientSlot::Ready { client, .. }) = self.clients.get(&language)
                {
                    let _ = client.did_save(&uri);
                }
                self.refresh_status();
                self.status.push_str("  ·  сохранено");
                cx.notify();
                true
            }
            Err(err) => {
                self.status = format!("Не удалось сохранить {}: {err}", path.display());
                cx.notify();
                false
            }
        }
    }

    fn on_edit(&mut self, id: u64, cx: &mut Context<Self>) {
        let active = self.active;
        let (language, uri, version, text, opened, change) =
            match self.buffers.iter_mut().find(|buffer| buffer.id == id) {
                Some(buffer) => {
                    buffer.version += 1;
                    let text = buffer.editor.read(cx).text().to_string();
                    buffer.dirty = text != buffer.saved_text;
                    let change = change_between(&buffer.synced_text, &text);
                    buffer.synced_text = text.clone();
                    (
                        buffer.language,
                        buffer.uri.clone(),
                        buffer.version,
                        text,
                        buffer.opened,
                        change,
                    )
                }
                None => return,
            };

        if active == Some(id) {
            self.refresh_status();
        }

        if opened
            && !uri.is_empty()
            && let Some(ClientSlot::Ready { client, .. }) = self.clients.get(&language)
        {
            let result = match client.sync_kind() {
                SyncKind::Incremental => match change {
                    Some(change) => {
                        client.did_change_incremental(&uri, version, std::slice::from_ref(&change))
                    }
                    None => Ok(()),
                },
                SyncKind::Full => client.did_change(&uri, version, &text),
                SyncKind::None => Ok(()),
            };
            if let Err(err) = result {
                eprintln!("[corvus] didChange failed: {err}");
            }
        }
        cx.notify();
    }

    fn sync_diagnostics(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.active else {
            return;
        };
        let Some(index) = self.buffers.iter().position(|buffer| buffer.id == id) else {
            return;
        };

        let (language, uri, last_signature) = {
            let buffer = &self.buffers[index];
            (buffer.language, buffer.uri.clone(), buffer.diagnostics)
        };
        if uri.is_empty() {
            return;
        }
        let Some(ClientSlot::Ready { client, .. }) = self.clients.get(&language) else {
            return;
        };
        let client = client.clone();
        let raw = client.diagnostics(&uri);
        let signature = {
            let serialized = serde_json::to_string(&raw).unwrap_or_default();
            let mut hasher = DefaultHasher::new();
            serialized.hash(&mut hasher);
            hasher.finish()
        };
        if signature == last_signature {
            return;
        }
        self.buffers[index].diagnostics = signature;

        let text = self.buffers[index].editor.read(cx).text().clone();
        let mut diagnostics = Vec::new();
        for value in raw {
            let Ok(diagnostic) = serde_json::from_value::<lsp_types::Diagnostic>(value) else {
                continue;
            };

            let start = lsp_position_to_char(&text, &diagnostic.range.start);
            let end = lsp_position_to_char(&text, &diagnostic.range.end);
            let severity = match diagnostic.severity {
                Some(lsp_types::DiagnosticSeverity::ERROR) => DiagnosticSeverity::Error,
                Some(lsp_types::DiagnosticSeverity::WARNING) => DiagnosticSeverity::Warning,
                Some(lsp_types::DiagnosticSeverity::INFORMATION) => DiagnosticSeverity::Info,
                Some(lsp_types::DiagnosticSeverity::HINT) => DiagnosticSeverity::Hint,
                _ => DiagnosticSeverity::Warning,
            };

            diagnostics
                .push(Diagnostic::new(start..end, diagnostic.message).with_severity(severity));
        }

        self.buffers[index].editor.update(cx, |state, cx| {
            if let Some(set) = state.diagnostics_mut() {
                set.clear();
                set.extend(diagnostics);
            }
            cx.notify();
        });
    }

    fn client_label(&self, language: Language) -> String {
        match self.clients.get(&language) {
            Some(ClientSlot::Starting { label, .. }) => label.clone(),
            Some(ClientSlot::Ready { label, .. }) => label.clone(),
            Some(ClientSlot::Failed(label)) => label.clone(),
            None if !language.has_language_server() => "—".to_string(),
            None => "сервер не запущен".to_string(),
        }
    }

    fn refresh_status(&mut self) {
        let status = if let Some(buffer) = self
            .active
            .and_then(|id| self.buffers.iter().find(|buffer| buffer.id == id))
        {
            let label = self.client_label(buffer.language);
            format!(
                "{}  ·  {}  ·  {}  ·  AI: {}{}",
                buffer.path.display(),
                buffer.language.language_id(),
                label,
                if self.model.is_some() {
                    "вкл"
                } else {
                    "выкл"
                },
                if buffer.dirty {
                    "  ·  не сохранено"
                } else {
                    ""
                }
            )
        } else if let Some(root) = &self.root {
            format!("{}  ·  файл не открыт", root.display())
        } else {
            "Проект не открыт".to_string()
        };
        self.status = status;
    }

    fn title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let project = self
            .root
            .as_ref()
            .map(|root| {
                root.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| root.display().to_string())
            })
            .unwrap_or_else(|| "Проект не открыт".to_string());
        let file = self
            .active
            .and_then(|id| self.buffers.iter().find(|buffer| buffer.id == id))
            .and_then(|buffer| buffer.path.file_name())
            .map(|name| name.to_string_lossy().into_owned());
        let title = match file {
            Some(file) => format!("{file} — {project}"),
            None => project,
        };

        TitleBar::new().child(
            h_flex()
                .w_full()
                .h_full()
                .items_center()
                .gap_2()
                .pl(px(2.))
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(IconName::Bird)
                                .with_size(px(16.))
                                .text_color(cx.theme().blue),
                        )
                        .child(Label::new("CorvusIDE").text_sm().font_semibold()),
                )
                .child(
                    div()
                        .w(px(1.))
                        .h(px(14.))
                        .flex_shrink_0()
                        .bg(cx.theme().title_bar_border),
                )
                .child(
                    div()
                        .h(px(26.))
                        .w(px(180.))
                        .flex_shrink_0()
                        .child(self.menu_bar.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .justify_center()
                        .px_4()
                        .child(
                            Label::new(title)
                                .text_xs()
                                .truncate()
                                .text_color(cx.theme().muted_foreground),
                        ),
                )
                .child(
                    Button::new("title-save")
                        .icon(IconName::Save)
                        .ghost()
                        .small()
                        .tooltip("Сохранить (Ctrl+S)")
                        .on_click(cx.listener(|this, _, _window, cx| this.save_active(cx))),
                ),
        )
    }

    /// File tabs live inside the editor pane, directly above the code, like in
    /// VS Code and PHPStorm. The active tab shares the editor background and
    /// carries a thin accent line along its top edge.
    fn editor_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let active = self.active;
        let tabs =
            self.buffers
                .iter()
                .map(|buffer| {
                    let id = buffer.id;
                    let is_active = active == Some(id);
                    let name = buffer
                        .path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| buffer.path.display().to_string());
                    let (icon_name, icon_color) = file_icon(&buffer.path, cx);
                    let text_color = if is_active {
                        cx.theme().tab_active_foreground
                    } else {
                        cx.theme().tab_foreground
                    };

                    let this_click = this.clone();
                    let this_close = this.clone();

                    let mut tab = div()
                        .id(("buffer-tab", id))
                        .relative()
                        .h_full()
                        .min_w(px(120.))
                        .max_w(px(220.))
                        .px_3()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .cursor_pointer()
                        .border_r_1()
                        .border_color(cx.theme().border)
                        .on_click(move |_, window, cx| {
                            this_click
                                .update(cx, |this, cx| this.activate_buffer(id, window, cx))
                                .ok();
                        })
                        .child(
                            Icon::new(icon_name)
                                .with_size(px(13.))
                                .text_color(icon_color),
                        )
                        .child(
                            div().flex_1().min_w(px(0.)).child(
                                Label::new(name).text_sm().truncate().text_color(text_color),
                            ),
                        )
                        .when(buffer.dirty, |tab| {
                            tab.child(
                                div()
                                    .w(px(6.))
                                    .h(px(6.))
                                    .rounded_full()
                                    .bg(cx.theme().yellow),
                            )
                        })
                        .child(
                            div()
                                .id(("buffer-close", id))
                                .p(px(2.))
                                .rounded_sm()
                                .cursor_pointer()
                                .hover(|style| style.bg(cx.theme().secondary_hover))
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    this_close
                                        .update(cx, |this, cx| this.close_buffer(id, window, cx))
                                        .ok();
                                })
                                .child(
                                    Icon::new(IconName::Close)
                                        .with_size(px(11.))
                                        .text_color(cx.theme().muted_foreground),
                                ),
                        );

                    if is_active {
                        tab = tab.bg(cx.theme().tab_active).child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .w_full()
                                .h(px(2.))
                                .bg(cx.theme().blue),
                        );
                    } else {
                        tab = tab.hover(|style| style.bg(cx.theme().tab));
                    }

                    tab
                })
                .collect::<Vec<_>>();

        h_flex()
            .id("tab-bar")
            .h(px(36.))
            .w_full()
            .bg(cx.theme().tab_bar)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .id("editor-tabs-scroll")
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .overflow_x_scroll()
                    .children(tabs)
                    .when(self.buffers.is_empty(), |this| {
                        this.child(
                            div().h_full().px_3().flex().items_center().child(
                                Label::new("Нет открытых файлов")
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground),
                            ),
                        )
                    }),
            )
    }

    fn terminal_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let label = self
            .terminal
            .as_ref()
            .map(|terminal| terminal.read(cx).shell_label().to_string())
            .unwrap_or_else(|| "оболочка".to_string());

        let header = h_flex()
            .h(px(HEADER_HEIGHT))
            .flex_shrink_0()
            .px_3()
            .items_center()
            .gap_1()
            .bg(cx.theme().tab_bar)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Icon::new(IconName::Terminal)
                    .with_size(px(14.))
                    .text_color(cx.theme().green),
            )
            .child(
                Label::new("ТЕРМИНАЛ")
                    .text_xs()
                    .font_semibold()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                Label::new(label)
                    .text_xs()
                    .truncate()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(div().flex_1())
            .child(
                Button::new("terminal-clear")
                    .icon(IconName::Eraser)
                    .ghost()
                    .small()
                    .tooltip("Очистить экран")
                    .on_click(cx.listener(|this, _, window, cx| this.clear_terminal(window, cx))),
            )
            .child(
                Button::new("terminal-restart")
                    .icon(IconName::RotateCcw)
                    .ghost()
                    .small()
                    .tooltip("Перезапустить оболочку")
                    .on_click(cx.listener(|this, _, window, cx| this.restart_terminal(window, cx))),
            )
            .child(
                Button::new("terminal-close")
                    .icon(IconName::Close)
                    .ghost()
                    .small()
                    .tooltip("Закрыть терминал (Ctrl+`)")
                    .on_click(cx.listener(|this, _, window, cx| this.close_terminal(window, cx))),
            );

        let body: AnyElement = match &self.terminal {
            Some(terminal) => div()
                .flex_1()
                .min_h(px(0.))
                .child(terminal.clone())
                .into_any_element(),
            None => v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(
                    Label::new("Терминал запускается…")
                        .text_sm()
                        .text_color(cx.theme().muted_foreground),
                )
                .into_any_element(),
        };

        v_flex()
            .id("terminal-panel")
            .h(px(PANEL_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .bg(cx.theme().background)
            .border_t_1()
            .border_color(cx.theme().border)
            .child(header)
            .child(body)
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tree = self.tree.clone();
        let this = cx.weak_entity();

        let tree_view = Tree::new(&tree, move |ix, entry, _selected, _window, cx| {
            let id = entry.item().id.clone();
            let label = entry.item().label.clone();
            let depth = entry.depth();
            let parsed = workspace::parse_entry_id(&id);
            let is_dir = parsed.as_ref().map(|(is_dir, _)| *is_dir).unwrap_or(false);
            let path = parsed.map(|(_, path)| path);

            let chevron: AnyElement = if is_dir {
                Icon::new(if entry.is_expanded() {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .with_size(px(12.))
                .text_color(cx.theme().muted_foreground)
                .into_any_element()
            } else {
                div().w(px(12.)).into_any_element()
            };

            let (icon_name, icon_color) = match &path {
                Some(_) if is_dir => (
                    if entry.is_expanded() {
                        IconName::FolderOpen
                    } else {
                        IconName::Folder
                    },
                    cx.theme().yellow,
                ),
                Some(path) => file_icon(path, cx),
                None => (IconName::File, cx.theme().muted_foreground),
            };

            let this = this.clone();
            ListItem::new(ix)
                .h(px(24.))
                .py_0()
                .pl(px(8. + 12. * depth as f32))
                .pr_2()
                .text_sm()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_1()
                        .child(chevron)
                        .child(
                            Icon::new(icon_name)
                                .with_size(px(15.))
                                .text_color(icon_color),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(Label::new(label).truncate()),
                        ),
                )
                .on_click(move |event, window, cx| {
                    let Some((is_dir, path)) = workspace::parse_entry_id(&id) else {
                        return;
                    };
                    if is_dir {
                        // Directories are expanded/collapsed by `TreeState`.
                    } else if event.click_count() == 1 {
                        this.update(cx, |this, cx| this.open_file(path, window, cx))
                            .ok();
                    }
                })
        });

        let mut sidebar = v_flex()
            .w(px(280.))
            .h_full()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .h(px(38.))
                    .px_3()
                    .items_center()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Label::new("ПРОЕКТ")
                            .text_xs()
                            .font_semibold()
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("sidebar-open-folder")
                            .icon(IconName::FolderOpen)
                            .ghost()
                            .small()
                            .tooltip("Открыть папку…")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.pick_folder(window, cx)),
                            ),
                    ),
            );

        let wsl_buttons = self.wsl_buttons(cx);
        if !wsl_buttons.is_empty() {
            sidebar = sidebar.child(
                h_flex()
                    .px_2()
                    .py_2()
                    .gap_1()
                    .flex_wrap()
                    .children(wsl_buttons),
            );
        }

        sidebar.child(div().flex_1().min_h(px(0.)).child(tree_view))
    }

    fn wsl_buttons(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if !cfg!(windows) {
            return Vec::new();
        }

        match &self.wsl {
            None => vec![
                Button::new("wsl-discover")
                    .label(if self.wsl_loading {
                        "WSL: поиск…"
                    } else {
                        "WSL…"
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.load_wsl(window, cx)))
                    .into_any_element(),
            ],
            Some(distros) if distros.is_empty() => {
                vec![Label::new("WSL: нет дистрибутивов").into_any_element()]
            }
            Some(distros) => distros
                .iter()
                .enumerate()
                .filter_map(|(index, distro)| {
                    let home = distro.home.clone()?;
                    Some(
                        Button::new(("wsl", index))
                            .label(distro.name.clone())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_project(home.clone(), None, window, cx);
                            }))
                            .into_any_element(),
                    )
                })
                .collect(),
        }
    }
}

impl Render for IdeApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.reap_dead_clients(cx);
        self.sync_diagnostics(cx);

        let terminal: Option<AnyElement> = self
            .terminal_visible
            .then(|| self.terminal_panel(cx).into_any_element());

        let content: AnyElement = if self.root.is_some() {
            let active_editor = self
                .active
                .and_then(|id| self.buffers.iter().find(|buffer| buffer.id == id))
                .map(|buffer| buffer.editor.clone());

            let pane: AnyElement = if let Some(editor) = active_editor {
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .child(
                        Editor::new(&editor)
                            .h(relative(1.))
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(cx.theme().mono_font_size)
                            .into_any_element(),
                    )
                    .into_any_element()
            } else {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .child(Label::new("Откройте файл в дереве слева"))
                    .into_any_element()
            };

            h_flex()
                .flex_1()
                .min_h(px(0.))
                .child(self.sidebar(cx))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(0.))
                        .h_full()
                        .child(self.editor_tabs(cx))
                        .child(pane),
                )
                .into_any_element()
        } else {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_3()
                .child(Label::new("Откройте папку проекта"))
                .child(
                    Button::new("open-folder-empty")
                        .label("Открыть папку…")
                        .on_click(cx.listener(|this, _, window, cx| this.pick_folder(window, cx))),
                )
                .children(self.wsl_buttons(cx))
                .into_any_element()
        };

        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &OpenProject, window, cx| {
                this.pick_folder(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SaveFile, _window, cx| {
                this.save_active(cx);
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                this.close_active(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                this.cycle_tab(1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| {
                this.cycle_tab(-1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleTerminal, window, cx| {
                this.toggle_terminal(window, cx);
            }))
            .child(self.title_bar(cx))
            .child(content)
            .children(terminal)
            .child(StatusBar::new().left(Label::new(self.status.clone())))
    }
}

/// `(root, optional file)` from the command line.
///
/// With no arguments the welcome screen is shown instead of guessing a project.
fn initial_target() -> (Option<PathBuf>, Option<PathBuf>) {
    let mut args = std::env::args().skip(1);
    let Some(first) = args.next().map(PathBuf::from) else {
        return (None, None);
    };
    let second = args.next().map(PathBuf::from);

    if first.is_file() {
        let root = first
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        (Some(root), Some(first))
    } else {
        (Some(first), second.filter(|path| path.is_file()))
    }
}

fn focus_editor(editor: &Entity<EditorState>, window: &mut Window, cx: &mut Context<IdeApp>) {
    let focus_handle = editor.focus_handle(cx);
    window.defer(cx, move |window, cx| {
        focus_handle.focus(window, cx);
    });
}

/// Write through a sibling temp file so an interrupted save does not truncate
/// the original. Falls back to a direct write where rename-over-existing is not
/// supported (some WSL shares).
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "buffer".to_string());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let temp = parent.join(format!(".{name}.corvus-{stamp}.tmp"));

    fs::write(&temp, text)?;
    if let Ok(metadata) = fs::metadata(path) {
        let _ = fs::set_permissions(&temp, metadata.permissions());
    }

    if fs::rename(&temp, path).is_ok() {
        return Ok(());
    }

    let result = fs::write(path, text);
    let _ = fs::remove_file(&temp);
    result
}

/// Spawn and initialize a server. Runs on `smol::unblock`, never on the UI
/// thread.
fn launch_client(launch: ClientLaunch) -> std::result::Result<(Arc<LspClient>, String), String> {
    match launch {
        ClientLaunch::Failed(label) => Err(label),
        ClientLaunch::Wsl {
            map,
            unix_root,
            language,
        } => {
            let Some(server) = workspace::wsl_server(&map, &unix_root, language) else {
                return Err(format!(
                    "WSL: {} не найден",
                    workspace::server_name(language)
                ));
            };
            let label = server.label.clone();
            let root_uri = map.unix_uri(&unix_root);
            let client = LspClient::spawn_command(server.command).map_err(|err| {
                eprintln!("[corvus] failed to spawn {label}: {err}");
                format!("{label} (ошибка)")
            })?;
            client.initialize_with_root_uri(&root_uri).map_err(|err| {
                eprintln!("[corvus] initialize failed for {label}: {err}");
                format!("{label} (ошибка)")
            })?;
            Ok((Arc::new(client), label))
        }
        ClientLaunch::Local { root, language } => {
            let Some(spec) = project::server_for(language) else {
                return Err("нет языкового сервера".to_string());
            };
            let label = spec.command.clone();
            let client = LspClient::spawn(&spec.command, &spec.args, &root).map_err(|err| {
                eprintln!("[corvus] failed to spawn {label}: {err}");
                format!("{label} (ошибка)")
            })?;
            client.initialize(&root).map_err(|err| {
                eprintln!("[corvus] initialize failed for {label}: {err}");
                format!("{label} (ошибка)")
            })?;
            Ok((Arc::new(client), label))
        }
    }
}

/// Map a URI from `window/showDocument` back to a file path.
fn target_path(map: &Option<workspace::WslPathMap>, uri: &lsp_types::Uri) -> Option<PathBuf> {
    let value = uri.as_str();
    if let Some(map) = map
        && let Some(path) = map.path_from_uri(value)
    {
        return Some(path);
    }
    url::Url::parse(value).ok()?.to_file_path().ok()
}

/// Build the smallest ranged change between two snapshots of the document.
///
/// A multi-cursor edit becomes one range spanning both cursors; that is still
/// a valid incremental update and keeps the protocol traffic small compared to
/// sending the whole document on every keystroke.
fn change_between(old: &str, new: &str) -> Option<TextChange> {
    if old == new {
        return None;
    }

    let old_bytes = old.as_bytes();
    let new_bytes = new.as_bytes();

    let mut prefix = 0;
    let limit = old_bytes.len().min(new_bytes.len());
    while prefix < limit && old_bytes[prefix] == new_bytes[prefix] {
        prefix += 1;
    }
    while prefix > 0 && !(old.is_char_boundary(prefix) && new.is_char_boundary(prefix)) {
        prefix -= 1;
    }

    let mut suffix = 0;
    while suffix < old_bytes.len() - prefix
        && suffix < new_bytes.len() - prefix
        && old_bytes[old_bytes.len() - 1 - suffix] == new_bytes[new_bytes.len() - 1 - suffix]
    {
        suffix += 1;
    }
    while suffix > 0
        && !(old.is_char_boundary(old.len() - suffix) && new.is_char_boundary(new.len() - suffix))
    {
        suffix -= 1;
    }

    let (start_line, start_character) = position_at(old, prefix);
    let (end_line, end_character) = position_at(old, old.len() - suffix);
    Some(TextChange {
        start_line,
        start_character,
        end_line,
        end_character,
        text: new[prefix..new.len() - suffix].to_string(),
    })
}

/// Convert a UTF-16 LSP position into the char-based position the editor uses.
fn lsp_position_to_char(rope: &Rope, position: &lsp_types::Position) -> Position {
    let row = (position.line as usize).min(rope.lines_len().saturating_sub(1));
    let line = rope.slice_line(row);
    let byte = line.utf16_to_byte_idx(position.character as usize);
    let character = line.byte_to_char_idx(byte);
    Position::new(row as u32, character as u32)
}

/// Zero-based line and character position of a byte offset.
fn position_at(text: &str, byte: usize) -> (u32, u32) {
    let before = &text[..byte];
    let line = before.bytes().filter(|byte| *byte == b'\n').count() as u32;
    let line_start = before.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let character = before[line_start..].encode_utf16().count() as u32;
    (line, character)
}

fn file_icon(path: &Path, cx: &App) -> (IconName, Hsla) {
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(project::is_dotenv_name)
    {
        return (IconName::FileCog, cx.theme().green);
    }

    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    match extension.as_str() {
        "go" => (IconName::Code, cx.theme().cyan),
        "php" | "phtml" => (IconName::FileCode, cx.theme().magenta),
        "rs" => (IconName::FileCode, cx.theme().yellow),
        "html" | "htm" | "xhtml" => (IconName::FileCode, cx.theme().red),
        "js" | "mjs" | "cjs" | "jsx" => (IconName::FileCode, cx.theme().yellow),
        "md" | "markdown" | "mdx" => (IconName::FileText, cx.theme().blue),
        "txt" | "rst" => (IconName::FileText, cx.theme().muted_foreground),
        "json" | "jsonc" => (IconName::FileBraces, cx.theme().yellow),
        "toml" | "yaml" | "yml" | "ini" | "conf" => (IconName::FileCog, cx.theme().blue),
        "sh" | "bash" | "zsh" | "fish" => (IconName::FileTerminal, cx.theme().green),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "svg" => {
            (IconName::FileImage, cx.theme().green)
        }
        "zip" | "gz" | "tar" | "xz" | "7z" => (IconName::FileArchive, cx.theme().yellow),
        "lock" => (IconName::FileLock, cx.theme().muted_foreground),
        _ => (IconName::File, cx.theme().muted_foreground),
    }
}

fn ai_enabled() -> bool {
    ["IDE_AI_MODEL", "IDE_AI_BASE_URL", "IDE_AI_API_KEY"]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
}

fn find_source_file(root: &Path, max_depth: usize) -> Option<PathBuf> {
    fn walk(dir: &Path, depth: usize, max_depth: usize, found: &mut Option<PathBuf>) {
        if depth > max_depth || found.is_some() {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());

        for entry in entries {
            if found.is_some() {
                return;
            }
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();

            if name.starts_with('.')
                || matches!(name.as_ref(), "target" | "vendor" | "node_modules" | "dist")
            {
                continue;
            }

            if path.is_dir() {
                walk(&path, depth + 1, max_depth, found);
            } else if matches!(
                Language::from_path(&path),
                Language::Go
                    | Language::Php
                    | Language::Html
                    | Language::JavaScript
                    | Language::Markdown
            ) {
                *found = Some(path);
                return;
            }
        }
    }

    let mut found = None;
    walk(root, 0, max_depth, &mut found);
    found
}

#[cfg(test)]
mod tests {
    // Import only what the tests need: `use super::*` would also pull in the
    // GPUI `#[test]` macro and shadow the built-in attribute.
    use super::{Rope, change_between, lsp_position_to_char, write_atomic};
    use std::{fs, path::PathBuf};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "corvus-save-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn atomic_write_replaces_existing_file() {
        let dir = temp_dir("replace");
        let path = dir.join("main.go");
        fs::write(&path, "old").unwrap();

        write_atomic(&path, "package main\n").unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "package main\n");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn atomic_write_creates_new_file_and_leaves_no_temp() {
        let dir = temp_dir("create");
        let path = dir.join("new.go");

        write_atomic(&path, "package new\n").unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "package new\n");
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name() != "new.go")
            .collect();
        assert!(leftovers.is_empty(), "temporary file was not cleaned up");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn computes_incremental_insertion() {
        let change = change_between("abc", "abXc").expect("one change");
        assert_eq!(change.start_line, 0);
        assert_eq!(change.start_character, 2);
        assert_eq!(change.end_line, 0);
        assert_eq!(change.end_character, 2);
        assert_eq!(change.text, "X");
    }

    #[test]
    fn computes_incremental_deletion() {
        let change = change_between("abXc", "abc").expect("one change");
        assert_eq!(change.start_character, 2);
        assert_eq!(change.end_character, 3);
        assert_eq!(change.text, "");
    }

    #[test]
    fn computes_multiline_change_with_unicode() {
        let change = change_between("a\nβc", "a\nβд").expect("one change");
        assert_eq!(change.start_line, 1);
        assert_eq!(change.start_character, 1);
        assert_eq!(change.end_line, 1);
        assert_eq!(change.end_character, 2);
        assert_eq!(change.text, "д");
    }

    #[test]
    fn change_positions_use_utf16_units() {
        let change = change_between("a🎉b", "a🎉c").expect("one change");
        assert_eq!(change.start_character, 3);
        assert_eq!(change.end_character, 4);
        assert_eq!(change.text, "c");
    }

    #[test]
    fn identical_text_produces_no_change() {
        assert!(change_between("same", "same").is_none());
    }

    #[test]
    fn converts_utf16_positions_to_editor_chars() {
        let rope = Rope::from_str("a🎉b");
        let position = lsp_position_to_char(&rope, &lsp_types::Position::new(0, 3));
        assert_eq!(position.line, 0);
        assert_eq!(position.character, 2);
    }
}
