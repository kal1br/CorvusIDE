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
    time::Duration,
};

use corvus_core::{
    ai::{AiConfig, LanguageModel, build_model},
    lsp::{LspClient, SyncKind, TextChange},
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
    menu::AppMenuBar,
    status_bar::StatusBar,
    tooltip::Tooltip,
    tree::{Tree, TreeEvent, TreeState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::languages::highlighter_for;
use crate::terminal::{HEADER_HEIGHT, TerminalLaunch, TerminalState};
use crate::workspace::{self, WslDistro};

use gpui_kit::component::Disableable;
mod agent;
mod changes;
mod commands;
mod database;
mod debugger;
mod editor_tools;
mod edits;
mod files;
mod intelligence;
mod opencode;
mod panels;
mod php_format;
mod recovery;
pub(crate) use recovery::install_panic_log;
mod saving;
mod session;
mod snapshot;
use saving::ActionAfterSave;

actions!(
    ide,
    [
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
    menu_bar: Entity<AppMenuBar>,
    tree: Entity<TreeState>,
    root: Option<PathBuf>,
    expanded: HashSet<PathBuf>,
    path_map: Option<workspace::WslPathMap>,
    buffers: Vec<Buffer>,
    active: Option<u64>,
    next_buffer_id: u64,
    prompt_pending: bool,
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
        let root = root.or_else(|| preferences.last_root());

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

        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() && this.root.is_some() && !this.prompt_pending {
                this.refresh_files(cx);
                this.git_refresh(cx);
            }
        });
        Self::watch_diagnostics(cx);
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
            menu_bar,
            tree,
            root: None,
            expanded: HashSet::new(),
            path_map: None,
            buffers: Vec::new(),
            active: None,
            next_buffer_id: 0,
            prompt_pending: false,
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
        self.client_restarts.clear();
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

    /// Activity-bar click: collapse the container when the requested view is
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
                        .unwrap_or_else(|| fs::read_to_string(&file));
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
        let language = Language::from_path(&file);
        let uri = self.uri_for(&file);

        let client = if uri.is_empty() || !language.has_language_server() {
            None
        } else {
            self.ensure_client(language, cx)
        };

        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(highlighter_for(language).name().to_string())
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
                Err(err) => eprintln!("[corvus] didOpen failed: {err}"),
            }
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
            saved_text: text.clone(),
            synced_text: text,
            opened,
            diagnostics: 0,
            _subscription: subscription,
        };
        if let Some(client) = client {
            self.attach_providers(&buffer, client, cx);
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
            self.clear_problems(language);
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
            laravel: self.laravel.clone(),
            cache: Default::default(),
            client,
            uri: buffer.uri.clone(),
            language_id: buffer.language.language_id().to_string(),
            model: self
                .model
                .clone()
                .filter(|_| !opencode::sensitive(&buffer.path)),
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

        buffer.editor.update(cx, |state, cx| {
            let lsp = state.lsp_mut();
            lsp.completion_provider = Some(providers.clone());
            lsp.hover_provider = Some(providers.clone());
            if buffer.language == Language::Go {
                lsp.inlay_hint_provider = Some(providers.clone());
            }
            lsp.code_action_providers = vec![Rc::new(changes::Actions::new(
                providers.clone(),
                buffer.path.clone(),
            ))];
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

        if self.buffers[index].opened
            && let Some(ClientSlot::Ready { client, .. }) =
                self.clients.get(&self.buffers[index].language)
        {
            let _ = client.did_close(&self.buffers[index].uri);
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
        let Some(buffer) = self.buffers.iter_mut().find(|b| b.id == id) else {
            return;
        };
        buffer.version += 1;
        let text = buffer.editor.read(cx).text();
        buffer.dirty = text != buffer.saved_text.as_str();
        self.recovery.changed = true;
        if buffer.opened
            && let Some(ClientSlot::Ready { client, .. }) = self.clients.get(&buffer.language)
        {
            let result = match client.sync_kind() {
                SyncKind::Incremental => {
                    let text = text.to_string();
                    let change = change_between(&buffer.synced_text, &text);
                    buffer.synced_text = text;
                    match change {
                        Some(change) => {
                            client.did_change_incremental(&buffer.uri, buffer.version, &[change])
                        }
                        None => Ok(()),
                    }
                }
                SyncKind::Full => client.did_change(&buffer.uri, buffer.version, &text.to_string()),
                SyncKind::None => Ok(()),
            };
            if let Err(err) = result {
                eprintln!("[corvus] didChange failed: {err}");
            }
        }
        self.mark_changes(id, false, cx);
        if self.active == Some(id) {
            self.refresh_status();
        }
        self.tools.edit_us = start.elapsed().as_micros();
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

        let title_bar = TitleBar::new().on_close_window(cx.listener(|this, _, window, cx| {
            this.request_action(ActionAfterSave::Quit, window, cx);
        }));
        title_bar.child(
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
                        .w(px(216.))
                        .flex_shrink_0()
                        .child(self.menu_bar.clone()),
                )
                .child(self.recent_button(cx))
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
                .child(self.settings_button(cx))
                .child(
                    Button::new("title-save")
                        .icon(IconName::Save)
                        .ghost()
                        .small()
                        .tooltip("Сохранить (Ctrl+S)")
                        .on_click(cx.listener(|this, _, window, cx| this.save_active(window, cx))),
                ),
        )
    }

    /// File tabs live inside the editor pane, directly above the code, like in
    /// VS Code and PHPStorm. The active tab shares the editor background and
    /// carries a thin accent line along its top edge.
    fn editor_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let active = self.active;
        let mut ordered = self.buffers.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|b| !self.tools.pinned.contains(&b.id));
        let tabs = ordered
            .into_iter()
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
        let mut sidebar = v_flex().w_full().h_full().bg(cx.theme().sidebar).child(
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

    /// The narrow icon strip left of the view container, VS Code style.
    fn activity_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let files_active = self.sidebar_visible && self.sidebar_view == SidebarView::Files;
        let search_active = self.sidebar_visible && self.sidebar_view == SidebarView::Search;

        v_flex()
            .w(px(panels::ACTIVITY_WIDTH))
            .h_full()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .py_2()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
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
                    IconName::Code,
                    self.sidebar_visible && self.sidebar_view == SidebarView::Debug,
                    cx,
                )
                .id("activity-debug")
                .tooltip(|w, c| Tooltip::new("Отладка · F5").build(w, c))
                .on_click(
                    cx.listener(|a, _, w, c| a.toggle_sidebar_view(SidebarView::Debug, w, c)),
                ),
            )
            .child(
                self.activity_item(
                    IconName::FileCog,
                    self.sidebar_visible && self.sidebar_view == SidebarView::Database,
                    cx,
                )
                .id("activity-db")
                .tooltip(|w, c| Tooltip::new("База данных · SQLite").build(w, c))
                .on_click(
                    cx.listener(|a, _, w, c| a.toggle_sidebar_view(SidebarView::Database, w, c)),
                ),
            )
            .child(
                self.activity_item(IconName::Search, search_active, cx)
                    .id("activity-search")
                    .tooltip(|window, cx| Tooltip::new("Поиск (Ctrl+Shift+F)").build(window, cx))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_sidebar_view(SidebarView::Search, window, cx)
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
            .child(
                self.activity_item(
                    IconName::TriangleAlert,
                    self.sidebar_visible && self.sidebar_view == SidebarView::Problems,
                    cx,
                )
                .id("activity-problems")
                .tooltip(|window, cx| Tooltip::new("Проблемы (Ctrl+Shift+M)").build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_sidebar_view(SidebarView::Problems, window, cx)
                })),
            )
            .child(
                self.activity_item(
                    IconName::ListTree,
                    self.sidebar_visible && self.sidebar_view == SidebarView::References,
                    cx,
                )
                .id("activity-references")
                .tooltip(|window, cx| Tooltip::new("Использования (Shift+F12)").build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_sidebar_view(SidebarView::References, window, cx)
                })),
            )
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let layout = self.panel_layout(window);
        let terminal = self.terminal_visible.then(|| {
            if let Some(term) = &self.terminal
                && term.read(cx).panel_height != layout.terminal
            {
                term.update(cx, |term, cx| {
                    term.panel_height = layout.terminal;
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

            let mut main = h_flex().flex_1().min_h(px(0.)).child(self.activity_bar(cx));
            if self.sidebar_visible {
                let sidebar = self.view_container(cx);
                main = main.child(self.resizable_panel(self.left_panel(), layout, sidebar, cx));
            }
            main.child(
                v_flex()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .child(self.editor_tabs(cx))
                    .children(if db { None } else { self.breadcrumb(cx) })
                    .child(if db { pane } else { self.with_split(pane, cx) }),
            )
            .children(
                self.oc_panel(layout.chat, cx)
                    .map(|chat| self.resizable_panel(panels::Panel::Chat, layout, chat, cx)),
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
            .children(terminal)
            .children(quick_open)
            .child(StatusBar::new().left(Label::new(
                if self.changes.branch.is_empty() || self.changes.branch == "Git недоступен"
                {
                    self.status.clone()
                } else {
                    format!("⑂  {}    ·    {}", self.changes.branch, self.status)
                },
            )))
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
    let url = url::Url::parse(value).ok()?;
    if let Some(map) = map
        && url.scheme() == "file"
        && url.host_str().is_none()
    {
        let path = percent_encoding::percent_decode_str(url.path())
            .decode_utf8()
            .ok()?;
        return Some(map.windows_path(&path));
    }
    url.to_file_path().ok()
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

/// Split a quick-open path into `(text, matched, is_file_name)` runs so the
/// directory can be muted, the file name brightened and matched characters
/// highlighted without a text-span API.
fn path_runs(path: &str, positions: &[usize]) -> Vec<(String, bool, bool)> {
    let chars: Vec<char> = path.chars().collect();
    let name_start = chars
        .iter()
        .rposition(|ch| *ch == '/')
        .map_or(0, |index| index + 1);

    let mut runs: Vec<(String, bool, bool)> = Vec::new();
    for (index, ch) in chars.iter().enumerate() {
        let matched = positions.contains(&index);
        let is_name = index >= name_start;
        match runs.last_mut() {
            Some((text, run_matched, run_name))
                if *run_matched == matched && *run_name == is_name =>
            {
                text.push(*ch);
            }
            _ => runs.push((ch.to_string(), matched, is_name)),
        }
    }
    runs
}

/// Group flat hits by file, preserving the order of first appearance.
fn group_hits(results: &[Hit]) -> Vec<(String, Vec<usize>)> {
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (index, hit) in results.iter().enumerate() {
        match groups.iter_mut().find(|(path, _)| *path == hit.path) {
            Some((_, indices)) => indices.push(index),
            None => groups.push((hit.path.clone(), vec![index])),
        }
    }
    groups
}

/// Child index (file headers included) of the selected result, for scrolling.
fn search_child_index(results: &[Hit], selected: usize) -> usize {
    let mut child = 0;
    for (_, indices) in group_hits(results) {
        child += 1; // file header
        if let Some(position) = indices.iter().position(|index| *index == selected) {
            return child + position;
        }
        child += indices.len();
    }
    0
}

/// Russian label for the number of results: 1 результат, 2–4 результата,
/// 5+ результатов (11–14 — результатов).
fn results_label(count: usize) -> String {
    let last_two = count % 100;
    let last = count % 10;
    let word = if (11..=14).contains(&last_two) {
        "результатов"
    } else {
        match last {
            1 => "результат",
            2..=4 => "результата",
            _ => "результатов",
        }
    };
    format!("{count} {word}")
}

/// Split a result line into `(text, matched)` runs so the match can be
/// highlighted without a text-span API.
fn highlight_runs(
    text: &str,
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
) -> Vec<(String, bool)> {
    let Some((start, end)) = project_search::find_match(text, query, case_sensitive, whole_word)
    else {
        return vec![(text.to_string(), false)];
    };

    let mut runs = Vec::new();
    if start > 0 {
        runs.push((text[..start].to_string(), false));
    }
    runs.push((text[start..end].to_string(), true));
    if end < text.len() {
        runs.push((text[end..].to_string(), false));
    }
    runs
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
    use super::{
        Rope, change_between, group_hits, highlight_runs, lsp_position_to_char, path_runs,
        results_label, search_child_index, write_atomic,
    };
    use corvus_core::project_search::Hit;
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
    fn splits_path_runs_for_highlighting() {
        let runs = path_runs("src/app.rs", &[4, 5, 6]);
        assert_eq!(
            runs,
            vec![
                ("src/".to_string(), false, false),
                ("app".to_string(), true, true),
                (".rs".to_string(), false, true),
            ]
        );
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

    fn hit(path: &str, line: u32) -> Hit {
        Hit {
            path: path.to_string(),
            line,
            column: 1,
            text: String::new(),
        }
    }

    #[test]
    fn groups_hits_by_file_and_counts_headers_for_scrolling() {
        let results = vec![hit("src/a.rs", 1), hit("src/b.rs", 2), hit("src/a.rs", 3)];

        let groups = group_hits(&results);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, "src/a.rs");
        assert_eq!(groups[0].1, vec![0, 2]);
        assert_eq!(groups[1].1, vec![1]);

        // Children: header(a), hit0, hit2, header(b), hit1.
        assert_eq!(search_child_index(&results, 0), 1);
        assert_eq!(search_child_index(&results, 2), 2);
        assert_eq!(search_child_index(&results, 1), 4);
    }

    #[test]
    fn highlights_the_matched_run_case_insensitively() {
        let runs = highlight_runs("let Needle = 1;", "needle", false, false);
        assert_eq!(
            runs,
            vec![
                ("let ".to_string(), false),
                ("Needle".to_string(), true),
                (" = 1;".to_string(), false),
            ]
        );
        assert_eq!(
            highlight_runs("nothing here", "needle", false, false),
            vec![("nothing here".to_string(), false)]
        );
    }

    #[test]
    fn pluralises_result_counts() {
        for (count, expected) in [
            (0usize, "0 результатов"),
            (1, "1 результат"),
            (2, "2 результата"),
            (4, "4 результата"),
            (5, "5 результатов"),
            (11, "11 результатов"),
            (12, "12 результатов"),
            (14, "14 результатов"),
            (21, "21 результат"),
            (22, "22 результата"),
            (25, "25 результатов"),
            (101, "101 результат"),
            (111, "111 результатов"),
        ] {
            assert_eq!(results_label(count), expected);
        }
    }
}
