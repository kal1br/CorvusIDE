//! Per-session drafts and queued prompts are intentionally kept in memory only.
use super::*;
use gpui_kit::component::input::{Input, InputState};

use std::collections::{HashMap, VecDeque};

pub(super) struct Draft {
    text: String,
    files: Vec<Attachment>,
}
#[derive(Default)]
pub(super) struct Composer {
    pub(super) tabs: tabs::SessionTabs,
    drafts: HashMap<String, Draft>,
    queue: VecDeque<(String, Draft)>,
    pub(super) preparing: bool,
    pub(super) reviewing: bool,
    pub(super) history_limit: usize,
    pub(super) paused: bool,
    pub(super) find: Option<(Entity<InputState>, Subscription)>,
    pub(super) cursor: usize,
    pub(super) mode: ChatMode,
}
fn matches(messages: &[protocol::Message], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return vec![];
    }
    messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            (matches!(m.role, Role::User | Role::Agent)
                && (m.text.to_lowercase().contains(&query)
                    || m.attachments
                        .iter()
                        .any(|a| a.to_lowercase().contains(&query))))
            .then_some(i)
        })
        .collect()
}
impl Panel {
    fn take_draft(&mut self, w: &mut Window, c: &mut App) -> Draft {
        let text = self.input.read(c).value().to_string();
        self.input.update(c, |s, c| s.set_value("", w, c));
        self.suggestions.clear();
        self.search = None;
        Draft {
            text,
            files: std::mem::take(&mut self.attachments),
        }
    }
    fn put_draft(&mut self, d: Draft, w: &mut Window, c: &mut App) {
        self.attachments = d.files;
        self.input.update(c, |s, c| {
            let end = d.text.len();
            s.set_value(d.text, w, c);
            s.set_selected_range(end..end, c);
        });
    }
}
impl IdeApp {
    pub(in crate::app) fn oc_review_done(&mut self, c: &mut Context<Self>) {
        if let Some(p) = &mut self.opencode {
            p.composer.reviewing = false
        }
        self.advance_queue(c);
    }
    pub(in crate::app) fn oc_sessions(&mut self, w: &mut Window, c: &mut Context<Self>) {
        self.oc_show(w, c);
        let Some(p) = self.opencode.as_ref() else {
            return;
        };
        if !p.client.ready() {
            return;
        }
        let items = p
            .client
            .sessions
            .iter()
            .enumerate()
            .map(|(i, (key, title))| {
                (
                    format!("{}  ·  {}", title, i + 1),
                    crate::app::commands::Choice::Session(key.clone()),
                )
            })
            .collect();
        self.picker(Some(items), w, c)
    }
    pub(in crate::app) fn oc_switch(
        &mut self,
        id: Option<String>,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        let Some(p) = &mut self.opencode else { return };
        if !p.can_switch_session() || id.as_ref() == Some(&p.client.session) {
            return;
        }
        p.preview = None;
        let draft = p.take_draft(w, c);
        if !draft.text.is_empty() || !draft.files.is_empty() {
            p.composer.drafts.insert(p.client.session.clone(), draft);
        }
        if let Some(key) = &id
            && let Some(d) = p.composer.drafts.remove(key)
        {
            p.put_draft(d, w, c)
        }
        p.composer.history_limit = 0;
        p.composer.find = None;
        p.composer.paused = true;
        self.oc_action(|client| client.open(id), c)
    }
    pub(super) fn submit(&mut self, w: &mut Window, c: &mut Context<Self>) {
        let Some(p) = &mut self.opencode else { return };
        if !p.suggestions.is_empty() {
            let item = p.suggestions[p.composer.cursor.min(p.suggestions.len() - 1)].clone();
            self.oc_choose(item, w, c);
            return;
        }
        if !p.has_prompt(c) {
            return;
        }
        if p.composer.preparing || p.composer.reviewing || p.client.busy == Some(Pending::Prompt) {
            if p.composer.queue.len() >= 12 {
                p.client.status = "Очередь заполнена".into();
                c.notify();
                return;
            }
            let d = p.take_draft(w, c);
            if p.composer.queue.is_empty() && !p.client.cancelling {
                p.composer.paused = false
            }
            p.composer.queue.push_back((p.client.session.clone(), d));
            c.notify();
        } else if p.client.ready() {
            let d = p.take_draft(w, c);
            self.oc_dispatch(d, c)
        }
    }
    fn oc_dispatch(&mut self, draft: Draft, c: &mut Context<Self>) {
        let Some(p) = &mut self.opencode else { return };
        let Some(root) = self.root.clone() else {
            return;
        };
        let generation = self.project_generation;
        p.composer.preparing = true;
        p.client.status = "Фиксирую состояние проекта…".into();
        c.notify();
        let session = p.client.session.clone();
        c.spawn(async move |view, c| {
            let snapshot =
                smol::unblock(move || crate::app::snapshot::Snapshot::start(&root)).await;
            let _ = view.update(c, |a, c| {
                if generation != a.project_generation {
                    return;
                }
                let Some(p) = &mut a.opencode else { return };
                p.composer.preparing = false;
                if !p.client.ready() || p.client.session != session {
                    p.composer.paused = true;
                    p.composer.queue.push_front((session, draft));
                    c.notify();
                    return;
                }
                if snapshot.as_ref().is_none_or(|s| s.partial) {
                    a.status = "Неполный снимок проекта. Проверьте также Git".into()
                }
                let (labels, blocks) = draft.files.into_iter().map(|f| (f.label, f.block)).unzip();
                p.selected = None;
                a.changes.snapshot = snapshot;
                a.changes.reported.clear();
                a.changes.before = Self::review_buffers(&a.buffers);
                p.client.prompt(&draft.text, blocks, labels);
                p.scroll.scroll_to_bottom();
                c.notify()
            });
        })
        .detach()
    }
    pub(in crate::app) fn advance_queue(&mut self, c: &mut Context<Self>) {
        let Some(p) = &mut self.opencode else { return };
        if p.composer.preparing || p.composer.reviewing || !p.client.ready() || p.composer.paused {
            return;
        }
        if let Some(i) = p
            .composer
            .queue
            .iter()
            .position(|(id, _)| id == &p.client.session)
            && let Some((_, d)) = p.composer.queue.remove(i)
        {
            self.oc_dispatch(d, c)
        }
    }
    pub(super) fn queue_panel(&self, p: &Panel, c: &mut Context<Self>) -> Option<AnyElement> {
        let rows = p
            .composer
            .queue
            .iter()
            .enumerate()
            .filter(|(_, (id, _))| id == &p.client.session)
            .collect::<Vec<_>>();
        if rows.is_empty() {
            return None;
        }
        let mut list = v_flex().px_2().child(
            h_flex()
                .child(
                    div()
                        .text_xs()
                        .flex_1()
                        .child(format!("Очередь · {}", rows.len())),
                )
                .child(
                    Button::new("queue-play")
                        .small()
                        .ghost()
                        .label(if p.composer.paused {
                            "Продолжить"
                        } else {
                            "Пауза"
                        })
                        .on_click(c.listener(|a, _, _, c| {
                            if let Some(p) = &mut a.opencode {
                                p.composer.paused = !p.composer.paused
                            }
                            a.advance_queue(c);
                            c.notify()
                        })),
                ),
        );
        for (i, (_, d)) in rows {
            list = list.child(
                h_flex()
                    .child(
                        div()
                            .text_xs()
                            .flex_1()
                            .truncate()
                            .child(compact(&d.text, 70)),
                    )
                    .child(
                        Button::new(("edit-queue", i))
                            .small()
                            .ghost()
                            .label("Изменить")
                            .disabled(
                                !p.input.read(c).value().is_empty() || !p.attachments.is_empty(),
                            )
                            .on_click(c.listener(move |a, _, w, c| {
                                if let Some(p) = &mut a.opencode
                                    && let Some((_, d)) = p.composer.queue.remove(i)
                                {
                                    p.put_draft(d, w, c);
                                    p.input.focus_handle(c).focus(w, c);
                                    c.notify()
                                }
                            })),
                    )
                    .child(
                        Button::new(("drop-queue", i))
                            .small()
                            .ghost()
                            .label("×")
                            .on_click(c.listener(move |a, _, _, c| {
                                if let Some(p) = &mut a.opencode {
                                    p.composer.queue.remove(i);
                                    c.notify()
                                }
                            })),
                    ),
            );
        }
        Some(
            div()
                .id("queue-list")
                .max_h(px(112.))
                .overflow_y_scroll()
                .child(list)
                .into_any_element(),
        )
    }
    pub(super) fn toggle_find(&mut self, w: &mut Window, c: &mut Context<Self>) {
        let Some(p) = &mut self.opencode else { return };
        if p.composer.find.take().is_none() {
            let field = c.new(|c| InputState::new(w, c).placeholder("Поиск по переписке"));
            let sub = c.subscribe(&field, |a, f, event: &InputEvent, c| {
                if matches!(event, InputEvent::Change) {
                    if let Some(p) = &a.opencode {
                        let hit = matches(&p.client.messages, &f.read(c).value())
                            .first()
                            .copied();
                        if hit.is_some() {
                            a.chat_jump(hit, c)
                        }
                    }
                    c.notify()
                }
            });
            field.focus_handle(c).focus(w, c);
            p.composer.find = Some((field, sub))
        } else {
            p.input.focus_handle(c).focus(w, c)
        }
        c.notify()
    }
    pub(super) fn find_panel(&self, p: &Panel, c: &mut Context<Self>) -> Option<AnyElement> {
        let (field, _) = p.composer.find.as_ref()?;
        let hits = matches(&p.client.messages, &field.read(c).value());
        let index = hits.iter().position(|i| Some(*i) == p.selected);
        let mut row = h_flex()
            .flex_shrink_0()
            .py_1()
            .px_2()
            .gap_1()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .child(Input::new(field).small()),
            )
            .child(div().text_xs().child(format!(
                "{} / {}",
                index.map_or(0, |n| n + 1),
                hits.len()
            )));
        for prev in [true, false] {
            let target = if hits.is_empty() {
                None
            } else {
                let n = hits.len();
                Some(
                    hits[if prev {
                        (index.unwrap_or(0) + n - 1) % n
                    } else {
                        (index.unwrap_or(n - 1) + 1) % n
                    }],
                )
            };
            row = row.child(
                Button::new(if prev { "oc-find-prev" } else { "oc-find-next" })
                    .small()
                    .ghost()
                    .label(if prev { "↑" } else { "↓" })
                    .disabled(target.is_none())
                    .on_click(c.listener(move |a, _, _, c| a.chat_jump(target, c))),
            );
        }
        Some(row.into_any_element())
    }
    pub(super) fn mode_select(&self, p: &Panel, c: &mut Context<Self>) -> AnyElement {
        let selected = p.composer.mode;
        let view = c.weak_entity();
        Button::new("oc-mode")
            .small()
            .ghost()
            .label(format!("{} ▾", selected.label()))
            .tooltip("Режим отображения чата")
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for mode in [ChatMode::Full, ChatMode::Compact] {
                    let view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(mode.label())
                            .checked(mode == selected)
                            .on_click(move |_, _, c| {
                                let _ = view.update(c, |a, c| {
                                    if let Some(p) = &mut a.opencode
                                        && p.composer.mode != mode
                                    {
                                        let anchor = p.top_message();
                                        let bottom = at_bottom(&p.scroll);
                                        if let Some(preview) = &p.preview
                                            && at_bottom(&preview.scroll)
                                        {
                                            preview.scroll.scroll_to_bottom();
                                        }
                                        p.composer.mode = mode;
                                        if bottom {
                                            p.scroll.scroll_to_bottom();
                                        } else {
                                            p.reveal_message(anchor);
                                        }
                                        c.notify();
                                    }
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }
    pub(super) fn oc_tools(&self, c: &mut Context<Self>) -> AnyElement {
        h_flex()
            .gap_1()
            .child(
                Button::new("oc-transcript")
                    .small()
                    .ghost()
                    .icon(IconName::Copy)
                    .tooltip("Скопировать вопросы и ответы в Markdown")
                    .on_click(c.listener(|a, _, _, c| {
                        if let Some(p) = &a.opencode {
                            let text = p
                                .client
                                .messages
                                .iter()
                                .filter_map(|m| match m.role {
                                    Role::User => Some(format!("## Вы\n\n{}", m.text)),
                                    Role::Agent => Some(format!("## OpenCode\n\n{}", m.text)),
                                    _ => None,
                                })
                                .collect::<Vec<_>>()
                                .join("\n\n");
                            if !text.is_empty() {
                                c.write_to_clipboard(ClipboardItem::new_string(text))
                            }
                        }
                    })),
            )
            .into_any_element()
    }
}
#[cfg(test)]
mod tests {
    use super::{
        matches,
        protocol::{Message, Role},
    };
    #[test]
    fn unicode_search_and_attachments() {
        let messages = [
            Message {
                expanded: false,
                elapsed: None,
                stamp: None,
                agent_name: None,
                role: Role::User,
                text: "Код".into(),
                attachments: vec!["main.go".into()],
            },
            Message {
                expanded: false,
                elapsed: None,
                stamp: None,
                agent_name: None,
                role: Role::Tool("id".into()),
                text: "Код".into(),
                attachments: vec![],
            },
        ];
        assert_eq!(matches(&messages, "КОД"), [0]);
        assert_eq!(matches(&messages, "main"), [0]);
        assert!(matches(&messages, " ").is_empty())
    }
}
