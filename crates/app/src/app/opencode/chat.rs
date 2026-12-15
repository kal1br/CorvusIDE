use super::{IdeApp, Panel, Role, compact, protocol::Message};
use crate::palette::cli;
use gpui_kit::{
    assets::IconName,
    base::{StyledExt as _, TextView, TextViewStyle, text::CodeBlock},
    component::{
        ActiveTheme, Disableable, Icon, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        highlighter::SyntaxHighlighter,
        input::Rope,
        menu::{DropdownMenu, PopupMenuItem},
        spinner::Spinner,
        v_flex,
    },
    *,
};

use std::{
    ops::Range,
    sync::{Arc, LazyLock},
};

mod agents;
mod headings;
use headings::{LABELS, response_markdown};

// Base TextView supports heading colors. Keep a stable callback so it can
// reuse syntax highlighting while the chat scrolls.
type CodeHighlighter = fn(&CodeBlock) -> Vec<(Range<usize>, HighlightStyle)>;
static HIGHLIGHT: LazyLock<Arc<CodeHighlighter>> = LazyLock::new(|| Arc::new(highlight_block));

fn highlight_block(block: &CodeBlock) -> Vec<(Range<usize>, HighlightStyle)> {
    let Some(language) = block.lang() else {
        return Vec::new();
    };
    let code = block.code();
    let mut parser = SyntaxHighlighter::new(language.as_ref());
    parser.update(None, &Rope::from_str(code.as_ref()), None);
    parser.styles(&(0..code.len()), cli::CODE.as_ref())
}

pub(super) fn follow_stream(selected: Option<usize>, distance_from_end: Pixels) -> bool {
    selected.is_none() && distance_from_end < px(2.)
}

fn activity_color(line: &str) -> Rgba {
    rgb(match line.chars().next() {
        Some('✓') => cli::SUCCESS,
        Some('▶') => cli::PRIMARY,
        Some('×') => cli::ERROR,
        _ => cli::MUTED,
    })
}

fn neighbors(rows: &[usize], anchor: usize) -> [Option<usize>; 2] {
    [
        rows.iter().rev().copied().find(|&i| i < anchor),
        rows.iter().copied().find(|&i| i > anchor),
    ]
}

fn percentage(usage: Option<(u64, u64)>) -> Option<f32> {
    let (used, size) = usage?;
    (size > 0).then(|| (used as f32 / size as f32).min(1.))
}

fn context_caption(usage: Option<(u64, u64)>) -> String {
    let Some((used, _)) = usage else {
        return "Контекст".into();
    };
    let tokens = if used < 1000 {
        used.to_string()
    } else {
        let thousands = format!("{:.1}", used as f64 / 1000.);
        format!("{}k", thousands.trim_end_matches(".0"))
    };
    match percentage(usage) {
        Some(ratio) => format!("{tokens} ({:.0}%)", ratio * 100.),
        None => format!("{tokens} (—%)"),
    }
}

fn working_icon() -> Spinner {
    Spinner::new()
        .icon(IconName::LoaderCircle)
        .with_size(px(17.))
        .color(rgb(cli::PRIMARY).into())
        .ease(|t| t)
}

pub(super) fn working_row(label: &str) -> AnyElement {
    h_flex()
        .flex_shrink_0()
        .mx_4()
        .gap_2()
        .h(px(36.))
        .border_t_1()
        .border_color(rgb(cli::BORDER))
        .child(working_icon())
        .child(
            div()
                .text_sm()
                .text_color(rgb(cli::PRIMARY))
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .child(label.to_owned()),
        )
        .into_any_element()
}

