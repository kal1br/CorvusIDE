use super::{
    ClientSlot, IdeApp, Jump, Language, LspClient, Rope, SidebarView, TabSize,
    edits::{self, Change, Document, Snapshot},
    target_path,
    workspace::WslPathMap,
};
use crate::providers::LspProviders;
use gpui_kit::base::StyledExt as _;
use gpui_kit::{
    component::{
        ActiveTheme, WindowExt,
        input::{Input, InputState},
        label::Label,
        v_flex,
    },
    *,
};
use lsp_types::{Diagnostic, DiagnosticSeverity, Location, Position, WorkspaceEdit};
use std::{cell::Cell, collections::HashMap, fs, path::PathBuf, sync::Arc, time::Duration};

#[derive(Default)]
pub(super) struct Intelligence {
    problems: Vec<Row>,
    references: Vec<Row>,
    request: u64,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
}

#[derive(Clone)]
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
    Format,
    Imports,
}

enum Response {
    References(Vec<Row>),
    Changes(Vec<Change>),
}

fn identifier(text: &str, cursor: usize) -> &str {
    let delimiter = |ch: char| !ch.is_alphanumeric() && ch != '_';
    let start = text[..cursor]
        .rfind(delimiter)
        .map_or(0, |i| i + text[i..].chars().next().unwrap().len_utf8());
    let end = text[cursor..]
        .find(delimiter)
        .map_or(text.len(), |i| cursor + i);
    &text[start..end]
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

struct Request {
    client: Arc<LspClient>,
    command: Command,
    language: Language,
    uri: String,
    path: PathBuf,
    position: Position,
    tab: TabSize,
    map: Option<WslPathMap>,
    root: PathBuf,
    buffers: HashMap<PathBuf, (u64, i64, Rope)>,
}

impl Request {
    fn execute(self) -> Result<Response, String> {
        let Self {
            client,
            command,
            language,
            uri,
            path,
            position: pos,
            tab,
            map,
            root,
            buffers,
        } = self;
        if matches!(command, Command::Format) && !client.supports_formatting() {
            if language != Language::Php {
                return Err("Сервер не поддерживает форматирование".into());
            }
            let before = buffers[&path].2.to_string();
            let after = super::php_format::format(&map, &root, &before)?;
            let changes = if before == after {
                Vec::new()
            } else {
                vec![Change {
                    path,
                    before,
                    after,
                }]
            };
            return Ok(Response::Changes(changes));
        }
        let reply = match &command {
            Command::References => client.references(&uri, pos.line, pos.character),
            Command::Rename(name) => client.rename(&uri, pos.line, pos.character, name),
            Command::Imports=>{
                let text=&buffers[&path].2;
                let end=LspProviders::position(text,text.len());
                client.request_value("textDocument/codeAction",serde_json::json!({
                    "textDocument":{"uri":uri},
                    "range":{"start":{"line":0,"character":0},"end":end},
                    "context":{"only":["source.organizeImports"],"diagnostics":[]}
                }))
            }
            Command::Format => client.formatting(&uri, tab.tab_size, !tab.hard_tabs),
        }
        .map_err(|e| {
            let message=e.to_string();
            if language==Language::Php && message.contains("Dirty index file path"){
                return "Phpactor не нашёл индекс. В терминале проекта выполните phpactor index:build".to_owned();
            }
            format!("Ошибка LSP: {}",message.lines().next().unwrap_or_default().chars().take(240).collect::<String>())
        })?;
        let invalid = |e: serde_json::Error| format!("Некорректный ответ LSP: {e}");
        let snapshots = |paths: std::collections::HashSet<PathBuf>| {
            buffers
                .into_iter()
                .filter(|(p, _)| paths.contains(p))
                .map(|(p, (_, version, text))| {
                    (
                        p,
                        Snapshot {
                            version,
                            text: text.to_string(),
                        },
                    )
                })
                .collect()
        };
        let docs = match command {
            Command::References => {
                let items = serde_json::from_value::<Option<Vec<Location>>>(reply)
                    .map_err(invalid)?
                    .unwrap_or_default();
                let open = snapshots(
                    items
                        .iter()
                        .filter_map(|item| target_path(&map, &item.uri))
                        .collect(),
                );
                return Ok(Response::References(references(
                    items, &map, language, open,
                )));
            }
            Command::Imports => {
                let edit = reply
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|action| {
                        action["kind"] == "source.organizeImports"
                            && action["edit"].is_object()
                            && action["disabled"].is_null()
                            && action["command"].is_null()
                    })
                    .ok_or("Сервер не предложил изменений импортов")?;
                edits::documents(serde_json::from_value(edit["edit"].clone()).map_err(invalid)?)?
            }
            Command::Rename(_) => {
                let edit = serde_json::from_value::<Option<WorkspaceEdit>>(reply)
                    .map_err(invalid)?
                    .ok_or("Сервер не предложил переименование")?;
                edits::documents(edit)?
            }
            Command::Format => {
                if reply.is_null() {
                    return Err("Сервер не предложил форматирование".into());
                }
                vec![Document {
                    uri: uri.parse().map_err(|_| "Некорректный URI")?,
                    version: None,
                    edits: serde_json::from_value(reply).map_err(invalid)?,
                }]
            }
        };
        let open = snapshots(
            docs.iter()
                .filter_map(|doc| target_path(&map, &doc.uri))
                .collect(),
        );
        edits::prepare(&root, &map, docs, open).map(Response::Changes)
    }
}

