//! One active ACP session. Keep session IDs and request IDs separate:
//! the server can send permission requests during a streaming prompt.
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::mpsc::Sender;

#[derive(Clone, Debug, PartialEq)]
pub enum Role {
    User,
    Agent,
    Thought,
    Tool(String),
    Notice,
}
fn local_time() -> String {
    jiff::Zoned::now().strftime("%H:%M").to_string()
}
#[derive(Clone)]
pub struct Message {
    pub expanded: bool,
    pub elapsed: Option<std::time::Duration>,
    pub stamp: Option<String>,
    pub agent_name: Option<String>,
    pub role: Role,
    pub text: String,
    pub attachments: Vec<String>,
}
#[derive(Clone)]
pub struct Permission {
    pub id: Value,
    pub title: String,
    pub options: Vec<(String, String)>,
}
#[derive(Clone)]
pub struct Choice {
    pub id: String,
    pub name: String,
    pub options: Vec<(String, String)>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Pending {
    Init,
    List,
    New,
    Load,
    Config,
    Prompt,
}
pub struct Client {
    tx: Sender<Value>,
    cwd: String,
    next: u64,
    pub busy: Option<Pending>,
    pub connected: bool,
    pub new_on_connect: bool,
    pub cancelling: bool,
    pub status: String,
    pub version: String,
    pub sessions: Vec<(String, String)>,
    pub session: String,
    pub choices: Vec<Choice>,
    pub messages: Vec<Message>,
    pub activity: super::activity::Activity,
    pub usage: Option<(u64, u64)>,
    pub permissions: VecDeque<Permission>,
    pub commands: Vec<String>,
    pub cursor: Option<String>,
    pub completed: u64,
    pub failed_prompt: Option<String>,
    draft: String,
    // Compare replay progress without retaining any reasoning content.
    pub(super) progress_units: usize,
    prompt_started: Option<std::time::Instant>,
    phase: Option<&'static str>,
}

impl Drop for Client {
    fn drop(&mut self) {
        if self.busy == Some(Pending::Prompt) && !self.cancelling {
            self.cancel();
        }
    }
}

impl Client {
    pub(super) fn empty(cwd: String, tx: Sender<Value>) -> Self {
        Self {
            tx,
            cwd,
            next: 0,
            busy: None,
            connected: false,
            new_on_connect: false,
            cancelling: false,
            status: "Подключение…".into(),
            version: String::new(),
            sessions: vec![],
            session: String::new(),
            choices: vec![],
            messages: vec![],
            activity: Default::default(),
            usage: None,
            permissions: VecDeque::new(),
            commands: vec![],
            cursor: None,
            completed: 0,
            failed_prompt: None,
            draft: String::new(),
            progress_units: 0,
            prompt_started: None,
            phase: None,
        }
    }

