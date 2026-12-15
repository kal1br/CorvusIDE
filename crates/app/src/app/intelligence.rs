use super::{
    ClientSlot, IdeApp, Jump, Language, LspClient, Rope, SidebarView, TabSize,
    agent::Agent,
    edits::{self, Change, Document, Snapshot},
    lsp_short, target_path,
    workspace::WslPathMap,
};
use crate::providers::LspProviders;
use corvus_core::php::PhpEngine;
use gpui_kit::base::StyledExt as _;
use gpui_kit::{
    component::{
        ActiveTheme, Sizable, WindowExt,
        button::{Button, ButtonVariants},
        h_flex,
        input::{Input, InputState},
        label::Label,
        v_flex,
    },
    *,
};
use lsp_types::{
    CodeAction, Diagnostic, DiagnosticSeverity, Location, Position, Range, WorkspaceEdit,
};
use serde_json::{Value, json};
use std::{cell::Cell, collections::HashMap, fs, path::PathBuf, sync::Arc, time::Duration};

#[derive(Default)]
pub(super) struct Intelligence {
    undo_batch: Vec<Change>,
    problems: Vec<Row>,
    references: Vec<Row>,
    request: u64,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
    /// Short visible errors per language (status bar / problems panel / log).
    pub(super) lsp_errors: HashMap<Language, String>,
}

#[derive(Clone, Debug)]
struct Row {
    path: PathBuf,
    position: Position,
    message: String,
    severity: Option<DiagnosticSeverity>,
    language: Language,
}

pub(super) enum Command {
    References,
    Rename(String),
    Fix(WorkspaceEdit),
    Format,
    Imports,
    FixAll,
    CodeAction(CodeAction),
}

enum Response {
    References(Vec<Row>),
    Changes(edits::Prepared),
    Status(String),
}

struct ActionOutcome {
    edit: Option<WorkspaceEdit>,
    command_ran: bool,
    server_applied: bool,
}

fn workspace_edit_from_value(value: &Value) -> Option<WorkspaceEdit> {
    if !value.is_object() {
        return None;
    }
    let edit: WorkspaceEdit = serde_json::from_value(value.clone()).ok()?;
    edits::has_payload(&edit).then_some(edit)
}

fn identifier(text: &str, cursor: usize) -> &str {
    let delimiter = |ch: char| !ch.is_alphanumeric() && ch != '_';
    let start = text[..cursor].rfind(delimiter).map_or(0, |i| {
        i + text[i..].chars().next().map_or(0, char::len_utf8)
    });
    let end = text[cursor..]
        .find(delimiter)
        .map_or(text.len(), |i| cursor + i);
    &text[start..end]
}

fn php_problem_rows(path: &std::path::Path, diagnostics: &[Diagnostic]) -> Vec<Row> {
    diagnostics
        .iter()
        .map(|diagnostic| Row {
            path: path.to_path_buf(),
            position: diagnostic.range.start,
            message: diagnostic.message.clone(),
            severity: diagnostic.severity.or(Some(DiagnosticSeverity::WARNING)),
            language: Language::Php,
        })
        .collect()
}

fn references(
    locations: Vec<Location>,
    map: &Option<WslPathMap>,
    language: Language,
    open: HashMap<PathBuf, Snapshot>,
) -> Vec<Row> {
    let mut groups = std::collections::BTreeMap::new();
    for location in locations {
        if let Some(path) = target_path(map, &location.uri) {
            groups
                .entry(path)
                .or_insert_with(Vec::new)
                .push(location.range.start);
        }
    }
    let mut rows = Vec::new();
    for (path, mut positions) in groups {
        positions.sort_by_key(|p| (p.line, p.character));
        positions.dedup();
        let text = open.get(&path).map(|s| s.text.as_str());
        let disk = if text.is_none() {
            fs::read_to_string(&path).ok()
        } else {
            None
        };
        let lines: Vec<_> = text
            .or(disk.as_deref())
            .unwrap_or_default()
            .lines()
            .collect();
        for position in positions {
            let message = lines
                .get(position.line as usize)
                .unwrap_or(&"")
                .trim()
                .chars()
                .take(240)
                .collect();
            rows.push(Row {
                path: path.clone(),
                position,
                message,
                severity: None,
                language,
            });
        }
    }
    rows
}

#[derive(Clone)]
enum RequestBackend {
    Lsp(Arc<LspClient>),
    Php(Arc<PhpEngine>),
}

struct Request {
    backend: RequestBackend,
    command: Command,
    language: Language,
    uri: String,
    path: PathBuf,
    position: Position,
    tab: TabSize,
    map: Option<WslPathMap>,
    root: PathBuf,
    buffers: HashMap<PathBuf, (u64, i64, Rope)>,
    agent: Option<Agent>,
}

impl Request {
    fn lsp_error(&self, err: impl ToString) -> String {
        let message = err.to_string();
        format!("Ошибка LSP: {}", short_error(&message))
    }

    fn php_error(&self, err: impl ToString) -> String {
        format!("Ошибка PHP-движка: {}", short_error(&err.to_string()))
    }

    fn open_snapshots(&self) -> HashMap<PathBuf, Snapshot> {
        self.open_snapshots_for(None)
    }

    fn open_snapshots_for(
        &self,
        paths: Option<std::collections::HashSet<PathBuf>>,
    ) -> HashMap<PathBuf, Snapshot> {
        self.buffers
            .iter()
            .filter(|(path, _)| paths.as_ref().is_none_or(|paths| paths.contains(*path)))
            .map(|(path, (_, version, text))| {
                (
                    path.clone(),
                    Snapshot {
                        version: *version,
                        text: text.to_string(),
                    },
                )
            })
            .collect()
    }

    fn prepare(&self, edit: WorkspaceEdit) -> Result<edits::Prepared, String> {
        edits::prepare_workspace(
            &self.root,
            &self.map,
            edit,
            self.open_snapshots(),
            self.agent.as_ref(),
        )
    }

    fn full_range(&self) -> Range {
        let text = &self.buffers[&self.path].2;
        let end = LspProviders::position(text, text.len());
        Range::new(Position::new(0, 0), end)
    }

