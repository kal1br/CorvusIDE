//! ACP reports tool calls incrementally. A status-only update must not erase
//! the original command, result, or the identity of a delegated task.
use super::{
    compact,
    protocol::{Message, Role},
};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Activity {
    pub tools: BTreeMap<String, Tool>,
    pub plans: BTreeMap<String, Vec<PlanLine>>,
    pub agents: BTreeMap<String, Agent>,
    pub agents_collapsed: bool,
    pub completed_expanded: bool,
    pub expanded: bool,
}

pub(super) struct PlanLine {
    marker: Option<&'static str>,
    text: String,
}

#[derive(Default)]
pub(super) struct Tool {
    title: String,
    status: String,
    pub input: String,
    pub output: String,
    pub expanded: bool,
    pub agent: Option<String>,
    pub files: Vec<(String, usize, usize)>,
    pub session: Option<String>,
}

#[derive(Default)]
pub(super) struct Agent {
    pub name: String,
    pub task: String,
    pub state: String,
    pub expanded: bool,
    pub steps: Vec<Step>,
    elapsed: Option<u64>,
    since: Option<std::time::Instant>,
    // A task tool may finish before the delegated session does.
    session_status: bool,
}

#[derive(Default)]
pub(super) struct Step {
    id: String,
    pub title: String,
    pub status: String,
}

impl Agent {
    pub fn record_step(&mut self, update: &Value) {
        match update["sessionUpdate"].as_str() {
            Some("plan" | "plan_update") => {
                let plan = update.get("plan").unwrap_or(update);
                let Some(entries) = plan["entries"].as_array() else {
                    return;
                };
                self.steps = entries
                    .iter()
                    .rev()
                    .filter(|e| matches!(e["status"].as_str(), Some("completed" | "in_progress")))
                    .filter_map(|e| {
                        Some(Step {
                            title: compact(e["content"].as_str()?, 160),
                            status: e["status"].as_str()?.into(),
                            ..Default::default()
                        })
                    })
                    .take(2)
                    .collect();
                self.steps.reverse();
            }
            Some("tool_call" | "tool_call_update") => {
                let Some(id) = update["toolCallId"].as_str() else {
                    return;
                };
                let index = if let Some(i) = self.steps.iter().position(|s| s.id == id) {
                    i
                } else {
                    let Some(title) = update["title"].as_str() else {
                        return;
                    };
                    if self.steps.len() == 2 {
                        self.steps.remove(0);
                    }
                    self.steps.push(Step {
                        id: id.into(),
                        title: compact(title, 160),
                        ..Default::default()
                    });
                    self.steps.len() - 1
                };
                if let Some(status) = update["status"].as_str()
                    && let Some(step) = self.steps.get_mut(index)
                {
                    step.status = status.into();
                }
            }
            _ => {}
        }
    }

    pub fn finished(&self) -> bool {
        matches!(
            self.state.as_str(),
            "completed" | "failed" | "cancelled" | "interrupted" | "idle"
        )
    }

    pub fn seconds(&self) -> Option<u64> {
        self.since
            .map(|start| self.elapsed.unwrap_or(0) + start.elapsed().as_secs())
            .or(self.elapsed)
    }

    pub fn sync_seconds(&mut self, seconds: u64) {
        self.elapsed = Some(seconds);
        self.since = self.running().then(std::time::Instant::now);
    }

    fn change_state(&mut self, status: &str) {
        let was_running = self.running();
        self.state = status.to_owned();
        if self.running() && !was_running {
            self.since = Some(std::time::Instant::now());
        } else if was_running && !self.running() {
            self.elapsed = self.seconds();
            self.since = None;
        }
    }

    pub fn set_status(&mut self, status: &str) {
        self.change_state(status);
        self.session_status = true;
    }

    pub fn running(&self) -> bool {
        matches!(self.state.as_str(), "running" | "busy" | "in_progress")
    }
}

fn display(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => compact(s, 12000),
        _ => compact(
            &serde_json::to_string_pretty(value).unwrap_or_default(),
            12000,
        ),
    }
}

fn describe_content(u: &Value) -> String {
    let mut parts = Vec::new();
    for item in u["content"].as_array().into_iter().flatten().take(32) {
        match item["type"].as_str() {
            Some("content") => parts.push(display(&item["content"]["text"])),
            Some("diff") => parts.push(format!(
                "Изменение {}\nБыло\n{}\nСтало\n{}",
                display(&item["path"]),
                display(&item["oldText"]),
                display(&item["newText"])
            )),
            Some("terminal") => parts.push(format!("Терминал {}", display(&item["terminalId"]))),
            _ => {}
        }
    }
    let text = parts.join("\n");
    if text.trim().is_empty() {
        display(&u["rawOutput"])
    } else {
        compact(&text, 12000)
    }
}