impl IdeApp {
    pub(super) fn watch_diagnostics(cx: &mut Context<Self>) {
        cx.spawn(async move |view, cx| {
            loop {
                smol::Timer::after(Duration::from_millis(350)).await;
                if view
                    .update(cx, |this, cx| {
                        this.reap_dead_clients(cx);
                        let mut changed = false;
                        for (&language, slot) in &this.clients {
                            let ClientSlot::Ready { client, .. } = slot else {
                                continue;
                            };
                            let Some(documents) = client.take_diagnostics_update() else {
                                continue;
                            };
                            changed = true;
                            this.intelligence
                                .problems
                                .retain(|row| row.language != language);
                            for (uri, items) in documents {
                                let Some(path) = uri
                                    .parse()
                                    .ok()
                                    .and_then(|uri| target_path(&this.path_map, &uri))
                                else {
                                    continue;
                                };
                                for item in items {
                                    let Ok(d) = serde_json::from_value::<Diagnostic>(item) else {
                                        continue;
                                    };
                                    this.intelligence.problems.push(Row {
                                        path: path.clone(),
                                        position: d.range.start,
                                        message: d.message,
                                        severity: d.severity.or(Some(DiagnosticSeverity::WARNING)),
                                        language,
                                    });
                                }
                            }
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
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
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
        if count == 0 {
            let message = if problems {
                "Нет сообщений от языковых серверов"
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
        let Some(ClientSlot::Ready { client, .. }) =
            self.clients.get(&language).filter(|_| buffer.opened)
        else {
            self.status = format!(
                "Языковой сервер недоступен: {}",
                self.client_label(language)
            );
            cx.notify();
            return;
        };
        let client = client.clone();
        let path = buffer.path.clone();
        let uri = buffer.uri.clone();
        let state = buffer.editor.read(cx);
        let pos = LspProviders::position(state.text(), state.cursor());
        let id = buffer.id;
        let version = buffer.version;
        let epoch = self.file_epoch;
        let root = self.root.clone().unwrap();
        let map = self.path_map.clone();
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
            Command::Imports => "Упорядочиваю импорты…",
            Command::Format => "Форматирование…",
        }
        .into();
        cx.notify();
        let view = cx.weak_entity();
        let job = Request {
            client: client.clone(),
            command,
            language,
            uri,
            path,
            position: pos,
            tab,
            map,
            root,
            buffers: snapshots,
        };
        window
            .spawn(cx, async move |cx| {
                let response = smol::unblock(move || job.execute()).await;
                let _ = cx.update(|window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this.file_epoch != epoch || this.intelligence.request != request {
                            return;
                        }
                        let same_server = matches!(
                            this.clients.get(&language),
                            Some(ClientSlot::Ready { client: now, .. }) if Arc::ptr_eq(&client, now)
                        );
                        let current = this
                            .buffers
                            .iter()
                            .any(|b| b.id == id && b.version == version);
                        if !same_server || !current || this.prompt_pending || this.file_busy {
                            this.status = "Документ изменился. Повторите команду.".into();
                        } else {
                            this.finish_command(response, &versions, window, cx);
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    fn finish_command(
        &mut self,
        response: Result<Response, String>,
        versions: &HashMap<PathBuf, (u64, i64)>,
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
            Ok(Response::Changes(changes)) => {
                let stale = changes.iter().any(|c| {
                    let now = self
                        .buffers
                        .iter()
                        .find(|b| b.path == c.path)
                        .map(|b| (b.id, b.version));
                    now != versions.get(&c.path).copied()
                });
                if stale {
                    self.status = "Файлы изменились. Повторите команду.".into();
                } else {
                    self.apply_changes(changes, window, cx);
                }
            }
        }
    }

    pub(super) fn apply_changes(
        &mut self,
        changes: Vec<Change>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.active;
        let count = changes.len();
        if count > 0 {
            self.intelligence.references.clear();
        }
        for change in changes {
            if !self.buffers.iter().any(|b| b.path == change.path) {
                self.install_file(change.path.clone(), change.before, window, cx);
            }
            let buffer = self.buffers.iter().find(|b| b.path == change.path).unwrap();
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

#[cfg(test)]
mod tests {
    use super::{Language, Snapshot, identifier, references};
    use lsp_types::{Location, Position, Range};
    use std::collections::HashMap;
    #[test]
    fn word_at_cursor_handles_unicode_and_php_sigil() {
        let text = "return $привет_2;";
        assert_eq!(identifier(text, "return $пр".len()), "привет_2");
        assert_eq!(identifier("Greet()", 5), "Greet");
        assert_eq!(identifier("x + y", 2), "");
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