    fn fetch_actions(
        &self,
        client: &Arc<LspClient>,
        only: &str,
    ) -> Result<Vec<CodeAction>, String> {
        let text = &self.buffers[&self.path].2;
        let end = LspProviders::position(text, text.len());
        let reply = client
            .request_value(
                "textDocument/codeAction",
                json!({
                    "textDocument": {"uri": self.uri},
                    "range": {"start": {"line": 0, "character": 0}, "end": end},
                    "context": {"only": [only], "diagnostics": []}
                }),
            )
            .map_err(|err| self.lsp_error(err))?;
        Ok(reply
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|value| serde_json::from_value::<CodeAction>(value.clone()).ok())
            .filter(|action| action.disabled.is_none())
            .collect())
    }

    fn resolve_action(
        &self,
        client: &Arc<LspClient>,
        mut action: CodeAction,
    ) -> Result<CodeAction, String> {
        if action.edit.is_none() && action.command.is_none() && action.data.is_some() {
            let value = serde_json::to_value(&action)
                .map_err(|err| format!("Некорректное действие LSP: {err}"))?;
            let reply = client
                .resolve_code_action(&value)
                .map_err(|err| self.lsp_error(err))?;
            if reply.is_null() {
                return Err("Сервер не разрешил действие codeAction/resolve".into());
            }
            action = serde_json::from_value(reply)
                .map_err(|err| format!("Некорректный ответ codeAction/resolve: {err}"))?;
        }
        Ok(action)
    }

    fn run_action(
        &self,
        client: &Arc<LspClient>,
        action: CodeAction,
    ) -> Result<ActionOutcome, String> {
        let action = self.resolve_action(client, action)?;
        let mut outcome = ActionOutcome {
            edit: None,
            command_ran: false,
            server_applied: false,
        };
        if let Some(command) = &action.command {
            let before = client.apply_edit_generation();
            let reply = client
                .execute_command(&command.command, command.arguments.as_deref())
                .map_err(|err| self.lsp_error(err))?;
            outcome.command_ran = true;
            if client.apply_edit_generation() > before {
                outcome.server_applied = true;
            } else if let Some(edit) = workspace_edit_from_value(&reply) {
                outcome.edit = Some(edit);
            }
        }
        if !outcome.server_applied
            && let Some(edit) = action.edit
        {
            if outcome.edit.is_none() {
                outcome.edit = Some(edit);
            } else if let Some(previous) = outcome.edit.take() {
                outcome.edit = Some(
                    edits::merge_text_edits(&[previous.clone(), edit.clone()]).unwrap_or(previous),
                );
            }
        }
        Ok(outcome)
    }

    fn action_result(&self, outcome: ActionOutcome) -> Result<Response, String> {
        if let Some(edit) = outcome.edit {
            let prepared = self.prepare(edit)?;
            if prepared.is_empty() {
                return Ok(Response::Status(
                    if outcome.server_applied || outcome.command_ran {
                        "Правка применена сервером".into()
                    } else {
                        "Нет изменений".into()
                    },
                ));
            }
            return Ok(Response::Changes(prepared));
        }
        if outcome.server_applied {
            Ok(Response::Status("Правка применена сервером".into()))
        } else if outcome.command_ran {
            Ok(Response::Status("Команда выполнена".into()))
        } else {
            Err("Действие не содержит изменений".into())
        }
    }

    fn execute(self) -> Result<Response, String> {
        if let Command::Fix(edit) = &self.command {
            let prepared = self.prepare(edit.clone())?;
            return Ok(Response::Changes(prepared));
        }
        if self.language == Language::Php && matches!(&self.command, Command::Format) {
            let before = self.buffers[&self.path].2.to_string();
            let after = super::php_format::format(&self.map, &self.root, &before)?;
            let changes = if before == after {
                Vec::new()
            } else {
                vec![Change {
                    path: self.path.clone(),
                    before,
                    after,
                }]
            };
            return Ok(Response::Changes(edits::Prepared {
                changes,
                ops: Vec::new(),
            }));
        }
        match self.backend.clone() {
            RequestBackend::Lsp(client) => self.execute_lsp(&client),
            RequestBackend::Php(engine) => self.execute_php(&engine),
        }
    }

    fn execute_lsp(&self, client: &Arc<LspClient>) -> Result<Response, String> {
        let Self {
            command,
            language,
            uri,
            position: pos,
            tab,
            map,
            root,
            agent,
            ..
        } = self;
        if matches!(command, Command::Format) && !client.supports_formatting() {
            return Err("Сервер не поддерживает форматирование".into());
        }
        let reply = match command {
            Command::Fix(_) => unreachable!(),
            Command::CodeAction(action) => {
                let outcome = self.run_action(client, action.clone())?;
                return self.action_result(outcome);
            }
            Command::Imports => {
                let actions = self.fetch_actions(client, "source.organizeImports")?;
                if actions.is_empty() {
                    return Err("Сервер не предложил изменений импортов".into());
                }
                let chosen = actions
                    .iter()
                    .position(|action| {
                        action.kind.as_ref().is_some_and(|kind| {
                            kind.as_str() == "source.organizeImports"
                                || kind.as_str().starts_with("source.organizeImports.")
                        })
                    })
                    .unwrap_or(0);
                let Some(action) = actions.into_iter().nth(chosen) else {
                    return Err("Сервер не предложил изменений импортов".into());
                };
                let outcome = self.run_action(client, action)?;
                return self.action_result(outcome);
            }
            Command::FixAll => {
                let actions = self.fetch_actions(client, "source.fixAll")?;
                if actions.is_empty() {
                    return Err("Сервер не предложил исправлений".into());
                }
                let filtered: Vec<_> = actions
                    .iter()
                    .filter(|action| {
                        action.kind.as_ref().is_some_and(|kind| {
                            kind.as_str() == "source.fixAll"
                                || kind.as_str().starts_with("source.fixAll.")
                        })
                    })
                    .cloned()
                    .collect();
                let chosen = if filtered.is_empty() {
                    actions
                } else {
                    filtered
                };
                let mut edits_out = Vec::new();
                let mut command_ran = false;
                let mut server_applied = false;
                for action in chosen {
                    let outcome = self.run_action(client, action)?;
                    command_ran |= outcome.command_ran;
                    server_applied |= outcome.server_applied;
                    if let Some(edit) = outcome.edit {
                        edits_out.push(edit);
                    }
                }
                if !edits_out.is_empty() {
                    let edit = if edits_out.len() == 1 {
                        edits_out.pop().ok_or("Нет исправлений")?
                    } else {
                        edits::merge_text_edits(&edits_out)
                            .ok_or("Не удалось объединить несколько файловых исправлений")?
                    };
                    let prepared = self.prepare(edit)?;
                    if prepared.is_empty() {
                        return Ok(Response::Status(if server_applied || command_ran {
                            "Исправления применены сервером".into()
                        } else {
                            "Нет изменений".into()
                        }));
                    }
                    return Ok(Response::Changes(prepared));
                }
                if server_applied {
                    return Ok(Response::Status("Исправления применены сервером".into()));
                }
                if command_ran {
                    return Ok(Response::Status("Команда выполнена".into()));
                }
                return Err("Сервер не предложил исправлений".into());
            }
            Command::References => client.references(uri, pos.line, pos.character),
            Command::Rename(name) => client.rename(uri, pos.line, pos.character, name),
            Command::Format => client.formatting(uri, tab.tab_size, !tab.hard_tabs),
        }
        .map_err(|err| self.lsp_error(err))?;
        let invalid = |e: serde_json::Error| format!("Некорректный ответ LSP: {e}");
        match command {
            Command::Fix(_) | Command::CodeAction(_) | Command::Imports | Command::FixAll => {
                unreachable!()
            }
            Command::References => {
                let items = serde_json::from_value::<Option<Vec<Location>>>(reply)
                    .map_err(invalid)?
                    .unwrap_or_default();
                let open = self.open_snapshots_for(Some(
                    items
                        .iter()
                        .filter_map(|item| target_path(map, &item.uri))
                        .collect(),
                ));
                Ok(Response::References(references(
                    items, map, *language, open,
                )))
            }
            Command::Rename(_) => {
                let edit = serde_json::from_value::<Option<WorkspaceEdit>>(reply)
                    .map_err(invalid)?
                    .ok_or("Сервер не предложил переименование")?;
                edits::prepare_workspace(root, map, edit, self.open_snapshots(), agent.as_ref())
                    .map(Response::Changes)
            }
            Command::Format => {
                if reply.is_null() {
                    return Err("Сервер не предложил форматирование".into());
                }
                let docs = vec![Document {
                    uri: uri.parse().map_err(|_| "Некорректный URI")?,
                    version: None,
                    edits: serde_json::from_value(reply).map_err(invalid)?,
                }];
                let open = self.open_snapshots();
                edits::prepare(root, map, docs, open).map(|changes| {
                    Response::Changes(edits::Prepared {
                        changes,
                        ops: Vec::new(),
                    })
                })
            }
        }
    }

    fn execute_php(&self, engine: &Arc<PhpEngine>) -> Result<Response, String> {
        let language = self.language;
        let path = &self.path;
        let pos = self.position;
        match &self.command {
            Command::References => {
                let items = engine.references(path, pos, true);
                let open = self.open_snapshots_for(Some(
                    items
                        .iter()
                        .filter_map(|item| target_path(&self.map, &item.uri))
                        .collect(),
                ));
                Ok(Response::References(references(
                    items, &self.map, language, open,
                )))
            }
            Command::Rename(name) => {
                let edit = engine
                    .rename(path, pos, name)
                    .map_err(|err| self.php_error(err))?;
                edits::prepare_workspace(
                    &self.root,
                    &self.map,
                    edit,
                    self.open_snapshots(),
                    self.agent.as_ref(),
                )
                .map(Response::Changes)
            }
            Command::Format => unreachable!(),
            Command::Fix(_) => unreachable!(),
            Command::CodeAction(action) => {
                let edit = action
                    .edit
                    .clone()
                    .ok_or("Действие не содержит изменений")?;
                self.prepare(edit).map(Response::Changes)
            }
            Command::Imports => {
                let actions = engine.code_actions(path, self.full_range(), &[]);
                let action = pick_php_import_action(&actions)
                    .ok_or("PHP-движок не предложил изменений импортов")?;
                let edit = action.edit.ok_or("Действие не содержит изменений")?;
                self.prepare(edit).map(Response::Changes)
            }
            Command::FixAll => {
                let diagnostics = engine.diagnostics(path);
                let actions = engine.code_actions(path, self.full_range(), &diagnostics);
                let chosen = select_php_fix_all(&actions);
                if chosen.is_empty() {
                    return Err("PHP-движок не предложил исправлений".into());
                }
                let edits_out: Vec<WorkspaceEdit> = chosen
                    .into_iter()
                    .filter_map(|action| action.edit)
                    .collect();
                let edit = if edits_out.len() == 1 {
                    edits_out.into_iter().next().ok_or("Нет исправлений")?
                } else {
                    edits::merge_text_edits(&edits_out)
                        .ok_or("Не удалось объединить несколько файловых исправлений")?
                };
                let prepared = self.prepare(edit)?;
                if prepared.is_empty() {
                    return Ok(Response::Status("Нет изменений".into()));
                }
                Ok(Response::Changes(prepared))
            }
        }
    }
}

