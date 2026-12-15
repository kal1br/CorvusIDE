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
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use corvus_core::{
    ai::LanguageModel,
    lsp::{LspClient, SyncKind},
    php::PhpEngine,
    project::{self, Language},
    project_search::{self, Hit, SearchOptions},
    source_index,
};
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{
    ActiveTheme, Icon, Selectable, Sizable, TitleBar,
    button::{Button, ButtonVariants},
    h_flex,
    highlighter::{Diagnostic, DiagnosticSeverity},
    input::{
        Editor, EditorState, Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp,
        Position, Rope, RopeExt, ShowDocumentHandler, TabSize,
    },
    label::Label,
    list::ListItem,
    status_bar::StatusBar,
    tooltip::Tooltip,
    tree::{Tree, TreeEvent, TreeState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::terminal::{HEADER_HEIGHT, TerminalLaunch, TerminalState};
use crate::workspace;

use gpui_kit::component::Disableable;
mod agent;
pub(crate) mod ai_runtime;
mod changes;
mod commands;
mod context;
mod database;
mod debugger;
mod editor_tools;
mod edits;
mod files;
mod history;
mod intelligence;
mod lsp_log;
mod lsp_state;
mod opencode;
mod panels;
pub(crate) mod php_backend;
mod php_format;
mod recovery;
pub(crate) use recovery::install_panic_log;
mod saving;
mod session;
mod settings;
mod snapshot;
mod util;
use saving::ActionAfterSave;
use util::{
    MAX_OPEN_FILE_BYTES, ensure_text_size, find_source_file, lsp_short, read_file_text,
    target_path, write_atomic,
};
use util::{
    change_between, group_hits, highlight_runs, lsp_position_to_char, path_runs, results_label,
    search_child_index,
};

#[derive(Action, Clone, PartialEq)]
#[action(no_json)]
pub struct Shortcut(pub usize);
actions!(
    ide,
    [
        OpenSettings,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        DebugStart,
        DebugStop,
        DebugNext,
        DebugIn,
        DebugOut,
        TogglePoint,
        InlineEdit,
        ProjectSymbols,
        CommentLines,
        LineUp,
        LineDown,
        Palette,
        SplitPane,
        SourceControl,
        NextMatch,
        Outline,
        GoLine,
        BackJump,
        ForwardJump,
        RunTests,
        ReplaceProject,
        OpenProject,
        QuickOpen,
        ProjectSearch,
        SaveFile,
        RenameFile,
        SaveAll,
        ShowProblems,
        NextProblem,
        PrevProblem,
        FindReferences,
        RenameSymbol,
        FormatFile,
        CloseTab,
        NextTab,
        PrevTab,
        ToggleTerminal,
        ToggleOpenCode,
        OpenCodeSelection,
        OpenCodeEdit,
        NewOpenCode,
        ToggleSidebar
    ]
);

/// Which view the narrow activity bar shows in the left container.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarView {
    Database,
    Debug,
    Changes,
    Problems,
    References,
    Files,
    Search,
}

/// One open file. The editor entity owns the document text and undo history;
/// the rest is the per-file session state needed by the language server.
struct Buffer {
    baseline: Option<Arc<String>>,
    mark_task: Option<Task<()>>,
    gutter: gpui_kit::component::input::GutterDecorationCollection,

    id: u64,
    path: PathBuf,
    /// URI as the language server sees it (Linux path for WSL projects).
    uri: String,
    language: Language,
    editor: Entity<EditorState>,
    version: i64,
    dirty: bool,
    autosave_at: Option<std::time::Instant>,
    recovered: bool,
    /// Text last written to disk (or loaded on open). `dirty` is derived from
    /// it so programmatic editor updates and undo back to the saved state do
    /// not leave a false "unsaved" marker.
    saved_text: String,
    /// Text as the language server last saw it. Used to build a ranged
    /// `didChange` from the previous and current snapshots.
    synced_text: String,
    /// `textDocument/didOpen` has been sent for this buffer.
    opened: bool,
    diagnostics: u64,
    _subscription: Subscription,
}

/// How many quick-open results are shown at once.
const QUICK_OPEN_LIMIT: usize = 50;

/// How many project-search rows are requested from the core.
const PROJECT_SEARCH_LIMIT: usize = 200;

/// Quiet period after the last keystroke before the search starts.
const PROJECT_SEARCH_DEBOUNCE: Duration = Duration::from_millis(250);

/// A quick-open (`Ctrl+P`) session: the query field, the current filtered
/// results and the highlighted row.
struct QuickOpenState {
    choices: Option<Vec<(String, commands::Choice)>>,
    filtering: bool,
    task: Option<Task<()>>,
    input: Entity<InputState>,
    results: Vec<source_index::Match>,
    selected: usize,
    /// Keeps the highlighted row visible while the user navigates.
    scroll: ScrollHandle,
    _subscription: Subscription,
}

/// A project-wide search (`Ctrl+Shift+F`) session shown in the left view
/// container: query field, toggles, grouped results and a status line.
struct ProjectSearchState {
    input: Entity<InputState>,
    case_sensitive: bool,
    whole_word: bool,
    results: Vec<Hit>,
    /// Flat index into `results` (file headers are not selectable).
    selected: usize,
    searching: bool,
    cancel: Arc<AtomicBool>,
    task: Option<Task<()>>,
    /// Only the newest request may install its results.
    generation: u64,
    scroll: ScrollHandle,
    _subscription: Subscription,
}

impl Drop for ProjectSearchState {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// A language server process shared by every buffer of one language.
enum ClientSlot {
    Starting {
        name: String,
        /// Unique token used to ignore results from a superseded launch.
        attempt: u64,
        /// Human attempt number (1 for the first start).
        number: u32,
        /// `Some` while waiting for a delayed restart; `None` while spawning.
        retry_at: Option<Instant>,
        reason: Option<String>,
    },
    Ready {
        client: Arc<LspClient>,
        label: String,
    },
    Failed {
        name: String,
        message: String,
    },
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

enum Jump {
    Cursor(Position),
    Lsp(lsp_types::Position),
}

pub struct IdeApp {
    laravel: crate::laravel::Laravel,
    laravel_request: u64,
    database: database::Database,
    debugger: debugger::Debugger,
    tools: commands::Tools,
    changes: changes::State,
    agent: Option<agent::Agent>,
    opencode: Option<opencode::Panel>,
    intelligence: intelligence::Intelligence,
    preferences: session::Preferences,
    panel_save: Option<Task<()>>,
    restoring: bool,
    recovery: recovery::Recovery,
    disk_checks: opencode::DiskChecks,
    file_epoch: u64,
    file_busy: bool,
    navigation: u64,
    project_request: u64,
    menu_focus: FocusHandle,
    settings: Option<Entity<settings::Settings>>,
    tree: Entity<TreeState>,
    root: Option<PathBuf>,
    expanded: HashSet<PathBuf>,
    path_map: Option<workspace::WslPathMap>,
    buffers: Vec<Buffer>,
    active: Option<u64>,
    next_buffer_id: u64,
    prompt_pending: bool,
    clients: HashMap<Language, ClientSlot>,
    client_backoff: HashMap<Language, lsp_state::Backoff>,
    next_client_attempt: u64,
    php: Option<php_backend::PhpBackend>,
    project_generation: u64,
    model: Option<Arc<dyn LanguageModel>>,
    /// Shared AI latency metrics and last error.
    ai_runtime: ai_runtime::SharedRuntime,
    /// API key of the active model, used only to redact error text.
    ai_secret: Option<String>,
    status: String,
    terminal: Option<Entity<TerminalState>>,
    terminal_visible: bool,
    sidebar_view: SidebarView,
    sidebar_visible: bool,
    /// Fuzzy index of the current project's files, built in the background.
    index: Option<Arc<Vec<String>>>,
    tree_generation: u64,
    index_pending: bool,
    index_building: bool,
    quick_open: Option<QuickOpenState>,
    project_search: Option<ProjectSearchState>,
    _subscriptions: Vec<Subscription>,
}

impl IdeApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (root, file) = initial_target();
        let preferences = session::Preferences::load();
        preferences.appearance(cx);
        let root = root.or_else(|| preferences.last_root());

        let tree = cx.new(|cx| TreeState::new(cx));

        let ai_config = session::current_ai_config(&preferences.ai);
        let ai_secret = ai_config.as_ref().and_then(|config| config.api_key.clone());
        let model: Option<Arc<dyn LanguageModel>> = ai_runtime::build_ai_model(ai_config.as_ref());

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

        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() && this.root.is_some() && !this.prompt_pending {
                this.refresh_files(cx);
                this.git_refresh(cx);
            }
        });
        Self::watch_diagnostics(window, cx);
        Self::watch_recovery(window, cx);
        let mut app = Self {
            laravel: Default::default(),
            laravel_request: 0,
            database: Default::default(),
            debugger: Default::default(),
            tools: Default::default(),
            changes: Default::default(),
            agent: None,
            opencode: None,
            intelligence: Default::default(),
            preferences,
            panel_save: None,
            restoring: false,
            recovery: Default::default(),
            disk_checks: Default::default(),
            file_epoch: 0,
            file_busy: false,
            navigation: 0,
            project_request: 0,
            menu_focus: cx.focus_handle(),
            settings: None,
            tree,
            root: None,
            expanded: HashSet::new(),
            path_map: None,
            buffers: Vec::new(),
            active: None,
            next_buffer_id: 0,
            prompt_pending: false,
            clients: HashMap::new(),
            client_backoff: HashMap::new(),
            next_client_attempt: 0,
            php: None,
            project_generation: 0,
            model,
            ai_runtime: ai_runtime::shared(),
            ai_secret,
            status: "Проект не открыт".to_string(),
            terminal: None,
            terminal_visible: false,
            sidebar_view: SidebarView::Files,
            sidebar_visible: true,
            index: None,
            tree_generation: 0,
            index_pending: false,
            index_building: false,
            quick_open: None,
            project_search: None,
            _subscriptions: vec![tree_subscription, activation],
        };

        if let Some(root) = root {
            app.open_project(root, file, window, cx);
        }

        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| {
                if this.prompt_pending || this.file_busy {
                    return false;
                }
                if !this.buffers.iter().any(|buffer| buffer.dirty) {
                    this.checkpoint(true, true, cx);
                    this.persist(cx);
                    return true;
                }
                this.request_action(ActionAfterSave::Quit, window, cx);
                false
            })
            .unwrap_or(false)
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

    fn open_project(
        &mut self,
        root: PathBuf,
        preferred: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.project_request += 1;
        let request = self.project_request;
        let view = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let (root, exists) = smol::unblock(move || {
                    let root = workspace::normalize_root(root);
                    let exists = root.is_dir();
                    (root, exists)
                })
                .await;
                let _ = cx.update(|window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this.project_request != request {
                            return;
                        }
                        if exists {
                            this.request_action(
                                ActionAfterSave::OpenProject(root, preferred),
                                window,
                                cx,
                            );
                        } else {
                            this.status = format!("Папка недоступна: {}", root.display());
                            cx.notify();
                        }
                    });
                });
            })
            .detach();
    }

    fn replace_project(
        &mut self,
        root: PathBuf,
        preferred: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.root.is_some() {
            self.checkpoint(true, true, cx);
            self.persist(cx);
        }
        self.file_epoch += 1;
        self.close_all_buffers(cx);
        self.intelligence = Default::default();
        self.opencode = None;
        self.laravel = Default::default();
        self.database = Default::default();
        self.debugger = Default::default();
        self.tools = Default::default();
        self.changes = Default::default();
        self.agent = None;
        self.clients.clear();
        self.client_backoff.clear();
        self.php = None;
        // A running shell keeps the old project's working directory.
        self.terminal = None;
        // The file index and an open quick-open dialog belong to the old
        // project.
        self.index = None;
        self.index_pending = false;
        self.index_building = false;
        self.quick_open = None;
        self.project_search = None;
        // Every new project starts with the explorer visible.
        self.sidebar_visible = true;
        self.sidebar_view = SidebarView::Files;
        // Background starts from the previous project must not install their
        // servers into this one.
        self.project_generation += 1;
        // Must be set before `rebuild_tree`: the tree reads `self.root`.
        self.root = Some(root.clone());
        if let Some(settings) = &self.settings {
            settings.update(cx, |s, cx| s.set_root(self.root.clone(), cx));
        }
        self.path_map = workspace::WslPathMap::from_unc(&root);
        self.start_agent(window, cx);
        self.git_refresh(cx);
        self.tree
            .update(cx, |tree, cx| tree.set_items(Vec::new(), cx));
        self.expanded.clear();
        self.expanded.insert(root.clone());
        self.begin_recovery(&root);
        self.restore_tabs(root, preferred, window, cx);
        self.rebuild_tree(cx);

        // Reopen the terminal in the new project if it was visible.
        if self.terminal_visible {
            self.ensure_terminal(cx);
        }

        // Indexing runs in the background; `Ctrl+P` shows a progress line
        // until the files arrive.
        self.start_index_build(cx);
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
        let expanded = self.expanded.clone();
        self.tree_generation += 1;
        let generation = self.tree_generation;
        let agent = self.agent.clone();
        cx.spawn(async move |this, cx| {
            let items = smol::unblock(move || {
                agent
                    .and_then(|a| a.tree(&expanded))
                    .unwrap_or_else(|| workspace::visible_items(&root, &expanded))
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                if this.tree_generation != generation {
                    return;
                }
                let items: Vec<_> = items.into_iter().map(workspace::Entry::into_item).collect();
                this.tree.update(cx, |tree, cx| {
                    let selection = tree.selected_item().cloned();
                    tree.set_items(items, cx);
                    if let Some(item) = selection {
                        tree.set_selected_item(Some(&item), cx);
                    }
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_files(&mut self, cx: &mut Context<Self>) {
        self.rebuild_tree(cx);
        self.start_index_build(cx);
    }

    /// Build the quick-open file index away from the UI thread.
    ///
    /// The result is dropped when the project changed in the meantime, the same
    /// generation check the language-server starts use.
    fn start_index_build(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        if self.index_building {
            self.index_pending = true;
            return;
        }
        self.index_building = true;
        let start = std::time::Instant::now();

        let generation = self.project_generation;
        // WSL projects are indexed inside the distribution: a UNC walk over
        // 9P is much slower than `find`.
        let wsl = self
            .path_map
            .as_ref()
            .and_then(|map| map.unix_path(&root).map(|unix| (map.distro.clone(), unix)));
        let task = cx.background_spawn(async move {
            smol::unblock(move || match wsl {
                Some((distro, unix_root)) => source_index::build_wsl(&distro, &unix_root),
                None => source_index::build_local(&root),
            })
            .await
        });
        cx.spawn(async move |this, cx| {
            let files = task.await;
            this.update(cx, |this, cx| {
                if generation == this.project_generation {
                    this.tools.index_ms = start.elapsed().as_millis();
                }
                this.on_index_ready(generation, files, cx)
            })
            .ok();
        })
        .detach();
    }

    fn on_index_ready(&mut self, generation: u64, files: Vec<String>, cx: &mut Context<Self>) {
        if generation != self.project_generation {
            return;
        }
        self.index_building = false;
        if std::mem::take(&mut self.index_pending) {
            self.start_index_build(cx);
            return;
        }
        let changed = self.index.as_deref() != Some(&files);
        let files = Arc::new(files);
        self.index = Some(files.clone());
        if files
            .iter()
            .any(|name| name == "artisan" || name == "routes/web.php")
            && let Some(root) = self.root.clone()
        {
            self.laravel_request += 1;
            let token = self.laravel_request;
            cx.spawn(async move |v, c| {
                let index =
                    smol::unblock(move || crate::laravel::Laravel::build(&root, &files)).await;
                let _ = v.update(c, |a, _| {
                    if generation == a.project_generation && token == a.laravel_request {
                        a.laravel.replace(index)
                    }
                });
            })
            .detach();
        }
        if changed && self.quick_open.is_some() {
            self.refresh_quick_open(cx);
        }
        if changed
            && self.project_search.is_some()
            && (self.path_map.is_none() || self.sidebar_view == SidebarView::Search)
        {
            // The panel was waiting for the index; run the pending query now.
            self.schedule_project_search(false, cx);
        }
        cx.notify();
    }

    /// `Ctrl+P`: open the dialog, or close it if it is already showing.
    fn toggle_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_open.is_some() {
            self.close_quick_open(window, cx);
        } else {
            self.open_quick_open(window, cx);
        }
    }

    fn open_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker(None, window, cx)
    }
    fn picker(
        &mut self,
        choices: Option<Vec<(String, commands::Choice)>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.root.is_none() {
            self.status = "Сначала откройте проект".to_string();
            cx.notify();
            return;
        }
        if self.quick_open.is_some() {
            return;
        }

        let files = choices.is_none();
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(if files {
                "Начните вводить имя файла…"
            } else {
                "Введите команду или имя…"
            })
        });
        let subscription = cx.subscribe(&input, |this, _input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.refresh_quick_open(cx);
            }
        });
        self.quick_open = Some(QuickOpenState {
            choices,
            filtering: false,
            task: None,
            input: input.clone(),
            results: Vec::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
            _subscription: subscription,
        });
        self.refresh_quick_open(cx);
        input.update(cx, |input, cx| input.focus(window, cx));

        if files && !self.index_building {
            self.start_index_build(cx);
        }
        cx.notify();
    }

    fn close_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_open.take().is_none() {
            return;
        }
        // Focus goes back to the editor the dialog was opened over.
        if let Some(editor) = self.active_editor() {
            focus_editor(&editor, window, cx);
        }
        cx.notify();
    }

    /// Re-run the current query against the index and select the best match.
    fn refresh_quick_open(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &mut self.quick_open else {
            return;
        };
        let query = open.input.read(cx).value().to_string();
        open.task = None;
        open.filtering = false;
        open.results.clear();
        open.selected = 0;
        open.scroll.scroll_to_item(0);
        if let Some(choices) = &open.choices {
            open.results = source_index::filter(
                &choices
                    .iter()
                    .map(|(name, _)| name.clone())
                    .collect::<Vec<_>>(),
                &query,
                QUICK_OPEN_LIMIT,
            );
        } else if let Some(index) = self.index.clone() {
            if query.is_empty() || index.len() < 2000 {
                open.results = source_index::filter(&index, &query, QUICK_OPEN_LIMIT);
            } else {
                open.filtering = true;
                open.task = Some(cx.spawn(async move |this, cx| {
                    smol::Timer::after(Duration::from_millis(35)).await;
                    let results = smol::unblock(move || {
                        source_index::filter(&index, &query, QUICK_OPEN_LIMIT)
                    })
                    .await;
                    let _ = this.update(cx, |this, cx| {
                        if let Some(open) = &mut this.quick_open {
                            open.results = results;
                            open.filtering = false;
                            cx.notify();
                        }
                    });
                }));
            }
        }
        cx.notify();
    }

    fn quick_open_move(&mut self, step: isize, cx: &mut Context<Self>) {
        let Some(open) = &mut self.quick_open else {
            return;
        };
        if open.results.is_empty() {
            return;
        }
        let len = open.results.len() as isize;
        open.selected = (open.selected as isize + step).rem_euclid(len) as usize;
        open.scroll.scroll_to_item(open.selected);
        cx.notify();
    }

    /// Open the selected result (Enter or click).
    fn quick_open_accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.quick_open.as_ref().map(|open| open.selected) else {
            return;
        };
        self.quick_open_accept_index(index, window, cx);
    }

    fn quick_open_accept_index(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(found) = self
            .quick_open
            .as_ref()
            .and_then(|open| open.results.get(index))
            .cloned()
        else {
            return;
        };
        let Some(root) = self.root.clone() else {
            return;
        };

        if let Some(choice) = self
            .quick_open
            .as_ref()
            .and_then(|o| o.choices.as_ref())
            .and_then(|v| v.iter().find(|(name, _)| *name == found.path))
            .map(|(_, c)| c.clone())
        {
            self.close_quick_open(window, cx);
            self.execute_choice(choice, window, cx);
            return;
        }
        let relative = found.path.replace('/', std::path::MAIN_SEPARATOR_STR);
        self.close_quick_open(window, cx);
        self.open_file(root.join(relative), window, cx);
    }

    /// `Ctrl+Shift+F`: show the search view in the left container and focus its
    /// query field. Pressing it again only refocuses the field; `Esc` or the
    /// close button switches back to the file tree.
    fn show_project_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.root.is_none() {
            self.status = "Сначала откройте проект".to_string();
            cx.notify();
            return;
        }
        self.sidebar_visible = true;
        self.sidebar_view = SidebarView::Search;

        if self.project_search.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Искать в проекте…"));
            let subscription = cx.subscribe(&input, |this, _input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.schedule_project_search(true, cx);
                }
            });
            self.project_search = Some(ProjectSearchState {
                input: input.clone(),
                case_sensitive: false,
                whole_word: false,
                results: Vec::new(),
                selected: 0,
                searching: false,
                cancel: Arc::default(),
                task: None,
                generation: 0,
                scroll: ScrollHandle::new(),
                _subscription: subscription,
            });
        }
        if !self.index_building && self.path_map.is_none() {
            self.start_index_build(cx);
        }

        if let Some(search) = &self.project_search {
            search.input.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// Close the search view: the left container goes back to the file tree.
    /// The query and results are kept, so reopening the view is instant.
    fn close_project_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_view = SidebarView::Files;
        if let Some(editor) = self.active_editor() {
            focus_editor(&editor, window, cx);
        }
        cx.notify();
    }

    /// Sidebar toggle: collapse the container when the requested view is
    /// already showing, otherwise show it (or switch the container to it).
    fn toggle_sidebar_view(
        &mut self,
        view: SidebarView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.root.is_none() {
            return;
        }
        if self.sidebar_visible && self.sidebar_view == view {
            self.sidebar_visible = false;
            if let Some(editor) = self.active_editor() {
                focus_editor(&editor, window, cx);
            }
            cx.notify();
            return;
        }

        self.sidebar_visible = true;
        self.sidebar_view = view;
        match view {
            SidebarView::Files => {
                if let Some(editor) = self.active_editor() {
                    focus_editor(&editor, window, cx);
                }
                cx.notify();
            }
            SidebarView::Database | SidebarView::Debug => cx.notify(),
            SidebarView::Changes => self.git_refresh(cx),
            SidebarView::Search => self.show_project_search(window, cx),
            SidebarView::Problems | SidebarView::References => cx.notify(),
        }
    }

    /// `Ctrl+B`: show or hide the whole left container, keeping the last view.
    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.root.is_none() {
            return;
        }
        self.sidebar_visible = !self.sidebar_visible;
        if !self.sidebar_visible
            && let Some(editor) = self.active_editor()
        {
            focus_editor(&editor, window, cx);
        }
        cx.notify();
    }

    /// Start a search after `debounce` milliseconds (or immediately) and
    /// discard any older response that is still in flight.
    fn schedule_project_search(&mut self, debounce: bool, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        // A WSL project is searched inside the distribution, so the local file
        // index is irrelevant there.
        let wsl = self
            .path_map
            .as_ref()
            .and_then(|map| map.unix_path(&root).map(|unix| (map.distro.clone(), unix)));
        let index = self.index.clone();

        let Some(search) = self.project_search.as_mut() else {
            return;
        };
        search.cancel.store(true, Ordering::Relaxed);
        search.task = None;
        search.cancel = Arc::default();
        let cancel = search.cancel.clone();
        search.generation += 1;
        let generation = search.generation;
        let query = search.input.read(cx).value().to_string();
        search.selected = 0;

        if query.is_empty() {
            search.results.clear();
            search.searching = false;
            cx.notify();
            return;
        }
        if index.is_none() && wsl.is_none() {
            // Local search reads the file list; `on_index_ready` reruns the query.
            search.results.clear();
            search.searching = false;
            cx.notify();
            return;
        }
        search.results.clear();
        search.searching = true;

        let opts = SearchOptions {
            case_sensitive: search.case_sensitive,
            whole_word: search.whole_word,
            max_results: PROJECT_SEARCH_LIMIT,
        };
        let project_generation = self.project_generation;

        search.task = Some(cx.spawn(async move |this, cx| {
            if debounce {
                smol::Timer::after(PROJECT_SEARCH_DEBOUNCE).await;
            }
            let hits = smol::unblock(move || match wsl {
                Some((distro, unix_root)) => project_search::search_wsl_cancellable(
                    &distro, &unix_root, &query, &opts, &cancel,
                ),
                None => match index {
                    Some(index) => project_search::search_local_cancellable(
                        &root, &index, &query, &opts, &cancel,
                    ),
                    None => Vec::new(),
                },
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.on_project_search_ready(project_generation, generation, hits, cx)
            });
        }));
        cx.notify();
    }

    fn on_project_search_ready(
        &mut self,
        project_generation: u64,
        generation: u64,
        hits: Vec<Hit>,
        cx: &mut Context<Self>,
    ) {
        if project_generation != self.project_generation {
            return;
        }
        let Some(search) = self.project_search.as_mut() else {
            return;
        };
        if search.generation != generation {
            return;
        }
        search.results = hits;
        search.selected = 0;
        search.searching = false;
        search.scroll.scroll_to_item(0);
        cx.notify();
    }

    fn project_search_move(&mut self, step: isize, cx: &mut Context<Self>) {
        let Some(search) = self.project_search.as_mut() else {
            return;
        };
        if search.results.is_empty() {
            return;
        }
        let len = search.results.len() as isize;
        search.selected = (search.selected as isize + step).rem_euclid(len) as usize;
        let child = search_child_index(&search.results, search.selected);
        search.scroll.scroll_to_item(child);
        cx.notify();
    }

    fn project_search_accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.project_search.as_ref().map(|search| search.selected) else {
            return;
        };
        self.project_search_accept_index(index, window, cx);
    }

    fn project_search_accept_index(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let Some(hit) = self
            .project_search
            .as_ref()
            .and_then(|search| search.results.get(index))
            .cloned()
        else {
            return;
        };

        let path = root.join(hit.path.replace('/', std::path::MAIN_SEPARATOR_STR));
        let pos = Position::new(hit.line.saturating_sub(1), hit.column.saturating_sub(1));
        self.load_file(path, Some(Jump::Cursor(pos)), window, cx);
    }

    fn toggle_project_search_case(&mut self, cx: &mut Context<Self>) {
        if let Some(search) = self.project_search.as_mut() {
            search.case_sensitive = !search.case_sensitive;
        }
        self.schedule_project_search(false, cx);
    }

    fn toggle_project_search_word(&mut self, cx: &mut Context<Self>) {
        if let Some(search) = self.project_search.as_mut() {
            search.whole_word = !search.whole_word;
        }
        self.schedule_project_search(false, cx);
    }

    fn open_file(&mut self, file: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            file.extension().and_then(|x| x.to_str()),
            Some("sqlite" | "db" | "sqlite3")
        ) && let Some(r) = &self.root
            && let Ok(rel) = file.strip_prefix(r)
        {
            self.open_db(
                rel.to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/"),
                cx,
            );
            return;
        }
        self.load_file(file, None, window, cx);
    }

    fn load_file(
        &mut self,
        file: PathBuf,
        jump: Option<Jump>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remember_jump(&file, jump.is_some(), cx);
        if self.sidebar_view == SidebarView::Database {
            self.sidebar_view = SidebarView::Files
        }
        self.changes.selection += 1;
        self.changes.preview = None;
        self.navigation += 1;
        if let Some(b) = self.buffers.iter().find(|b| b.path == file) {
            self.activate_buffer(b.id, window, cx);
            if let Some(jump) = jump {
                self.jump_to(jump, window, cx);
            }
            return;
        }
        let epoch = self.file_epoch;
        let request = self.navigation;
        let view = cx.weak_entity();
        let reader = self.agent.clone();
        let start = std::time::Instant::now();
        window
            .spawn(cx, async move |cx| {
                let (file, result) = smol::unblock(move || {
                    let text = reader
                        .and_then(|a| a.read(&file))
                        .map(Ok)
                        .unwrap_or_else(|| read_file_text(&file, MAX_OPEN_FILE_BYTES))
                        .and_then(|text| ensure_text_size(text, MAX_OPEN_FILE_BYTES));
                    (file, text)
                })
                .await;
                let _ = cx.update(|window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this.file_epoch != epoch {
                            return;
                        }
                        if let Some(b) = this.buffers.iter().find(|b| b.path == file) {
                            if request == this.navigation {
                                this.activate_buffer(b.id, window, cx);
                                if let Some(jump) = jump {
                                    this.jump_to(jump, window, cx);
                                }
                            }
                            return;
                        }
                        match result {
                            Ok(text) => {
                                let previous = this.active;
                                this.install_file(file, text, window, cx);
                                this.tools.read_ms = start.elapsed().as_millis();
                                if let Some(jump) = jump {
                                    this.jump_to(jump, window, cx);
                                }
                                if request != this.navigation
                                    && let Some(id) = previous
                                {
                                    this.activate_buffer(id, window, cx);
                                }
                            }
                            Err(err) => {
                                this.status =
                                    format!("Не удалось прочитать {}: {err}", file.display());
                                cx.notify();
                            }
                        }
                    });
                });
            })
            .detach();
    }

    fn install_file(
        &mut self,
        file: PathBuf,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let language = Language::from_source(&file, &text);
        let uri = self.uri_for(&file);
        let php = if language == Language::Php {
            let _ = self.ensure_php_backend(cx);
            self.php.as_ref().map(|php| php.engine.clone())
        } else {
            None
        };

        let client = if uri.is_empty() || !language.has_language_server() {
            None
        } else {
            self.ensure_client(language, cx)
        };

        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language.highlighter_name().to_string())
                .searchable(true)
                .folding(true)
                .gutter_decorations_width(px(4.))
                .line_number(self.preferences.numbers)
                .indent_guides(self.preferences.guides)
                .tab_size(self.preferences.tab_size())
                .soft_wrap(self.preferences.wrap)
                .default_value(text.clone())
                .placeholder("Начните печатать")
        });

        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let subscription = cx.subscribe(&editor, move |this, _editor, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Focus)
                && this.tools.split == Some(id)
                && this.active != Some(id)
            {
                this.tools.select(this.active, id);
                this.active = Some(id);
                this.navigation += 1;
                this.changes.preview = None;
                this.sync_diagnostics(cx);
                this.refresh_status();
                cx.notify()
            }
            if matches!(event, InputEvent::Change) {
                this.on_edit(id, cx);
            }
        });

        let mut opened = false;
        if let Some(client) = &client {
            match client.did_open(&uri, language.language_id(), &text) {
                Ok(()) => opened = true,
                Err(err) => self.report_lsp_error(language, "didOpen", &err.to_string()),
            }
        }
        if let Some(engine) = &php {
            let diagnostics = engine.did_open(&file, &text);
            if let Some(php) = &mut self.php {
                php.note_open(&file, diagnostics);
            }
            opened = true;
        }

        let gutter = editor.update(cx, |s, c| s.create_gutter_decorations_collection(vec![], c));
        let buffer = Buffer {
            gutter,
            baseline: None,
            mark_task: None,
            id,
            path: file.clone(),
            uri,
            language,
            editor: editor.clone(),
            version: 1,
            dirty: false,
            autosave_at: None,
            recovered: false,
            saved_text: text.clone(),
            synced_text: text,
            opened,
            diagnostics: 0,
            _subscription: subscription,
        };
        if let Some(client) = client {
            self.attach_providers(&buffer, client, cx);
        } else if let Some(engine) = php {
            self.attach_php_providers(&buffer, engine, cx);
        }
        self.buffers.push(buffer);
        self.mark_changes(id, true, cx);
        self.tools.select(self.active, id);
        self.active = Some(id);
        self.sync_diagnostics(cx);
        self.refresh_status();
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

    fn ensure_client(
        &mut self,
        language: Language,
        cx: &mut Context<Self>,
    ) -> Option<Arc<LspClient>> {
        if language == Language::Php {
            return None;
        }
        match self.clients.get(&language) {
            Some(ClientSlot::Ready { client, .. }) => Some(client.clone()),
            Some(ClientSlot::Starting { .. } | ClientSlot::Failed { .. }) => None,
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

    fn client_name(&self, language: Language) -> String {
        if language == Language::Php {
            return workspace::server_name(language).to_string();
        }
        if self.path_map.is_some() {
            format!("{} (WSL)", workspace::server_name(language))
        } else {
            workspace::server_name(language).to_string()
        }
    }

    fn redact_lsp(&self, text: &str) -> String {
        ai_runtime::redact_secret(text, self.ai_secret.as_deref())
    }

    pub(super) fn log_lsp(&self, tag: &str, message: &str) {
        lsp_log::log(tag, message, self.ai_secret.as_deref());
    }

    /// Record a visible LSP protocol error (didOpen/didChange/initialize) in
    /// the log, the problems panel and (via status refresh) the status bar.
    fn report_lsp_error(&mut self, language: Language, context: &str, error: &str) {
        let message = self.redact_lsp(&format!("{context}: {error}"));
        self.log_lsp(
            "error",
            &format!("{}: {message}", self.client_name(language)),
        );
        self.intelligence
            .lsp_errors
            .insert(language, lsp_short(&message, 180));
        self.refresh_status();
    }

    fn start_client(&mut self, language: Language, cx: &mut Context<Self>) {
        if language == Language::Php || self.clients.contains_key(&language) {
            return;
        }
        let number = self
            .client_backoff
            .get(&language)
            .map(lsp_state::Backoff::next_attempt)
            .unwrap_or(1);
        let reason = self
            .client_backoff
            .get(&language)
            .and_then(|backoff| backoff.last_reason().map(str::to_owned));
        self.spawn_client(language, number, None, reason, cx);
    }

    fn spawn_client(
        &mut self,
        language: Language,
        number: u32,
        retry_at: Option<Instant>,
        reason: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let launch = self.client_launch(language);
        let attempt = self.next_client_attempt;
        self.next_client_attempt += 1;
        let generation = self.project_generation;
        let name = self.client_name(language);
        if number > 1 || reason.is_some() {
            self.log_lsp(
                "start",
                &format!(
                    "{name}: попытка {number}{}",
                    reason
                        .as_deref()
                        .map(|r| format!(", причина: {r}"))
                        .unwrap_or_default()
                ),
            );
        }
        self.clients.insert(
            language,
            ClientSlot::Starting {
                name,
                attempt,
                number,
                retry_at,
                reason,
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

    fn schedule_retry(&mut self, language: Language, name: String, reason: String) {
        let reason = lsp_short(&self.redact_lsp(&reason), 200);
        let now = Instant::now();
        let decision = self
            .client_backoff
            .entry(language)
            .or_default()
            .on_failure(now, reason.clone());
        match decision {
            lsp_state::Failure::Retry { delay, attempt } => {
                let due = now + delay;
                self.log_lsp(
                    "retry",
                    &format!(
                        "{name}: перезапуск через {} мс (попытка {attempt}, {reason})",
                        delay.as_millis()
                    ),
                );
                self.intelligence
                    .lsp_errors
                    .insert(language, reason.clone());
                let token = self.next_client_attempt;
                self.next_client_attempt += 1;
                self.clients.insert(
                    language,
                    ClientSlot::Starting {
                        name,
                        attempt: token,
                        number: attempt,
                        retry_at: Some(due),
                        reason: Some(reason),
                    },
                );
            }
            lsp_state::Failure::GiveUp { message } => {
                let message = lsp_short(&self.redact_lsp(&message), 240);
                self.log_lsp("failed", &format!("{name}: {message}"));
                self.intelligence
                    .lsp_errors
                    .insert(language, message.clone());
                self.clients
                    .insert(language, ClientSlot::Failed { name, message });
            }
        }
    }

    fn advance_client_retries(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let due: Vec<_> = self
            .clients
            .iter()
            .filter_map(|(&language, slot)| match slot {
                ClientSlot::Starting {
                    retry_at: Some(at), ..
                } if now >= *at => Some(language),
                _ => None,
            })
            .collect();
        for language in due {
            let launched = self
                .client_backoff
                .get_mut(&language)
                .is_some_and(|backoff| backoff.take_due(now));
            if !launched {
                continue;
            }
            let number = self
                .client_backoff
                .get(&language)
                .map(lsp_state::Backoff::next_attempt)
                .unwrap_or(2);
            let reason = match self.clients.get(&language) {
                Some(ClientSlot::Starting { reason, .. }) => reason.clone(),
                _ => continue,
            };
            // Preserve the attempt token shape: spawn_client allocates a new
            // one, so a stale result from the old launch cannot match it.
            self.spawn_client(language, number, None, reason, cx);
            self.refresh_status();
            cx.notify();
        }
    }

    fn tick_client_stability(&mut self) {
        let now = Instant::now();
        for (language, slot) in &self.clients {
            if matches!(slot, ClientSlot::Ready { .. })
                && let Some(backoff) = self.client_backoff.get_mut(language)
            {
                backoff.tick(now);
            }
        }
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
        let name = match self.clients.get(&language) {
            Some(ClientSlot::Starting {
                attempt: current,
                name,
                ..
            }) if *current == attempt => name.clone(),
            _ => return,
        };

        match result {
            Ok((client, label)) => {
                let now = Instant::now();
                self.log_lsp("start", &format!("{label}: сервер готов"));
                self.clients
                    .insert(language, ClientSlot::Ready { client, label });
                self.client_backoff
                    .entry(language)
                    .or_default()
                    .on_ready(now);
                self.intelligence.lsp_errors.remove(&language);
                self.sync_language_buffers(language, cx);
            }
            Err(reason) => {
                let reason = self.redact_lsp(&reason);
                self.log_lsp("error", &format!("{name}: {reason}"));
                self.schedule_retry(language, name, reason);
            }
        }
        self.refresh_status();
        cx.notify();
    }

    /// Restart the language server for the active buffer (or a specific
    /// language from the problems panel) without reopening the project.
    pub(super) fn restart_lsp(&mut self, language: Option<Language>, cx: &mut Context<Self>) {
        let language = language
            .or_else(|| {
                self.active
                    .and_then(|id| self.buffers.iter().find(|b| b.id == id))
                    .map(|b| b.language)
            })
            .or_else(|| {
                self.clients
                    .keys()
                    .copied()
                    .find(|language| language.has_language_server())
            })
            .or_else(|| self.php.as_ref().map(|_| Language::Php))
            .or_else(|| {
                self.buffers
                    .iter()
                    .map(|b| b.language)
                    .find(|language| language.has_language_server() || *language == Language::Php)
            });
        let Some(language) = language
            .filter(|language| language.has_language_server() || *language == Language::Php)
        else {
            self.status = "Нет языкового сервера для перезапуска".into();
            cx.notify();
            return;
        };
        if language == Language::Php {
            self.restart_php(cx);
            return;
        }
        let name = self.client_name(language);
        if matches!(self.clients.get(&language), Some(ClientSlot::Ready { .. })) {
            self.clear_problems(language);
            self.detach_providers(language, cx);
            for index in 0..self.buffers.len() {
                if self.buffers[index].language == language {
                    self.buffers[index].opened = false;
                }
            }
        }
        self.clients.remove(&language);
        if let Some(backoff) = self.client_backoff.get_mut(&language) {
            backoff.reset();
        }
        self.intelligence.lsp_errors.remove(&language);
        self.log_lsp("restart", &format!("{name}: перезапуск вручную"));
        self.start_client(language, cx);
        self.status = format!("{name} · перезапуск…");
        self.refresh_status();
        cx.notify();
    }

    /// Open every buffer of `language` in the freshly started server and attach
    /// the editor providers. Buffers edited while the server was starting get
    /// their current text through `didOpen`.
    fn sync_language_buffers(&mut self, language: Language, cx: &mut Context<Self>) {
        if language == Language::Php {
            return;
        }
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
                        self.report_lsp_error(language, "didOpen", &err.to_string());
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
                lsp.code_action_providers.clear();
                lsp.inlay_hint_provider = None;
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

    /// Replace servers whose reader thread has ended. Restarts use exponential
    /// backoff and become `Failed` with a reason and the manual restart command
    /// after the per-window limit.
    fn reap_dead_clients(&mut self, cx: &mut Context<Self>) {
        let dead: Vec<(Language, String, String)> = self
            .clients
            .iter()
            .filter_map(|(language, slot)| match slot {
                ClientSlot::Ready { client, label, .. } if !client.is_alive() => {
                    let tail = client.stderr_tail(3).join(" | ");
                    let reason = if tail.trim().is_empty() {
                        format!("{} неожиданно завершился", label)
                    } else {
                        format!("{} завершился: {tail}", label)
                    };
                    Some((*language, label.clone(), reason))
                }
                _ => None,
            })
            .collect();

        let had_dead = !dead.is_empty();
        for (language, label, reason) in dead {
            self.clients.remove(&language);
            self.clear_problems(language);
            self.detach_providers(language, cx);
            for index in 0..self.buffers.len() {
                if self.buffers[index].language == language {
                    self.buffers[index].opened = false;
                }
            }
            let reason = self.redact_lsp(&reason);
            self.log_lsp("crash", &reason);

            // No tabs of this language are open: start a fresh server lazily
            // the next time one is opened instead of restarting now.
            if !self
                .buffers
                .iter()
                .any(|buffer| buffer.language == language)
            {
                self.client_backoff.remove(&language);
                self.intelligence.lsp_errors.remove(&language);
                continue;
            }
            self.schedule_retry(language, label, reason);
        }

        if had_dead {
            self.refresh_status();
            cx.notify();
        }
    }

    fn attach_providers(&self, buffer: &Buffer, client: Arc<LspClient>, cx: &mut Context<Self>) {
        self.attach_backend_providers(buffer, crate::providers::Backend::Lsp(client), cx);
    }

    fn attach_backend_providers(
        &self,
        buffer: &Buffer,
        backend: crate::providers::Backend,
        cx: &mut Context<Self>,
    ) {
        let providers = Rc::new(crate::providers::LspProviders {
            laravel: self.laravel.clone(),
            cache: Default::default(),
            backend,
            uri: buffer.uri.clone(),
            language_id: buffer.language.language_id().to_string(),
            model: ai_runtime::model_for_path(&self.model, &buffer.path),
            runtime: self.ai_runtime.clone(),
            secret: self.ai_secret.clone(),
            owner: Some(cx.weak_entity()),
            path_map: self.path_map.clone(),
        });

        // Follow LSP locations across files: open (or reuse) a tab and place
        // the cursor on the target symbol instead of jumping inside the
        // current document.
        let this = cx.weak_entity();
        let path_map = self.path_map.clone();
        let source = buffer.editor.downgrade();
        let show_document: ShowDocumentHandler = Rc::new(move |params, window, cx| {
            let Some(path) = target_path(&path_map, &params.uri) else {
                return false;
            };
            let selection = params.selection;
            // GPUI calls show_document while it holds the source editor's
            // mutable lease. Even focusing that same tab would reborrow it.
            let this = this.clone();
            let source = source.clone();
            window.defer(cx, move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    if let Some(editor) = source.upgrade()
                        && this.active_editor().as_ref() == Some(&editor)
                    {
                        this.open_file_at(path, selection, window, cx);
                    }
                });
            });
            true
        });

        let owner = cx.weak_entity();
        buffer.editor.update(cx, |state, cx| {
            let lsp = state.lsp_mut();
            lsp.completion_provider = Some(providers.clone());
            lsp.hover_provider = Some(providers.clone());
            if buffer.language == Language::Go {
                lsp.inlay_hint_provider = Some(providers.clone());
            }
            lsp.code_action_providers =
                vec![Rc::new(changes::Actions::new(providers.clone(), owner))];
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
        self.load_file(
            path,
            selection.map(|range| Jump::Lsp(range.start)),
            window,
            cx,
        );
    }

    fn jump_to(&self, jump: Jump, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor() else {
            return;
        };
        editor.update(cx, |state, cx| {
            let position = match jump {
                Jump::Cursor(pos) => pos,
                Jump::Lsp(pos) => lsp_position_to_char(state.text(), &pos),
            };
            state.set_cursor_position(position, window, cx);
        });
    }

    fn activate_buffer(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.sidebar_view == SidebarView::Database {
            self.sidebar_view = SidebarView::Files
        }
        self.changes.selection += 1;
        self.changes.preview = None;
        let Some(editor) = self
            .buffers
            .iter()
            .find(|buffer| buffer.id == id)
            .map(|buffer| buffer.editor.clone())
        else {
            return;
        };

        self.tools.select(self.active, id);
        self.active = Some(id);
        self.sync_diagnostics(cx);
        self.refresh_status();
        focus_editor(&editor, window, cx);
        cx.notify();
    }

    fn close_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.active {
            self.request_action(ActionAfterSave::Close(id), window, cx);
        }
    }

    fn order_tabs(&mut self) {
        self.buffers
            .sort_by_key(|b| !self.tools.pinned.contains(&b.id));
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

    fn remove_buffer(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.buffers.iter().position(|buffer| buffer.id == id) else {
            return;
        };

        let mut php_close = None;
        if self.buffers[index].language == Language::Php {
            let path = self.buffers[index].path.clone();
            if let Some(php) = &mut self.php {
                let token = php.engine.did_close_begin(&path);
                php.note_close(&path);
                php_close = Some((path.clone(), token));
            }
            self.forget_php_problems(&path);
        } else if self.buffers[index].opened
            && let Some(ClientSlot::Ready { client, .. }) =
                self.clients.get(&self.buffers[index].language)
        {
            let _ = client.did_close(&self.buffers[index].uri);
        }

        if let Some(close) = php_close {
            self.finish_php_close(vec![close], cx);
        }
        self.buffers.remove(index);
        self.tools.forget(id);
        self.checkpoint(true, false, cx);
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
        if self.tools.split == next {
            self.tools.split = None
        }
        self.active = next;
        match next {
            Some(next) => self.activate_buffer(next, window, cx),
            None => {
                self.refresh_status();
                cx.notify();
            }
        }
    }

    fn close_all_buffers(&mut self, cx: &mut Context<Self>) {
        let buffers = std::mem::take(&mut self.buffers);
        let php_engine = self.php.as_ref().map(|php| php.engine.clone());
        let mut php_closes = Vec::new();
        for buffer in buffers {
            if buffer.language == Language::Php {
                if let Some(engine) = &php_engine {
                    let token = engine.did_close_begin(&buffer.path);
                    php_closes.push((buffer.path.clone(), token));
                    if let Some(php) = &mut self.php {
                        php.note_close(&buffer.path);
                    }
                }
            } else if buffer.opened
                && let Some(ClientSlot::Ready { client, .. }) = self.clients.get(&buffer.language)
            {
                let _ = client.did_close(&buffer.uri);
            }
            drop(buffer._subscription);
        }
        if let Some(php) = &mut self.php {
            php.diagnostics_dirty = true;
        }
        self.finish_php_close(php_closes, cx);
        self.active = None;
    }

    fn save_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.active {
            self.request_action(ActionAfterSave::Save(id), window, cx);
        } else {
            self.status = "Нечего сохранять: файл не открыт".to_string();
            cx.notify();
        }
    }

    fn on_edit(&mut self, id: u64, cx: &mut Context<Self>) {
        let start = std::time::Instant::now();
        let Some(index) = self.buffers.iter().position(|b| b.id == id) else {
            return;
        };
        let text = {
            let buffer = &mut self.buffers[index];
            buffer.version += 1;
            let text = buffer.editor.read(cx).text().to_string();
            buffer.dirty = text != buffer.saved_text.as_str();
            buffer.autosave_at = (self.preferences.autosave && buffer.dirty && !buffer.recovered)
                .then(|| start + Duration::from_secs(3));
            text
        };
        self.recovery.changed = true;
        let language = self.buffers[index].language;
        let path = self.buffers[index].path.clone();
        let mut lsp_error = None;
        if language == Language::Php {
            if let Some(php) = &mut self.php {
                let diagnostics = php.engine.did_change(&path, &text);
                php.note_change(&path, diagnostics);
            }
            self.buffers[index].synced_text = text.clone();
        } else if self.buffers[index].opened
            && let Some(ClientSlot::Ready { client, .. }) = self.clients.get(&language)
        {
            let buffer = &mut self.buffers[index];
            let result = match client.sync_kind() {
                SyncKind::Incremental => {
                    let change = change_between(&buffer.synced_text, &text);
                    buffer.synced_text = text.clone();
                    match change {
                        Some(change) => {
                            client.did_change_incremental(&buffer.uri, buffer.version, &[change])
                        }
                        None => Ok(()),
                    }
                }
                SyncKind::Full => client.did_change(&buffer.uri, buffer.version, &text),
                SyncKind::None => Ok(()),
            };
            if let Err(err) = result {
                lsp_error = Some(err.to_string());
            }
        }
        if let Some(err) = lsp_error {
            self.report_lsp_error(language, "didChange", &err);
        }
        self.mark_changes(id, false, cx);
        if self.active == Some(id) {
            self.refresh_status();
        }
        self.tools.edit_us = start.elapsed().as_micros();
        self.tools
            .input
            .push(self.tools.edit_us.min(u32::MAX as u128) as u32);
        cx.notify();
    }

    fn sync_diagnostics(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.active else {
            return;
        };
        let Some(index) = self.buffers.iter().position(|buffer| buffer.id == id) else {
            return;
        };

        let (language, uri, last_signature, path) = {
            let buffer = &self.buffers[index];
            (
                buffer.language,
                buffer.uri.clone(),
                buffer.diagnostics,
                buffer.path.clone(),
            )
        };
        if language == Language::Php {
            let Some(php) = &self.php else {
                return;
            };
            let raw = match php.cached_diagnostics(&path) {
                Some(diagnostics) => diagnostics.clone(),
                None => php.engine.diagnostics(&path),
            };
            let signature = diagnostics_signature(&raw);
            if signature == last_signature {
                return;
            }
            self.buffers[index].diagnostics = signature;
            let text = self.buffers[index].editor.read(cx).text().clone();
            let diagnostics = editor_diagnostics(&text, raw);
            self.buffers[index].editor.update(cx, |state, cx| {
                if let Some(set) = state.diagnostics_mut() {
                    set.clear();
                    set.extend(diagnostics);
                }
                cx.notify();
            });
            return;
        }
        if uri.is_empty() {
            return;
        }
        let Some(ClientSlot::Ready { client, .. }) = self.clients.get(&language) else {
            return;
        };
        let client = client.clone();
        let raw = client.diagnostics(&uri);
        let signature = diagnostics_signature(&raw);
        if signature == last_signature {
            return;
        }
        self.buffers[index].diagnostics = signature;

        let text = self.buffers[index].editor.read(cx).text().clone();
        let items: Vec<lsp_types::Diagnostic> = raw
            .into_iter()
            .filter_map(|value| serde_json::from_value(value).ok())
            .collect();
        let diagnostics = editor_diagnostics(&text, items);

        self.buffers[index].editor.update(cx, |state, cx| {
            if let Some(set) = state.diagnostics_mut() {
                set.clear();
                set.extend(diagnostics);
            }
            cx.notify();
        });
    }

    fn client_label(&self, language: Language) -> String {
        if language == Language::Php {
            return self
                .php
                .as_ref()
                .map(|php| php.status_label())
                .unwrap_or_else(|| "PHP · встроенный движок".into());
        }
        let now = Instant::now();
        match self.clients.get(&language) {
            Some(ClientSlot::Starting {
                name,
                number,
                retry_at,
                reason,
                ..
            }) => {
                if let Some(at) = retry_at {
                    let remaining = at.saturating_duration_since(now);
                    let mut text = format!(
                        "{name} · перезапуск через {}",
                        lsp_state::retry_caption(remaining)
                    );
                    if *number > 1 {
                        text.push_str(&format!(" · попытка {number}"));
                    }
                    if let Some(reason) = reason {
                        text.push_str(&format!(" · {}", lsp_short(reason, 40)));
                    }
                    text
                } else if *number > 1 {
                    format!("{name} · запускается… (попытка {number})")
                } else {
                    format!("{name} · запускается…")
                }
            }
            Some(ClientSlot::Ready { label, .. }) => {
                if let Some(error) = self.intelligence.lsp_errors.get(&language) {
                    format!("{label} · ошибка: {}", lsp_short(error, 60))
                } else {
                    label.clone()
                }
            }
            Some(ClientSlot::Failed { name, message }) => {
                format!("{name}: ошибка: {}", lsp_short(message, 70))
            }
            None if !language.has_language_server() => "—".to_string(),
            None => "сервер не запущен".to_string(),
        }
    }

    pub(crate) fn refresh_status(&mut self) {
        let status = if let Some(buffer) = self
            .active
            .and_then(|id| self.buffers.iter().find(|buffer| buffer.id == id))
        {
            let label = self.client_label(buffer.language);
            format!(
                "{}  ·  {}  ·  {}{}",
                buffer.path.display(),
                label,
                self.ai_status(),
                if buffer.dirty {
                    "  ·  не сохранено"
                } else {
                    ""
                }
            )
        } else if let Some(root) = &self.root {
            let php = self
                .php
                .as_ref()
                .map(|php| format!("  ·  {}", php.status_label()))
                .unwrap_or_default();
            format!(
                "{}  ·  файл не открыт{php}  ·  {}",
                root.display(),
                self.ai_status()
            )
        } else {
            format!("Проект не открыт  ·  {}", self.ai_status())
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
        let title_bar = TitleBar::new().on_close_window(cx.listener(|this, _, window, cx| {
            this.request_action(ActionAfterSave::Quit, window, cx);
        }));
        let branch = &self.changes.branch;
        title_bar.child(
            h_flex()
                .w_full()
                .h_full()
                .items_center()
                .gap_1()
                .px_2()
                .child(self.main_menu(cx))
                .child(self.recent_button(project, cx))
                .when(
                    !branch.is_empty() && branch != "Git недоступен",
                    |bar| bar.child(self.branch_menu("title-branch", 36, cx)),
                ),
        )
    }

    /// File tabs live inside the editor pane, directly above the code, like in
    /// VS Code and PHPStorm. The active tab shares the editor background and
    /// carries a thin accent line along its top edge.
    fn editor_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let active = self.active;
        let tabs = self
            .buffers
            .iter()
            .map(|buffer| {
                let id = buffer.id;
                let is_active = active == Some(id);
                let name = buffer
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| buffer.path.display().to_string());
                let name = if self.tools.pinned.contains(&id) {
                    format!("◆ {name}")
                } else {
                    name
                };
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
                    .on_drag(DraggedTab(id, name.clone()), |tab, _, _, cx| {
                        cx.new(|_| tab.clone())
                    })
                    .on_drop(cx.listener(move |this, tab: &DraggedTab, _, cx| {
                        let Some(from) = this.buffers.iter().position(|b| b.id == tab.0) else {
                            return;
                        };
                        let Some(to) = this.buffers.iter().position(|b| b.id == id) else {
                            return;
                        };
                        let b = this.buffers.remove(from);
                        this.buffers.insert(to, b);
                        this.order_tabs();
                        this.persist(cx);
                        cx.notify();
                    }))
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
                            .update(cx, |this, cx| {
                                this.navigation += 1;
                                this.activate_buffer(id, window, cx)
                            })
                            .ok();
                    })
                    .child(
                        Icon::new(icon_name)
                            .with_size(px(13.))
                            .text_color(icon_color),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(Label::new(name).text_sm().truncate().text_color(text_color)),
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
                                    .update(cx, |this, cx| {
                                        this.request_action(ActionAfterSave::Close(id), window, cx)
                                    })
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

    /// The quick-open dialog: a query field over a list of fuzzy matches.
    fn quick_open_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = self.quick_open.as_ref() else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let input = open.input.clone();
        let selected = open.selected;
        let results = open.results.clone();
        let scroll = open.scroll.clone();

        let rows: Vec<AnyElement> = results
            .iter()
            .enumerate()
            .map(|(index, found)| {
                let (icon_name, icon_color) = if open.choices.is_some() {
                    (IconName::ChevronRight, theme.blue)
                } else {
                    file_icon(Path::new(&found.path), cx)
                };
                let spans: Vec<AnyElement> = path_runs(&found.path, &found.positions)
                    .into_iter()
                    .map(|(text, matched, is_name)| {
                        let color = if matched {
                            theme.blue
                        } else if is_name {
                            theme.popover_foreground
                        } else {
                            theme.muted_foreground
                        };
                        div().text_color(color).child(text).into_any_element()
                    })
                    .collect();

                h_flex()
                    .id(("quick-open-result", index))
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .cursor_pointer()
                    .when(index == selected, |row| row.bg(theme.accent))
                    .hover(|row| row.bg(theme.secondary_hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.quick_open_accept_index(index, window, cx);
                    }))
                    .child(
                        Icon::new(icon_name)
                            .with_size(px(14.))
                            .text_color(icon_color),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .children(spans),
                    )
                    .into_any_element()
            })
            .collect();

        let message = if open.choices.is_none() && self.index_building && self.index.is_none() {
            Some("Индексирую файлы…")
        } else if open.filtering {
            Some("Поиск…")
        } else if results.is_empty() {
            Some("Ничего не найдено")
        } else {
            None
        };

        v_flex()
            .id("quick-open")
            .w(relative(0.6))
            .max_w(px(760.))
            .max_h(relative(0.5))
            .overflow_hidden()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius_lg)
            .shadow_lg()
            // Capture phase: the query field would otherwise consume Up/Down
            // (cursor movement) and Enter (submit) before the dialog sees them.
            .capture_action(cx.listener(|this, _: &MoveUp, _window, cx| {
                this.quick_open_move(-1, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _window, cx| {
                this.quick_open_move(1, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                this.quick_open_accept(window, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                this.close_quick_open(window, cx);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(Input::new(&input).appearance(false).p_0().w_full()),
            )
            .child(
                v_flex()
                    .id("quick-open-results")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .children(rows)
                    .when_some(message, |list, message| {
                        list.child(
                            div().px_3().py_2().child(
                                Label::new(message)
                                    .text_sm()
                                    .text_color(theme.muted_foreground),
                            ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .px_3()
                    .py_1()
                    .gap_3()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_color(theme.muted_foreground)
                    .child(Label::new("↑↓ — выбор").text_xs())
                    .child(
                        Label::new(if open.choices.is_some() {
                            "Enter — выбрать"
                        } else {
                            "Enter — открыть"
                        })
                        .text_xs(),
                    )
                    .child(Label::new("Esc — закрыть").text_xs()),
            )
            .into_any_element()
    }

    /// The project-search view rendered inside the left view container.
    fn project_search_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(search) = self.project_search.as_ref() else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let input = search.input.clone();
        let selected = search.selected;
        let case_sensitive = search.case_sensitive;
        let whole_word = search.whole_word;
        let results = search.results.clone();
        let scroll = search.scroll.clone();
        let query = input.read(cx).value().to_string();

        let mut rows: Vec<AnyElement> = Vec::new();
        for (group_index, (path, indices)) in group_hits(&results).into_iter().enumerate() {
            let name = Path::new(&path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.clone());
            let (icon_name, icon_color) = file_icon(Path::new(&path), cx);
            rows.push(
                h_flex()
                    .id(("project-search-file", group_index))
                    .w_full()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .items_center()
                    .child(
                        Icon::new(icon_name)
                            .with_size(px(13.))
                            .text_color(icon_color),
                    )
                    .child(
                        div().flex_1().min_w(px(0.)).child(
                            Label::new(name)
                                .text_xs()
                                .truncate()
                                .text_color(theme.popover_foreground),
                        ),
                    )
                    .child(
                        Label::new(indices.len().to_string())
                            .text_xs()
                            .text_color(theme.muted_foreground),
                    )
                    .into_any_element(),
            );

            for index in indices {
                let hit = &results[index];
                let spans: Vec<AnyElement> =
                    highlight_runs(&hit.text, &query, case_sensitive, whole_word)
                        .into_iter()
                        .map(|(text, matched)| {
                            let color = if matched {
                                theme.blue
                            } else {
                                theme.popover_foreground
                            };
                            div().text_color(color).child(text).into_any_element()
                        })
                        .collect();

                rows.push(
                    h_flex()
                        .id(("project-search-hit", index))
                        .w_full()
                        .h(px(22.))
                        .pl(px(22.))
                        .pr_2()
                        .gap_2()
                        .items_center()
                        .cursor_pointer()
                        .when(index == selected, |row| row.bg(theme.accent))
                        .hover(|row| row.bg(theme.secondary_hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.project_search_accept_index(index, window, cx);
                        }))
                        .child(
                            div().w(px(34.)).flex_shrink_0().flex().justify_end().child(
                                Label::new(hit.line.to_string())
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                            ),
                        )
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .children(spans),
                        )
                        .into_any_element(),
                );
            }
        }

        let message = if search.searching {
            "Ищу…".to_string()
        } else if self.index.is_none() && self.index_building {
            "Индексирую файлы…".to_string()
        } else if results.is_empty() {
            if query.is_empty() {
                "Введите запрос".to_string()
            } else {
                "Ничего не найдено".to_string()
            }
        } else {
            results_label(results.len())
        };

        let header = h_flex()
            .h(px(38.))
            .px_3()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(theme.border)
            .child(
                Label::new("ПОИСК ПО ПРОЕКТУ")
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground),
            )
            .child(div().flex_1())
            .child(
                Button::new("project-search-close")
                    .icon(IconName::Close)
                    .ghost()
                    .small()
                    .tooltip("Закрыть (Esc)")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.close_project_search(window, cx)),
                    ),
            );

        let query_row = h_flex()
            .px_2()
            .py_2()
            .gap_1()
            .flex_shrink_0()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .child(Input::new(&input).cleanable(true)),
            )
            .child(
                Button::new("project-search-case")
                    .label("Aa")
                    .small()
                    .ghost()
                    .selected(case_sensitive)
                    .toggled(case_sensitive)
                    .tooltip("Учитывать регистр")
                    .on_click(
                        cx.listener(|this, _, _window, cx| this.toggle_project_search_case(cx)),
                    ),
            )
            .child(
                Button::new("project-search-word")
                    .label("Слово")
                    .small()
                    .ghost()
                    .selected(whole_word)
                    .toggled(whole_word)
                    .tooltip("Слово целиком")
                    .on_click(
                        cx.listener(|this, _, _window, cx| this.toggle_project_search_word(cx)),
                    ),
            );

        v_flex()
            .id("project-search-panel")
            .w_full()
            .h_full()
            .flex_shrink_0()
            .bg(theme.sidebar)
            // Capture phase: the query field would otherwise consume Up/Down
            // and Enter before the result list sees them.
            .capture_action(cx.listener(|this, _: &MoveUp, _window, cx| {
                this.project_search_move(-1, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _window, cx| {
                this.project_search_move(1, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                this.project_search_accept(window, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                this.close_project_search(window, cx);
                cx.stop_propagation();
            }))
            .child(header)
            .child(query_row)
            .child(
                div().px_3().pb_2().flex_shrink_0().child(
                    Label::new(message)
                        .text_xs()
                        .text_color(theme.muted_foreground),
                ),
            )
            .child(
                v_flex()
                    .id("project-search-results")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .children(rows),
            )
            .into_any_element()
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
                Button::new("switch-terminal")
                    .small()
                    .ghost()
                    .label(if self.tools.task_active {
                        "Оболочка"
                    } else {
                        "Задача"
                    })
                    .disabled(!self.tools.task_active && self.tools.other_terminal.is_none())
                    .on_click(cx.listener(|a, _, w, c| a.swap_terminal(w, c))),
            )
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
            .size_full()
            .bg(cx.theme().background)
            .child(header)
            .child(body)
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tree = self.tree.clone();
        let this = cx.weak_entity();

        let labels = self.changes.labels.clone();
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
                    rgb(0xced0d6).into(),
                ),
                Some(path) => file_icon(path, cx),
                None => (IconName::File, cx.theme().muted_foreground),
            };

            let badge = path.as_ref().and_then(|p| labels.get(p)).map(|s| {
                div()
                    .text_xs()
                    .text_color(if s.contains('D') {
                        cx.theme().red
                    } else if s.contains('M') {
                        cx.theme().yellow
                    } else {
                        cx.theme().green
                    })
                    .child(s.clone())
            });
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
                        )
                        .children(badge),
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

        let view = cx.weak_entity();
        let root = self.root.clone().unwrap_or_default();
        let tree_view = tree_view.context_menu(move |_, entry, menu, _, _| {
            Self::file_menu(view.clone(), menu, &entry.item().id, &root)
        });
        let sidebar = v_flex().w_full().h_full().bg(cx.theme().sidebar).child(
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
                    Button::new("refresh-files")
                        .label("↻")
                        .small()
                        .ghost()
                        .tooltip("Обновить дерево и индекс")
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_files(cx))),
                )
                .child(
                    Button::new("sidebar-open-folder")
                        .icon(IconName::FolderOpen)
                        .ghost()
                        .small()
                        .tooltip("Открыть папку…")
                        .on_click(cx.listener(|this, _, window, cx| this.pick_folder(window, cx))),
                ),
        );

        sidebar.child(div().flex_1().min_h(px(0.)).child(tree_view))
    }

    fn activity_strip(cx: &App) -> Div {
        v_flex()
            .w(px(panels::ACTIVITY_WIDTH))
            .h_full()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .py_2()
            .bg(cx.theme().sidebar)
            .border_color(cx.theme().border)
    }

    fn left_activity_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let files_active = self.sidebar_visible && self.sidebar_view == SidebarView::Files;
        Self::activity_strip(cx)
            .border_r_1()
            .child(
                self.activity_item(IconName::Files, files_active, cx)
                    .id("activity-files")
                    .tooltip(|window, cx| Tooltip::new("Файлы (Ctrl+B)").build(window, cx))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_sidebar_view(SidebarView::Files, window, cx)
                    })),
            )
            .child(
                self.activity_item(
                    IconName::FileCode,
                    self.sidebar_visible && self.sidebar_view == SidebarView::Changes,
                    cx,
                )
                .id("activity-changes")
                .tooltip(|w, c| Tooltip::new("Git и проверка правок (Ctrl+Shift+G)").build(w, c))
                .on_click(
                    cx.listener(|this, _, w, c| {
                        this.toggle_sidebar_view(SidebarView::Changes, w, c)
                    }),
                ),
            )
            .into_any_element()
    }

    fn right_activity_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        Self::activity_strip(cx)
            .border_l_1()
            .child(
                self.activity_item(IconName::Bot, self.oc_visible(), cx)
                    .id("activity-opencode")
                    .tooltip(|window, cx| Tooltip::new("OpenCode (Ctrl+L)").build(window, cx))
                    .on_click(cx.listener(|this, _, window, cx| this.oc_toggle(window, cx))),
            )
            .child(
                self.activity_item(IconName::Terminal, self.terminal_visible, cx)
                    .id("activity-terminal")
                    .tooltip(|window, cx| Tooltip::new("Терминал (Ctrl+`)").build(window, cx))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_terminal(window, cx))),
            )
            .into_any_element()
    }

    /// One 36×36 activity-bar button: icon, hover, and a left accent stripe
    /// while its view is showing.
    fn activity_item(&self, icon: IconName, active: bool, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let color = if active {
            theme.popover_foreground
        } else {
            theme.muted_foreground
        };

        let mut item = div()
            .relative()
            .w(px(36.))
            .h(px(36.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|style| style.bg(theme.secondary_hover))
            .child(Icon::new(icon).with_size(px(20.)).text_color(color));

        if active {
            item = item.bg(theme.sidebar_accent).child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(7.))
                    .bottom(px(7.))
                    .w(px(2.))
                    .rounded_full()
                    .bg(theme.blue),
            );
        }
        item
    }

    /// The fixed-width container between the activity bar and the editor.
    fn view_container(&self, cx: &mut Context<Self>) -> AnyElement {
        let content: AnyElement = match self.sidebar_view {
            SidebarView::Files => self.sidebar(cx).into_any_element(),
            SidebarView::Database => self.db_tables(cx),
            SidebarView::Debug => self.debug_panel(cx),
            SidebarView::Changes => self.changes_panel(cx),
            SidebarView::Search => self.project_search_panel(cx),
            SidebarView::Problems | SidebarView::References => self.results_panel(cx),
        };

        div()
            .size_full()
            .bg(cx.theme().sidebar)
            .child(content)
            .into_any_element()
    }
}

