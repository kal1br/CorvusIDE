//! A separate ACP connection can replay the child while the parent streams.
//! Dropping the preview closes its transport without touching the parent.
use super::*;
use std::time::Instant;

const RECHECK: Duration = Duration::from_secs(2);

pub(super) struct Preview {
    pub client: Client,
    id: String,
    pub(super) scroll: ScrollHandle,
    last_event: Option<Instant>,
    last_change: Option<Instant>,
    _reader: Task<()>,
}

// OpenCode prefixes delegated tool IDs on the root connection. A direct
// session/load uses the original IDs, so both streams must use the same key.
fn child_update<'a>(root: &str, frame: &'a mut Value) -> Option<&'a mut Value> {
    let method = frame["method"].as_str()?.trim_start_matches('_');
    if method != "opencode/session/child_update" || frame["params"]["rootSessionId"] != root {
        return None;
    }
    let params = &mut frame["params"];
    let id = params["childSessionId"]
        .as_str()
        .filter(|s| !s.is_empty())?
        .to_owned();
    if let Some(key) = params["update"]["toolCallId"].as_str()
        && let Some(local) = key.strip_prefix(&id).and_then(|k| k.strip_prefix(':'))
    {
        params["update"]["toolCallId"] = json!(local);
    }
    Some(params)
}

async fn read_replay(mut client: Client, events: transport::Events) -> Client {
    while client.busy.is_some() {
        match events.recv().await {
            Ok(Ok(value)) => client.receive(value),
            Ok(Err(err)) => client.disconnect(err),
            Err(_) => client.disconnect("OpenCode завершил работу".into()),
        }
    }
    client
}

fn install_replay(current: &mut Client, mut replay: Client) {
    for (id, tool) in &mut replay.activity.tools {
        tool.expanded = current.activity.tools.get(id).is_some_and(|t| t.expanded);
    }
    for (old, new) in current.messages.iter().zip(&mut replay.messages) {
        if old.role == new.role {
            new.expanded = old.expanded;
        }
    }
    *current = replay;
}

type States = std::collections::BTreeMap<String, (String, Option<u64>)>;

fn read_status(
    root: &Path,
    agent: Option<crate::app::agent::Agent>,
    parent: &str,
) -> Option<States> {
    if let Some(agent) = agent
        && let Some(result) = agent.request(json!({"op":"opencode_children","parent":parent}))
    {
        return serde_json::from_value(result.ok()?).ok();
    }
    let output = crate::app::debugger::python(
        root,
        concat!(
            include_str!("child_status.py"),
            "
import json, sys
print(json.dumps(child_status(sys.argv[1])))"
        ),
    )
    .ok()?
    .arg(parent)
    .output()
    .ok()?;
    serde_json::from_slice(&output.stdout).ok()
}

fn apply_status(client: &mut Client, parent: &str, states: States) -> bool {
    if client.session != parent {
        return false;
    }
    let mut changed = false;
    for (id, (status, seconds)) in states {
        if let Some(agent) = client.activity.agents.get_mut(&id) {
            if agent.state != status {
                agent.set_status(&status);
                changed = true;
            }
            if let Some(seconds) = seconds
                && agent.seconds() != Some(seconds)
            {
                agent.sync_seconds(seconds);
                changed = true;
            }
        }
    }
    changed
}

pub(super) fn watch_status(cx: &mut Context<IdeApp>) -> Task<()> {
    cx.spawn(async move |view, cx| {
        loop {
            smol::Timer::after(RECHECK).await;
            let Ok(request) = view.update(cx, |a, _| {
                let p = a.opencode.as_ref()?;
                if !p.visible
                    || p.client.activity.agents.is_empty()
                    || p.client.busy == Some(Pending::Load)
                {
                    return None;
                }
                Some((a.root.clone()?, a.agent.clone(), p.client.session.clone()))
            }) else {
                break;
            };
            let Some((root, agent, parent)) = request else {
                continue;
            };
            let key = parent.clone();
            let states = smol::unblock(move || read_status(&root, agent, &key)).await;
            let _ = view.update(cx, |a, c| {
                if let Some(p) = &mut a.opencode
                    && (states.is_some_and(|s| apply_status(&mut p.client, &parent, s))
                        || p.client.activity.agents.values().any(|a| a.running()))
                {
                    c.notify();
                }
            });
        }
    })
}

fn child_label<'a>(client: &'a Client, state: &str, recent: bool) -> Option<&'a str> {
    match state {
        "completed" | "failed" | "cancelled" | "interrupted" | "idle" => None,
        "running" | "in_progress" | "busy" => Some(client.action_label()),
        _ if recent => Some("Недавняя активность"),
        _ => None,
    }
}