fn short_error(message: &str) -> String {
    message
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(240)
        .collect::<String>()
}

fn action_kind_matches(action: &CodeAction, expected: &str) -> bool {
    action.kind.as_ref().is_some_and(|kind| {
        let value = kind.as_str();
        value == expected || value.starts_with(&format!("{expected}."))
    })
}

fn pick_php_import_action(actions: &[CodeAction]) -> Option<CodeAction> {
    actions
        .iter()
        .find(|action| action_kind_matches(action, "source.organizeImports"))
        .or_else(|| {
            actions
                .iter()
                .find(|action| action.title == "Remove unused imports")
        })
        .filter(|action| action.edit.is_some())
        .cloned()
}

fn select_php_fix_all(actions: &[CodeAction]) -> Vec<CodeAction> {
    let source: Vec<CodeAction> = actions
        .iter()
        .filter(|action| {
            action_kind_matches(action, "source.fixAll")
                || action_kind_matches(action, "source.organizeImports")
        })
        .filter(|action| action.edit.is_some())
        .cloned()
        .collect();
    if !source.is_empty() {
        return source;
    }
    let mut chosen: Vec<CodeAction> = Vec::new();
    let mut used: Vec<(String, Range)> = Vec::new();
    for action in actions {
        let Some(edit) = &action.edit else {
            continue;
        };
        let Some(changes) = &edit.changes else {
            continue;
        };
        let ranges: Vec<(String, Range)> = changes
            .iter()
            .flat_map(|(uri, edits)| {
                edits
                    .iter()
                    .map(move |edit| (uri.as_str().to_string(), edit.range))
            })
            .collect();
        let conflict = ranges.iter().any(|(uri, range)| {
            used.iter().any(|(used_uri, used_range)| {
                used_uri == uri
                    && ((range.start < used_range.end && used_range.start < range.end)
                        || (range.start == range.end
                            && used_range.start == used_range.end
                            && range.start == used_range.start))
            })
        });
        if conflict {
            continue;
        }
        used.extend(ranges);
        chosen.push(action.clone());
    }
    chosen
}