impl Render for IdeApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let layout = self.panel_layout(window);
        let terminal = self.terminal_visible.then(|| {
            let panel_size = size(px(layout.terminal_width), px(layout.terminal));
            if let Some(term) = &self.terminal
                && term.read(cx).panel_size != panel_size
            {
                term.update(cx, |term, cx| {
                    term.panel_size = panel_size;
                    cx.notify();
                });
            }
            let content = self.terminal_panel(cx).into_any_element();
            self.resizable_panel(panels::Panel::Terminal, layout, content, cx)
        });

        let quick_open: Option<AnyElement> = self.quick_open.is_some().then(|| {
            div()
                .id("quick-open-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_start()
                .justify_center()
                .pt(px(72.))
                .bg(cx.theme().overlay)
                .occlude()
                .child(self.quick_open_overlay(cx))
                .into_any_element()
        });

        let content: AnyElement = if self.root.is_some() {
            let active_editor = self
                .active
                .and_then(|id| self.buffers.iter().find(|buffer| buffer.id == id))
                .map(|buffer| buffer.editor.clone());

            let db = self.sidebar_visible && self.sidebar_view == SidebarView::Database;
            let pane: AnyElement = if db {
                self.db_grid(cx)
            } else if let Some(preview) = self.preview_panel(cx) {
                preview
            } else if let Some(editor) = active_editor {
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

            let mut main = h_flex()
                .flex_1()
                .min_h(px(0.))
                .child(self.left_activity_bar(cx));
            if self.sidebar_visible {
                let sidebar = self.view_container(cx);
                main = main.child(self.resizable_panel(self.left_panel(), layout, sidebar, cx));
            }
            let main = main.child(
                v_flex()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .child(self.editor_tabs(cx))
                    .children(if db { None } else { self.breadcrumb(cx) })
                    .child(if db { pane } else { self.with_split(pane, cx) }),
            );
            h_flex()
                .flex_1()
                .min_h(px(0.))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(0.))
                        .h_full()
                        .child(main)
                        .children(terminal),
                )
                .children(
                    self.oc_panel(layout.chat, cx)
                        .map(|chat| self.resizable_panel(panels::Panel::Chat, layout, chat, cx)),
                )
                .child(self.right_activity_bar(cx))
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
                .into_any_element()
        };

        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .track_focus(&self.menu_focus)
            .on_action(cx.listener(|a, _: &DebugStart, w, c| a.debug_command("continue", w, c)))
            .on_action(cx.listener(|a, _: &DebugStop, w, c| a.debug_command("stop", w, c)))
            .on_action(cx.listener(|a, _: &DebugNext, w, c| a.debug_command("next", w, c)))
            .on_action(cx.listener(|a, _: &DebugIn, w, c| a.debug_command("stepIn", w, c)))
            .on_action(cx.listener(|a, _: &DebugOut, w, c| a.debug_command("stepOut", w, c)))
            .on_action(cx.listener(|a, _: &TogglePoint, _, c| a.toggle_point(c)))
            .on_action(cx.listener(|a, _: &InlineEdit, w, c| a.inline_prompt(w, c)))
            .on_action(cx.listener(|a, _: &ProjectSymbols, w, c| a.workspace_symbols(w, c)))
            .on_action(cx.listener(|a, _: &CommentLines, w, c| a.lines(0, w, c)))
            .on_action(cx.listener(|a, _: &LineUp, w, c| a.lines(-1, w, c)))
            .on_action(cx.listener(|a, _: &LineDown, w, c| a.lines(1, w, c)))
            .on_action(cx.listener(|a, _: &Palette, w, c| a.palette(w, c)))
            .on_action(cx.listener(|a, _: &SplitPane, w, c| a.split(w, c)))
            .on_action(cx.listener(|a, _: &SourceControl, w, c| {
                a.toggle_sidebar_view(SidebarView::Changes, w, c)
            }))
            .on_action(cx.listener(|a, _: &NextMatch, w, c| a.next_match(w, c)))
            .on_action(cx.listener(|a, _: &Outline, w, c| a.outline(w, c)))
            .on_action(cx.listener(|a, _: &GoLine, w, c| a.ask_text(commands::Prompt::Line, w, c)))
            .on_action(cx.listener(|a, _: &BackJump, w, c| a.travel(false, w, c)))
            .on_action(cx.listener(|a, _: &ForwardJump, w, c| a.travel(true, w, c)))
            .on_action(cx.listener(|a, _: &RunTests, w, c| a.tests(w, c)))
            .on_action(
                cx.listener(|a, _: &ReplaceProject, w, c| a.ask_text(commands::Prompt::Find, w, c)),
            )
            .on_action(
                cx.listener(|this, _: &ToggleOpenCode, window, cx| this.oc_toggle(window, cx)),
            )
            .on_action(cx.listener(|this, _: &OpenCodeSelection, window, cx| {
                this.oc_attach(None, false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenCodeEdit, window, cx| {
                this.oc_attach(None, true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &NewOpenCode, window, cx| this.oc_new(window, cx)))
            .on_action(cx.listener(|this, _: &OpenProject, window, cx| {
                this.pick_folder(window, cx);
            }))
            .on_action(cx.listener(|this, _: &QuickOpen, window, cx| {
                this.toggle_quick_open(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ProjectSearch, window, cx| {
                this.show_project_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowProblems, _, cx| this.show_problems(cx)))
            .on_action(
                cx.listener(|this, _: &NextProblem, window, cx| {
                    this.next_problem(false, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &PrevProblem, window, cx| {
                    this.next_problem(true, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &RenameSymbol, window, cx| this.rename_dialog(window, cx)),
            )
            .on_action(cx.listener(|this, _: &FindReferences, window, cx| {
                this.run_command(intelligence::Command::References, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FormatFile, window, cx| {
                this.run_command(intelligence::Command::Format, window, cx)
            }))
            .on_action(cx.listener(|this, slot: &Shortcut, w, c| this.run_shortcut(slot.0, w, c)))
            .on_action(cx.listener(|this, _: &OpenSettings, w, c| this.open_settings(w, c)))
            .on_action(cx.listener(|this, _: &ZoomIn, _, c| this.zoom(1, c)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, c| this.zoom(-1, c)))
            .on_action(cx.listener(|this, _: &ZoomReset, _, c| this.zoom(0, c)))
            .on_action(cx.listener(|this, _: &SaveAll, window, cx| {
                this.request_action(ActionAfterSave::SaveAll, window, cx)
            }))
            .on_action(cx.listener(|this, _: &RenameFile, window, cx| {
                this.rename_selected(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SaveFile, window, cx| {
                this.save_active(window, cx);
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
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                this.toggle_sidebar(window, cx);
            }))
            .child(self.title_bar(cx))
            .child(content)
            .children(quick_open)
            .child(
                StatusBar::new()
                    .left(Label::new(self.status.clone()).truncate())
                    .when_some(self.active_editor(), |bar, editor| {
                        let syntax = editor.read(cx).language_name();
                        bar.right(
                            Button::new("syntax")
                                .xsmall()
                                .ghost()
                                .label(crate::languages::caption(&syntax))
                                .tooltip("Изменить подсветку синтаксиса")
                                .on_click(cx.listener(|a, _, w, c| a.pick_syntax(w, c))),
                        )
                    }),
            )
    }
}

/// `(root, optional file)` from the command line.
///
/// When omitted, the caller checks the session before showing the welcome screen.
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
            let client = LspClient::spawn_command(server.command)
                .map_err(|err| format!("не удалось запустить: {err}"))?;
            client.initialize_with_root_uri(&root_uri).map_err(|err| {
                let tail = client.stderr_tail(3).join(" | ");
                if tail.is_empty() {
                    format!("ошибка initialize: {err}")
                } else {
                    format!("ошибка initialize: {err}; stderr: {tail}")
                }
            })?;
            Ok((Arc::new(client), label))
        }
        ClientLaunch::Local { root, language } => {
            let Some(spec) = project::server_for(language) else {
                return Err("нет языкового сервера".to_string());
            };
            let label = spec.command.clone();
            let client = LspClient::spawn(&spec.command, &spec.args, &root)
                .map_err(|err| format!("не удалось запустить: {err}"))?;
            client.initialize(&root).map_err(|err| {
                let tail = client.stderr_tail(3).join(" | ");
                if tail.is_empty() {
                    format!("ошибка initialize: {err}")
                } else {
                    format!("ошибка initialize: {err}; stderr: {tail}")
                }
            })?;
            Ok((Arc::new(client), label))
        }
    }
}

fn diagnostics_signature<T: serde::Serialize>(value: &T) -> u64 {
    let serialized = serde_json::to_string(value).unwrap_or_default();
    let mut hasher = DefaultHasher::new();
    serialized.hash(&mut hasher);
    hasher.finish()
}

fn editor_diagnostics(text: &Rope, raw: Vec<lsp_types::Diagnostic>) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    for diagnostic in raw {
        let start = lsp_position_to_char(text, &diagnostic.range.start);
        let end = lsp_position_to_char(text, &diagnostic.range.end);
        let severity = match diagnostic.severity {
            Some(lsp_types::DiagnosticSeverity::ERROR) => DiagnosticSeverity::Error,
            Some(lsp_types::DiagnosticSeverity::WARNING) => DiagnosticSeverity::Warning,
            Some(lsp_types::DiagnosticSeverity::INFORMATION) => DiagnosticSeverity::Info,
            Some(lsp_types::DiagnosticSeverity::HINT) => DiagnosticSeverity::Hint,
            _ => DiagnosticSeverity::Warning,
        };
        diagnostics.push(Diagnostic::new(start..end, diagnostic.message).with_severity(severity));
    }
    diagnostics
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
        _ => match Language::from_path(path) {
            Language::Other => (IconName::File, cx.theme().muted_foreground),
            Language::Yaml
            | Language::Ini
            | Language::Toml
            | Language::GitIgnore
            | Language::Dockerfile
            | Language::GoMod
            | Language::Make
            | Language::CMake => (IconName::FileCog, cx.theme().blue),
            Language::GoSum => (IconName::FileLock, cx.theme().muted_foreground),
            Language::Json => (IconName::FileBraces, cx.theme().yellow),
            Language::PowerShell | Language::Bash => (IconName::FileTerminal, cx.theme().green),
            _ => (IconName::FileCode, cx.theme().cyan),
        },
    }
}

#[derive(Clone)]
struct DraggedTab(u64, String);
impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(cx.theme().secondary)
            .child(self.1.clone())
    }
}
#[cfg(test)]
pub(super) mod tests {
    use std::{fs, path::PathBuf};

    pub(super) fn temp_dir(tag: &str) -> PathBuf {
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
}
