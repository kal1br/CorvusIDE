//! Native OpenCode sidebar. The CLI owns credentials, history and tool execution.
mod activity;
mod chat;
mod composer;
mod images;
mod protocol;
mod subagents;
mod tabs;
mod transport;
pub(super) use transport::local_executable;

use super::{IdeApp, context, focus_editor, source_index};
use crate::palette::cli;
use corvus_core::project::Language;
use gpui_kit::{
    assets::IconName,
    base::StyledExt as _,
    component::{
        Disableable, Icon, Sizable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        h_flex,
        input::{Enter, InputEvent, RopeExt, Textarea, TextareaState},
        label::Label,
        menu::{DropdownMenu, PopupMenuItem},
        scroll::{Scrollbar, ScrollbarMode},
        v_flex,
    },
    *,
};
use protocol::{Client, Pending, Role};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Default)]
pub(super) struct DiskChecks {
    stamps: std::collections::HashMap<u64, Option<(std::time::SystemTime, u64)>>,
    busy: bool,
}

struct DiskChange {
    id: u64,
    saved: String,
    disk: Option<String>,
}

struct Attachment {
    label: String,
    block: Value,
}

#[derive(Clone)]
enum Suggestion {
    Command(String),
    File(String),
    Retrieval {
        path: String,
        line: u32,
        text: String,
    },
    Symbol {
        path: PathBuf,
        relative: String,
        line: u32,
        name: String,
        kind: String,
    },
}

impl Suggestion {
    fn label(&self) -> String {
        match self {
            Self::Command(command) => command.clone(),
            Self::File(path) => path.clone(),
            Self::Retrieval { path, line, text } => {
                format!("{path}:{line}: {}", compact(text, 48))
            }
            Self::Symbol {
                relative,
                line,
                name,
                kind,
                ..
            } => {
                if kind.is_empty() {
                    format!("{name} · {relative}:{line}")
                } else {
                    format!("{kind} {name} · {relative}:{line}")
                }
            }
        }
    }
}

pub(super) struct Panel {
    composer: composer::Composer,
    client: Client,
    preview: Option<subagents::Preview>,
    visible: bool,
    input: Entity<TextareaState>,
    attachments: Vec<Attachment>,
    scroll: ScrollHandle,
    selected: Option<usize>,
    show_context: bool,
    _subscription: Subscription,
    _reader: Option<Task<()>>,
    _child_status: Task<()>,
    usage_reader: Option<Task<()>>,
    suggestions: Vec<Suggestion>,
    search: Option<Task<()>>,
}

fn saved_usage(root: &Path, session: &str) -> Option<(u64, u64)> {
    let output = super::debugger::python(root, include_str!("opencode/session_usage.py"))
        .ok()?
        .arg(session)
        .output()
        .ok()?;
    serde_json::from_slice(&output.stdout).ok()
}

pub(super) fn sensitive(path: &Path) -> bool {
    corvus_core::context::sensitive(path)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ChatMode {
    #[default]
    Full,
    Compact,
}

impl ChatMode {
    fn label(self) -> &'static str {
        match self {
            Self::Full => "Полный",
            Self::Compact => "Компактный",
        }
    }
    fn visible(self, messages: &[protocol::Message], i: usize) -> bool {
        self.shows(&messages[i].role)
            && !(i > 0
                && matches!(messages[i].role, Role::Tool(_))
                && matches!(messages[i - 1].role, Role::Tool(_)))
    }
    fn shows(self, role: &Role) -> bool {
        self == Self::Full || !matches!(role, Role::Tool(_) | Role::Thought)
    }
}

// Only rendered rows occupy scroll positions. The optional first row loads older history.
struct HistoryRows {
    indices: Vec<usize>,
    older: bool,
}
impl HistoryRows {
    fn new(messages: &[protocol::Message], mode: ChatMode, limit: usize) -> Self {
        let mut visible = messages
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(i, _)| mode.visible(messages, i).then_some(i));
        let mut indices: Vec<_> = visible.by_ref().take(limit).collect();
        let older = visible.next().is_some();
        indices.reverse();
        Self { indices, older }
    }
    fn message(&self, row: usize) -> usize {
        self.indices
            .get(row.saturating_sub(usize::from(self.older)))
            .copied()
            .unwrap_or(0)
    }
    fn row(&self, i: usize) -> usize {
        self.indices
            .partition_point(|&index| index < i)
            .min(self.indices.len().saturating_sub(1))
            + usize::from(self.older)
    }
}

fn at_bottom(scroll: &ScrollHandle) -> bool {
    chat::follow_stream(None, scroll.max_offset().y + scroll.offset().y)
}

impl Panel {
    fn can_switch_session(&self) -> bool {
        !self.composer.preparing && self.client.connected && self.client.busy.is_none()
    }

    fn history_rows(&self) -> HistoryRows {
        HistoryRows::new(
            &self.client.messages,
            self.composer.mode,
            self.composer.history_limit.max(80),
        )
    }
    fn top_message(&self) -> usize {
        self.history_rows().message(self.scroll.top_item())
    }
    fn reveal_message(&mut self, i: usize) {
        let mut rows = self.history_rows();
        if rows.older && i < rows.message(0) {
            self.composer.history_limit = (i..self.client.messages.len())
                .filter(|&j| self.composer.mode.visible(&self.client.messages, j))
                .count()
                + 8;
            rows = self.history_rows();
        }
        self.scroll.scroll_to_top_of_item(rows.row(i));
    }
}
fn capture_diffs(
    update: &Value,
    root: &Path,
    map: Option<&crate::workspace::WslPathMap>,
    out: &mut std::collections::HashMap<PathBuf, (String, String)>,
) {
    for item in update["content"].as_array().into_iter().flatten() {
        if item["type"] != "diff" || out.len() >= 64 {
            continue;
        }
        let (Some(name), Some(old), Some(new)) = (
            item["path"].as_str(),
            item["oldText"].as_str(),
            item["newText"].as_str(),
        ) else {
            continue;
        };
        if old.len() + new.len() > 1024 * 1024 {
            continue;
        }
        let path = if let Some(map) = map
            && name.starts_with('/')
        {
            map.windows_path(name)
        } else {
            root.join(name)
        };
        if !path.starts_with(root)
            || sensitive(&path)
            || path
                .components()
                .any(|p| matches!(p, std::path::Component::ParentDir))
        {
            continue;
        }
        out.entry(path)
            .and_modify(|pair| pair.1 = new.into())
            .or_insert_with(|| (old.into(), new.into()));
    }
}
fn mention(text: &str) -> Option<&str> {
    let word = text.split_whitespace().next_back()?;
    if text.ends_with(word) {
        word.strip_prefix('@')
    } else {
        None
    }
}