impl IdeApp {
    pub(super) fn watch_diagnostics(window: &Window, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                loop {
                    smol::Timer::after(Duration::from_millis(350)).await;
                    if cx
                        .update(|window, cx| {
                            view.update(cx, |this, cx| {
                                this.reap_dead_clients(cx);
                                this.advance_client_retries(cx);
                                this.tick_client_stability();

                                // Drain live server stderr into lsp.log.
                                let ready: Vec<_> = this
                                    .clients
                                    .iter()
                                    .filter_map(|(&language, slot)| match slot {
                                        ClientSlot::Ready { client, label, .. } => {
                                            Some((language, client.clone(), label.clone()))
                                        }
                                        _ => None,
                                    })
                                    .collect();
                                for (_, client, label) in ready {
                                    for line in client.take_log_lines() {
                                        this.log_lsp("stderr", &format!("{label}: {line}"));
                                    }
                                }
                                this.poll_server_requests(window, cx);

                                let mut changed = false;
                                let mut waiting = false;
                                for (&language, slot) in &this.clients {
                                    match slot {
                                        ClientSlot::Starting {
                                            retry_at: Some(_), ..
                                        } => waiting = true,
                                        ClientSlot::Ready { client, .. } => {
                                            let Some(documents) = client.take_diagnostics_update()
                                            else {
                                                continue;
                                            };
                                            changed = true;
                                            this.intelligence
                                                .problems
                                                .retain(|row| row.language != language);
                                            for (uri, items) in documents {
                                                let Some(path) = uri.parse().ok().and_then(|uri| {
                                                    target_path(&this.path_map, &uri)
                                                }) else {
                                                    continue;
                                                };
                                                for item in items {
                                                    let Ok(d) =
                                                        serde_json::from_value::<Diagnostic>(item)
                                                    else {
                                                        continue;
                                                    };
                                                    this.intelligence.problems.push(Row {
                                                        path: path.clone(),
                                                        position: d.range.start,
                                                        message: d.message,
                                                        severity: d
                                                            .severity
                                                            .or(Some(DiagnosticSeverity::WARNING)),
                                                        language,
                                                    });
                                                }
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                if this.php.as_ref().is_some_and(|php| php.diagnostics_dirty) {
                                    let mut rows = Vec::new();
                                    if let Some(php) = &this.php {
                                        for buffer in &this.buffers {
                                            if buffer.language != Language::Php {
                                                continue;
                                            }
                                            if let Some(diagnostics) =
                                                php.cached_diagnostics(&buffer.path)
                                            {
                                                rows.extend(php_problem_rows(
                                                    &buffer.path,
                                                    diagnostics,
                                                ));
                                            }
                                        }
                                    }
                                    this.intelligence
                                        .problems
                                        .retain(|row| row.language != Language::Php);
                                    this.intelligence.problems.extend(rows);
                                    if let Some(php) = &mut this.php {
                                        php.diagnostics_dirty = false;
                                    }
                                    changed = true;
                                }
                                if changed {
                                    this.intelligence.problems.sort_by(|a, b| {
                                        (&a.path, a.position.line, a.position.character).cmp(&(
                                            &b.path,
                                            b.position.line,
                                            b.position.character,
                                        ))
                                    });
                                    this.intelligence.selected = None;
                                    this.sync_diagnostics(cx);
                                }
                                if waiting {
                                    this.refresh_status();
                                }
                                if changed || waiting {
                                    cx.notify();
                                }
                            })
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
    }

    fn buffer_snapshots(&self, cx: &App) -> HashMap<PathBuf, Snapshot> {
        self.buffers
            .iter()
            .map(|buffer| {
                (
                    buffer.path.clone(),
                    Snapshot {
                        version: buffer.version,
                        text: buffer.editor.read(cx).text().to_string(),
                    },
                )
            })
            .collect()
    }

    fn buffer_versions(&self) -> HashMap<PathBuf, (u64, i64)> {
        self.buffers
            .iter()
            .map(|buffer| (buffer.path.clone(), (buffer.id, buffer.version)))
            .collect()
    }

    fn poll_server_requests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let clients: Vec<(Language, Arc<LspClient>)> = self
            .clients
            .iter()
            .filter_map(|(&language, slot)| match slot {
                ClientSlot::Ready { client, .. } => Some((language, client.clone())),
                _ => None,
            })
            .collect();
        for (language, client) in clients {
            for request in client.take_server_requests() {
                if request.method == "workspace/applyEdit" {
                    self.handle_apply_edit(
                        language,
                        client.clone(),
                        request.id,
                        request.params,
                        window,
                        cx,
                    );
                } else {
                    let _ = client.respond_error(
                        request.id,
                        &format!("Метод {} не поддерживается", request.method),
                    );
                }
            }
        }
    }

    fn handle_apply_edit(
        &mut self,
        language: Language,
        client: Arc<LspClient>,
        request_id: i64,
        params: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit_value) = params.get("edit") else {
            self.fail_apply_edit(
                language,
                &client,
                request_id,
                "В запросе applyEdit нет параметра edit".into(),
                cx,
            );
            return;
        };
        let edit: WorkspaceEdit = match serde_json::from_value(edit_value.clone()) {
            Ok(edit) => edit,
            Err(err) => {
                self.fail_apply_edit(
                    language,
                    &client,
                    request_id,
                    format!("Некорректный WorkspaceEdit: {err}"),
                    cx,
                );
                return;
            }
        };
        let Some(root) = self.root.clone() else {
            self.fail_apply_edit(language, &client, request_id, "Проект не открыт".into(), cx);
            return;
        };
        let map = self.path_map.clone();
        let agent = self.agent.clone();
        let snapshots = self.buffer_snapshots(cx);
        let versions = self.buffer_versions();
        let generation = self.project_generation;
        let view = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = smol::unblock(move || {
                    edits::prepare_workspace(&root, &map, edit, snapshots, agent.as_ref())
                })
                .await;
                let _ = cx.update(|window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this.project_generation != generation {
                            let _ = client.respond(
                                request_id,
                                json!({"applied": false, "failureReason": "Проект сменился"}),
                            );
                            return;
                        }
                        match result {
                            Ok(prepared) => this.apply_prepared(
                                language,
                                prepared,
                                versions,
                                Some((client.clone(), request_id)),
                                window,
                                cx,
                            ),
                            Err(err) => {
                                this.fail_apply_edit(language, &client, request_id, err, cx)
                            }
                        }
                    });
                });
            })
            .detach();
    }

    fn fail_apply_edit(
        &mut self,
        language: Language,
        client: &Arc<LspClient>,
        request_id: i64,
        message: String,
        cx: &mut Context<Self>,
    ) {
        let message = lsp_short(&self.redact_lsp(&message), 200);
        self.log_lsp(
            "applyEdit",
            &format!("{}: {message}", self.client_name(language)),
        );
        self.intelligence
            .lsp_errors
            .insert(language, message.clone());
        let _ = client.respond(
            request_id,
            json!({"applied": false, "failureReason": message}),
        );
        self.status = format!("LSP applyEdit: {message}");
        cx.notify();
    }

    fn changes_stale(&self, changes: &[Change], versions: &HashMap<PathBuf, (u64, i64)>) -> bool {
        changes.iter().any(|change| {
            let now = self
                .buffers
                .iter()
                .find(|b| b.path == change.path)
                .map(|b| (b.id, b.version));
            now != versions.get(&change.path).copied()
        })
    }