    pub fn new(cwd: String, tx: Sender<Value>) -> Self {
        let mut client = Self::empty(cwd, tx);
        client.request(
            Pending::Init,
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {"plan":{},"subagents":{},"_meta":{"opencode/child-session-updates":true}},
                "clientInfo": {"name": "CorvusIDE", "version": env!("CARGO_PKG_VERSION")}
            }),
        );
        client
    }

    // A preview has one transport reader. Stage the next replay separately so the
    // displayed transcript remains usable while session/load is in flight.
    pub(super) fn reload_preview(&mut self) -> Self {
        let mut replay = Self::empty(self.cwd.clone(), self.tx.clone());
        replay.next = self.next;
        replay.connected = true;
        replay.open(Some(self.session.clone()));
        self.next = replay.next;
        replay
    }

    fn send(&mut self, frame: Value) {
        if self.tx.send(frame).is_err() {
            self.disconnect("Нет связи с OpenCode".into());
        }
    }
    fn request(&mut self, kind: Pending, method: &str, params: Value) {
        self.next += 1;
        self.busy = Some(kind);
        self.send(json!({"jsonrpc":"2.0","id":self.next,"method":method,"params":params}));
    }
    pub fn disconnect(&mut self, error: String) {
        if self.busy == Some(Pending::Prompt) {
            self.failed_prompt = Some(std::mem::take(&mut self.draft));
            self.completed += 1;
        }
        self.connected = false;
        self.busy = None;
        self.permissions.clear();
        self.status = error;
    }
    pub fn list(&mut self, more: bool) {
        if !self.connected || self.busy.is_some() {
            return;
        }
        let mut params = json!({"cwd":self.cwd});
        if more {
            let Some(cursor) = &self.cursor else {
                return;
            };
            params["cursor"] = json!(cursor);
        } else {
            self.sessions.clear();
            self.cursor = None;
        }
        self.status = "Загрузка сессий…".into();
        self.request(Pending::List, "session/list", params);
    }
    pub fn open(&mut self, id: Option<String>) {
        if !self.connected || self.busy.is_some() {
            return;
        }
        self.messages.clear();
        self.progress_units = 0;
        self.phase = None;
        self.activity = Default::default();
        self.usage = None;
        self.choices.clear();
        self.commands.clear();
        self.failed_prompt = None;
        self.session = id.unwrap_or_default();
        self.status = "Открытие сессии…".into();
        if self.session.is_empty() {
            self.request(
                Pending::New,
                "session/new",
                json!({"cwd":self.cwd,"mcpServers":[]}),
            );
        } else {
            self.request(
                Pending::Load,
                "session/load",
                json!({"cwd":self.cwd,"sessionId":self.session,"mcpServers":[]}),
            );
        }
    }
    pub(super) fn restore_usage(&mut self, session: &str, usage: (u64, u64)) -> bool {
        if self.session != session || self.usage.is_some() || self.busy == Some(Pending::Load) {
            return false;
        }
        self.usage = Some(usage);
        true
    }
    pub fn ready(&self) -> bool {
        self.connected && !self.session.is_empty() && self.busy.is_none()
    }
    pub fn configure(&mut self, id: &str, value: &str) {
        if !self.ready() {
            return;
        }
        self.status = "Настройка…".into();
        self.request(
            Pending::Config,
            "session/set_config_option",
            json!({"sessionId":self.session,"configId":id,"value":value}),
        );
    }
    pub fn prompt(&mut self, text: &str, context: Vec<Value>, attachments: Vec<String>) {
        if !self.ready()
            || (text.trim().is_empty() && !context.iter().any(|v| v["type"] == "image"))
        {
            return;
        }
        let mut prompt = Vec::new();
        if !text.trim().is_empty() {
            prompt.push(json!({"type":"text","text":text}));
        }
        prompt.extend(context);
        self.messages.push(Message {
            expanded: false,
            elapsed: None,
            stamp: Some(local_time()),
            agent_name: None,
            role: Role::User,
            text: text.into(),
            attachments,
        });
        self.prompt_started = Some(std::time::Instant::now());
        self.draft = text.to_string();
        self.failed_prompt = None;
        self.phase = None;
        self.status = "Выполняется…".into();
        self.request(
            Pending::Prompt,
            "session/prompt",
            json!({"sessionId":self.session,"prompt":prompt}),
        );
    }
    pub fn cancel(&mut self) {
        if self.busy != Some(Pending::Prompt) {
            return;
        }
        self.permissions.clear();
        self.cancelling = true;
        self.status = "Остановка…".into();
        self.send(
            json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":self.session}}),
        );
    }
    pub fn decide(&mut self, id: &Value, option: &str) {
        let Some(p) = self.permissions.front() else {
            return;
        };
        if &p.id != id || !p.options.iter().any(|(value, _)| value == option) {
            return;
        }
        self.permissions.pop_front();
        self.send(json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"selected","optionId":option}}}));
    }
    pub fn receive(&mut self, value: Value) {
        if let Some(method) = value["method"].as_str() {
            let params = &value["params"];
            if method == "session/update" && params["sessionId"] == self.session {
                self.update(&params["update"]);
            } else if let Some(id) = value.get("id") {
                if method == "session/request_permission"
                    && params["sessionId"] == self.session
                    && !self.cancelling
                    && self.busy == Some(Pending::Prompt)
                {
                    let options = params["options"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|v| {
                            Some((
                                v["optionId"].as_str()?.to_owned(),
                                v["name"].as_str()?.to_owned(),
                            ))
                        })
                        .collect::<Vec<_>>();
                    if !options.is_empty() {
                        let tool = &params["toolCall"];
                        let mut title = tool["title"]
                            .as_str()
                            .unwrap_or("Запрос разрешения")
                            .to_string();
                        for key in ["command", "filePath", "path", "url", "pattern"] {
                            if let Some(target) = tool["rawInput"][key].as_str() {
                                title.push('\n');
                                title.push_str(target);
                            }
                        }
                        self.permissions.push_back(Permission {
                            id: id.clone(),
                            title,
                            options,
                        });
                        return;
                    }
                }
                if method == "session/request_permission" {
                    self.send(json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"cancelled"}}}));
                } else {
                    self.send(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unsupported client method"}}));
                }
            }
            return;
        }
        if value["id"].as_u64() != Some(self.next) {
            return;
        }
        let Some(kind) = self.busy.take() else {
            return;
        };
        if kind == Pending::Prompt {
            if let Some(start) = self.prompt_started.take()
                && value.get("error").is_none()
                && matches!(
                    value["result"]["stopReason"].as_str(),
                    Some("end_turn") | None
                )
                && let Some(answer) = self
                    .messages
                    .iter_mut()
                    .rev()
                    .take_while(|m| m.role != Role::User)
                    .find(|m| m.role == Role::Agent)
            {
                answer.elapsed = Some(start.elapsed());
            }
            self.cancelling = false;
            self.permissions.clear();
            self.completed += 1;
        }
        if let Some(error) = value.get("error") {
            self.status = error["message"]
                .as_str()
                .unwrap_or("Ошибка OpenCode")
                .chars()
                .take(400)
                .collect();
            if error["code"] == -32000 || error["data"]["errorName"] == "ProviderAuthError" {
                self.status = "Выполните opencode auth login в терминале проекта".into();
            }
            if kind == Pending::Prompt {
                self.failed_prompt = Some(std::mem::take(&mut self.draft));
            }
            if kind == Pending::Load {
                self.session.clear();
            }
            return;
        }
        let r = &value["result"];
        self.status = "Готов".into();
        match kind {
            Pending::Init => {
                if r["protocolVersion"] != 1 {
                    self.disconnect("Неподдерживаемая версия ACP".into());
                    return;
                }
                self.connected = true;
                self.version = r["agentInfo"]["version"]
                    .as_str()
                    .unwrap_or("ACP")
                    .to_string();
                if self.session.is_empty() {
                    self.list(false);
                } else {
                    // A preview connection only loads the requested child.
                    self.open(Some(self.session.clone()));
                }
            }
            Pending::List => {
                let previous_len = self.sessions.len();
                for item in r["sessions"].as_array().into_iter().flatten() {
                    let Some(id) = item["sessionId"].as_str() else {
                        continue;
                    };
                    if item["_meta"]["opencode/child-session"].is_object()
                        || item["parentID"].is_string()
                        || item["parentId"].is_string()
                    {
                        continue;
                    }
                    if !self.sessions.iter().any(|(key, _)| key == id) {
                        self.sessions
                            .push((id.into(), item["title"].as_str().unwrap_or(id).to_string()));
                    }
                }
                let previous_cursor = self.cursor.take();
                self.cursor = r["nextCursor"]
                    .as_str()
                    .filter(|s| !s.is_empty() && Some(*s) != previous_cursor.as_deref())
                    .map(str::to_owned);
                // Entire pages can consist of delegated tasks.
                if self.sessions.len() == previous_len
                    && self.cursor.is_some()
                    && !self.new_on_connect
                {
                    self.list(true);
                    return;
                }
                if self.session.is_empty() {
                    let session = if std::mem::take(&mut self.new_on_connect) {
                        None
                    } else {
                        self.sessions.first().map(|(id, _)| id.clone())
                    };
                    self.open(session);
                }
            }
            Pending::New | Pending::Load | Pending::Config => {
                if kind == Pending::New {
                    let Some(id) = r["sessionId"].as_str() else {
                        self.status = "Не получен ID сессии".into();
                        return;
                    };
                    self.session = id.into();
                    self.sessions
                        .insert(0, (self.session.clone(), "Новая сессия".into()));
                }
                self.options(&r["configOptions"]);
            }
            Pending::Prompt => {
                self.draft.clear();
                self.status = match r["stopReason"].as_str() {
                    Some("cancelled") => "Остановлено",
                    Some("max_tokens") => "Достигнут лимит токенов",
                    _ => "Готов",
                }
                .into();
            }
        }
    }
    fn options(&mut self, options: &Value) {
        let Some(items) = options.as_array() else {
            return;
        };
        self.choices = items
            .iter()
            .filter_map(|item| {
                let id = item["id"].as_str()?.to_string();
                let current = item["currentValue"].as_str()?;
                let options = item["options"]
                    .as_array()?
                    .iter()
                    .filter_map(|v| {
                        Some((
                            v["value"].as_str()?.to_string(),
                            v["name"].as_str()?.to_string(),
                        ))
                    })
                    .collect::<Vec<_>>();
                let name = options
                    .iter()
                    .find(|(v, _)| v == current)
                    .map(|(_, n)| n.clone())
                    .unwrap_or_else(|| current.into());
                Some(Choice { id, name, options })
            })
            .collect();
    }
    pub(super) fn action_label(&self) -> &str {
        self.activity
            .running_tool(&self.messages)
            .or(self.phase)
            .or_else(|| self.activity.progress().2)
            .unwrap_or("В работе…")
    }

    pub(super) fn prompt_label(&self) -> Option<&str> {
        if self.busy != Some(Pending::Prompt) || !self.permissions.is_empty() {
            return None;
        }
        Some(if self.cancelling {
            "Останавливаю…"
        } else {
            self.action_label()
        })
    }

    pub(super) fn update(&mut self, u: &Value) {
        let kind = u["sessionUpdate"].as_str().unwrap_or_default();
        match kind {
            "agent_thought_chunk" | "agent_message_chunk" => {
                self.progress_units += u["content"]["text"].as_str().map_or(0, str::len);
                self.phase = Some(if kind == "agent_message_chunk" {
                    "Пишет ответ…"
                } else {
                    "Обдумывает…"
                });
            }
            "tool_call" | "tool_call_update" => {
                self.progress_units += 1;
                self.phase = None;
            }
            _ => {}
        }
        match kind {
            "usage_update" => {
                self.usage = u["used"].as_u64().zip(u["size"].as_u64());
            }
            "agent_message_chunk" | "user_message_chunk" | "agent_thought_chunk" => {
                let user = u["sessionUpdate"] == "user_message_chunk";
                if user && self.busy == Some(Pending::Prompt) {
                    return;
                }
                let content = &u["content"];
                let attachment = if user {
                    match content["type"].as_str() {
                        Some("resource_link") => {
                            content["name"].as_str().or(content["uri"].as_str())
                        }
                        Some("image") => Some("Изображение"),
                        Some("resource") => content["resource"]["uri"].as_str(),
                        _ => None,
                    }
                } else {
                    None
                };
                let text = content["text"].as_str().unwrap_or_default();
                if text.is_empty() && attachment.is_none() {
                    return;
                }
                let role = match kind {
                    "user_message_chunk" => Role::User,
                    "agent_thought_chunk" => Role::Thought,
                    _ => Role::Agent,
                };
                if self.messages.last().is_none_or(|last| last.role != role) {
                    self.messages.push(Message {
                        expanded: false,
                        elapsed: None,
                        stamp: (self.busy == Some(Pending::Prompt)).then(local_time),
                        agent_name: (self.busy == Some(Pending::Prompt))
                            .then(|| {
                                self.choices
                                    .iter()
                                    .find(|c| c.id == "mode")
                                    .map(|c| c.name.clone())
                            })
                            .flatten(),
                        role,
                        text: String::new(),
                        attachments: vec![],
                    });
                }
                if let Some(last) = self.messages.last_mut() {
                    last.text.push_str(text);
                    if let Some(name) = attachment {
                        last.attachments.push(name.into());
                    }
                }
            }
            "tool_call" | "tool_call_update" | "plan" | "plan_update" | "plan_removed"
            | "subagent_update" => {
                self.activity.update(u, &mut self.messages);
            }
            "config_option_update" => self.options(&u["configOptions"]),
            "session_info_update" => {
                if let Some(title) = u["title"].as_str()
                    && let Some(item) = self.sessions.iter_mut().find(|(id, _)| *id == self.session)
                {
                    item.1 = title.to_string();
                }
            }
            "available_commands_update" => {
                self.commands = u["availableCommands"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v["name"].as_str().map(str::to_owned))
                    .collect()
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, channel};

    fn session() -> (Client, Receiver<Value>) {
        let (tx, rx) = channel();
        let mut c = Client::new("/project".into(), tx);
        assert_eq!(rx.recv().unwrap()["method"], "initialize");
        c.receive(json!({"id":1,"result":{"protocolVersion":1,"agentInfo":{"version":"2.5.1"}}}));
        assert_eq!(rx.recv().unwrap()["params"]["cwd"], "/project");
        c.receive(json!({"id":2,"result":{"sessions":[{"sessionId":"a","title":"Saved"}]}}));
        assert_eq!(rx.recv().unwrap()["method"], "session/load");
        c.receive(json!({"id":3,"result":{"configOptions":[{
            "id":"mode","currentValue":"manager","options":[{"value":"manager","name":"Manager"}]
        }]}}));
        assert!(c.ready());
        assert_eq!(c.choices[0].name, "Manager");
        (c, rx)
    }
    fn update(id: &str, event: Value) -> Value {
        json!({"method":"session/update","params":{"sessionId":id,"update":event}})
    }
    #[test]
    fn session_list_skips_child_pages_before_opening_a_root() {
        let (tx, rx) = channel();
        let mut c = Client::new("/project".into(), tx);
        rx.recv().unwrap();
        c.receive(json!({"id":1,"result":{"protocolVersion":1}}));
        rx.recv().unwrap();
        let child =
            json!({"sessionId":"child","_meta":{"opencode/child-session":{"parentID":"root"}}});
        c.receive(json!({"id":2,"result":{"sessions":[child],"nextCursor":"more"}}));
        assert_eq!(rx.recv().unwrap()["params"]["cursor"], "more");
        c.receive(
            json!({"id":3,"result":{"sessions":[child,{"sessionId":"root","title":"Субагенты"}]}}),
        );
        assert_eq!(rx.recv().unwrap()["params"]["sessionId"], "root");
        assert_eq!(c.sessions, [("root".into(), "Субагенты".into())]);
    }

    #[test]
    fn new_session_on_connect_does_not_load_or_replace_existing_history() {
        let (tx, rx) = channel();
        let mut c = Client::new("/project".into(), tx);
        c.new_on_connect = true;
        rx.recv().unwrap();
        c.receive(json!({"id":1,"result":{"protocolVersion":1}}));
        rx.recv().unwrap();
        c.receive(json!({"id":2,"result":{"sessions":[{"sessionId":"saved"}]}}));
        assert_eq!(rx.recv().unwrap()["method"], "session/new");
        c.receive(json!({"id":3,"result":{"sessionId":"new"}}));
        assert!(c.ready());
        assert_eq!(c.session, "new");
        assert_eq!(c.sessions[1].0, "saved");
    }
    #[test]
    fn image_only_prompt_has_no_empty_text_block() {
        let (mut client, rx) = session();
        let image = json!({"type":"image","data":"AAAA","mimeType":"image/png"});
        client.prompt("", vec![image.clone()], vec!["test.png".into()]);
        let frame = rx.try_recv().unwrap();
        assert_eq!(frame["params"]["prompt"], json!([image]));
        assert_eq!(client.messages[0].attachments, ["test.png"]);
    }
    #[test]
    fn delegated_sessions_can_outlive_the_parent_turn() {
        let (mut client, _rx) = session();
        client.update(&json!({"sessionUpdate":"tool_call","toolCallId":"t","name":"subagent","rawInput":{"agent":"dev","sessionId":"child"},"status":"in_progress"}));
        assert!(client.activity.agents["child"].running());
        client.update(
            &json!({"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed"}),
        );
        assert_eq!(client.activity.agents["child"].state, "completed");
        client.update(
            &json!({"sessionUpdate":"subagent_update","sessionId":"child","state":"running"}),
        );
        assert!(client.activity.agents["child"].running());
        client.prompt("next", vec![], vec![]);
        assert!(client.activity.agents["child"].running());
    }

    #[test]
    fn activity_survives_partial_updates_and_resets_on_session_change() {
        let (mut client, _rx) = session();
        for event in [
            json!({"sessionUpdate":"tool_call","toolCallId":"t","title":"Task","rawInput":{"subagent_type":"developer","description":"Fix"}}),
            json!({"sessionUpdate":"tool_call_update","toolCallId":"t","content":[{"type":"content","content":{"type":"text","text":"passed"}}]}),
            json!({"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed"}),
            json!({"sessionUpdate":"plan","entries":[{"content":"First","status":"in_progress"}]}),
            json!({"sessionUpdate":"plan","entries":[{"content":"Done","status":"completed"}]}),
            json!({"sessionUpdate":"subagent_update","sessionId":"child","title":"Reviewer","state":{"state":"running"}}),
        ] {
            client.receive(update("a", event));
        }
        assert_eq!(client.messages.len(), 1);
        assert!(client.activity.tools["t"].input.contains("Fix"));
        assert_eq!(client.activity.tools["t"].output, "passed");
        assert_eq!(client.activity.agents["task:t"].state, "completed");
        assert_eq!(client.activity.agents["child"].state, "running");
        assert_eq!(client.activity.plan_summary(), ["✓  Done"]);
        client.open(None);
        assert!(client.activity.plan_summary().is_empty());
        assert!(client.activity.tools.is_empty());
        assert!(client.activity.agents.is_empty());
    }
    #[test]
    fn chat_progress_and_file_counts_follow_updates() {
        let (mut client, _rx) = session();
        client.receive(update("a",json!({"sessionUpdate":"plan","entries":[{"content":"Read","status":"completed"},{"content":"Edit","status":"in_progress"},{"content":"Test","status":"pending"}]})));
        assert_eq!(client.activity.progress(), (2, 3, Some("Edit")));
        client.receive(update("a",json!({"sessionUpdate":"tool_call","toolCallId":"t","content":[{"type":"diff","path":"lib.rs","oldText":"a\nb\n","newText":"a\nc\nd\n"}]})));
        client.receive(update(
            "a",
            json!({"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed"}),
        ));
        assert_eq!(client.activity.tools["t"].files, [("lib.rs".into(), 2, 1)]);
    }
    #[test]
    fn live_messages_use_local_time_and_replay_stays_undated() {
        let (mut client, _rx) = session();
        let reply = update(
            "a",
            json!({"sessionUpdate":"agent_message_chunk","content":{"text":"ok"}}),
        );
        client.receive(reply.clone());
        assert!(client.messages[0].stamp.is_none());
        client.prompt("run", vec![], vec![]);
        client.receive(reply);
        assert!(client.messages[1].stamp.is_some());
        assert!(client.messages[2].stamp.is_some());
        assert_eq!(client.messages[2].agent_name.as_deref(), Some("Manager"));
    }
    #[test]
    fn named_plans_can_be_replaced_and_removed() {
        let (mut client, _rx) = session();
        client.receive(update("a",json!({"sessionUpdate":"plan_update","plan":{"planId":"p","type":"markdown","content":"Draft"}})));
        assert_eq!(client.activity.plan_summary(), ["Draft"]);
        client.receive(update(
            "a",
            json!({"sessionUpdate":"plan_removed","planId":"p"}),
        ));
        assert!(client.activity.plan_summary().is_empty());
    }
    #[test]
    fn saved_usage_never_replaces_live_usage_or_crosses_sessions() {
        let (mut client, _rx) = session();
        assert!(client.restore_usage("a", (100, 8000)));
        client.receive(update(
            "a",
            json!({"sessionUpdate":"usage_update","used":200,"size":8000}),
        ));
        assert!(!client.restore_usage("a", (100, 8000)));
        assert_eq!(client.usage, Some((200, 8000)));
        client.open(Some("b".into()));
        assert!(!client.restore_usage("a", (100, 8000)));
        assert_eq!(client.usage, None);
    }

    #[test]
    fn context_is_scoped_to_active_session_and_includes_replayed_files() {
        let (mut client, _rx) = session();
        for (id, used) in [("a", 4800), ("other", 120)] {
            client.receive(update(
                id,
                json!({"sessionUpdate":"usage_update","used":used,"size":8000}),
            ));
        }
        assert_eq!(client.usage, Some((4800, 8000)));
        for content in [
            json!({"type":"text","text":"read"}),
            json!({"type":"resource_link","name":"lib.rs"}),
        ] {
            client.receive(update(
                "a",
                json!({"sessionUpdate":"user_message_chunk","content":content}),
            ));
        }
        assert_eq!(client.messages.len(), 1);
        assert_eq!(client.messages[0].attachments, ["lib.rs"]);
        client.open(None);
        assert_eq!(client.usage, None);
        assert!(client.messages.is_empty());
    }
    #[test]
    fn streams_only_the_active_session_and_matches_request_ids() {
        let (mut c, rx) = session();
        c.prompt(
            "hello",
            vec![json!({"type":"text","text":"selection"})],
            vec![],
        );
        let p = rx.recv().unwrap();
        assert_eq!(p["params"]["prompt"][1]["text"], "selection");
        c.prompt("duplicate", vec![], vec![]);
        assert!(rx.try_recv().is_err());
        for (session, text) in [("a", "one"), ("other", "wrong"), ("a", " two")] {
            c.receive(update(session,json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}})));
        }
        assert_eq!(c.messages[1].text, "one two");
        c.receive(json!({"id":3,"result":{}}));
        assert_eq!(c.busy, Some(Pending::Prompt));
        c.cancel();
        assert_eq!(rx.recv().unwrap()["method"], "session/cancel");
        c.receive(json!({"id":4,"result":{"stopReason":"cancelled"}}));
        assert!(c.ready());
        assert_eq!(c.completed, 1);
    }
    #[test]
    fn permissions_require_an_explicit_valid_choice() {
        let (mut c, rx) = session();
        c.prompt("test", vec![], vec![]);
        rx.recv().unwrap();
        c.receive(
            json!({"method":"session/request_permission","id":"p","params":{
                "sessionId":"a","toolCall":{"title":"write","rawInput":{"filePath":"main.go"}},
                "options":[{"optionId":"reject","name":"Reject"}]
            }}),
        );
        assert_eq!(c.prompt_label(), None);
        assert_eq!(c.permissions.front().unwrap().title, "write\nmain.go");
        c.decide(&json!("p"), "always");
        assert!(rx.try_recv().is_err());
        c.decide(&json!("p"), "reject");
        let answer = rx.recv().unwrap();
        assert_eq!(answer["id"], "p");
        assert_eq!(answer["result"]["outcome"]["optionId"], "reject");
        assert!(c.permissions.is_empty());
        assert!(c.prompt_label().is_some());
    }

    #[test]
    fn duration_belongs_only_to_the_final_answer() {
        let (mut c, _rx) = session();
        c.prompt("test", vec![], vec![]);
        for (kind, text) in [
            ("agent_message_chunk", "plan"),
            ("agent_thought_chunk", "..."),
            ("agent_message_chunk", "done"),
        ] {
            c.receive(update(
                "a",
                json!({"sessionUpdate":kind,"content":{"text":text}}),
            ));
        }
        c.receive(json!({"id":4,"result":{"stopReason":"end_turn"}}));
        assert!(c.messages[1].elapsed.is_none());
        assert!(c.messages[3].elapsed.is_some());
    }

    #[test]
    fn activity_follows_prompt_events_and_stops_with_the_request() {
        let (mut c, _rx) = session();
        assert_eq!(c.prompt_label(), None);
        c.prompt("test", vec![], vec![]);
        assert_eq!(c.prompt_label(), Some("В работе…"));
        c.receive(update(
            "a",
            json!({"sessionUpdate":"agent_thought_chunk","content":{"text":"..."}}),
        ));
        assert_eq!(c.prompt_label(), Some("Обдумывает…"));
        c.receive(update(
            "a",
            json!({"sessionUpdate":"agent_thought_chunk","content":{"text":"more"}}),
        ));
        assert_eq!(c.messages.len(), 2);
        assert_eq!(c.messages[1].role, Role::Thought);
        assert_eq!(c.messages[1].text, "...more");
        c.receive(update("a",json!({"sessionUpdate":"tool_call","toolCallId":"t","title":"Read lib.rs","status":"in_progress"})));
        assert_eq!(c.prompt_label(), Some("Read lib.rs"));
        c.receive(update(
            "a",
            json!({"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed"}),
        ));
        assert_eq!(c.prompt_label(), Some("В работе…"));
        c.receive(update(
            "a",
            json!({"sessionUpdate":"agent_message_chunk","content":{"text":"ok"}}),
        ));
        assert_eq!(c.prompt_label(), Some("Пишет ответ…"));
        c.cancel();
        assert_eq!(c.prompt_label(), Some("Останавливаю…"));
        c.receive(json!({"id":4,"result":{"stopReason":"cancelled"}}));
        assert_eq!(c.prompt_label(), None);
    }

    #[test]
    fn tracks_tools_and_recovers_rejected_prompt() {
        let (mut c, _rx) = session();
        c.prompt("recover", vec![], vec![]);
        c.receive(update(
            "a",
            json!({"sessionUpdate":"tool_call","title":"Read","toolCallId":"t"}),
        ));
        c.receive(update(
            "a",
            json!({"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed"}),
        ));
        assert_eq!(c.messages.len(), 2);
        assert_eq!(c.messages[1].text, "✓ Read");
        c.receive(json!({"id":4,"error":{"message":"Login required"}}));
        assert_eq!(c.failed_prompt.as_deref(), Some("recover"));
        assert!(c.ready());
    }
}