impl Panel {
    pub(super) fn route_child(&mut self, frame: &mut Value) -> bool {
        let Some(params) = child_update(&self.client.session, frame) else {
            return false;
        };
        let Some(id) = params["childSessionId"].as_str() else {
            return false;
        };
        let agent = self
            .client
            .activity
            .agents
            .entry(id.to_owned())
            .or_default();
        if params["type"] == "update" {
            agent.record_step(&params["update"]);
        }
        if agent.name.is_empty()
            && let Some(title) = params["title"].as_str()
        {
            agent.name = compact(title, 80);
        }
        if let Some(status) = params["status"].as_str() {
            agent.set_status(status);
            if let Some(preview) = &mut self.preview
                && preview.id == id
            {
                preview.last_change = None;
            }
        }
        if let Some(preview) = &mut self.preview
            && preview.id == id
            && preview.client.ready()
            && params["type"] == "update"
        {
            let follow = at_bottom(&preview.scroll);
            preview.client.update(&params["update"]);
            preview.last_event = Some(Instant::now());
            preview.last_change = None;
            if follow {
                preview.scroll.scroll_to_bottom();
            }
        }
        true
    }

    pub(super) fn display_client(&self) -> &Client {
        self.preview.as_ref().map_or(&self.client, |p| &p.client)
    }
}

impl IdeApp {
    pub(super) fn open_agent(&mut self, id: &str, cx: &mut Context<Self>) {
        let (Some(root), Some(panel)) = (&self.root, &mut self.opencode) else {
            return;
        };
        if !panel.client.activity.agents.contains_key(id) || !panel.client.permissions.is_empty() {
            return;
        }
        let (cwd, command) = match transport::launch(root, self.path_map.as_ref()) {
            Ok(pair) => pair,
            Err(error) => {
                panel.client.status = error;
                cx.notify();
                return;
            }
        };
        let (tx, events) = transport::start(command);
        let client = Client::empty(cwd.clone(), tx.clone());
        let mut initial = Client::new(cwd, tx);
        initial.session = id.to_owned();
        let target = id.to_owned();
        let reader = cx.spawn(async move |view, cx| {
            let mut request = initial;
            loop {
                // Parse potentially large session/load replies off the UI thread.
                let started = Instant::now();
                let loaded = cx
                    .background_spawn(read_replay(request, events.clone()))
                    .await;
                let result = view.update(cx, |this, cx| {
                    let Some(preview) = this
                        .opencode
                        .as_mut()
                        .and_then(|p| p.preview.as_mut())
                        .filter(|p| p.id == target)
                    else {
                        return false;
                    };
                    if !loaded.ready() {
                        preview.client.disconnect(loaded.status.clone());
                        cx.notify();
                        return false;
                    }
                    // A snapshot requested before a live update may be stale.
                    if preview.last_event.is_none_or(|t| t < started) {
                        let follow = !preview.client.ready() || at_bottom(&preview.scroll);
                        if preview.client.ready()
                            && loaded.progress_units != preview.client.progress_units
                        {
                            preview.last_change = Some(Instant::now());
                        }
                        install_replay(&mut preview.client, loaded);
                        if follow {
                            preview.scroll.scroll_to_bottom();
                        }
                        cx.notify();
                    }
                    true
                });
                if !matches!(result, Ok(true)) {
                    return;
                }
                // Commands launched by another terminal have no root event
                // stream here. Reuse this ACP transport only while visible.
                request = loop {
                    smol::Timer::after(RECHECK).await;
                    let result = view.update(cx, |this, _| {
                        let panel = this.opencode.as_mut()?;
                        let preview = panel.preview.as_mut().filter(|p| p.id == target)?;
                        Some(
                            (panel.visible
                                && preview.last_event.is_none_or(|t| t.elapsed() >= RECHECK))
                            .then(|| preview.client.reload_preview()),
                        )
                    });
                    match result {
                        Ok(Some(Some(next))) => break next,
                        Ok(Some(None)) => continue,
                        _ => return,
                    }
                };
            }
        });
        panel.preview = Some(Preview {
            client,
            id: id.to_owned(),
            last_event: None,
            last_change: None,
            scroll: ScrollHandle::new(),
            _reader: reader,
        });
        cx.notify();
    }

