//! The GPUI application view: an editor pane wired to a language server and,
//! optionally, an AI model.

use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use gpui_kit::component::{
    ActiveTheme,
    highlighter::{Diagnostic, DiagnosticSeverity},
    input::{Editor, EditorState, InputEvent, Position, TabSize},
    label::Label,
    status_bar::StatusBar,
    v_flex,
};
use gpui_kit::*;
use ide_core::{
    ai::{AiConfig, LanguageModel, build_model},
    lsp::LspClient,
    project::{self, Language},
};

use crate::languages::highlighter_for;

pub struct IdeApp {
    editor: Entity<EditorState>,
    uri: String,
    client: Option<Arc<LspClient>>,
    version: i64,
    status: String,
    last_diagnostics: u64,
    _subscriptions: Vec<Subscription>,
}

impl IdeApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let root = std::env::args()
            .nth(1)
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let root = std::fs::canonicalize(&root).unwrap_or(root);

        let file = std::env::args()
            .nth(2)
            .map(PathBuf::from)
            .or_else(|| find_source_file(&root))
            .unwrap_or_else(|| root.join("untitled.go"));

        let language = Language::from_path(&file);
        let text = read_file_or_placeholder(&file, language);
        let uri = url::Url::from_file_path(&file)
            .map(|url| url.to_string())
            .unwrap_or_else(|_| format!("file://{}", file.display()));

        let highlighter = highlighter_for(language);
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(highlighter.name().to_string())
                .line_number(true)
                .indent_guides(true)
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: language == Language::Go,
                })
                .soft_wrap(false)
                .default_value(text.clone())
                .placeholder("Open a .go or .php file")
        });

        // Bring up the language server synchronously at startup. Fine for a
        // spike; production should do this off the UI thread and update the
        // providers when the handshake completes.
        let server_spec = project::server_for(language);
        let mut server_label = server_spec
            .as_ref()
            .map(|spec| spec.command.clone())
            .unwrap_or_else(|| "no language server".to_string());

        let client = server_spec.as_ref().and_then(|spec| {
            match LspClient::spawn(&spec.command, &spec.args, &root) {
                Ok(client) => match client.initialize(&root) {
                    Ok(_) => {
                        if let Err(err) = client.did_open(&uri, &spec.language_id, &text) {
                            eprintln!("[ide] didOpen failed: {err}");
                        }
                        Some(Arc::new(client))
                    }
                    Err(err) => {
                        eprintln!("[ide] initialize failed for {}: {err}", spec.command);
                        server_label = format!("{} (failed)", spec.command);
                        None
                    }
                },
                Err(err) => {
                    eprintln!("[ide] failed to spawn {}: {err}", spec.command);
                    server_label = format!("{} (failed)", spec.command);
                    None
                }
            }
        });

        let model: Option<Arc<dyn LanguageModel>> = if ai_enabled() {
            let model: Box<dyn LanguageModel> = build_model(&AiConfig::from_env());
            Some(Arc::from(model))
        } else {
            None
        };

        if let Some(client) = client.clone() {
            let providers = crate::providers::LspProviders {
                client,
                uri: uri.clone(),
                language_id: language.language_id().to_string(),
                model: model.clone(),
            };

            editor.update(cx, |state, cx| {
                let providers = Rc::new(providers);
                state.lsp_mut().completion_provider = Some(providers.clone());
                state.lsp_mut().hover_provider = Some(providers.clone());
                state.lsp_mut().definition_provider = Some(providers);
                cx.notify();
            });
        }

        let focus_handle = editor.focus_handle(cx);
        window.defer(cx, move |window, cx| {
            focus_handle.focus(window, cx);
        });

        let _subscriptions = vec![cx.subscribe(&editor, |this, _editor, _: &InputEvent, cx| {
            this.on_edit(cx);
        })];

        let status = format!(
            "{}  ·  {}  ·  {}  ·  AI: {}",
            file.display(),
            language.language_id(),
            server_label,
            if model.is_some() { "on" } else { "off" }
        );

        Self {
            editor,
            uri,
            client,
            version: 1,
            status,
            last_diagnostics: 0,
            _subscriptions,
        }
    }

    fn on_edit(&mut self, cx: &mut Context<Self>) {
        let Some(client) = &self.client else {
            return;
        };
        let text = self.editor.read(cx).text().to_string();
        self.version += 1;
        if let Err(err) = client.did_change(&self.uri, self.version, &text) {
            eprintln!("[ide] didChange failed: {err}");
        }
    }

    fn sync_diagnostics(&mut self, cx: &mut Context<Self>) {
        let Some(client) = &self.client else {
            return;
        };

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
}

impl Render for IdeApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_diagnostics(cx);

        v_flex()
            .size_full()
            .child(
                Editor::new(&self.editor)
                    .h(relative(1.))
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(cx.theme().mono_font_size)
                    .into_any_element(),
            )
            .child(StatusBar::new().left(Label::new(self.status.clone())))
    }
}

fn ai_enabled() -> bool {
    ["IDE_AI_MODEL", "IDE_AI_BASE_URL", "IDE_AI_API_KEY"]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
}

fn find_source_file(root: &Path) -> Option<PathBuf> {
    fn walk(dir: &Path, depth: usize, found: &mut Option<PathBuf>) {
        if depth > 4 || found.is_some() {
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
                walk(&path, depth + 1, found);
            } else if matches!(Language::from_path(&path), Language::Go | Language::Php) {
                *found = Some(path);
                return;
            }
        }
    }

    let mut found = None;
    walk(root, 0, &mut found);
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