fn compact(text: &str, n: usize) -> String {
    let mut s: String = text.chars().take(n).collect();
    if s.len() < text.len() {
        s.push('…');
    }
    s
}

impl IdeApp {
    pub(super) fn oc_visible(&self) -> bool {
        self.opencode.as_ref().is_some_and(|p| p.visible)
    }

    pub(super) fn oc_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.as_deref() else {
            return;
        };
        let (client, events) = match transport::launch(root, self.path_map.as_ref()) {
            Ok((cwd, command)) => {
                let (tx, rx) = transport::start(command);
                (Client::new(cwd, tx), Some(rx))
            }
            Err(error) => {
                let mut client = Client::new(String::new(), std::sync::mpsc::channel().0);
                client.disconnect(error);
                (client, None)
            }
        };
        let mut old = self.opencode.take();
        let input = old.as_ref().map(|p| p.input.clone()).unwrap_or_else(|| {
            cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 7)
                    .placeholder("Задача для OpenCode…  @файл  /команда")
            })
        });
        let subscription = cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.oc_suggest(cx);
            }
        });
        let handle = window.window_handle();
        let reader = events.map(|events| {
            cx.spawn(async move |view, cx| {
                while let Ok(first) = events.recv().await {
                    let mut batch = vec![first];
                    smol::Timer::after(Duration::from_millis(24)).await;
                    while batch.len() < 128 {
                        match events.try_recv() {
                            Ok(event) => batch.push(event),
                            Err(_) => break,
                        }
                    }
                    if view
                        .update(cx, |this, cx| {
                            let Some(panel) = &mut this.opencode else {
                                return;
                            };
                            let completed = panel.client.completed;
                            let old_len = panel.client.messages.len();
                            let loading = panel.client.busy == Some(Pending::Load);
                            let follow = loading
                                || chat::follow_stream(
                                    panel.selected,
                                    panel.scroll.max_offset().y + panel.scroll.offset().y,
                                );
                            for event in batch {
                                match event {
                                    Ok(mut value) => {
                                        if panel.route_child(&mut value) {
                                            continue;
                                        }
                                        if panel.client.busy == Some(Pending::Prompt)
                                            && value["method"] == "session/update"
                                            && value["params"]["sessionId"] == panel.client.session
                                            && let Some(root) = &this.root
                                        {
                                            capture_diffs(
                                                &value["params"]["update"],
                                                root,
                                                this.path_map.as_ref(),
                                                &mut this.changes.reported,
                                            );
                                        }
                                        if panel.client.busy == Some(Pending::Prompt)
                                            && value.get("method").is_none()
                                            && (value["error"].is_object()
                                                || value["result"]["stopReason"] != "end_turn")
                                        {
                                            panel.composer.paused = true
                                        }
                                        panel.client.receive(value)
                                    }
                                    Err(err) => panel.client.disconnect(err),
                                }
                            }
                            if loading
                                && panel.client.ready()
                                && panel.client.usage.is_none()
                                && let Some(root) = this.root.clone()
                            {
                                let session = panel.client.session.clone();
                                panel.usage_reader = Some(cx.spawn(async move |view, cx| {
                                    let id = session.clone();
                                    let usage =
                                        smol::unblock(move || saved_usage(&root, &id)).await;
                                    if let Some(usage) = usage {
                                        let _ = view.update(cx, |this, cx| {
                                            if let Some(panel) = &mut this.opencode
                                                && panel.client.restore_usage(&session, usage)
                                            {
                                                cx.notify();
                                            }
                                        });
                                    }
                                }));
                            }
                            panel.composer.tabs.sync(&panel.client);
                            if !panel.client.permissions.is_empty() {
                                panel.preview = None;
                                panel.visible = true;
                            }
                            if !follow {
                                let added = (old_len..panel.client.messages.len())
                                    .filter(|&i| {
                                        panel.composer.mode.visible(&panel.client.messages, i)
                                    })
                                    .count();
                                panel.composer.history_limit =
                                    panel.composer.history_limit.max(80) + added;
                            }
                            if follow {
                                panel.scroll.scroll_to_bottom();
                            }
                            if completed != panel.client.completed {
                                panel.composer.reviewing = true;
                                this.oc_refresh(handle, cx);
                                this.finish_review(cx);
                            }
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
        });
        self.opencode = Some(Panel {
            composer: old
                .as_mut()
                .map(|p| {
                    p.composer.reviewing = false;
                    p.composer.paused = true;
                    std::mem::take(&mut p.composer)
                })
                .unwrap_or_default(),
            client,
            preview: None,
            visible: true,
            input,
            attachments: old.map(|p| p.attachments).unwrap_or_default(),
            scroll: ScrollHandle::new(),
            selected: None,
            show_context: false,
            _reader: reader,
            _child_status: subagents::watch_status(cx),
            usage_reader: None,
            _subscription: subscription,
            suggestions: vec![],
            search: None,
        });
        cx.notify();
    }

    pub(super) fn oc_toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.oc_visible() {
            if let Some(panel) = &mut self.opencode {
                panel.visible = false;
            }
            if let Some(editor) = self.active_editor() {
                focus_editor(&editor, window, cx);
            }
            cx.notify();
        } else {
            self.oc_show(window, cx);
        }
    }

    pub(super) fn oc_show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.root.is_none() {
            self.status = "Сначала откройте проект".into();
            cx.notify();
            return;
        }
        if self.opencode.is_none() {
            self.oc_connect(window, cx);
        }
        if let Some(panel) = &mut self.opencode {
            panel.visible = true;
            panel.input.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn check_disk(&mut self, handle: AnyWindowHandle, cx: &mut Context<Self>) {
        if self.restoring || self.file_busy || self.disk_checks.busy || self.buffers.is_empty() {
            return;
        }
        self.disk_checks.busy = true;
        let paths = self
            .buffers
            .iter()
            .map(|b| (b.id, b.path.clone()))
            .collect::<Vec<_>>();
        let epoch = self.file_epoch;
        cx.spawn(async move |view, cx| {
            let stamps = smol::unblock(move || {
                paths
                    .into_iter()
                    .map(|(id, path)| {
                        let stamp = std::fs::metadata(path)
                            .ok()
                            .and_then(|m| Some((m.modified().ok()?, m.len())));
                        (id, stamp)
                    })
                    .collect::<std::collections::HashMap<_, _>>()
            })
            .await;
            let _ = view.update(cx, |this, cx| {
                this.disk_checks.busy = false;
                if epoch != this.file_epoch || this.file_busy {
                    return;
                }
                let changed = stamps
                    .iter()
                    .filter_map(|(id, s)| {
                        (this.disk_checks.stamps.get(id) != Some(s)).then_some(*id)
                    })
                    .collect::<Vec<_>>();
                this.disk_checks.stamps = stamps;
                if !changed.is_empty() {
                    this.read_changed(handle, Some(&changed), cx);
                }
            });
        })
        .detach();
    }

    fn oc_refresh(&mut self, handle: AnyWindowHandle, cx: &mut Context<Self>) {
        self.refresh_files(cx);
        self.read_changed(handle, None, cx);
    }

    fn read_changed(
        &mut self,
        handle: AnyWindowHandle,
        ids: Option<&[u64]>,
        cx: &mut Context<Self>,
    ) {
        let epoch = self.file_epoch;
        let open: Vec<_> = self
            .buffers
            .iter()
            .filter(|b| ids.is_none_or(|ids| ids.contains(&b.id)))
            .map(|b| (b.id, b.path.clone(), b.saved_text.clone()))
            .collect();
        let session = self
            .opencode
            .as_ref()
            .filter(|_| ids.is_none())
            .map(|p| p.client.session.clone());
        cx.spawn(async move |view, cx| {
            let changed = smol::unblock(move || {
                open.into_iter()
                    .filter_map(|(id, path, saved)| {
                        let disk = std::fs::read_to_string(path).ok();
                        (disk.as_ref() != Some(&saved)).then_some(DiskChange { id, saved, disk })
                    })
                    .collect::<Vec<_>>()
            })
            .await;
            if changed.is_empty() {
                return;
            }
            let _ = cx.update_window(handle, |_, window, cx| {
                let _ = view.update(cx, |this, cx| {
                    if this.file_epoch == epoch {
                        this.oc_reload_buffers(changed, session, window, cx);
                    }
                });
            });
        })
        .detach();
    }

    fn oc_reload_buffers(
        &mut self,
        changes: Vec<DiskChange>,
        session: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focused = window.focused(cx);
        let mut conflicts = vec![];
        let mut refreshed = vec![];
        let php_engine = self.php.as_ref().map(|php| php.engine.clone());
        for DiskChange { id, saved, disk } in changes {
            let Some(buffer) = self.buffers.iter_mut().find(|b| b.id == id) else {
                continue;
            };
            // A save or edit can happen while the disk read is in flight.
            if buffer.saved_text != saved {
                continue;
            }
            let name = buffer
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let Some(text) =
                disk.filter(|_| !buffer.dirty && buffer.editor.read(cx).text() == saved.as_str())
            else {
                conflicts.push(name);
                continue;
            };
            buffer.saved_text = text.clone();
            buffer.editor.update(cx, |state, cx| {
                let pos = state.cursor_position();
                state.replace_all(text.clone(), window, cx);
                state.set_cursor_position(pos, window, cx);
            });
            if buffer.language == Language::Php
                && let Some(engine) = &php_engine
            {
                let diagnostics = engine.did_change(&buffer.path, &text);
                buffer.synced_text = text;
                if let Some(php) = &mut self.php {
                    php.note_change(&buffer.path, diagnostics);
                }
            }
            refreshed.push(name);
        }
        if let Some(focus) = focused
            && !refreshed.is_empty()
        {
            focus.focus(window, cx);
        }
        if !conflicts.is_empty() {
            self.status = format!(
                "На диске другая версия или файл недоступен. Правки сохранены в редакторе: {}",
                conflicts.join(", ")
            );
        }
        if let Some(panel) = &mut self.opencode
            && Some(&panel.client.session) == session.as_ref()
        {
            let warning =
                "Файлы изменены или недоступны на диске. Текст в редакторе сохранён в памяти";
            for (files, prefix) in [(refreshed, "Обновлены с диска"), (conflicts, warning)]
            {
                if !files.is_empty() {
                    panel.client.messages.push(protocol::Message {
                        expanded: false,
                        elapsed: None,
                        stamp: None,
                        agent_name: None,
                        role: Role::Notice,
                        attachments: vec![],
                        text: format!("{prefix}: {}", files.join(", ")),
                    });
                }
            }
        }
        cx.notify();
    }

    fn oc_suggest(&mut self, cx: &mut Context<Self>) {
        let root = self.root.clone();
        let index = self.index.clone();
        let search_source = root
            .as_ref()
            .map(|root| context::SearchSource::new(root, self.path_map.as_ref(), index.clone()));
        let symbol_source = {
            let source = context::SymbolSource::from_app(self);
            source.has_clients().then_some(source)
        };
        let Some(panel) = &mut self.opencode else {
            return;
        };
        cx.notify();
        panel.search = None;
        panel.composer.cursor = 0;
        panel.suggestions.clear();
        let text = panel.input.read(cx).value().to_string();
        if let Some(query) = mention(&text) {
            let query = query.to_owned();
            panel.search = Some(cx.spawn(async move |view, cx| {
                smol::Timer::after(Duration::from_millis(65)).await;
                let rows = smol::unblock(move || {
                    let mut rows = Vec::new();
                    if let Some(index) = index {
                        rows.extend(
                            source_index::filter(&index, &query, 10)
                                .into_iter()
                                .filter(|m| !sensitive(Path::new(&m.path)))
                                .take(4)
                                .map(|m| Suggestion::File(m.path)),
                        );
                    }
                    if !query.trim().is_empty() {
                        if let Some(symbol_source) = symbol_source {
                            let root = root.clone().unwrap_or_default();
                            for symbol in symbol_source.collect_workspace(&query, 3) {
                                let path = root
                                    .join(symbol.path.replace('/', std::path::MAIN_SEPARATOR_STR));
                                rows.push(Suggestion::Symbol {
                                    path,
                                    relative: symbol.path,
                                    line: symbol.line,
                                    name: symbol.name,
                                    kind: symbol.kind,
                                });
                            }
                        }
                        if let Some(search_source) = search_source {
                            for hit in search_source.search(&query, 3, false) {
                                rows.push(Suggestion::Retrieval {
                                    path: hit.path,
                                    line: hit.line,
                                    text: hit.text,
                                });
                            }
                        }
                    }
                    rows
                })
                .await;
                let _ = view.update(cx, |this, cx| {
                    if let Some(panel) = &mut this.opencode {
                        panel.suggestions = rows;
                        cx.notify();
                    }
                });
            }));
        } else if let Some(cmd) = text.strip_prefix('/')
            && !cmd.contains(char::is_whitespace)
        {
            panel.suggestions = panel
                .client
                .commands
                .iter()
                .filter(|name| name.starts_with(cmd))
                .take(5)
                .map(|name| Suggestion::Command(format!("/{name}")))
                .collect();
        }
        cx.notify();
    }

    pub(super) fn oc_attach(
        &mut self,
        path: Option<PathBuf>,
        edit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.root.as_ref() else {
            return;
        };
        let buffer = self.buffers.iter().find(|b| match &path {
            Some(path) => b.path == *path,
            None => Some(b.id) == self.active,
        });
        let Some(file) = path.as_ref().or_else(|| buffer.map(|b| &b.path)) else {
            self.status = "Откройте файл для добавления контекста".into();
            cx.notify();
            return;
        };
        let Ok(relative) = file.strip_prefix(root) else {
            self.status = "Файл вне проекта".into();
            cx.notify();
            return;
        };
        if sensitive(file) {
            self.status = "Этот файл исключён из вложений OpenCode".into();
            cx.notify();
            return;
        }
        let mut label = relative.display().to_string();
        let uri = self.uri_for(file);
        let block = if let Some(buffer) = buffer {
            let state = buffer.editor.read(cx);
            let range = state.selected_range();
            if path.is_none() && !range.is_empty() {
                let start = state.text().offset_to_position(range.start);
                let end = state.text().offset_to_position(range.end);
                label.push_str(&format!(
                    ":{}:{}–{}:{}",
                    start.line + 1,
                    start.character + 1,
                    end.line + 1,
                    end.character + 1
                ));
                json!({"type":"text","text":format!("Выделение в {label}:\n{}",state.selected_text()),"annotations":{"audience":["assistant"]}})
            } else {
                json!({"type":"resource","resource":{"uri":uri,"text":state.text().to_string()}})
            }
        } else {
            json!({"type":"resource_link","name":label,"uri":uri})
        };
        self.oc_show(window, cx);
        let Some(panel) = &mut self.opencode else {
            return;
        };
        panel.attachments.retain(|a| a.label != label);
        panel.attachments.push(Attachment { label, block });
        if edit && panel.input.read(cx).value().is_empty() {
            panel.input.update(cx, |input, cx| {
                input.insert("Измени приложенный код: ", window, cx)
            });
        }
        cx.notify();
    }

    fn oc_add_attachment(&mut self, label: String, block: Value, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.opencode else {
            return;
        };
        panel.attachments.retain(|a| a.label != label);
        panel.attachments.push(Attachment { label, block });
        cx.notify();
    }

    fn oc_attach_text(&mut self, label: String, text: String, cx: &mut Context<Self>) {
        let block = json!({
            "type": "text",
            "text": text,
            "annotations": {"audience": ["assistant"]}
        });
        self.oc_add_attachment(label, block, cx);
    }

    fn oc_attach_symbol(
        &mut self,
        path: PathBuf,
        relative: String,
        line: u32,
        name: String,
        kind: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if sensitive(&path) {
            self.status = "Этот файл исключён из вложений OpenCode".into();
            cx.notify();
            return;
        }
        let label = if kind.is_empty() {
            format!("{name} · {relative}:{line}")
        } else {
            format!("{kind} {name} · {relative}:{line}")
        };
        self.oc_show(window, cx);
        cx.spawn(async move |view, cx| {
            let text = smol::unblock(move || {
                let source = corvus_core::context::read_text(&path, 512 * 1024).unwrap_or_default();
                let lines: Vec<&str> = source.lines().collect();
                if lines.is_empty() {
                    return format!("{relative}:{line} {name}");
                }
                let center = (line.max(1) as usize - 1).min(lines.len() - 1);
                let start = center.saturating_sub(3);
                let end = (center + 6).min(lines.len());
                let mut out = format!("Символ {name} · {relative}:{}-{}\n", start + 1, end);
                for (offset, source_line) in lines[start..end].iter().enumerate() {
                    out.push_str(&format!("{}: {}\n", start + offset + 1, source_line));
                }
                out
            })
            .await;
            let _ = view.update(cx, |this, cx| {
                this.oc_attach_text(label, text, cx);
            });
        })
        .detach();
    }

    /// Collect open buffers, LSP symbols and project-search hits and attach
    /// the budgeted block to the current OpenCode draft as a text attachment.
    pub(super) fn oc_attach_context(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.root.is_none() {
            self.status = "Сначала откройте проект".into();
            cx.notify();
            return;
        }
        let instruction = self
            .opencode
            .as_ref()
            .map(|panel| panel.input.read(cx).value().to_string())
            .unwrap_or_default();
        let selection = self
            .buffers
            .iter()
            .find(|buffer| Some(buffer.id) == self.active)
            .and_then(|buffer| {
                let state = buffer.editor.read(cx);
                let range = state.selected_range();
                (!range.is_empty()).then(|| state.selected_text().to_string())
            });
        let request = self.context_request(cx, &instruction, selection.as_deref());
        let generation = self.project_generation;
        self.oc_show(window, cx);
        self.status = "Контекст AI · собираю буферы, символы и поиск…".into();
        cx.notify();
        cx.spawn(async move |view, cx| {
            let rendered = smol::unblock(move || request.render()).await;
            let _ = view.update(cx, |this, cx| {
                if this.project_generation != generation {
                    return;
                }
                if rendered.trim().is_empty() {
                    this.status = "Контекст AI · нет доступных данных".into();
                    cx.notify();
                    return;
                }
                let chars = rendered.chars().count();
                let label = format!("Контекст AI · {chars} симв.");
                let block = json!({
                    "type": "text",
                    "text": format!("Контекст проекта ({chars} символов):\n{rendered}"),
                    "annotations": {"audience": ["assistant"]}
                });
                if let Some(panel) = &mut this.opencode {
                    panel
                        .attachments
                        .retain(|old| !old.label.starts_with("Контекст AI"));
                    panel.attachments.push(Attachment { label, block });
                }
                this.status = format!("OpenCode · контекст приложен · {chars} симв.");
                cx.notify();
            });
        })
        .detach();
    }

    fn oc_choose(&mut self, item: Suggestion, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.opencode else {
            return;
        };
        let command = matches!(item, Suggestion::Command(_));
        let text = panel.input.read(cx).value().to_string();
        let value = if command {
            format!("{} ", item.label())
        } else if let Some(at) = text.rfind('@') {
            text[..at].to_string()
        } else {
            return;
        };
        panel.input.update(cx, |input, cx| {
            input.set_value(value.clone(), window, cx);
            input.set_selected_range(value.len()..value.len(), cx);
            input.focus(window, cx);
        });
        panel.suggestions.clear();
        panel.search = None;
        if !command && let Some(root) = self.root.clone() {
            match item {
                Suggestion::File(path) => self.oc_attach(
                    Some(root.join(path.replace('/', std::path::MAIN_SEPARATOR_STR))),
                    false,
                    window,
                    cx,
                ),
                Suggestion::Retrieval { path, line, text } => {
                    let label = format!("{path}:{line}");
                    let body = format!("Поиск по проекту · {label}\n{text}");
                    self.oc_attach_text(label, body, cx);
                }
                Suggestion::Symbol {
                    path,
                    relative,
                    line,
                    name,
                    kind,
                } => self.oc_attach_symbol(path, relative, line, name, kind, window, cx),
                Suggestion::Command(_) => {}
            }
        }
        cx.notify();
    }

    pub(super) fn ai_prompt(
        &mut self,
        text: &str,
        attach: bool,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        if attach {
            self.oc_attach(None, false, w, c)
        } else {
            self.oc_show(w, c)
        }
        if let Some(p) = &self.opencode {
            p.input.update(c, |i, c| i.insert(text, w, c))
        }
    }
    fn oc_cursor(&mut self, step: isize, c: &mut Context<Self>) {
        if let Some(p) = &mut self.opencode
            && !p.suggestions.is_empty()
        {
            p.composer.cursor = (p.composer.cursor as isize + step)
                .rem_euclid(p.suggestions.len() as isize) as usize;
            c.stop_propagation();
            c.notify()
        } else {
            c.propagate()
        }
    }
    fn oc_action(&mut self, action: impl FnOnce(&mut Client), cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.opencode {
            action(&mut panel.client);
            if matches!(panel.client.busy, Some(Pending::New | Pending::Load)) {
                panel.selected = None;
                panel.scroll = ScrollHandle::new();
                panel.scroll.scroll_to_bottom();
            }
            cx.notify();
        }
    }

    pub(super) fn oc_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let connected = self.opencode.is_some();
        self.oc_show(window, cx);
        if connected {
            self.oc_switch(None, window, cx);
        } else if let Some(p) = &mut self.opencode {
            p.client.new_on_connect = true;
        }
    }
}

impl IdeApp {
    fn oc_history(&self, panel: &Panel, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.weak_entity();
        Button::new("oc-sessions")
            .small()
            .ghost()
            .icon(IconName::Clock)
            .label("Сессии ▾")
            .tooltip("Открыть сессию из истории")
            .disabled(!panel.can_switch_session())
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, cx| {
                let Ok((items, cursor)) = view.read_with(cx, |this, _| {
                    this.opencode
                        .as_ref()
                        .map(|p| (p.client.sessions.clone(), p.client.cursor.is_some()))
                        .unwrap_or_default()
                }) else {
                    return menu;
                };
                menu = menu.max_w(px(400.)).max_h(px(420.)).scrollable(true);
                let search = view.clone();
                let refresh = view.clone();
                menu = menu
                    .item(
                        PopupMenuItem::new("Найти сессию…").on_click(move |_, w, c| {
                            let _ = search.update(c, |a, c| a.oc_sessions(w, c));
                        }),
                    )
                    .item(
                        PopupMenuItem::new("Обновить список").on_click(move |_, _, cx| {
                            let _ = refresh
                                .update(cx, |this, cx| this.oc_action(|c| c.list(false), cx));
                        }),
                    )
                    .separator();
                for (id, title) in items {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(compact(&title, 50)).on_click(
                        move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.oc_switch(Some(id.clone()), window, cx)
                            });
                        },
                    ));
                }
                if cursor {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new("Загрузить ещё…").on_click(
                        move |_, _, cx| {
                            let _ =
                                view.update(cx, |this, cx| this.oc_action(|c| c.list(true), cx));
                        },
                    ));
                }
                menu
            })
            .into_any_element()
    }

    fn oc_options(&self, panel: &Panel, cx: &mut Context<Self>) -> AnyElement {
        let mut row = h_flex().min_w(px(0.)).flex_1().flex_wrap();
        let mut choices: Vec<_> = panel.client.choices.iter().enumerate().collect();
        choices.sort_by_key(|(_, c)| match c.id.as_str() {
            "model" => 0,
            "effort" => 1,
            "mode" => 2,
            _ => 3,
        });
        let mut context = Some(self.context_button(panel, cx));
        for (i, choice) in choices {
            let view = cx.weak_entity();
            let key = choice.id.clone();
            let title = match key.as_str() {
                "mode" => "Агент",
                "model" => "Модель",
                "effort" => "Усилие",
                _ => "Параметр",
            };
            let name = choice.name.split(" / ").last().unwrap_or(&choice.name);
            let name = compact(name, if key == "model" { 25 } else { 15 });
            let button = Button::new(("oc-config", i))
                .small()
                .ghost()
                .label(format!("{name} ▾"))
                .tooltip(format!("{title} · {}", choice.name))
                .disabled(!panel.client.ready())
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, cx| {
                    let options = view
                        .read_with(cx, |this, _| {
                            this.opencode.as_ref().and_then(|p| {
                                p.client
                                    .choices
                                    .iter()
                                    .find(|c| c.id == key)
                                    .map(|c| c.options.clone())
                            })
                        })
                        .ok()
                        .flatten()
                        .unwrap_or_default();
                    menu = menu
                        .max_h(px(360.))
                        .max_w(px(440.))
                        .scrollable(true)
                        .label(title);
                    for (value, label) in options {
                        let key = key.clone();
                        let view = view.clone();
                        menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.oc_action(|c| c.configure(&key, &value), cx)
                            });
                        }));
                    }
                    menu
                });
            row = row.child(div().w(px(1.)).h(px(15.)).bg(rgb(cli::BORDER)));
            row = if choice.id == "mode" {
                row.child(
                    h_flex()
                        .flex_shrink_0()
                        .child(button)
                        .children(context.take()),
                )
            } else {
                row.child(button)
            };
        }
        row.children(context).into_any_element()
    }

    fn chat_viewport(
        &self,
        history: impl IntoElement,
        scroll: &ScrollHandle,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let bottom = at_bottom(scroll);
        // Markdown and code blocks may gain height after the first layout.
        let previous_max = scroll.max_offset().y;
        let follow_layout = bottom
            && self
                .opencode
                .as_ref()
                .is_some_and(|p| p.preview.is_some() || p.selected.is_none());
        let handle = scroll.clone();
        let view = cx.entity_id();
        v_flex()
            .relative()
            .flex_1()
            .min_h(px(0.))
            .child(history)
            .child(Scrollbar::vertical(scroll).mode(ScrollbarMode::Always))
            .children((!bottom).then(|| {
                h_flex()
                    .absolute()
                    .bottom_2()
                    .left_0()
                    .right_0()
                    .justify_center()
                    .child(
                        Button::new("oc-latest")
                            .small()
                            .icon(IconName::ArrowDown)
                            .label("К последнему сообщению")
                            .on_click(cx.listener(|a, _, _, c| {
                                if let Some(preview) =
                                    a.opencode.as_ref().and_then(|p| p.preview.as_ref())
                                {
                                    preview.scroll.scroll_to_bottom();
                                    c.notify();
                                } else {
                                    a.chat_jump(None, c)
                                }
                            })),
                    )
            }))
            // Programmatic jumps and layout changes update offsets after rendering.
            .on_children_prepainted(move |_, _, cx| {
                if follow_layout && handle.max_offset().y > previous_max && !at_bottom(&handle) {
                    handle.scroll_to_bottom();
                }
                if bottom != at_bottom(&handle) {
                    cx.notify(view)
                }
            })
    }

    pub(super) fn oc_panel(&self, width: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = self.opencode.as_ref().filter(|p| p.visible)?;
        let client = &panel.client;
        let busy = client.busy == Some(Pending::Prompt);
        let primary = ButtonCustomVariant::new(cx)
            .color(rgb(cli::PRIMARY).into())
            .foreground(rgb(cli::BG).into())
            .hover(rgb(0xffd9bf).into())
            .active(rgb(0xeeb38d).into());
        let muted = rgb(cli::MUTED);
        let border = rgb(cli::BORDER);
        let bg = rgb(cli::BG);
        let composer_bg = rgb(cli::PANEL);

        let green = rgb(cli::SUCCESS);
        let yellow = rgb(cli::WARNING);
        let text = rgb(cli::TEXT);
        let wide = width > 450.;
        let header = h_flex()
            .h(px(42.))
            .flex_shrink_0()
            .px_3()
            .gap_1()
            .border_b_1()
            .border_color(border)
            .child(Icon::new(IconName::SquareDashed).with_size(px(19.)))
            .child(Label::new("OpenCode").font_semibold().text_size(px(15.)))
            .child(
                Label::new(client.version.clone())
                    .text_sm()
                    .text_color(muted),
            )
            .child(div().size(px(8.)).rounded_full().bg(if client.connected {
                green
            } else {
                yellow
            }))
            .child(div().flex_1())
            .child(
                Button::new("oc-new")
                    .ghost()
                    .small()
                    .icon(IconName::Plus)
                    .tooltip("Новая сессия (Ctrl+Alt+N)")
                    .disabled(!panel.can_switch_session())
                    .on_click(cx.listener(|this, _, window, cx| this.oc_new(window, cx))),
            )
            .child(
                Button::new("oc-restart")
                    .ghost()
                    .small()
                    .icon(IconName::RotateCw)
                    .tooltip("Переподключить OpenCode")
                    .disabled(panel.composer.preparing || busy && !client.cancelling)
                    .on_click(cx.listener(|this, _, window, cx| this.oc_connect(window, cx))),
            )
            .child(
                Button::new("oc-hide")
                    .ghost()
                    .small()
                    .icon(IconName::Close)
                    .tooltip("Скрыть панель (Ctrl+L)")
                    .on_click(cx.listener(|this, _, window, cx| this.oc_toggle(window, cx))),
            );
        if let Some(preview) = &panel.preview {
            return Some(
                v_flex()
                    .size_full()
                    .bg(bg)
                    .text_color(text)
                    .child(header)
                    .child(self.agent_chat(panel, preview, cx))
                    .into_any_element(),
            );
        }
        let mut history = v_flex()
            .id("oc-history")
            .flex_1()
            .min_h(px(0.))
            .px(px(if wide { 20. } else { 12. }))
            .py_5()
            .gap_4()
            .overflow_y_scroll()
            .track_scroll(&panel.scroll);
        if client.messages.is_empty() && client.ready() {
            let intro = "Добавьте выделение через Ctrl+Shift+L или введите @ для поиска файла, символа LSP или строки проекта. Команды доступны через /. Кнопка с документом прикладывает собранный контекст AI.";
            history = history.child(
                v_flex()
                    .py_4()
                    .gap_2()
                    .child(Label::new("Задача для проекта").font_semibold())
                    .child(div().text_sm().text_color(muted).child(intro))
                    .child(
                        ["Объясни код", "Найди ошибки", "Напиши тесты"]
                            .into_iter()
                            .enumerate()
                            .fold(h_flex().flex_wrap().gap_1(), |row, (i, text)| {
                                row.child(
                                    Button::new(("oc-quick", i)).small().label(text).on_click(
                                        cx.listener(move |a, _, w, c| {
                                            a.ai_prompt(text, true, w, c)
                                        }),
                                    ),
                                )
                            }),
                    ),
            );
        }
        let rows = panel.history_rows();
        if rows.older {
            let first = rows.message(0);
            history = history.child(
                Button::new("oc-older")
                    .small()
                    .ghost()
                    .label("Загрузить предыдущие сообщения")
                    .on_click(cx.listener(move |a, _, _, c| {
                        if let Some(p) = &mut a.opencode {
                            p.composer.history_limit = p.composer.history_limit.max(80) + 80;
                            p.reveal_message(first);
                            c.notify()
                        }
                    })),
            )
        }
        for i in rows.indices {
            history =
                history.child(self.chat_row(i, &client.messages[i], panel.selected == Some(i), cx));
        }
        let history = history.on_scroll(cx.listener(|this, _, _, cx| {
            if let Some(p) = &mut this.opencode {
                p.selected = None;
                cx.notify();
            }
        }));
        let mut footer = v_flex()
            .id("oc-message-drop")
            .drag_over::<ExternalPaths>(|style, _, _, _| style.border_color(rgb(cli::PRIMARY)))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, w, c| this.drop_images(paths, w, c)))
            .flex_shrink_0()
            .border_1()
            .rounded_xl()
            .border_color(rgb(0x737477))
            .pt_2()
            .bg(composer_bg)
            .gap_1();
        let reviews = self.agent_reviews();
        if reviews > 0 {
            footer = footer.child(
                Button::new("oc-review")
                    .small()
                    .primary()
                    .label(format!("Правки · {reviews}"))
                    .on_click(cx.listener(|a, _, _, c| a.review_agent(c))),
            );
        }
        if let Some(permission) = client.permissions.front() {
            let mut buttons = h_flex().gap_1().flex_wrap();
            for (i, (value, label)) in permission.options.iter().enumerate() {
                let id = permission.id.clone();
                let value = value.clone();
                buttons = buttons.child(
                    Button::new(("oc-allow", i))
                        .small()
                        .label(label.clone())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.oc_action(|client| client.decide(&id, &value), cx)
                        })),
                );
            }
            footer = footer.child(
                v_flex()
                    .px_3()
                    .py_2()
                    .gap_1()
                    .child(
                        Label::new("OpenCode запрашивает разрешение")
                            .text_xs()
                            .text_color(yellow),
                    )
                    .child(
                        div()
                            .id("oc-permission")
                            .max_h(px(120.))
                            .overflow_y_scroll()
                            .text_sm()
                            .child(permission.title.clone()),
                    )
                    .child(buttons),
            );
        }
        footer = footer.children(self.queue_panel(panel, cx));
        for (i, suggestion) in panel.suggestions.iter().enumerate() {
            let item = suggestion.clone();
            let text = suggestion.label();
            footer = footer.child(
                Button::new(("oc-suggest", i))
                    .ghost()
                    .small()
                    .label(format!(
                        "{}{}",
                        if i == panel.composer.cursor {
                            "› "
                        } else {
                            ""
                        },
                        compact(&text, 54)
                    ))
                    .tooltip(text)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.oc_choose(item.clone(), window, cx)
                    })),
            );
        }
        if !panel.attachments.is_empty() {
            let mut tags = h_flex().flex_wrap().gap_1().px_2();
            for (i, a) in panel.attachments.iter().enumerate() {
                tags = tags.child(
                    Button::new(("oc-remove", i))
                        .small()
                        .label(format!("{} ×", compact(&a.label, 32)))
                        .tooltip(a.label.clone())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(p) = &mut this.opencode
                                && i < p.attachments.len()
                            {
                                p.attachments.remove(i);
                                cx.notify();
                            }
                        })),
                );
            }
            footer = footer.child(
                div()
                    .id("oc-tags")
                    .max_h(px(82.))
                    .overflow_y_scroll()
                    .child(tags),
            );
        }
        footer =
            footer.child(
                div()
                    .px_2()
                    .capture_action(cx.listener(
                        |a, _: &gpui_kit::component::input::Paste, w, c| a.paste_image(w, c),
                    ))
                    .capture_action(cx.listener(|a, _: &super::MoveDown, _, c| a.oc_cursor(1, c)))
                    .capture_action(cx.listener(|a, _: &super::MoveUp, _, c| a.oc_cursor(-1, c)))
                    .capture_action(cx.listener(|a, _: &super::Escape, _, c| {
                        if let Some(p) = &mut a.opencode
                            && !p.suggestions.is_empty()
                        {
                            p.suggestions.clear();
                            c.stop_propagation();
                            c.notify()
                        } else {
                            c.propagate()
                        }
                    }))
                    .capture_action(cx.listener(|this, e: &Enter, window, cx| {
                        if !e.shift {
                            cx.stop_propagation();
                            this.submit(window, cx);
                        } else {
                            cx.propagate();
                        }
                    }))
                    .child(Textarea::new(&panel.input).appearance(false)),
            );
        let mut actions = h_flex()
            .flex_wrap()
            .px_2()
            .pb_2()
            .gap_1()
            .child(
                Button::new("oc-attach")
                    .small()
                    .ghost()
                    .icon(IconName::Paperclip)
                    .tooltip("Прикрепить изображение · Ctrl+V или перетащите файл сюда")
                    .on_click(cx.listener(|this, _, w, c| this.pick_image(w, c))),
            )
            .child(
                Button::new("oc-attach-code")
                    .small()
                    .ghost()
                    .icon(IconName::FileCode)
                    .tooltip("Добавить выделение или активный файл")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.oc_attach(None, false, window, cx)),
                    ),
            )
            .child(
                Button::new("oc-attach-context")
                    .small()
                    .ghost()
                    .icon(IconName::FileText)
                    .tooltip("Приложить контекст AI: открытые буферы, символы LSP и поиск")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.oc_attach_context(window, cx)),
                    ),
            )
            .child(self.oc_options(panel, cx));
        if !busy && !panel.composer.preparing && (!client.ready() || client.status != "Готов")
        {
            footer = footer.child(
                div()
                    .px_3()
                    .pb_1()
                    .text_xs()
                    .text_color(if client.ready() { green } else { yellow })
                    .child(compact(&client.status, 120)),
            );
        }
        if client.failed_prompt.is_some() {
            actions = actions.child(
                Button::new("oc-retry")
                    .small()
                    .ghost()
                    .label("Вернуть текст")
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(p) = &mut this.opencode
                            && let Some(text) = p.client.failed_prompt.take()
                        {
                            p.input
                                .update(cx, |input, cx| input.insert(text, window, cx));
                            cx.notify();
                        }
                    })),
            );
        }
        if busy && panel.has_prompt(cx) {
            actions = actions.child(
                Button::new("oc-queue")
                    .small()
                    .ghost()
                    .icon(IconName::ListPlus)
                    .tooltip("В очередь")
                    .on_click(cx.listener(|a, _, w, c| a.submit(w, c))),
            )
        }
        actions = if busy {
            actions.child(
                Button::new("oc-stop")
                    .small()
                    .custom(primary)
                    .label("■")
                    .tooltip("Стоп")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(p) = &mut this.opencode {
                            p.composer.paused = true
                        }
                        this.oc_action(Client::cancel, cx)
                    })),
            )
        } else {
            actions.child(
                Button::new("oc-send")
                    .small()
                    .custom(primary)
                    .icon(IconName::Send)
                    .tooltip("Отправить · Enter")
                    .disabled(!client.ready() || !panel.has_prompt(cx))
                    .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
            )
        };
        Some(
            v_flex()
                .size_full()
                .bg(bg)
                .text_color(text)
                .child(header)
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .px_2()
                        .h(px(40.))
                        .gap_1()
                        .border_b_1()
                        .border_color(border)
                        .child(self.oc_history(panel, cx))
                        .child(div().w(px(1.)).h(px(18.)).bg(border))
                        .child(self.session_tabs(panel, cx))
                        .child(self.mode_select(panel, cx)),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(border)
                        .gap_1()
                        .px_2()
                        .py_1()
                        .flex_wrap()
                        .child(self.chat_toolbar(panel, cx))
                        .child(div().w(px(1.)).h(px(16.)).bg(border))
                        .child(self.oc_tools(cx))
                        .child(div().flex_1())
                        .child(
                            Button::new("oc-size")
                                .ghost()
                                .small()
                                .icon(if wide {
                                    IconName::ChevronsRight
                                } else {
                                    IconName::ChevronsLeft
                                })
                                .tooltip(if wide {
                                    "Сузить панель"
                                } else {
                                    "Расширить панель"
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let size = if wide { 412. } else { 600. };
                                    this.set_panel_size(super::panels::Panel::Chat, size, cx);
                                })),
                        ),
                )
                .children(self.find_panel(panel, cx))
                .child(self.chat_viewport(history, &panel.scroll, cx))
                .children(self.activity_panel(panel, cx))
                .children(self.agents_panel(panel, cx))
                .child(
                    div()
                        .id("oc-controls")
                        .px(px(if wide { 18. } else { 10. }))
                        .pb_4()
                        .pt_2()
                        .max_h(relative(0.75))
                        .flex_shrink_0()
                        .overflow_y_scroll()
                        .child(footer.child(self.context_panel(panel, cx)).child(actions)),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Client, compact, mention, sensitive, transport};
    use std::{path::Path, time::Duration};
    #[test]
    fn history_uses_last_step_and_cached_model_limit() {
        let root = tempfile::tempdir().unwrap();
        let fixture = r#"
import sqlite3, json, base64, gzip
db = sqlite3.connect(":memory:")
db.executescript("""
    CREATE TABLE session_v2(id, model);
    CREATE TABLE session_message(session_id, type, seq, data);
    CREATE TABLE kv(key, value, time_updated);
    INSERT INTO session_v2 VALUES ('a', NULL);
    INSERT INTO session_message VALUES ('a','assistant',1,'{"tokens":{"input":9999}}');
    INSERT INTO session_message VALUES ('a','assistant',2,
      '{"model":{"providerID":"p","id":"m"},"tokens":{"input":100,"output":20,"reasoning":3,"cache":{"read":40,"write":5}}}');
""")
assert session_usage(db, "missing") is None
assert session_usage(db, "a") == (168, 0)
catalog = [{"info":{"id":"p"},"models":[{"id":"m","limit":{"context":8000}}]}]
base = base64.b64encode(gzip.compress(json.dumps(catalog).encode())).decode()
db.execute("INSERT INTO kv VALUES ('models-dev:v7:catalog', ?, 1)", (json.dumps({"base":base}),))
assert session_usage(db, "a") == (168, 8000)
"#;
        let script = format!(
            "__name__ = 'test'\n{}\n{fixture}",
            include_str!("opencode/session_usage.py")
        );
        let output = super::super::debugger::python(root.path(), &script)
            .unwrap()
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn compact_history_pages_and_jumps_count_only_visible_rows() {
        use super::{ChatMode, HistoryRows, Role, protocol::Message};
        let message = |role| Message {
            role,
            expanded: false,
            elapsed: None,
            stamp: None,
            agent_name: None,
            text: String::new(),
            attachments: vec![],
        };
        assert!(ChatMode::Full.shows(&Role::Thought));
        assert!(!ChatMode::Compact.shows(&Role::Thought));
        let mut messages = vec![message(Role::User)];
        messages.extend((0..100).map(|i| message(Role::Tool(i.to_string()))));
        messages.push(message(Role::Agent));
        messages.push(message(Role::Notice));
        let compact = HistoryRows::new(&messages, ChatMode::Compact, 80);
        assert_eq!(compact.indices, [0, 101, 102]);
        assert!(!compact.older);
        assert_eq!(compact.row(50), 1);
        assert_eq!(compact.message(1), 101);
        let page = HistoryRows::new(&messages, ChatMode::Compact, 2);
        assert!(page.older);
        assert_eq!(page.message(0), 101);
        assert_eq!(page.row(101), 1);
        assert_eq!(page.message(page.row(102)), 102);
        let full = HistoryRows::new(&messages, ChatMode::Full, 80);
        assert_eq!(full.indices, [0, 1, 101, 102]);
        assert_eq!(full.row(101), 2);
        let hidden = HistoryRows::new(&messages[1..101], ChatMode::Compact, 80);
        assert!(hidden.indices.is_empty() && !hidden.older);
    }

    #[test]
    fn collects_first_and_last_text_in_project() {
        let mut out = std::collections::HashMap::new();
        let root = Path::new("project");
        for (old, new) in [("a", "b"), ("b", "c")] {
            for path in ["x.php", "../secret", ".env"] {
                let update = serde_json::json!({"content":[{"type":"diff","path":path,"oldText":old,"newText":new}]});
                super::capture_diffs(&update, root, None, &mut out)
            }
        }
        assert_eq!(out.len(), 1);
        assert_eq!(out[&root.join("x.php")], ("a".into(), "c".into()));
    }
    #[test]
    fn filters_secret_names_and_email_addresses() {
        for file in [".env", ".env.local", "a/id_rsa", "a/my.PEM", "auth.json"] {
            assert!(sensitive(Path::new(file)));
        }
        assert!(!sensitive(Path::new("main.go")));
        assert_eq!(mention("проверь @сервис"), Some("сервис"));
        assert_eq!(mention("person@example.org"), None);
        assert_eq!(mention("@finished "), None);
        assert_eq!(compact("привет", 3), "при…");
    }

    #[test]
    #[ignore = "requires OpenCode v2 with permission to start its private service"]
    fn real_opencode_isolated_profile() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("test project");
        std::fs::create_dir(&root).unwrap();
        let (cwd, mut command) = transport::launch(&root, None).unwrap();
        for key in [
            "HOME",
            "USERPROFILE",
            "XDG_DATA_HOME",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_STATE_HOME",
        ] {
            command.env(key, temp.path().join(key));
        }
        command
            .env_remove("OPENCODE_CONFIG")
            .env_remove("OPENCODE_CONFIG_CONTENT");
        let (tx, events) = transport::start(command);
        let mut client = Client::new(cwd, tx);
        let drain = |c: &mut Client| {
            while c.busy.is_some() {
                let event = smol::block_on(smol::future::race(
                    async { events.recv().await.unwrap() },
                    async {
                        smol::Timer::after(Duration::from_secs(12)).await;
                        Err("Timeout".into())
                    },
                ));
                c.receive(event.unwrap());
            }
            assert!(c.ready(), "{}", c.status);
        };
        drain(&mut client);
        let first = client.session.clone();
        let mode = client
            .choices
            .iter()
            .find(|c| c.id == "mode")
            .unwrap()
            .options[0]
            .0
            .clone();
        client.configure("mode", &mode);
        drain(&mut client);
        assert_eq!(client.status, "Готов");
        client.open(None);
        drain(&mut client);
        assert_ne!(first, client.session);
        client.list(false);
        drain(&mut client);
        assert!(client.sessions.iter().any(|(id, _)| id == &first));
        client.open(Some(first.clone()));
        drain(&mut client);
        assert_eq!(client.session, first);
        drop(client);
        drop(events);
    }
}