pub(super) fn agent_card(agent: &super::activity::Agent) -> Div {
    let running = agent.running();
    let (label, color) = match agent.state.as_str() {
        _ if running => ("Работает", cli::PRIMARY),
        "completed" => ("Готово", cli::SUCCESS),
        "failed" => ("Ошибка", cli::ERROR),
        "cancelled" | "interrupted" => ("Остановлен", cli::WARNING),
        "created" | "pending" => ("Ожидает", cli::WARNING),
        "" => ("Нет данных", cli::MUTED),
        _ => ("Неактивен", cli::MUTED),
    };
    let mut badge = h_flex()
        .flex_shrink_0()
        .gap_1()
        .rounded_full()
        .px_2()
        .py_1()
        .bg(rgb(cli::BG))
        .text_xs()
        .text_color(rgb(color));
    if running {
        badge = badge.child(working_icon());
    } else {
        badge = badge.child(div().size(px(6.)).rounded_full().bg(rgb(color)));
    }
    let mut info = v_flex().flex_1().min_w(px(0.)).gap_1().child(
        div()
            .truncate()
            .font_semibold()
            .text_sm()
            .text_color(rgb(cli::HEADING))
            .child(if agent.name.is_empty() {
                "Субагент".to_owned()
            } else {
                agent.name.clone()
            }),
    );
    if !agent.task.is_empty() {
        info = info.child(
            div()
                .text_xs()
                .truncate()
                .text_color(rgb(cli::MUTED))
                .child(agent.task.clone()),
        );
    }
    h_flex()
        .flex_shrink_0()
        .min_w(px(0.))
        .gap_2()
        .rounded_md()
        .border_1()
        .border_color(rgb(if running { cli::PRIMARY } else { cli::BORDER }))
        .bg(rgb(cli::PANEL))
        .p_2()
        .child(
            Icon::new(IconName::GitFork)
                .with_size(px(16.))
                .text_color(rgb(cli::ACCENT)),
        )
        .child(info)
        .child(badge.child(label))
}

impl IdeApp {
    pub(super) fn chat_jump(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        let Some(p) = &mut self.opencode else { return };
        if let Some(i) = index {
            if i >= p.client.messages.len() {
                return;
            }
            p.reveal_message(i);
        } else {
            p.scroll.scroll_to_bottom();
        }
        p.selected = index;
        cx.notify();
    }

