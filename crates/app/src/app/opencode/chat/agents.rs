use super::super::activity::Agent;
use super::*;

fn indicator(status: &str) -> AnyElement {
    let (symbol, color) = match status {
        "running" | "busy" | "in_progress" => return working_icon().into_any_element(),
        "completed" => {
            return Icon::new(IconName::CircleCheck)
                .with_size(px(16.))
                .text_color(rgb(cli::SUCCESS))
                .into_any_element();
        }
        "failed" => ("×", cli::ERROR),
        "cancelled" | "interrupted" => ("×", cli::WARNING),
        "idle" => ("○", cli::MUTED),
        _ => ("…", cli::MUTED),
    };
    div()
        .w(px(16.))
        .text_center()
        .text_color(rgb(color))
        .child(symbol)
        .into_any_element()
}

fn disclosure(open: bool) -> Icon {
    Icon::new(if open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    })
    .with_size(px(15.))
}

impl IdeApp {
    pub(in super::super) fn agents_panel(
        &self,
        p: &Panel,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = &p.client.activity;
        let agents = &state.agents;
        if agents.is_empty() {
            return None;
        }
        let running = agents.values().filter(|a| a.running()).count();
        let finished = agents.values().filter(|a| a.finished()).count();
        let header = h_flex()
            .h(px(36.))
            .gap_2()
            .px_3()
            .child(
                Icon::new(IconName::GitFork)
                    .with_size(px(18.))
                    .text_color(rgb(cli::ACCENT)),
            )
            .child(div().font_semibold().child("Субагенты"))
            .child(
                div()
                    .rounded_full()
                    .bg(rgb(cli::RAISED))
                    .px_1p5()
                    .text_xs()
                    .font_semibold()
                    .child(agents.len().to_string()),
            )
            .child(div().flex_1())
            .child(div().size(px(8.)).rounded_full().bg(rgb(if running > 0 {
                cli::WARNING
            } else {
                cli::MUTED
            })))
            .child(div().text_xs().child(format!("{running} в работе")))
            .child(
                Icon::new(if state.agents_collapsed {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronUp
                })
                .with_size(px(16.)),
            );
        let mut panel = v_flex()
            .mx_2()
            .mt_2()
            .pb_1()
            .px_1()
            .max_h(relative(0.40))
            .flex_shrink_0()
            .text_sm()
            .rounded_xl()
            .border_1()
            .border_color(rgb(cli::BORDER))
            .bg(rgb(0x1c1d20))
            .child(
                v_flex()
                    .id("agents-header")
                    .flex_shrink_0()
                    .items_center()
                    .pt_1p5()
                    .cursor_pointer()
                    .child(div().w(px(32.)).h(px(4.)).rounded_full().bg(rgb(0x747578)))
                    .child(header.w_full())
                    .on_click(cx.listener(|a, _, _, cx| {
                        a.oc_action(|c| c.activity.agents_collapsed ^= true, cx)
                    })),
            );
        if !state.agents_collapsed {
            let mut list = v_flex();
            for done in [false, true] {
                if done {
                    if finished == 0 {
                        break;
                    }
                    list = list.child(
                        h_flex()
                            .id("agents-completed")
                            .h(px(36.))
                            .px_2()
                            .gap_2()
                            .cursor_pointer()
                            .border_t_1()
                            .border_color(rgb(cli::BORDER))
                            .hover(|s| s.bg(rgb(cli::RAISED)))
                            .child(disclosure(state.completed_expanded))
                            .child(indicator(if agents.values().any(|a| a.state == "failed") {
                                "failed"
                            } else {
                                "completed"
                            }))
                            .child(div().font_semibold().child("Завершённые"))
                            .child(
                                div()
                                    .text_color(rgb(cli::MUTED))
                                    .child(format!("· {finished}")),
                            )
                            .on_click(cx.listener(|a, _, _, cx| {
                                a.oc_action(|c| c.activity.completed_expanded ^= true, cx)
                            })),
                    );
                    if !state.completed_expanded {
                        break;
                    }
                }
                for (i, (id, agent)) in agents
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, a))| a.finished() == done)
                {
                    list = list.child(self.agent_row(i, id, agent, cx));
                }
            }
            panel = panel.child(
                div()
                    .id("agents-list")
                    .min_h(px(0.))
                    .max_h(px(240.))
                    .overflow_y_scroll()
                    .child(list),
            );
        }
        Some(panel.into_any_element())
    }

    fn agent_row(&self, i: usize, id: &str, agent: &Agent, cx: &mut Context<Self>) -> Div {
        let key = id.to_owned();
        let task = if !agent.task.is_empty() {
            agent.task.clone()
        } else if !agent.name.is_empty() {
            agent.name.clone()
        } else {
            "Субагент".into()
        };
        let tooltip = task.clone();
        let mut row = h_flex()
            .id(("oc-agent", i))
            .gap_2()
            .h(px(36.))
            .pl_3()
            .pr_2()
            .cursor_pointer()
            .hover(|s| s.bg(rgba(0xffffff0a)))
            .child(indicator(&agent.state))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .font_semibold()
                    .child(task),
            )
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
            })
            .on_click(cx.listener(move |a, _, _, cx| {
                a.oc_action(
                    |c| {
                        if let Some(agent) = c.activity.agents.get_mut(&key) {
                            agent.expanded ^= true;
                        }
                    },
                    cx,
                )
            }));
        if !agent.task.is_empty() && !agent.name.is_empty() && agent.name != agent.task {
            row = row.child(
                div()
                    .max_w(relative(0.23))
                    .truncate()
                    .text_xs()
                    .text_color(rgb(cli::MUTED))
                    .child(agent.name.clone()),
            );
        }
        if let Some(s) = agent.seconds() {
            row = row.child(div().flex_shrink_0().text_xs().child(format!(
                "{:02}:{:02}",
                s / 60,
                s % 60
            )));
        }
        let mut card = v_flex()
            .flex_shrink_0()
            .border_t_1()
            .border_color(rgb(cli::BORDER))
            .child(row.child(disclosure(agent.expanded)));
        if agent.expanded {
            card = card
                .my_1()
                .rounded_md()
                .overflow_hidden()
                .border_1()
                .border_color(rgb(0x665954))
                .relative()
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(px(4.))
                        .bg(rgb(cli::PRIMARY)),
                )
                .bg(rgb(0x302a29))
                .pb_2();
            let mut details = v_flex().pl_8().pr_3().text_xs();
            for (index, step) in agent.steps.iter().enumerate() {
                if index > 0 {
                    details = details.child(div().ml_2().w(px(1.)).h(px(7.)).bg(rgb(cli::MUTED)));
                }
                let status = if agent.finished()
                    && matches!(step.status.as_str(), "running" | "in_progress" | "busy")
                {
                    "idle"
                } else {
                    &step.status
                };
                details = details.child(
                    h_flex().gap_2().child(indicator(status)).child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .child(step.title.clone()),
                    ),
                );
            }
            if agent.steps.is_empty() || agent.finished() && agent.state != "completed" {
                let label = match agent.state.as_str() {
                    "failed" => "Ошибка",
                    "cancelled" | "interrupted" => "Остановлен",
                    "idle" => "Неактивен",
                    "completed" => "Выполнено",
                    _ if agent.running() => "В работе…",
                    _ => "Ожидание…",
                };
                details = details.child(div().text_color(rgb(cli::MUTED)).child(label));
            }
            if !id.starts_with("task:") {
                let id = id.to_owned();
                details = details.child(
                    h_flex().justify_end().mt_1().child(
                        div()
                            .id(("agent-chat", i))
                            .cursor_pointer()
                            .border_b_1()
                            .border_color(rgb(cli::TEXT))
                            .hover(|s| s.text_color(rgb(cli::PRIMARY)))
                            .child("Открыть чат  ↗")
                            .on_click(cx.listener(move |a, _, _, cx| a.open_agent(&id, cx))),
                    ),
                );
            }
            card = card.child(details);
        }
        card
    }
}