    pub(super) fn agent_chat(
        &self,
        panel: &Panel,
        preview: &Preview,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let client = &preview.client;
        let id = preview.id.clone();
        let refresh = id.clone();
        let mut controls = h_flex()
            .flex_shrink_0()
            .flex_wrap()
            .gap_1()
            .px_2()
            .py_1()
            .bg(rgb(cli::PANEL))
            .child(
                Button::new("agent-back")
                    .small()
                    .ghost()
                    .label("‹ К основной сессии")
                    .on_click(cx.listener(|a, _, w, c| {
                        if let Some(p) = &mut a.opencode {
                            p.preview = None;
                            p.selected = None;
                            p.scroll.scroll_to_bottom();
                            p.input.focus_handle(c).focus(w, c);
                            c.notify();
                        }
                    })),
            )
            .child(div().flex_1())
            .child(self.mode_select(panel, cx))
            .child(
                Button::new("agent-refresh")
                    .small()
                    .ghost()
                    .icon(IconName::RotateCw)
                    .tooltip("Обновить переписку")
                    .on_click(cx.listener(move |a, _, _, c| a.open_agent(&refresh, c))),
            );
        if panel.can_switch_session() && client.ready() {
            controls = controls.child(
                Button::new("agent-tab")
                    .small()
                    .ghost()
                    .label("Во вкладку")
                    .tooltip("Открыть сессию для продолжения чата")
                    .on_click(cx.listener(move |a, _, w, c| {
                        if let Some(p) = &mut a.opencode
                            && let Some(agent) = p.client.activity.agents.get(&id)
                        {
                            let title = if agent.name.is_empty() {
                                "Субагент"
                            } else {
                                &agent.name
                            };
                            p.composer.tabs.remember_child(&id, title);
                        }
                        a.oc_switch(Some(id.clone()), w, c)
                    })),
            );
        }
        let mut page = v_flex().flex_1().min_h(px(0.)).child(controls);
        if let Some(agent) = panel.client.activity.agents.get(&preview.id) {
            page = page.child(chat::agent_card(agent).mx_2().mt_2());
        }
        let mut history = v_flex()
            .id("agent-history")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .track_scroll(&preview.scroll)
            .px_2()
            .gap_2()
            .py_2();
        for (i, m) in client.messages.iter().enumerate() {
            if panel.composer.mode.visible(&client.messages, i) {
                history = history.child(self.chat_row(i, m, false, cx));
            }
        }
        if !client.ready() || client.messages.is_empty() {
            history = history.child(div().text_sm().child(if client.ready() {
                "Сообщений пока нет".to_owned()
            } else {
                client.status.clone()
            }));
        }
        let state = panel
            .client
            .activity
            .agents
            .get(&preview.id)
            .map_or("", |a| a.state.as_str());
        let recent = preview
            .last_change
            .is_some_and(|t| t.elapsed() < RECHECK * 3);
        let activity = if client.ready() {
            child_label(client, state, recent)
        } else {
            None
        };
        page.child(self.chat_viewport(history, &preview.scroll, cx))
            .children(activity.map(chat::working_row))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Client, Role, child_update, install_replay, read_replay, transport};
    use serde_json::json;
    use std::{path::Path, sync::mpsc, time::Duration};

    #[test]
    fn background_sessions_override_replayed_launch_status_only_for_their_parent() {
        let (tx, _) = mpsc::channel();
        let mut client = Client::empty("/project".into(), tx);
        client.session = "parent".into();
        let mut states = super::States::new();
        for n in 0..5 {
            let id = format!("child{n}");
            client
                .activity
                .agents
                .entry(id.clone())
                .or_default()
                .set_status("running");
            states.insert(
                id,
                (if n < 2 { "running" } else { "completed" }.into(), Some(65)),
            );
        }
        assert!(!super::apply_status(&mut client, "other", states.clone()));
        assert!(super::apply_status(&mut client, "parent", states.clone()));
        assert_eq!(
            client
                .activity
                .agents
                .values()
                .filter(|a| a.running())
                .count(),
            2
        );
        assert!(!super::apply_status(&mut client, "parent", states));
    }

    #[test]
    fn idle_replays_do_not_imply_work() {
        let (tx, _) = mpsc::channel();
        let c = Client::empty("/project".into(), tx);
        assert!(super::child_label(&c, "running", false).is_some());
        assert_eq!(super::child_label(&c, "completed", true), None);
        assert_eq!(super::child_label(&c, "idle", false), None);
        assert_eq!(
            super::child_label(&c, "", true),
            Some("Недавняя активность")
        );
    }

    #[test]
    fn delegated_events_match_replayed_tools_and_stay_scoped_to_root() {
        let (tx, rx) = mpsc::channel();
        let mut child = Client::new("/project".into(), tx);
        assert_eq!(
            rx.recv().unwrap()["params"]["clientCapabilities"]["_meta"]["opencode/child-session-updates"],
            true
        );
        child.update(&json!({"sessionUpdate":"tool_call","toolCallId":"tool","title":"Read","status":"in_progress"}));
        let mut frame = json!({"method":"_opencode/session/child_update","params":{
            "rootSessionId":"root","childSessionId":"child","type":"update",
            "update":{"sessionUpdate":"tool_call_update","toolCallId":"child:tool","status":"completed"}
        }});
        assert!(child_update("other", &mut frame).is_none());
        let params = child_update("root", &mut frame).unwrap();
        child.update(&params["update"]);
        assert_eq!(child.messages.len(), 1);
        assert_eq!(child.messages[0].text, "✓ Read");
    }