    fn check_ops_safe(&self, ops: &[edits::FileOp]) -> Result<(), String> {
        for op in ops {
            match op {
                edits::FileOp::Delete { path, .. } => {
                    if self
                        .buffers
                        .iter()
                        .any(|b| b.path.starts_with(path) && b.dirty)
                    {
                        return Err(format!(
                            "Есть несохранённые изменения в удаляемом файле: {}",
                            path.display()
                        ));
                    }
                }
                edits::FileOp::Create {
                    path,
                    overwrite: true,
                    ..
                } => {
                    if self.buffers.iter().any(|b| b.path == *path && b.dirty) {
                        return Err(format!(
                            "Есть несохранённые изменения в перезаписываемом файле: {}",
                            path.display()
                        ));
                    }
                }
                edits::FileOp::Rename { from, to, .. } => {
                    if self
                        .buffers
                        .iter()
                        .any(|b| b.path.starts_with(to) && !b.path.starts_with(from))
                    {
                        return Err(format!(
                            "Новый путь уже открыт в редакторе: {}",
                            to.display()
                        ));
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn apply_prepared(
        &mut self,
        language: Language,
        prepared: edits::Prepared,
        versions: HashMap<PathBuf, (u64, i64)>,
        reply: Option<(Arc<LspClient>, i64)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let edits::Prepared { changes, ops } = prepared;
        let respond_error = |client: &Option<(Arc<LspClient>, i64)>, message: &str| {
            if let Some((client, id)) = client {
                let _ = client.respond(*id, json!({"applied": false, "failureReason": message}));
            }
        };
        if let Err(err) = self.check_ops_safe(&ops) {
            let message = lsp_short(&self.redact_lsp(&err), 200);
            respond_error(&reply, &message);
            self.status = format!("LSP: {message}");
            self.log_lsp(
                "error",
                &format!("{}: {message}", self.client_name(language)),
            );
            self.intelligence.lsp_errors.insert(language, message);
            cx.notify();
            return;
        }
        if self.changes_stale(&changes, &versions) {
            let message = "Файлы изменились. Повторите команду.";
            respond_error(&reply, message);
            self.status = message.into();
            cx.notify();
            return;
        }
        if ops.is_empty() {
            if changes.is_empty() && reply.is_none() {
                self.status = "Нет изменений".into();
                cx.notify();
                return;
            }
            self.apply_changes(changes, window, cx);
            if let Some((client, id)) = reply {
                let _ = client.respond(id, json!({"applied": true}));
            }
            cx.notify();
            return;
        }

        let Some(root) = self.root.clone() else {
            let message = "Проект не открыт";
            respond_error(&reply, message);
            self.status = message.into();
            cx.notify();
            return;
        };
        let view = cx.weak_entity();
        let generation = self.project_generation;
        let map = self.path_map.clone();
        let agent = self.agent.clone();
        let ops_ui = ops.clone();
        let ops_disk = ops;
        let ops_count = ops_ui.len();
        let changes_ui = changes;
        let change_count = changes_ui.len();
        let (reply_client, reply_id) = match reply {
            Some((client, id)) => (Some(client), Some(id)),
            None => (None, None),
        };
        let label = self.client_name(language);
        self.status = "Применение файловых операций LSP…".into();
        cx.notify();
        window
            .spawn(cx, async move |cx| {
                let result =
                    smol::unblock(move || edits::apply_ops(&root, &map, agent.as_ref(), &ops_disk))
                        .await;
                let _ = cx.update(|window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this.project_generation != generation {
                            if let (Some(client), Some(id)) =
                                (reply_client.as_ref(), reply_id)
                            {
                                let _ = client.respond(
                                    id,
                                    json!({"applied": false, "failureReason": "Проект сменился"}),
                                );
                            }
                            return;
                        }
                        match result {
                            Err(err) => {
                                let message = lsp_short(&this.redact_lsp(&err), 200);
                                if let (Some(client), Some(id)) =
                                    (reply_client.as_ref(), reply_id)
                                {
                                    let _ = client.respond(
                                        id,
                                        json!({"applied": false, "failureReason": message}),
                                    );
                                }
                                this.status = format!("Ошибка LSP: {message}");
                                this.log_lsp("error", &format!("{label}: {message}"));
                                this.intelligence
                                    .lsp_errors
                                    .insert(language, message);
                                cx.notify();
                            }
                            Ok(()) => {
                                this.apply_file_ops_ui(&ops_ui, window, cx);
                                let stale = this.changes_stale(&changes_ui, &versions);
                                if stale {
                                    if let (Some(client), Some(id)) =
                                        (reply_client.as_ref(), reply_id)
                                    {
                                        let _ = client.respond(
                                            id,
                                            json!({
                                                "applied": false,
                                                "failureReason": "Файлы изменились. Повторите команду."
                                            }),
                                        );
                                    }
                                    this.status =
                                        "Файлы изменились. Повторите команду.".into();
                                } else {
                                    if let (Some(client), Some(id)) =
                                        (reply_client.as_ref(), reply_id)
                                    {
                                        let _ = client.respond(id, json!({"applied": true}));
                                    }
                                    this.apply_changes(changes_ui, window, cx);
                                    this.status = match (change_count, ops_count) {
                                        (0, ops) => format!("Файловых операций LSP: {ops}"),
                                        (changes, ops) => format!(
                                            "Изменено файлов: {changes}  ·  файловых операций: {ops}  ·  Сохранить все: Ctrl+Shift+S"
                                        ),
                                    };
                                }
                                this.refresh_files(cx);
                                this.git_refresh(cx);
                                cx.notify();
                            }
                        }
                    });
                });
            })
            .detach();
    }

    pub(super) fn forget_locations(&mut self, path: &std::path::Path) {
        self.intelligence
            .problems
            .retain(|row| !row.path.starts_with(path));
        self.intelligence
            .references
            .retain(|row| !row.path.starts_with(path));
        self.intelligence.selected = None;
    }

    pub(super) fn clear_problems(&mut self, language: Language) {
        self.intelligence
            .problems
            .retain(|row| row.language != language);
        self.intelligence.selected = None;
    }

    pub(super) fn forget_php_problems(&mut self, path: &std::path::Path) {
        self.intelligence
            .problems
            .retain(|row| !(row.language == Language::Php && row.path == path));
        self.intelligence.selected = None;
    }

    pub(super) fn show_problems(&mut self, cx: &mut Context<Self>) {
        self.sidebar_view = SidebarView::Problems;
        self.sidebar_visible = true;
        cx.notify();
    }

    pub(super) fn next_problem(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.show_problems(cx);
        let count = self.intelligence.problems.len();
        if count == 0 {
            return;
        }
        let index = match (self.intelligence.selected, back) {
            (None, false) => 0,
            (None, true) => count - 1,
            (Some(i), true) => (i + count - 1) % count,
            (Some(i), false) => (i + 1) % count,
        };
        self.intelligence
            .scroll
            .scroll_to_item(index, ScrollStrategy::Center);
        self.goto_result(index, window, cx);
    }

    fn result_rows(&self) -> &[Row] {
        if self.sidebar_view == SidebarView::Problems {
            &self.intelligence.problems
        } else {
            &self.intelligence.references
        }
    }

    fn goto_result(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.result_rows().get(index).cloned() else {
            return;
        };
        if self.sidebar_view == SidebarView::Problems {
            self.intelligence.selected = Some(index);
        }
        self.load_file(row.path, Some(Jump::Lsp(row.position)), window, cx);
        cx.notify();
    }

    pub(super) fn results_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let problems = self.sidebar_view == SidebarView::Problems;
        let count = self.result_rows().len();
        let title = if problems {
            "ПРОБЛЕМЫ"
        } else {
            "ИСПОЛЬЗОВАНИЯ"
        };
        let mut panel = v_flex().size_full().child(
            div()
                .px_3()
                .py_2()
                .text_xs()
                .font_semibold()
                .child(format!("{title}  ·  {count}")),
        );
        if problems && !self.intelligence.lsp_errors.is_empty() {
            let mut errors: Vec<_> = self
                .intelligence
                .lsp_errors
                .iter()
                .map(|(language, message)| (*language, message.clone()))
                .collect();
            errors.sort_by_key(|(language, _)| self.client_name(*language));
            let red = cx.theme().red;
            panel = panel.child(
                v_flex()
                    .px_3()
                    .pb_2()
                    .gap_1()
                    .children(errors.into_iter().enumerate().map(
                        |(index, (language, message))| {
                            let name = self.client_name(language);
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .text_xs()
                                        .text_color(red)
                                        .child(format!("{name}: {message}")),
                                )
                                .child(
                                    Button::new(("lsp-restart", index))
                                        .small()
                                        .ghost()
                                        .label(if language == Language::Php {
                                            "Переиндексировать PHP"
                                        } else {
                                            "Перезапустить LSP"
                                        })
                                        .on_click(cx.listener(move |a, _, _, cx| {
                                            if language == Language::Php {
                                                a.restart_php(cx)
                                            } else {
                                                a.restart_lsp(Some(language), cx)
                                            }
                                        })),
                                )
                        },
                    )),
            );
        }
        if count == 0 {
            let message = if problems {
                "Нет сообщений от языковых серверов и движков"
            } else {
                "Использования не найдены"
            };
            return panel
                .child(div().px_3().text_sm().child(message))
                .into_any_element();
        }
        let mut list = uniform_list(
            if problems { "problems" } else { "references" },
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|index| {
                        let row = this.result_rows().get(index)?;
                        let path = this
                            .root
                            .as_ref()
                            .and_then(|root| row.path.strip_prefix(root).ok())
                            .unwrap_or(&row.path);
                        let color = match row.severity {
                            Some(DiagnosticSeverity::ERROR) => cx.theme().red,
                            Some(DiagnosticSeverity::WARNING) => cx.theme().yellow,
                            _ => cx.theme().blue,
                        };
                        let severity = match row.severity {
                            Some(DiagnosticSeverity::ERROR) => "Ошибка · ",
                            Some(DiagnosticSeverity::WARNING) => "Предупреждение · ",
                            Some(DiagnosticSeverity::HINT) => "Подсказка · ",
                            Some(_) => "Информация · ",
                            None => "",
                        };
                        let label = format!(
                            "{severity}{}  ·  {}:{}",
                            path.display(),
                            row.position.line.saturating_add(1),
                            row.position.character.saturating_add(1)
                        );
                        let message = row.message.replace(['\n', '\r'], " ");
                        let detail = format!("{label} — {message}");
                        let mut item = v_flex()
                            .id(("result", index))
                            .h(px(52.))
                            .px_3()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|style| style.bg(cx.theme().secondary_hover))
                            .child(Label::new(label).text_xs().truncate().text_color(color))
                            .child(Label::new(message).text_sm().truncate())
                            .tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(detail.clone())
                                    .build(window, cx)
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.goto_result(index, window, cx)
                            }));
                        if problems && this.intelligence.selected == Some(index) {
                            item = item.bg(cx.theme().accent);
                        }
                        Some(item)
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .flex_1()
        .min_h(px(0.));
        if problems {
            list = list.track_scroll(&self.intelligence.scroll);
        }
        panel = panel.child(list);
        panel.into_any_element()
    }

    pub(super) fn rename_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor() else {
            return;
        };
        let state = editor.read(cx);
        let cursor = state.cursor();
        let text = state.text().to_string();
        let name = identifier(&text, cursor).to_owned();
        if name.is_empty() {
            self.status = "Установите курсор на имя символа".into();
            cx.notify();
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name.clone()));
        let view = cx.weak_entity();
        let first = Cell::new(true);
        window.open_alert_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.focus_handle(cx).focus(window, cx);
                input.update(cx, |state, cx| state.select_all(window, cx));
            }
            let view = view.clone();
            let editor = editor.clone();
            let input = input.clone();
            dialog
                .confirm()
                .title(format!("Переименовать «{name}»"))
                .description("Изменения откроются во вкладках. Сохранить все — Ctrl+Shift+S.")
                .child(Input::new(&input))
                .ok_text("Переименовать")
                .cancel_text("Отмена")
                .on_ok(move |_, window, cx| {
                    let name = input.read(cx).value().trim().to_owned();
                    if name.is_empty() {
                        return false;
                    }
                    let _ = view.update(cx, |this, cx| {
                        if this.active_editor().as_ref() == Some(&editor)
                            && editor.read(cx).cursor() == cursor
                        {
                            this.run_command(Command::Rename(name), window, cx);
                        }
                    });
                    true
                })
        });
    }

    pub(super) fn run_command(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(buffer) = self.buffers.iter().find(|b| Some(b.id) == self.active) else {
            self.status = "Откройте исходный файл".into();
            cx.notify();
            return;
        };
        let language = buffer.language;
        let id = buffer.id;
        let version = buffer.version;
        let opened = buffer.opened;
        let path = buffer.path.clone();
        let uri = buffer.uri.clone();
        let pos = {
            let state = buffer.editor.read(cx);
            LspProviders::position(state.text(), state.cursor())
        };
        let backend = if language == Language::Php {
            let Some(engine) = self.ensure_php_backend(cx) else {
                self.status = "PHP-движок недоступен".into();
                cx.notify();
                return;
            };
            RequestBackend::Php(engine)
        } else {
            let Some(ClientSlot::Ready { client, .. }) =
                self.clients.get(&language).filter(|_| opened)
            else {
                self.status = format!(
                    "Языковой сервер недоступен: {}",
                    self.client_label(language)
                );
                cx.notify();
                return;
            };
            RequestBackend::Lsp(client.clone())
        };
        let same_backend = backend.clone();
        let epoch = self.file_epoch;
        let Some(root) = self.root.clone() else {
            self.status = "Сначала откройте проект".into();
            cx.notify();
            return;
        };
        let map = self.path_map.clone();
        let agent = self.agent.clone();
        let tab = self.preferences.tab_size();
        let snapshots: HashMap<_, _> = self
            .buffers
            .iter()
            .map(|b| {
                (
                    b.path.clone(),
                    (b.id, b.version, b.editor.read(cx).text().clone()),
                )
            })
            .collect();
        let versions: HashMap<_, _> = snapshots
            .iter()
            .map(|(p, (id, v, _))| (p.clone(), (*id, *v)))
            .collect();
        self.intelligence.request += 1;
        let request = self.intelligence.request;
        self.status = match command {
            Command::References => "Поиск использований…",
            Command::Rename(_) => "Переименование…",
            Command::Fix(_) => "Проверка исправления…",
            Command::Imports => "Упорядочиваю импорты…",
            Command::FixAll => "Исправляю все проблемы…",
            Command::CodeAction(_) => "Выполнение действия…",
            Command::Format => "Форматирование…",
        }
        .into();
        cx.notify();
        let view = cx.weak_entity();
        let job = Request {
            backend,
            command,
            language,
            uri,
            path,
            position: pos,
            tab,
            map,
            root,
            buffers: snapshots,
            agent,
        };
        window
            .spawn(cx, async move |cx| {
                let response = smol::unblock(move || job.execute()).await;
                let _ = cx.update(|window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this.file_epoch != epoch || this.intelligence.request != request {
                            return;
                        }
                        let same_server = match &same_backend {
                            RequestBackend::Lsp(client) => matches!(
                                this.clients.get(&language),
                                Some(ClientSlot::Ready { client: now, .. }) if Arc::ptr_eq(client, now)
                            ),
                            RequestBackend::Php(engine) => this
                                .php
                                .as_ref()
                                .is_some_and(|php| Arc::ptr_eq(&php.engine, engine)),
                        };
                        let current = this
                            .buffers
                            .iter()
                            .any(|b| b.id == id && b.version == version);
                        // A command may have applied its own `workspace/applyEdit`
                        // while the request was in flight; that legitimately
                        // advances the buffer version.
                        let status_only = matches!(&response, Ok(Response::Status(_)));
                        if !same_server
                            || (!current && !status_only)
                            || this.prompt_pending
                            || this.file_busy
                        {
                            this.status = "Документ изменился. Повторите команду.".into();
                        } else {
                            this.finish_command(language, response, versions, window, cx);
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    fn finish_command(
        &mut self,
        language: Language,
        response: Result<Response, String>,
        versions: HashMap<PathBuf, (u64, i64)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match response {
            Err(err) => self.status = err,
            Ok(Response::References(rows)) => {
                self.status = format!("Использований с объявлением: {}", rows.len());
                self.intelligence.references = rows;
                self.sidebar_visible = true;
                self.sidebar_view = SidebarView::References;
            }
            Ok(Response::Status(message)) => self.status = message,
            Ok(Response::Changes(prepared)) => {
                self.apply_prepared(language, prepared, versions, None, window, cx);
            }
        }
    }

    pub(super) fn undo_batch(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.intelligence.undo_batch.is_empty() {
            self.status = "Нет правок для отмены".into();
            cx.notify();
            return;
        }
        let changes = std::mem::take(&mut self.intelligence.undo_batch);
        let conflict = undo_conflict(&changes, |path| {
            self.buffers
                .iter()
                .find(|b| &b.path == path)
                .map(|b| b.editor.read(cx).text().to_string())
        })
        .map(|change| change.path.clone());
        if let Some(path) = conflict {
            self.intelligence.undo_batch = changes;
            self.status = format!(
                "Отмена остановлена: файл закрыт или изменён · {}",
                path.display()
            );
            cx.notify();
            return;
        }
        let count = changes.len();
        for change in changes {
            let Some(buffer) = self.buffers.iter().find(|b| b.path == change.path) else {
                continue;
            };
            buffer.editor.update(cx, |state, cx| {
                let cursor = state.cursor_position();
                state.replace_all(change.after, w, cx);
                state.set_cursor_position(cursor, w, cx);
            });
        }
        self.intelligence.references.clear();
        self.status = format!("Отменено в редакторе · файлов: {count}");
        cx.notify();
    }

    pub(super) fn apply_changes(
        &mut self,
        changes: Vec<Change>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if changes.len() > 1 {
            self.intelligence.undo_batch = reverse_changes(&changes);
        }
        let active = self.active;
        let count = changes.len();
        if count > 0 {
            self.intelligence.references.clear();
        }
        for change in changes {
            if !self.buffers.iter().any(|b| b.path == change.path) {
                self.install_file(change.path.clone(), change.before, window, cx);
            }
            let Some(buffer) = self.buffers.iter().find(|b| b.path == change.path) else {
                continue;
            };
            buffer.editor.update(cx, |state, cx| {
                let cursor = state.cursor_position();
                state.replace_all(change.after, window, cx);
                state.set_cursor_position(cursor, window, cx);
            });
        }
        if let Some(id) = active {
            self.activate_buffer(id, window, cx);
        }
        self.status = if count == 0 {
            "Нет изменений".into()
        } else {
            format!("Изменено файлов: {count}  ·  Сохранить все: Ctrl+Shift+S")
        };
    }
}

fn reverse_changes(changes: &[Change]) -> Vec<Change> {
    changes
        .iter()
        .map(|change| Change {
            path: change.path.clone(),
            before: change.after.clone(),
            after: change.before.clone(),
        })
        .collect()
}

fn undo_conflict<'a>(
    changes: &'a [Change],
    mut current: impl FnMut(&PathBuf) -> Option<String>,
) -> Option<&'a Change> {
    changes
        .iter()
        .find(|change| current(&change.path).as_deref() != Some(change.before.as_str()))
}

#[cfg(test)]
mod tests {
    use super::{
        Change, Command, Language, Request, RequestBackend, Response, Snapshot, identifier,
        php_problem_rows, pick_php_import_action, references, reverse_changes, select_php_fix_all,
        undo_conflict,
    };
    use corvus_core::php::{LineIndex, PhpEngine};
    use lsp_types::{
        CodeAction, CodeActionKind, Diagnostic, DiagnosticSeverity, Location, Position, Range,
        TextEdit, WorkspaceEdit,
    };
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn action(title: &str, kind: CodeActionKind, range: Range, text: &str) -> CodeAction {
        let uri = "file:///tmp/a.php".parse().unwrap();
        let mut changes = HashMap::new();
        changes.insert(
            uri,
            vec![TextEdit {
                range,
                new_text: text.into(),
            }],
        );
        CodeAction {
            title: title.into(),
            kind: Some(kind),
            edit: Some(WorkspaceEdit {
                changes: Some(changes),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn php_problem_rows_keep_severity_and_default_to_warning() {
        let rows = php_problem_rows(
            std::path::Path::new("/tmp/a.php"),
            &[
                Diagnostic {
                    range: Range::new(Position::new(1, 2), Position::new(1, 5)),
                    severity: Some(DiagnosticSeverity::ERROR),
                    message: "syntax".into(),
                    ..Default::default()
                },
                Diagnostic {
                    range: Range::new(Position::new(2, 0), Position::new(2, 1)),
                    message: "warning".into(),
                    ..Default::default()
                },
            ],
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].language, Language::Php);
        assert_eq!(rows[0].position, Position::new(1, 2));
        assert_eq!(rows[0].severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(rows[1].severity, Some(DiagnosticSeverity::WARNING));
    }

    #[test]
    fn php_code_action_routing_prefers_organize_imports_and_avoids_conflicts() {
        let range = Range::new(Position::new(0, 0), Position::new(0, 4));
        let import = action(
            "Import App\\Models\\User",
            CodeActionKind::QUICKFIX,
            range,
            "use X;",
        );
        let sort = action(
            "Sort imports",
            CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
            Range::new(Position::new(3, 0), Position::new(5, 0)),
            "sorted",
        );
        let actions = vec![import, sort.clone()];
        let chosen = pick_php_import_action(&actions).expect("import action");
        assert_eq!(chosen.title, "Sort imports");
        let fixed = select_php_fix_all(&actions);
        assert_eq!(fixed.len(), 1);
        assert_eq!(fixed[0].title, "Sort imports");

        let overlapping = vec![
            action("A", CodeActionKind::QUICKFIX, range, "a"),
            action("B", CodeActionKind::QUICKFIX, range, "b"),
        ];
        assert_eq!(select_php_fix_all(&overlapping).len(), 1);
    }

    #[test]
    fn php_request_executes_references_and_rename_without_lsp_client() {
        let root = std::env::temp_dir().join(format!(
            "corvus-intelligence-php-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("src")).unwrap();
        let user = root.join("src/User.php");
        let service = root.join("src/Service.php");
        std::fs::write(
            &user,
            "<?php\nnamespace App;\nclass User {\n    public function greet(): string { return 'hi'; }\n}\n",
        )
        .unwrap();
        let service_text = "<?php\nnamespace App;\nfunction run(): void {\n    $u = new User();\n    $u->greet();\n}\n";
        std::fs::write(&service, service_text).unwrap();
        let engine = Arc::new(PhpEngine::local(&root));
        assert_eq!(engine.index(), 2);
        engine.did_open(&service, service_text);
        let line = LineIndex::new(service_text);
        let pos = line.offset_to_position(service_text, service_text.find("User()").unwrap());
        let buffers = HashMap::from([(
            service.clone(),
            (
                1,
                1,
                gpui_kit::component::input::Rope::from_str(service_text),
            ),
        )]);
        let request = |command| Request {
            backend: RequestBackend::Php(engine.clone()),
            command,
            language: Language::Php,
            uri: String::new(),
            path: service.clone(),
            position: pos,
            tab: Default::default(),
            map: None,
            root: root.clone(),
            buffers: buffers.clone(),
            agent: None,
        };
        let references = request(Command::References).execute().expect("references");
        let Response::References(rows) = references else {
            panic!("expected references")
        };
        assert!(rows.len() >= 2, "{rows:?}");
        assert!(rows.iter().any(|row| row.path == user));

        let rename = request(Command::Rename("Account".into()))
            .execute()
            .expect("rename");
        let Response::Changes(prepared) = rename else {
            panic!("expected changes")
        };
        assert!(
            prepared
                .changes
                .iter()
                .any(|change| change.path == user && change.after.contains("class Account"))
        );
        assert!(
            prepared
                .changes
                .iter()
                .any(|change| change.path == service && change.after.contains("new Account()"))
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn command_result_parses_workspace_edit_only_when_it_has_changes() {
        use super::workspace_edit_from_value;
        use serde_json::json;
        assert!(workspace_edit_from_value(&json!(null)).is_none());
        assert!(workspace_edit_from_value(&json!({})).is_none());
        let edit = workspace_edit_from_value(&json!({
            "changes": {"file:///tmp/a.go": [{
                "range": {"start": {"line": 0, "character": 0},
                          "end": {"line": 0, "character": 0}},
                "newText": "x"
            }]}
        }))
        .expect("workspace edit");
        assert!(edit.changes.is_some());
    }

    #[test]
    fn word_at_cursor_handles_unicode_and_php_sigil() {
        let text = "return $привет_2;";
        assert_eq!(identifier(text, "return $пр".len()), "привет_2");
        assert_eq!(identifier("Greet()", 5), "Greet");
        assert_eq!(identifier("x + y", 2), "");
    }

    #[test]
    fn undo_batch_reverses_changes_and_checks_text() {
        let path = PathBuf::from("/tmp/undo_batch.go");
        let changes = vec![Change {
            path: path.clone(),
            before: "old".into(),
            after: "new".into(),
        }];
        let reverse = reverse_changes(&changes);
        assert_eq!(reverse.len(), 1);
        assert_eq!(reverse[0].path, path);
        assert_eq!(reverse[0].before, "new");
        assert_eq!(reverse[0].after, "old");
        assert!(undo_conflict(&reverse, |_| Some("new".into())).is_none());
        assert!(undo_conflict(&reverse, |_| Some("changed".into())).is_some());
        assert!(undo_conflict(&reverse, |_| None).is_some());
    }

    #[test]
    fn references_prefer_open_text_sort_and_deduplicate() {
        let path = std::env::temp_dir().join("unsaved.go");
        let uri = url::Url::from_file_path(&path)
            .unwrap()
            .to_string()
            .parse::<lsp_types::Uri>()
            .unwrap();
        let loc = |line| {
            Location::new(
                uri.clone(),
                Range::new(Position::new(line, 0), Position::new(line, 1)),
            )
        };
        let rows = references(
            vec![loc(1), loc(0), loc(0)],
            &None,
            Language::Go,
            HashMap::from([(
                path,
                Snapshot {
                    version: 1,
                    text: "first\nsecond".into(),
                },
            )]),
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].message, "first");
        assert_eq!(rows[1].message, "second");
    }
}
