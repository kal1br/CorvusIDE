use super::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Write},
    process::Stdio,
    sync::mpsc,
};

#[derive(Default)]
pub(super) struct Debugger {
    points: BTreeSet<(String, u32)>,
    sender: Option<mpsc::Sender<String>>,
    state: String,
    paused: bool,
    frames: Vec<(String, u32, String)>,
    vars: Vec<String>,
    output: std::collections::VecDeque<String>,
}
pub(super) fn python(root: &Path, script: &str) -> Result<std::process::Command, String> {
    let program = if cfg!(windows) && !workspace::is_wsl_unc(root) {
        "python"
    } else {
        "python3"
    };
    let mut command = agent::command(root, program)?;
    command
        .args(["-I", "-u", "-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(command)
}
fn launch(root: PathBuf, config: Value) -> (mpsc::Sender<String>, smol::channel::Receiver<Value>) {
    let (tx, rx) = mpsc::channel::<String>();
    let (out, events) = smol::channel::bounded(80);
    std::thread::spawn(move || {
        let mut child = match python(&root, include_str!("debug_bridge.py"))
            .and_then(|mut cmd| cmd.spawn().map_err(|e| format!("Нужен Python 3 · {e}")))
        {
            Ok(p) => p,
            Err(e) => {
                let _ = out.send_blocking(json!({"output":e}));
                return;
            }
        };
        let (Some(mut input), Some(err)) = (child.stdin.take(), child.stderr.take()) else {
            let _ = out.send_blocking(json!({"output":"Не удалось открыть потоки отладчика"}));
            return;
        };
        let sender = out.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if sender.send_blocking(json!({"output":line})).is_err() {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            if writeln!(input, "{config}").is_err() {
                return;
            }
            for cmd in rx {
                if writeln!(input, "{}", json!(cmd)).is_err() || cmd == "stop" {
                    break;
                }
            }
        });
        let Some(stdout) = child.stdout.take() else {
            let _ = out.send_blocking(json!({"output":"Не удалось открыть stdout отладчика"}));
            let _ = child.wait();
            return;
        };
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(value) = serde_json::from_str::<Value>(&line)
                && out.send_blocking(value).is_err()
            {
                break;
            }
        }
        let _ = child.wait();
    });
    (tx, events)
}
impl IdeApp {
    fn debug_file(&self, c: &App) -> Option<(String, u32)> {
        let b = self.buffers.iter().find(|b| Some(b.id) == self.active)?;
        let p = b
            .path
            .strip_prefix(self.root.as_ref()?)
            .ok()?
            .to_str()?
            .replace(std::path::MAIN_SEPARATOR, "/");
        (p.ends_with(".php") || p.ends_with(".go"))
            .then(|| (p, b.editor.read(c).cursor_position().line + 1))
    }
    pub(super) fn toggle_point(&mut self, c: &mut Context<Self>) {
        if let Some(point) = self.debug_file(c) {
            if !self.debugger.points.remove(&point) {
                self.debugger.points.insert(point);
            }
            self.sidebar_view = SidebarView::Debug;
            self.sidebar_visible = true;
            if self.debugger.sender.is_some() {
                self.status = "Точки обновятся при следующем запуске".into()
            }
        } else {
            self.status = "Откройте файл Go или PHP".into()
        }
        c.notify()
    }
    pub(super) fn debug_command(&mut self, cmd: &str, w: &mut Window, c: &mut Context<Self>) {
        self.sidebar_visible = true;
        self.sidebar_view = SidebarView::Debug;
        c.notify();
        if let Some(tx) = &self.debugger.sender {
            if cmd == "stop" || self.debugger.paused {
                let _ = tx.send(cmd.into());
                self.debugger.paused = false;
                self.debugger.state = if cmd == "stop" {
                    "Остановка"
                } else {
                    "Выполнение"
                }
                .into()
            }
            return;
        }
        if cmd != "continue" {
            return;
        }
        let Some((path, _)) = self.debug_file(c) else {
            self.debugger.state = "Откройте файл Go или PHP".into();
            return;
        };
        if self.buffers.iter().any(|b| b.dirty) {
            self.debugger.state = "Сначала сохраните файлы · Ctrl+Shift+S".into();
            return;
        }
        let Some(root) = self.root.clone() else {
            self.debugger.state = "Сначала откройте проект".into();
            return;
        };
        let generation = self.project_generation;
        let (sender, events) = launch(
            root.clone(),
            json!({"path":path,"points":self.debugger.points}),
        );
        self.debugger = Debugger {
            points: std::mem::take(&mut self.debugger.points),
            sender: Some(sender),
            state: "Запуск…".into(),
            ..Default::default()
        };
        let view = c.weak_entity();
        w.spawn(c, async move |c| {
            while let Ok(event) = events.recv().await {
                let ok = c.update(|w, c| {
                    view.update(c, |a, c| {
                        if a.project_generation != generation {
                            return false;
                        }
                        let d = &mut a.debugger;
                        if let Some(line) = event["output"].as_str() {
                            if d.output.len() == 80 {
                                d.output.pop_front();
                            }
                            d.output.push_back(line.trim_end().to_owned());
                        }
                        if let Some(state) = event["state"].as_str() {
                            d.state = state.into()
                        }
                        if let Some(stack) = event["stack"].as_array() {
                            d.paused = true;
                            d.frames = stack
                                .iter()
                                .filter_map(|v| {
                                    Some((
                                        v["path"].as_str()?.into(),
                                        v["line"].as_u64()? as u32,
                                        v["name"].as_str()?.into(),
                                    ))
                                })
                                .collect();
                            d.vars = event["variables"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|v| v.as_str().map(str::to_owned))
                                .collect();
                            if let Some((path, line, _)) = d.frames.first().cloned()
                                && !path.is_empty()
                            {
                                a.load_file(
                                    root.join(path),
                                    Some(Jump::Cursor(Position::new(line.saturating_sub(1), 0))),
                                    w,
                                    c,
                                )
                            }
                        }
                        c.notify();
                        true
                    })
                });
                if !matches!(ok, Ok(Ok(true))) {
                    return;
                }
            }
            let _ = view.update(c, |a, c| {
                if a.project_generation == generation {
                    let d = &mut a.debugger;
                    d.sender = None;
                    d.paused = false;
                    d.state = "Завершено".into();
                    c.notify()
                }
            });
        })
        .detach()
    }
    pub(super) fn debug_panel(&self, c: &mut Context<Self>) -> AnyElement {
        let d = &self.debugger;
        let mut buttons = h_flex().flex_wrap().gap_1();
        for (cmd, label, tip) in [
            ("continue", "▶", "Пуск / Продолжить · F5"),
            ("next", "↷", "Шаг · F10"),
            ("stepIn", "↓", "Войти · F11"),
            ("stepOut", "↑", "Выйти · Shift+F11"),
            ("stop", "■", "Остановить · Shift+F5"),
        ] {
            let enabled = match cmd {
                "continue" => d.sender.is_none() || d.paused,
                "stop" => d.sender.is_some(),
                _ => d.paused,
            };
            buttons = buttons.child(
                Button::new(cmd)
                    .small()
                    .label(label)
                    .tooltip(tip)
                    .disabled(!enabled)
                    .on_click(c.listener(move |a, _, w, c| a.debug_command(cmd, w, c))),
            );
        }
        let mut panel = v_flex()
            .id("debug-panel")
            .size_full()
            .overflow_y_scroll()
            .px_3()
            .py_2()
            .gap_2()
            .text_sm()
            .child(
                div()
                    .text_xs()
                    .text_color(c.theme().muted_foreground)
                    .child("ОТЛАДКА   ·   GO / PHP"),
            )
            .child(buttons)
            .child(if d.state.is_empty() {
                "F9 — точка останова, F5 — запуск".into()
            } else {
                d.state.clone()
            })
            .child(
                Button::new("breakpoint")
                    .small()
                    .ghost()
                    .label("●   Точки останова   ·   F9")
                    .on_click(c.listener(|a, _, _, c| a.toggle_point(c))),
            );
        let mut rows = d
            .points
            .iter()
            .map(|(p, l)| (p.clone(), *l, format!("●  {p}:{l}")))
            .collect::<Vec<_>>();
        let count = rows.len();
        rows.extend(d.frames.clone());
        for (i, (path, line, label)) in rows.into_iter().enumerate() {
            if i == count {
                panel = panel.child("Стек вызовов")
            }
            let caption = if i < count {
                label
            } else {
                format!("{label}  ·  {line}")
            };
            panel = panel.child(
                div()
                    .id(("debug-link", i))
                    .cursor_pointer()
                    .text_color(if i < count {
                        c.theme().red
                    } else {
                        c.theme().blue
                    })
                    .child(caption)
                    .on_click(c.listener(move |a, _, w, c| {
                        if !path.is_empty()
                            && let Some(r) = &a.root
                        {
                            a.load_file(
                                r.join(&path),
                                Some(Jump::Cursor(Position::new(line.saturating_sub(1), 0))),
                                w,
                                c,
                            )
                        }
                    })),
            )
        }
        if !d.vars.is_empty() {
            panel = panel.child("Переменные").children(d.vars.iter().map(|s| {
                div()
                    .font_family(c.theme().mono_font_family.clone())
                    .child(s.clone())
            }))
        }
        panel
            .child("Вывод")
            .children(
                d.output
                    .iter()
                    .rev()
                    .map(|s| div().text_xs().child(s.clone())),
            )
            .into_any_element()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::{json, launch};
    #[test]
    #[ignore = "requires Go, Delve, PHP and Xdebug"]
    fn breakpoint_and_step() {
        for lang in ["go", "php"] {
            let d = tempfile::tempdir().unwrap();
            let root = d.path();
            let path = format!("main.{lang}");
            std::fs::write(root.join("go.mod"), "module test.local/sample\n\ngo 1.22\n").unwrap();
            std::fs::write(
                root.join(&path),
                if lang == "go" {
                    "package main\nfunc main(){\n x:=42\n println(x)\n println(x+1)\n}\n"
                } else {
                    "<?php\n\n$x=42;\necho $x;\necho $x+1;\n"
                },
            )
            .unwrap();
            let (tx, rx) = launch(root.to_owned(), json!({"path":path,"points":[[path,4]]}));
            let mut stops = vec![];
            let mut log = vec![];
            while let Ok(event) = rx.recv_blocking() {
                if let Some(text) = event["output"].as_str() {
                    log.push(text.to_string())
                }
                if let Some(frames) = event["stack"].as_array() {
                    stops.push(frames[0]["line"].as_u64().unwrap());
                    assert!(event["variables"].to_string().contains("42"));
                    tx.send(if stops.len() == 1 {
                        "next".into()
                    } else {
                        "continue".into()
                    })
                    .unwrap();
                }
                if event["done"] == true {
                    break;
                }
            }
            assert_eq!(stops, vec![4, 5], "{lang} {log:?}")
        }
    }
}