    #[test]
    fn refresh_shows_new_actions_without_clearing_or_duplicating_history() {
        let (tx, rx) = mpsc::channel();
        let mut child = Client::empty("/project".into(), tx);
        child.session = "child".into();
        let tool = json!({"sessionUpdate":"tool_call","toolCallId":"t","title":"Read"});
        child.update(&tool);
        child.activity.tools.get_mut("t").unwrap().expanded = true;
        let mut replay = child.reload_preview();
        let load = rx.recv().unwrap();
        assert_eq!(load["method"], "session/load");
        assert_eq!(load["params"]["sessionId"], "child");
        replay.update(&tool);
        replay.update(&json!({"sessionUpdate":"tool_call","toolCallId":"next","title":"Test"}));
        replay.receive(json!({"id":load["id"],"result":{}}));
        assert!(replay.ready());
        assert_eq!(child.messages.len(), 1);
        install_replay(&mut child, replay);
        assert_eq!(child.messages.len(), 2);
        assert!(child.activity.tools["t"].expanded);
        assert!(child.activity.tools.contains_key("next"));
        let _next = child.reload_preview();
        assert_ne!(rx.recv().unwrap()["id"], load["id"]);
    }

    #[test]
    fn child_load_skips_history_and_merges_incremental_task_events() {
        let (tx, rx) = mpsc::channel();
        let mut client = Client::new("/project".into(), tx);
        client.session = "parent".into();
        assert_eq!(rx.recv().unwrap()["method"], "initialize");
        client.receive(json!({"id":1,"result":{"protocolVersion":1}}));
        let load = rx.recv().unwrap();
        assert_eq!(load["method"], "session/load");
        assert_eq!(load["params"]["sessionId"], "parent");
        for update in [
            json!({"sessionUpdate":"tool_call","toolCallId":"t","name":"subagent","rawInput":{"agent":"developer","description":"Fix"}}),
            json!({"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed","rawOutput":{"metadata":{"sessionID":"child","status":"running"}}}),
            json!({"sessionUpdate":"subagent_update","sessionId":"child","state":{"state":"completed"}}),
            json!({"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed"}),
        ] {
            client.receive(
                json!({"method":"session/update","params":{"sessionId":"parent","update":update}}),
            );
        }
        client.receive(json!({"id":2,"result":{}}));
        assert!(client.ready());
        assert_eq!(client.activity.agents.len(), 1);
        let agent = &client.activity.agents["child"];
        assert_eq!(agent.name, "developer");
        assert_eq!(agent.task, "Fix");
        assert_eq!(agent.state, "completed");
        assert_eq!(client.activity.tools["t"].session.as_deref(), Some("child"));
    }

    #[test]
    #[ignore = "requires a saved project session with a subagent"]
    fn replay_project_child() {
        fn replay(id: String) -> Client {
            let root = std::env::var("CORVUS_TEST_ROOT").unwrap();
            let (cwd, command) = transport::launch(Path::new(&root), None).unwrap();
            let (tx, events) = transport::start(command);
            let mut client = Client::new(cwd, tx);
            client.session = id;
            let load = |request| {
                smol::block_on(smol::future::race(
                    read_replay(request, events.clone()),
                    async {
                        smol::Timer::after(Duration::from_secs(15)).await;
                        panic!("Replay timeout")
                    },
                ))
            };
            let mut client = load(client);
            assert!(client.ready());
            let replay = load(client.reload_preview());
            assert!(replay.ready());
            assert_eq!(client.session, replay.session);
            assert!(!replay.messages.is_empty());
            install_replay(&mut client, replay);
            client
        }
        let id = std::env::var("CORVUS_TEST_PARENT").unwrap();
        let mut parent = replay(id.clone());
        let root = std::env::var("CORVUS_TEST_ROOT").unwrap();
        let states = super::read_status(Path::new(&root), None, &id).unwrap();
        let running = states.values().filter(|(s, _)| s == "running").count();
        super::apply_status(&mut parent, &id, states);
        assert_eq!(
            parent
                .activity
                .agents
                .values()
                .filter(|a| a.running())
                .count(),
            running
        );
        eprintln!("Running: {running}/{}", parent.activity.agents.len());
        let child = parent
            .activity
            .agents
            .iter()
            .find(|(id, a)| !id.starts_with("task:") && a.state == "completed")
            .expect("requires a completed subagent with a reply")
            .0;
        let chat = replay(child.clone());
        assert!(chat.messages.iter().any(|m| m.role == Role::User));
        assert!(chat.messages.iter().any(|m| m.role == Role::Agent));
        assert_ne!(chat.session, parent.session);
    }
}