pub(super) fn status(s: &str) -> &'static str {
    match s {
        "completed" => "✓",
        "failed" | "cancelled" | "interrupted" => "×",
        "in_progress" | "running" => "▶",
        "idle" => "○",
        _ => "…",
    }
}

impl Activity {
    pub fn running_tool<'a>(&'a self, messages: &[Message]) -> Option<&'a str> {
        messages
            .iter()
            .rev()
            .take_while(|m| m.role != Role::User)
            .find_map(|m| {
                let Role::Tool(id) = &m.role else { return None };
                let tool = self.tools.get(id)?;
                (matches!(
                    tool.status.as_str(),
                    "in_progress" | "running" | "pending" | ""
                ) && !tool.title.is_empty())
                .then_some(tool.title.as_str())
            })
    }

    pub fn update(&mut self, u: &Value, messages: &mut Vec<Message>) {
        match u["sessionUpdate"].as_str() {
            Some("plan" | "plan_update" | "plan_removed") => {
                let plan = u.get("plan").unwrap_or(u);
                let key = plan["planId"]
                    .as_str()
                    .or(u["planId"].as_str())
                    .unwrap_or("default")
                    .to_owned();
                if u["sessionUpdate"] == "plan_removed" {
                    self.plans.remove(&key);
                    return;
                }
                let mut entries: Vec<_> = plan["entries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|item| {
                        let name = item["content"].as_str()?;
                        Some(PlanLine {
                            marker: Some(status(item["status"].as_str().unwrap_or_default())),
                            text: compact(name, 500),
                        })
                    })
                    .collect();
                if let Some(text) = plan["content"].as_str() {
                    entries.push(PlanLine {
                        marker: None,
                        text: compact(text, 4000),
                    });
                }
                if entries.is_empty() {
                    self.plans.remove(&key);
                } else {
                    self.plans.insert(key, entries);
                }
            }
            Some("subagent_update") => {
                let Some(id) = u["sessionId"].as_str() else {
                    return;
                };
                if id.is_empty() {
                    return;
                }
                let a = self.agents.entry(id.to_owned()).or_default();
                if let Some(name) = u["title"].as_str() {
                    a.name = compact(name, 80);
                }
                if let Some(task) = u["description"].as_str() {
                    a.task = compact(task, 350);
                }
                if let Some(state) = u.get("state")
                    && let Some(status) = state["state"].as_str().or(state.as_str())
                {
                    a.set_status(status);
                }
            }
            Some("tool_call" | "tool_call_update") => {
                let Some(id) = u["toolCallId"].as_str() else {
                    return;
                };
                let tool = self.tools.entry(id.into()).or_default();
                if let Some(title) = u["title"].as_str() {
                    tool.title = compact(title, 400);
                }
                if let Some(s) = u["status"].as_str() {
                    tool.status = s.into();
                }
                if let Some(input) = u.get("rawInput").filter(|i| !i.is_null()) {
                    tool.input = display(input);
                    if let Some(name) = input["subagent_type"]
                        .as_str()
                        .or(input["subagentType"].as_str())
                        .or_else(|| match u["name"].as_str() {
                            Some("subagent" | "task") => input["agent"].as_str(),
                            _ => None,
                        })
                    {
                        tool.agent = Some(compact(name, 80));
                    }
                }
                if u.get("content").is_some() || u.get("rawOutput").is_some() {
                    let files: Vec<_> = u["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|item| item["type"] == "diff")
                        .take(32)
                        .filter_map(|item| {
                            let name = item["path"].as_str()?;
                            let old = item["oldText"].as_str()?;
                            let new = item["newText"].as_str()?;
                            if old.len() + new.len() > 1024 * 1024 {
                                return None;
                            }
                            let diff = similar::TextDiff::configure()
                                .timeout(std::time::Duration::from_millis(10))
                                .diff_lines(old, new);
                            let (mut added, mut removed) = (0, 0);
                            for op in diff.ops() {
                                if op.tag() != similar::DiffTag::Equal {
                                    added += op.new_range().len();
                                    removed += op.old_range().len();
                                }
                            }
                            Some((name.to_owned(), added, removed))
                        })
                        .collect();
                    if !files.is_empty() {
                        tool.files = files;
                    }
                    let result = describe_content(u);
                    if !result.is_empty() {
                        tool.output = result;
                    }
                }
                let metadata = &u["rawOutput"]["metadata"];
                let session = metadata["sessionID"]
                    .as_str()
                    .or(metadata["sessionId"].as_str())
                    .or_else(|| {
                        tool.agent.as_ref()?;
                        u["rawInput"]["sessionID"]
                            .as_str()
                            .or(u["rawInput"]["sessionId"].as_str())
                            .or(u["sessionId"].as_str())
                    })
                    .filter(|s| !s.is_empty());
                if let Some(key) = session {
                    tool.session = Some(key.into());
                }
                if tool.agent.is_some() || tool.session.is_some() {
                    let pending = format!("task:{id}");
                    // The initial tool call only has a call ID. The result supplies
                    // the ACP session ID, also used by subagent_update.
                    let agent = if let Some(key) = &tool.session {
                        let initial = self.agents.remove(&pending).unwrap_or_default();
                        self.agents
                            .entry(key.clone())
                            .and_modify(|agent| {
                                if agent.task.is_empty() {
                                    agent.task.clone_from(&initial.task);
                                }
                                agent.expanded |= initial.expanded;
                            })
                            .or_insert(initial)
                    } else {
                        self.agents.entry(pending).or_default()
                    };
                    if let Some(name) = &tool.agent {
                        agent.name.clone_from(name);
                    }
                    if let Some(desc) = u["rawInput"]["description"].as_str() {
                        agent.task = compact(desc, 350);
                    }
                    if let Some(state) = metadata["status"].as_str() {
                        agent.set_status(state);
                    } else if !agent.session_status {
                        agent.change_state(&tool.status);
                    }
                }
                let role = Role::Tool(id.into());
                let title = if tool.title.is_empty() {
                    "Инструмент"
                } else {
                    &tool.title
                };
                let text = format!("{} {title}", status(&tool.status));
                if let Some(m) = messages.iter_mut().rev().find(|m| m.role == role) {
                    m.text = text;
                } else {
                    messages.push(Message {
                        expanded: false,
                        elapsed: None,
                        stamp: None,
                        agent_name: None,
                        role,
                        text,
                        attachments: vec![],
                    });
                }
            }
            _ => {}
        }
    }

    pub fn progress(&self) -> (usize, usize, Option<&str>) {
        let mut total = 0;
        let mut done = 0;
        let mut active = None;
        for line in self.plans.values().flatten() {
            match line.marker {
                None => continue,
                Some("✓") => done += 1,
                Some("▶") if active.is_none() => active = Some(line.text.as_str()),
                _ => {}
            }
            total += 1;
        }
        (done + usize::from(active.is_some()), total, active)
    }

    pub fn plan_summary(&self) -> Vec<String> {
        self.plans
            .values()
            .flatten()
            .map(|line| match line.marker {
                Some(marker) => format!("{marker}  {}", line.text),
                None => line.text.clone(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn step_updates_preserve_titles_and_limit_history() {
        let mut agent = Agent::default();
        for title in ["Read", "Edit", "Check"] {
            agent.record_step(&json!({"sessionUpdate":"tool_call","toolCallId":title,"title":title,"status":"in_progress"}));
        }
        agent.record_step(
            &json!({"sessionUpdate":"tool_call_update","toolCallId":"Edit","status":"completed"}),
        );
        assert_eq!(agent.steps.len(), 2);
        assert_eq!(agent.steps[0].title, "Edit");
        assert_eq!(agent.steps[0].status, "completed");
        assert_eq!(agent.steps[1].title, "Check");
        agent.record_step(&json!({"sessionUpdate":"plan","entries":[
            {"content":"Read","status":"completed"},
            {"content":"Build","status":"in_progress"},
            {"content":"Deploy","status":"pending"}
        ]}));
        assert_eq!(agent.steps.len(), 2);
        assert_eq!(agent.steps[1].title, "Build");
    }

    #[test]
    fn task_keeps_open_details_and_timer_when_session_arrives() {
        let mut activity = Activity::default();
        let mut messages = vec![];
        activity.update(
            &json!({"sessionUpdate":"tool_call","toolCallId":"t","status":"in_progress",
            "rawInput":{"subagent_type":"qa","description":"Check"}}),
            &mut messages,
        );
        let agent = activity.agents.get_mut("task:t").unwrap();
        agent.expanded = true;
        agent.sync_seconds(65);
        activity.update(
            &json!({"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed",
            "rawOutput":{"metadata":{"sessionID":"s"}}}),
            &mut messages,
        );
        let agent = &activity.agents["s"];
        assert!(agent.expanded && agent.finished());
        assert_eq!(agent.seconds(), Some(65));
        assert!(agent.since.is_none());
    }
}