    pub(super) fn chat_toolbar(&self, p: &Panel, cx: &mut Context<Self>) -> AnyElement {
        let client = &p.client;
        let indices: Vec<_> = client
            .messages
            .iter()
            .enumerate()
            .filter_map(|(i, m)| matches!(m.role, Role::User).then_some(i))
            .collect();
        let at_end = follow_stream(p.selected, p.scroll.max_offset().y + p.scroll.offset().y);
        let anchor = p.selected.unwrap_or_else(|| {
            if at_end {
                client.messages.len()
            } else {
                p.top_message()
            }
        });
        let [prev, next] = neighbors(&indices, anchor);
        let view = cx.weak_entity();
        let count = indices.len();
        let menu = Button::new("oc-jumps")
            .small()
            .ghost()
            .icon(IconName::List)
            .tooltip(format!("Мои сообщения ({count})"))
            .disabled(count == 0)
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, cx| {
                // Build excerpts only when the user opens the message list.
                let Ok(Some(entries)) = view.read_with(cx, |this, _| {
                    let messages = &this.opencode.as_ref()?.client.messages;
                    Some(
                        indices
                            .iter()
                            .filter_map(|&i| {
                                let m = messages.get(i)?;
                                let excerpt =
                                    compact(m.text.trim().lines().next().unwrap_or("Вложение"), 38);
                                Some((i, excerpt))
                            })
                            .collect::<Vec<_>>(),
                    )
                }) else {
                    return menu;
                };
                menu = menu.scrollable(true).max_h(px(380.)).max_w(px(440.));
                for (n, (index, title)) in entries.iter().enumerate() {
                    let view = view.clone();
                    let i = *index;
                    menu = menu.item(PopupMenuItem::new(format!("{}. {title}", n + 1)).on_click(
                        move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| this.chat_jump(Some(i), cx));
                        },
                    ));
                }
                menu
            });
        let mut row = h_flex()
            .flex_wrap()
            .gap_1()
            .min_w(px(0.))
            .child(
                Button::new("oc-find")
                    .small()
                    .ghost()
                    .icon(IconName::Search)
                    .tooltip("Поиск сообщений")
                    .on_click(cx.listener(|a, _, w, c| a.toggle_find(w, c))),
            )
            .child(menu);
        for (id, icon, tip, target) in [
            (
                "oc-prev",
                IconName::ArrowUp,
                "Моё предыдущее сообщение",
                prev,
            ),
            (
                "oc-next",
                IconName::ArrowDown,
                "Моё следующее сообщение",
                next,
            ),
            (
                "oc-bottom",
                IconName::ChevronsDown,
                "К последнему ответу",
                None,
            ),
        ] {
            row = row.child(
                Button::new(id)
                    .ghost()
                    .small()
                    .icon(icon)
                    .tooltip(tip)
                    .disabled(count == 0 || (target.is_none() && id != "oc-bottom"))
                    .on_click(cx.listener(move |this, _, _, cx| this.chat_jump(target, cx))),
            );
        }

        row.into_any_element()
    }

    pub(super) fn context_button(&self, p: &Panel, cx: &mut Context<Self>) -> AnyElement {
        Button::new("oc-context")
            .xsmall()
            .ghost()
            .label(context_caption(p.client.usage))
            .tooltip("Контекст: использование токенов и вложения")
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(p) = &mut this.opencode {
                    p.show_context = !p.show_context;
                    cx.notify();
                }
            }))
            .into_any_element()
    }

    pub(super) fn context_panel(&self, p: &Panel, cx: &mut Context<Self>) -> AnyElement {
        let client = &p.client;
        let ratio = percentage(client.usage);
        let mut bar = v_flex().flex_shrink_0();
        if let Some(r) = ratio {
            bar = bar.child(div().h(px(2.)).w(relative(r)).bg(if r >= 0.85 {
                rgb(cli::WARNING)
            } else {
                rgb(cli::SUCCESS)
            }));
        }
        if p.show_context {
            let usage = match client.usage {
                Some((used, 0)) => format!("{used} токенов · лимит неизвестен"),
                Some((used, size)) => format!(
                    "{used} из {size} токенов · доступно {}",
                    size.saturating_sub(used)
                ),
                None => "OpenCode пока не сообщил расход токенов".into(),
            };
            let mut details = v_flex()
                .px_3()
                .py_2()
                .gap_1()
                .text_xs()
                .child(div().font_semibold().child(usage));
            for a in &p.attachments {
                let kind = match a.block["type"].as_str() {
                    Some("image") => "Изображение",
                    Some("resource") => "Буфер",
                    Some("text") => "Выделение",
                    _ => "Файл",
                };
                details = details.child(format!("Черновик · {kind} · {}", a.label));
            }
            let mut any = false;
            for (i, m) in client.messages.iter().enumerate().rev() {
                for (j, name) in m.attachments.iter().enumerate() {
                    any = true;
                    details = details.child(
                        Button::new(SharedString::from(format!("oc-source-{i}-{j}")))
                            .small()
                            .ghost()
                            .tooltip(name.clone())
                            .label(format!("↗ {}", compact(name, 42)))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.chat_jump(Some(i), cx)),
                            ),
                    );
                }
            }
            if !any && p.attachments.is_empty() {
                details = details.child(
                    div()
                        .text_color(rgb(cli::MUTED))
                        .child("В сообщениях нет явных вложений"),
                );
            }
            bar = bar.child(
                div()
                    .id("oc-context-list")
                    .max_h(px(110.))
                    .overflow_y_scroll()
                    .child(details),
            );
        }
        bar.into_any_element()
    }

    pub(super) fn activity_panel(&self, p: &Panel, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = &p.client.activity;
        let working = if p.composer.preparing {
            Some("Подготовка проекта…")
        } else {
            p.client.prompt_label()
        };
        if state.plans.is_empty() {
            return working.map(working_row);
        }
        let (current, total, active) = state.progress();
        let title = active.unwrap_or(if total > 0 && current == total {
            "План выполнен"
        } else {
            "План работы"
        });
        let mut summary = h_flex().gap_2().h(px(36.));
        if let Some(label) = working {
            summary = summary.child(working_icon()).child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_color(rgb(cli::PRIMARY))
                    .child(label.to_owned()),
            );
        } else {
            summary = summary.child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .child(title.to_owned()),
            );
        }
        summary = summary.child(
            Icon::new(if state.expanded {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .with_size(px(15.))
            .text_color(rgb(cli::MUTED)),
        );
        if total > 0 {
            let mut segments = h_flex().gap_1().w(px(100.));
            for n in 0..total.min(10) {
                let fraction =
                    (current as f32 * total.min(10) as f32 / total as f32 - n as f32).clamp(0., 1.);
                segments = segments.child(
                    div()
                        .flex_1()
                        .h(px(6.))
                        .rounded_full()
                        .bg(rgb(cli::BORDER))
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .w(relative(fraction))
                                .bg(rgb(cli::PRIMARY)),
                        ),
                );
            }
            summary = summary.child(segments).child(format!("{current}/{total}"));
        }
        let mut area = v_flex()
            .flex_shrink_0()
            .mx_4()
            .text_sm()
            .border_t_1()
            .border_color(rgb(cli::BORDER))
            .child(
                div()
                    .id("oc-activity")
                    .cursor_pointer()
                    .child(summary)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.oc_action(|c| c.activity.expanded = !c.activity.expanded, cx)
                    })),
            );
        if state.expanded {
            let mut rows = v_flex().gap_1().text_xs();
            for line in state.plan_summary() {
                let color = activity_color(&line);
                rows = rows.child(div().text_color(color).child(line));
            }
            area = area.child(
                div()
                    .id("oc-activity-list")
                    .max_h(px(168.))
                    .overflow_y_scroll()
                    .child(rows),
            );
        }
        Some(area.into_any_element())
    }

    pub(super) fn chat_row(
        &self,
        i: usize,
        m: &Message,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !matches!(m.role, Role::Thought | Role::Tool(_)) {
            return self.message_body(i, m, selected, cx);
        }
        let Some(panel) = self.opencode.as_ref() else {
            return self.message_body(i, m, selected, cx);
        };
        let messages = &panel.display_client().messages;
        let (label, count) = if m.role == Role::Thought {
            ("Размышления".to_string(), 1)
        } else {
            let count = messages[i..]
                .iter()
                .take_while(|m| matches!(m.role, Role::Tool(_)))
                .count();
            (format!("Действия · {count}"), count)
        };
        let mut group = v_flex().flex_shrink_0().gap_1().child(
            h_flex()
                .id(("oc-group", i))
                .cursor_pointer()
                .gap_1()
                .py_1()
                .text_xs()
                .text_color(rgb(cli::MUTED))
                .hover(|s| s.bg(rgb(cli::RAISED)))
                .child(if m.expanded { "▾" } else { "▸" })
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(p) = &mut this.opencode {
                        let client = match &mut p.preview {
                            Some(v) => &mut v.client,
                            None => &mut p.client,
                        };
                        if let Some(m) = client.messages.get_mut(i) {
                            m.expanded ^= true;
                            cx.notify();
                        }
                    }
                })),
        );
        if m.expanded {
            for j in i..i + count {
                group = group.child(self.message_body(j, &messages[j], false, cx));
            }
        }
        group.into_any_element()
    }

    fn message_body(
        &self,
        i: usize,
        m: &Message,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = cx.weak_entity();

        let base = v_flex()
            .text_color(rgb(cli::TEXT))
            .flex_shrink_0()
            .w_full()
            .min_w(px(0.))
            .gap_1();
        match &m.role {
            Role::Tool(id) => {
                let Some(tool) = self
                    .opencode
                    .as_ref()
                    .and_then(|p| p.display_client().activity.tools.get(id))
                else {
                    return base.child(m.text.clone()).into_any_element();
                };
                let color = activity_color(&m.text);
                let id = id.clone();
                let expandable = !tool.input.is_empty() || !tool.output.is_empty();
                let arrow = if !expandable {
                    ""
                } else if tool.expanded {
                    "▾ "
                } else {
                    "▸ "
                };
                let mut title = v_flex().id(("oc-tool", i)).px_2().py_1().gap_1();
                if let Some(name) = &tool.agent {
                    let status = match m.text.chars().next() {
                        Some('✓') => "Готово",
                        Some('×') => "Прервано",
                        Some('▶') => "В работе",
                        _ => "Ожидание",
                    };
                    title = title.child(
                        h_flex()
                            .gap_2()
                            .py_1()
                            .child(Icon::new(IconName::GitFork).with_size(px(16.)))
                            .child("Субагент")
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .child(format!("›  {name}")),
                            )
                            .child(div().text_color(color).child(format!("{status} {arrow}"))),
                    );
                }
                if tool.expanded
                    || (tool.agent.is_none() && tool.files.is_empty())
                    || m.text.starts_with('×')
                {
                    title =
                        title.child(div().text_color(color).child(format!("{arrow}{}", m.text)));
                }
                if expandable {
                    title = title
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(cli::RAISED)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(panel) = &mut this.opencode {
                                let client = match &mut panel.preview {
                                    Some(preview) => &mut preview.client,
                                    None => &mut panel.client,
                                };
                                if let Some(tool) = client.activity.tools.get_mut(&id) {
                                    tool.expanded = !tool.expanded;
                                    cx.notify();
                                }
                            }
                        }));
                }
                let mut card = base
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(cli::BORDER))
                    .bg(rgb(cli::PANEL))
                    .text_sm();
                for (path, added, removed) in &tool.files {
                    let ext = std::path::Path::new(path)
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("file")
                        .to_uppercase();
                    title = title.child(
                        h_flex()
                            .px_1()
                            .py_1()
                            .gap_2()
                            .child(
                                div()
                                    .rounded_sm()
                                    .px_1()
                                    .text_xs()
                                    .bg(rgb(cli::PRIMARY))
                                    .text_color(rgb(cli::BG))
                                    .child(compact(&ext, 5)),
                            )
                            .child(div().flex_1().min_w(px(0.)).truncate().child(path.clone()))
                            .child(
                                div()
                                    .text_color(rgb(cli::SUCCESS))
                                    .child(format!("+{added}")),
                            )
                            .child(
                                div()
                                    .text_color(rgb(cli::ERROR))
                                    .child(format!("−{removed}")),
                            )
                            .child(arrow),
                    );
                }
                card = card.child(title);
                if let Some(session) = tool.session.clone()
                    && self.opencode.as_ref().is_some_and(|p| p.preview.is_none())
                {
                    card = card.child(
                        Button::new(("oc-tool-chat", i))
                            .ghost()
                            .small()
                            .label("Открыть чат субагента ›")
                            .on_click(cx.listener(move |a, _, _, c| a.open_agent(&session, c))),
                    );
                }
                if tool.expanded && expandable {
                    let mut details = v_flex().gap_1().px_2().pb_2();
                    for (label, text) in [("Параметры", &tool.input), ("Результат", &tool.output)]
                    {
                        if !text.is_empty() {
                            details = details
                                .child(
                                    div()
                                        .font_semibold()
                                        .text_color(rgb(cli::MUTED))
                                        .child(label),
                                )
                                .child(
                                    div()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .child(text.clone()),
                                );
                        }
                    }
                    card = card.child(
                        div()
                            .id(("oc-details", i))
                            .max_h(px(220.))
                            .overflow_y_scroll()
                            .child(details),
                    );
                }
                card.into_any_element()
            }
            Role::Thought => base
                .border_l_2()
                .border_color(rgb(cli::ACCENT))
                .pl_3()
                .py_1()
                .text_sm()
                .text_color(rgb(cli::MUTED))
                .child(m.text.clone())
                .into_any_element(),
            Role::Notice => base
                .text_xs()
                .text_color(rgb(cli::WARNING))
                .child(m.text.clone())
                .into_any_element(),
            role => {
                let user = *role == Role::User;
                let color = if user {
                    rgb(cli::PRIMARY)
                } else {
                    rgb(cli::ACCENT)
                };
                let preview = self.opencode.as_ref().is_some_and(|p| p.preview.is_some());
                let title = match (preview, user) {
                    (true, true) => "Задание",
                    (true, false) => "Субагент",
                    (false, true) => "Вы",
                    (false, false) => "OpenCode",
                };
                let card = if user {
                    base.p_3()
                        .rounded_lg()
                        .border_1()
                        .border_color(if selected { color } else { rgb(cli::BORDER) })
                        .bg(rgb(cli::PANEL))
                } else if selected {
                    base.p_1().border_l_2().border_color(color)
                } else {
                    base.px_1()
                };
                let mut card = card.child(
                    h_flex()
                        .gap_2()
                        .children((!user).then(|| {
                            Icon::new(IconName::SquareTerminal)
                                .with_size(px(21.))
                                .text_color(color)
                        }))
                        .child(
                            div()
                                .font_semibold()
                                .text_sm()
                                .text_color(if user { color } else { rgb(cli::TEXT) })
                                .child(title),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .text_xs()
                                .text_color(rgb(cli::MUTED))
                                .child(
                                    m.agent_name
                                        .iter()
                                        .chain(&m.stamp)
                                        .cloned()
                                        .collect::<Vec<_>>()
                                        .join("  ·  "),
                                ),
                        )
                        .child(
                            Button::new(("oc-copy", i))
                                .ghost()
                                .small()
                                .icon(IconName::Copy)
                                .tooltip("Копировать сообщение")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(m) = this
                                        .opencode
                                        .as_ref()
                                        .and_then(|p| p.display_client().messages.get(i))
                                    {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            m.text.clone(),
                                        ));
                                    }
                                })),
                        )
                        .children((!preview).then(|| {
                            Button::new(("oc-reuse", i))
                                .ghost()
                                .small()
                                .icon(if user {
                                    IconName::RotateCw
                                } else {
                                    IconName::Quote
                                })
                                .tooltip(if user {
                                    "Повторить"
                                } else {
                                    "Цитировать"
                                })
                                .on_click(cx.listener(move |a, _, w, c| {
                                    if let Some(p) = &a.opencode
                                        && let Some(m) = p.display_client().messages.get(i)
                                    {
                                        let text = if user {
                                            m.text.clone()
                                        } else {
                                            format!("> {}\n\n", m.text.replace('\n', "\n> "))
                                        };
                                        p.input.update(c, |s, c| {
                                            s.insert(text, w, c);
                                            s.focus(w, c)
                                        });
                                    }
                                }))
                        })),
                );
                if user {
                    card = card.child(div().text_sm().child(m.text.clone()));
                    for name in &m.attachments {
                        card = card.child(
                            div()
                                .text_xs()
                                .text_color(rgb(cli::MUTED))
                                .child(format!("@{name}")),
                        );
                    }
                } else {
                    let style = TextViewStyle::from_theme(&gpui_kit::base::Theme::global(cx))
                        .with_foreground(rgb(cli::TEXT).into())
                        .with_paragraph_gap(rems(0.55))
                        .with_heading(|level| {
                            StyleRefinement::default()
                                .text_color(rgb(cli::RESPONSE_HEADING))
                                .text_size(px(match level {
                                    1 => 19.,
                                    2 => 17.,
                                    _ => 15.,
                                }))
                        })
                        .with_inline_code(HighlightStyle {
                            color: Some(rgb(cli::SUCCESS).into()),
                            background_color: Some(rgb(cli::RAISED).into()),
                            ..Default::default()
                        })
                        .with_code_block(
                            StyleRefinement::default()
                                .bg(rgb(cli::PANEL))
                                .rounded_md()
                                .border_1()
                                .border_color(rgb(cli::BORDER))
                                .p_2()
                                .pt(px(34.)),
                        );
                    card = card.child(
                        div().w_full().text_sm().child(
                            TextView::markdown(("oc-response", i), response_markdown(&m.text))
                                .markdown_extensions(LABELS.clone())
                                .style(style)
                                .shared_code_block_highlighter(HIGHLIGHT.clone())
                                .selectable(true)
                                .code_block_actions(move |block, _, _| {
                                    let code = block.code();
                                    let snippet = code.to_string();
                                    let target = view.clone();
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            Button::new("offer-code")
                                                .small()
                                                .label("Вставить…")
                                                .tooltip(
                                                    "Сравнить с текущим выделением перед вставкой",
                                                )
                                                .on_click(move |_, _, c| {
                                                    let _ = target.update(c, |a, c| {
                                                        let Some(b) = a
                                                            .buffers
                                                            .iter()
                                                            .find(|b| Some(b.id) == a.active)
                                                        else {
                                                            a.status =
                                                                "Откройте файл для вставки".into();
                                                            c.notify();
                                                            return;
                                                        };
                                                        let state = b.editor.read(c);
                                                        let before = state.text().to_string();
                                                        let mut after = before.clone();
                                                        after.replace_range(
                                                            state.selected_range(),
                                                            &snippet,
                                                        );
                                                        a.offer(b.path.clone(), before, after, c)
                                                    });
                                                }),
                                        )
                                        .child(
                                            Button::new("copy-code")
                                                .small()
                                                .label("Код ⧉")
                                                .tooltip("Копировать код")
                                                .on_click(move |_, _, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(code.to_string()),
                                                    )
                                                }),
                                        )
                                })
                                .image_source(|_| ImageSource::from("icons/file.svg"))
                                .on_link_click(|url, _, _, cx| {
                                    if url.starts_with("https://") || url.starts_with("http://") {
                                        cx.open_url(url);
                                    }
                                }),
                        ),
                    );
                }
                if let Some(elapsed) = m.elapsed {
                    let secs = elapsed.as_secs();
                    let duration = match secs {
                        0 => "меньше секунды".to_string(),
                        1..60 => format!("{secs} с"),
                        _ => format!("{} мин {} с", secs / 60, secs % 60),
                    };
                    card = card.child(
                        div()
                            .text_xs()
                            .text_color(rgb(cli::MUTED))
                            .child(format!("Время ответа · {duration}")),
                    );
                }
                card.into_any_element()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{context_caption, follow_stream, neighbors, percentage, px};
    #[test]
    fn reading_history_suspends_stream_following_even_near_the_end() {
        assert!(follow_stream(None, px(0.)));
        assert!(!follow_stream(Some(0), px(0.)));
        assert!(!follow_stream(None, px(16.)));
    }
    #[test]
    fn navigation_skips_tools_and_stops_at_boundaries() {
        assert_eq!(neighbors(&[0, 3, 7], 3), [Some(0), Some(7)]);
        assert_eq!(neighbors(&[0, 3, 7], 8), [Some(7), None]);
        assert_eq!(neighbors(&[0, 3, 7], 0), [None, Some(3)]);
        assert_eq!(neighbors(&[], 0), [None, None]);
    }
    #[test]
    fn context_caption_shows_active_usage() {
        assert_eq!(context_caption(None), "Контекст");
        assert_eq!(context_caption(Some((420, 0))), "420 (—%)");
        assert_eq!(context_caption(Some((800, 8000))), "800 (10%)");
        assert_eq!(context_caption(Some((12_500, 50_000))), "12.5k (25%)");
        assert_eq!(context_caption(Some((32_000, 32_000))), "32k (100%)");
    }

    #[test]
    fn usage_handles_unknown_limits_and_overflow() {
        assert_eq!(percentage(None), None);
        assert_eq!(percentage(Some((42, 0))), None);
        assert_eq!(percentage(Some((500, 1000))), Some(0.5));
        assert_eq!(percentage(Some((123, 100))), Some(1.));
    }
}
