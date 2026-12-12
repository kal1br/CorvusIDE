//! The GPUI application view: a project sidebar, an editor pane wired to a
//! language server and, optionally, an AI model.

use std::{
    collections::{HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use corvus_core::{
    ai::{AiConfig, LanguageModel, build_model},
    lsp::LspClient,
    project::{self, Language},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme, Icon, Sizable,
    button::Button,
    h_flex,
    highlighter::{Diagnostic, DiagnosticSeverity},
    input::{Editor, EditorState, InputEvent, Position, TabSize},
    label::Label,
    list::ListItem,
    menu::AppMenuBar,
    status_bar::StatusBar,
    tree::{Tree, TreeEvent, TreeState},
    v_flex,
};
use gpui_kit::*;

use crate::languages::highlighter_for;
use crate::workspace::{self, WslDistro};

actions!(ide, [OpenProject]);

pub struct IdeApp {
    menu_bar: Entity<AppMenuBar>,
    editor: Entity<EditorState>,
    tree: Entity<TreeState>,
    root: Option<PathBuf>,
    expanded: HashSet<PathBuf>,
    path_map: Option<workspace::WslPathMap>,
    current_file: Option<PathBuf>,
    uri: String,
    language: Language,
    client: Option<Arc<LspClient>>,
    model: Option<Arc<dyn LanguageModel>>,
    version: i64,
    status: String,
    last_diagnostics: u64,
    wsl: Option<Vec<WslDistro>>,
    wsl_loading: bool,
    _subscriptions: Vec<Subscription>,
}

impl IdeApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (root, file) = initial_target();

        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(highlighter_for(Language::Other).name().to_string())
                .line_number(true)
                .indent_guides(true)
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                })
                .soft_wrap(false)
                .default_value("")
                .placeholder("Откройте файл в дереве слева")
        });
        let tree = cx.new(|cx| TreeState::new(cx));
        let menu_bar = AppMenuBar::new(cx);

        let model: Option<Arc<dyn LanguageModel>> = if ai_enabled() {
            let model: Box<dyn LanguageModel> = build_model(&AiConfig::from_env());
            Some(Arc::from(model))
        } else {
            None
        };

        let editor_subscription = cx.subscribe(&editor, |this, _editor, _: &InputEvent, cx| {
            this.on_edit(cx);
        });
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

        let focus_handle = editor.focus_handle(cx);
        window.defer(cx, move |window, cx| {
            focus_handle.focus(window, cx);
        });

        let mut app = Self {
            menu_bar,
            editor,
            tree,
            root: None,
            expanded: HashSet::new(),
            path_map: None,
            current_file: None,
            uri: String::new(),
            language: Language::Other,
            client: None,
            model,
            version: 1,
            status: "Проект не открыт".to_string(),
            last_diagnostics: 0,
            wsl: None,
            wsl_loading: false,
            _subscriptions: vec![editor_subscription, tree_subscription],
        };

        if let Some(root) = root {
            app.open_project(root, file, window, cx);
        }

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
        let root = workspace::normalize_root(root);
        self.root = Some(root.clone());
        self.path_map = workspace::WslPathMap::from_unc(&root);
        self.client = None;
        self.clear_providers(cx);
        self.expanded.clear();
        self.expanded.insert(root.clone());
        self.rebuild_tree(cx);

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
            self.current_file = None;
            self.uri.clear();
            self.client = None;
            self.language = Language::Other;
            self.clear_providers(cx);
            self.editor.update(cx, |state, cx| {
                state.set_value("", window, cx);
                state.set_highlighter(highlighter_for(Language::Other).name().to_string(), cx);
            });
            self.status = format!("{}  ·  файл не открыт", root.display());
            cx.notify();
        }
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
        let language = Language::from_path(&file);
        let text = read_file_or_placeholder(&file, language);

        self.editor.update(cx, |state, cx| {
            state.set_value(text.clone(), window, cx);
            state.set_highlighter(highlighter_for(language).name().to_string(), cx);
        });

        self.uri = if let Some(map) = &self.path_map {
            map.unix_path(&file)
                .map(|unix| map.unix_uri(&unix))
                .unwrap_or_default()
        } else {
            url::Url::from_file_path(&file)
                .map(|url| url.to_string())
                .unwrap_or_else(|_| format!("file://{}", file.display()))
        };
        self.current_file = Some(file.clone());
        self.language = language;
        self.version = 1;
        self.last_diagnostics = 0;

        self.start_lsp(&file, &text, language, cx);
        cx.notify();
    }

    fn start_lsp(&mut self, file: &Path, text: &str, language: Language, cx: &mut Context<Self>) {
        // Replacing the client drops the previous language-server process.
        self.client = None;
        let mut label = "нет языкового сервера".to_string();

        if let Some(map) = self.path_map.clone() {
            // The server runs inside WSL, so it needs Linux paths and URIs.
            let unix_root = self.root.as_deref().and_then(|root| map.unix_path(root));
            let unix_file = map.unix_path(file);
            match (unix_root, unix_file) {
                (Some(unix_root), Some(unix_file)) => {
                    let unix_uri = map.unix_uri(&unix_file);
                    self.uri = unix_uri.clone();
                    match workspace::wsl_server(&map, &unix_root, language) {
                        Some(server) => {
                            let server_label = server.label.clone();
                            match LspClient::spawn_command(server.command) {
                                Ok(client) => {
                                    let root_uri = map.unix_uri(&unix_root);
                                    match client.initialize_with_root_uri(&root_uri) {
                                        Ok(_) => {
                                            if let Err(err) = client.did_open(
                                                &unix_uri,
                                                language.language_id(),
                                                text,
                                            ) {
                                                eprintln!("[corvus] didOpen failed: {err}");
                                            }
                                            self.client = Some(Arc::new(client));
                                            label = server_label;
                                        }
                                        Err(err) => {
                                            eprintln!(
                                                "[corvus] WSL initialize failed for {}: {err}",
                                                server_label
                                            );
                                            label = format!("{server_label} (ошибка)");
                                        }
                                    }
                                }
                                Err(err) => {
                                    eprintln!("[corvus] failed to spawn WSL server: {err}");
                                    label = format!("{server_label} (ошибка)");
                                }
                            }
                        }
                        None => {
                            label = format!("WSL: {} не найден", workspace::server_name(language));
                        }
                    }
                }
                _ => {
                    label = "WSL: не удалось сопоставить путь".to_string();
                }
            }
        } else if let (Some(spec), Some(root)) = (project::server_for(language), self.root.clone())
        {
            match LspClient::spawn(&spec.command, &spec.args, &root) {
                Ok(client) => match client.initialize(&root) {
                    Ok(_) => {
                        if let Err(err) = client.did_open(&self.uri, &spec.language_id, text) {
                            eprintln!("[corvus] didOpen failed: {err}");
                        }
                        self.client = Some(Arc::new(client));
                        label = spec.command;
                    }
                    Err(err) => {
                        eprintln!("[corvus] initialize failed for {}: {err}", spec.command);
                        label = format!("{} (ошибка)", spec.command);
                    }
                },
                Err(err) => {
                    eprintln!("[corvus] failed to spawn {}: {err}", spec.command);
                    label = format!("{} (ошибка)", spec.command);
                }
            }
        }

        if let Some(client) = self.client.clone() {
            let providers = Rc::new(crate::providers::LspProviders {
                client,
                uri: self.uri.clone(),
                language_id: language.language_id().to_string(),
                model: self.model.clone(),
                path_map: self.path_map.clone(),
            });
            self.editor.update(cx, |state, _cx| {
                let lsp = state.lsp_mut();
                lsp.completion_provider = Some(providers.clone());
                lsp.hover_provider = Some(providers.clone());
                lsp.definition_provider = Some(providers);
            });
        } else {
            self.clear_providers(cx);
        }

        self.status = format!(
            "{}  ·  {}  ·  {}  ·  AI: {}",
            file.display(),
            language.language_id(),
            label,
            if self.model.is_some() {
                "вкл"
            } else {
                "выкл"
            }
        );
    }

    fn clear_providers(&mut self, cx: &mut Context<Self>) {
        self.editor.update(cx, |state, _cx| {
            let lsp = state.lsp_mut();
            lsp.completion_provider = None;
            lsp.hover_provider = None;
            lsp.definition_provider = None;
        });
    }

    fn on_edit(&mut self, cx: &mut Context<Self>) {
        let Some(client) = &self.client else {
            return;
        };
        if self.uri.is_empty() {
            return;
        }
        let text = self.editor.read(cx).text().to_string();
        self.version += 1;
        if let Err(err) = client.did_change(&self.uri, self.version, &text) {
            eprintln!("[corvus] didChange failed: {err}");
        }
    }

    fn sync_diagnostics(&mut self, cx: &mut Context<Self>) {
        let Some(client) = &self.client else {
            return;
        };
        if self.uri.is_empty() {
            return;
        }

        let raw = client.diagnostics(&self.uri);
        let signature = {
            let serialized = serde_json::to_string(&raw).unwrap_or_default();
            let mut hasher = DefaultHasher::new();
            serialized.hash(&mut hasher);
            hasher.finish()
        };
        if signature == self.last_diagnostics {
            return;
        }
        self.last_diagnostics = signature;

        let mut diagnostics = Vec::new();
        for value in raw {
            let Ok(diagnostic) = serde_json::from_value::<lsp_types::Diagnostic>(value) else {
                continue;
            };

            let start = Position::new(
                diagnostic.range.start.line,
                diagnostic.range.start.character,
            );
            let end = Position::new(diagnostic.range.end.line, diagnostic.range.end.character);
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

        self.editor.update(cx, |state, cx| {
            if let Some(set) = state.diagnostics_mut() {
                set.clear();
                set.extend(diagnostics);
            }
            cx.notify();
        });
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

        v_flex()
            .w(px(280.))
            .h_full()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                div().px_3().py_2().child(
                    Label::new("ПРОЕКТ")
                        .text_xs()
                        .text_color(cx.theme().muted_foreground),
                ),
            )
            .child(div().flex_1().min_h(px(0.)).child(tree_view))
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
        self.sync_diagnostics(cx);

        let toolbar = h_flex()
            .h(px(44.))
            .px_3()
            .gap_2()
            .items_center()
            .bg(cx.theme().background)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Icon::new(IconName::FolderRoot)
                    .with_size(px(16.))
                    .text_color(cx.theme().yellow),
            )
            .child(
                div().flex_1().min_w(px(0.)).child(
                    Label::new(
                        self.root
                            .as_ref()
                            .map(|root| root.display().to_string())
                            .unwrap_or_else(|| "Проект не открыт".to_string()),
                    )
                    .text_sm()
                    .truncate(),
                ),
            )
            .child(
                Button::new("open-folder")
                    .label("Открыть папку…")
                    .on_click(cx.listener(|this, _, window, cx| this.pick_folder(window, cx))),
            )
            .children(self.wsl_buttons(cx));

        let content: AnyElement = if self.root.is_some() {
            h_flex()
                .flex_1()
                .min_h(px(0.))
                .child(self.sidebar(cx))
                .child(
                    div().flex_1().min_w(px(0.)).h_full().child(
                        Editor::new(&self.editor)
                            .h(relative(1.))
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(cx.theme().mono_font_size)
                            .into_any_element(),
                    ),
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
            .child(
                div()
                    .h(px(28.))
                    .w_full()
                    .bg(cx.theme().title_bar)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(self.menu_bar.clone()),
            )
            .child(toolbar)
            .child(content)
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

fn file_icon(path: &Path, cx: &App) -> (IconName, Hsla) {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    match extension.as_str() {
        "go" => (IconName::Code, cx.theme().cyan),
        "php" | "phtml" => (IconName::FileCode, cx.theme().magenta),
        "rs" => (IconName::FileCode, cx.theme().yellow),
        "md" | "markdown" | "txt" | "rst" => (IconName::FileText, cx.theme().muted_foreground),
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
            } else if matches!(Language::from_path(&path), Language::Go | Language::Php) {
                *found = Some(path);
                return;
            }
        }
    }

    let mut found = None;
    walk(root, 0, max_depth, &mut found);
    found
}

fn read_file_or_placeholder(file: &Path, language: Language) -> String {
    if let Ok(text) = std::fs::read_to_string(file) {
        return text;
    }

    match language {
        Language::Go => {
            "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tfmt.Println(\"hello\")\n}\n".into()
        }
        Language::Php => "<?php\n\necho \"hello\";\n".into(),
        Language::Other => String::new(),
    }
}
