use super::*;
use commands::{Choice, Prompt};
use corvus_core::ai::{ChatMessage, strip_code_fences};
use gpui_kit::component::input::GutterDecoration;
use similar::{DiffTag, TextDiff};
use std::ops::Range;

fn marks(old: &str, new: &str) -> Vec<(Range<usize>, DiffTag)> {
    let mut offsets = vec![0];
    offsets.extend(new.match_indices('\n').map(|(i, _)| i + 1));
    offsets.push(new.len());
    TextDiff::configure()
        .timeout(Duration::from_millis(100))
        .diff_lines(old, new)
        .ops()
        .iter()
        .filter_map(|op| {
            let range = op.new_range();
            (op.tag() != DiffTag::Equal)
                .then(|| (offsets[range.start]..offsets[range.end], op.tag()))
        })
        .collect()
}
fn line_edit(
    text: &str,
    selection: Range<usize>,
    step: i32,
    comment: &str,
) -> Option<(String, Range<usize>)> {
    let start = text[..selection.start].rfind('\n').map_or(0, |i| i + 1);
    let last = if !selection.is_empty() && text[..selection.end].ends_with('\n') {
        selection.end - 1
    } else {
        selection.end
    };
    let end = text[last..].find('\n').map_or(text.len(), |i| last + i);
    let mut out = text.to_string();
    let block = &text[start..end];
    let (a, b, body, offset, len) = if step == 0 {
        let remove = block
            .lines()
            .filter(|l| !l.trim().is_empty())
            .all(|l| l.trim_start().starts_with(comment));
        let body = block
            .split('\n')
            .map(|line| {
                let code = line.trim_start();
                let indent = &line[..line.len() - code.len()];
                if code.is_empty() {
                    line.into()
                } else if remove {
                    let rest = &code[comment.len()..];
                    format!("{indent}{}", rest.strip_prefix(' ').unwrap_or(rest))
                } else {
                    format!("{indent}{comment} {code}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let len = body.len();
        (start, end, body, start, len)
    } else if step < 0 {
        if start == 0 {
            return None;
        }
        let a = text[..start - 1].rfind('\n').map_or(0, |i| i + 1);
        (
            a,
            end,
            format!("{block}\n{}", &text[a..start - 1]),
            a,
            block.len(),
        )
    } else {
        if end == text.len() {
            return None;
        }
        let b = text[end + 1..]
            .find('\n')
            .map_or(text.len(), |i| end + 1 + i);
        (
            start,
            b,
            format!("{}\n{block}", &text[end + 1..b]),
            start + b - end,
            block.len(),
        )
    };
    out.replace_range(a..b, &body);
    Some((out, offset..offset + len))
}
impl IdeApp {
    pub(super) fn lines(&mut self, step: i32, w: &mut Window, c: &mut Context<Self>) {
        let Some(b) = self.buffers.iter().find(|b| Some(b.id) == self.active) else {
            return;
        };
        if !b.editor.focus_handle(c).is_focused(w) {
            c.propagate();
            return;
        }
        let comment = match b.path.extension().and_then(|v| v.to_str()) {
            Some("py" | "sh" | "yaml" | "yml" | "toml") => "#",
            _ => "//",
        };
        b.editor.update(c, |s, c| {
            let text = s.text().to_string();
            let crlf = text.contains("\r\n");
            let mut range = s.selected_range();
            if crlf {
                range = text[..range.start].replace("\r\n", "\n").len()
                    ..text[..range.end].replace("\r\n", "\n").len()
            }
            if let Some((mut new, mut sel)) =
                line_edit(&text.replace("\r\n", "\n"), range, step, comment)
            {
                if crlf {
                    sel = new[..sel.start].replace('\n', "\r\n").len()
                        ..new[..sel.end].replace('\n', "\r\n").len();
                    new = new.replace('\n', "\r\n")
                }
                s.replace_all(new, w, c);
                s.set_selected_range(sel, c)
            }
        });
    }
    pub(super) fn fold(&self, all: bool, c: &mut Context<Self>) {
        if let Some(e) = self.active_editor() {
            e.update(c, |s, c| if all { s.fold_all(c) } else { s.unfold_all(c) })
        }
    }
    pub(super) fn mark_changes(&mut self, id: u64, fetch: bool, c: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let Some(b) = self.buffers.iter_mut().find(|b| b.id == id) else {
            return;
        };
        let Ok(path) = b.path.strip_prefix(&root) else {
            return;
        };
        let path = path.to_string_lossy().replace('\\', "/");
        let text = b.editor.read(c).text().clone();
        if text.len() > 1024 * 1024 {
            return;
        }
        let saved = b.saved_text.clone();
        let base = b.baseline.clone();
        let rev = b.version;
        b.mark_task = Some(c.spawn(async move |view, c| {
            smol::Timer::after(Duration::from_millis(if fetch { 80 } else { 400 })).await;
            let (base, rows) = smol::unblock(move || {
                let base = if fetch || base.is_none() {
                    changes::git(&root, &["show", &format!(":./{path}")], None)
                        .ok()
                        .map(Arc::new)
                } else {
                    base
                };
                let old = base.as_deref().unwrap_or(&saved);
                let rows = marks(
                    &old.replace("\r\n", "\n"),
                    &text.to_string().replace("\r\n", "\n"),
                );
                (base, rows)
            })
            .await;
            let _ = view.update(c, |a, c| {
                let Some(b) = a
                    .buffers
                    .iter_mut()
                    .find(|b| b.id == id && b.version == rev)
                else {
                    return;
                };
                b.baseline = base;
                let text = b.editor.read(c).text().to_string();
                let mut cr = text.match_indices("\r\n").map(|(i, _)| i).peekable();
                let mut extra = 0;
                let mut translate = |offset: usize| {
                    while cr.peek().is_some_and(|i| *i < offset + extra) {
                        cr.next();
                        extra += 1
                    }
                    offset + extra
                };
                let decorations = rows
                    .into_iter()
                    .map(|(range, tag)| {
                        GutterDecoration::new(translate(range.start)..translate(range.end))
                            .with_color(match tag {
                                DiffTag::Insert => c.theme().green,
                                DiffTag::Delete => c.theme().red,
                                _ => c.theme().blue,
                            })
                    })
                    .collect();
                b.gutter.set(decorations, c)
            });
        }))
    }
    pub(super) fn workspace_symbols(&mut self, w: &mut Window, c: &mut Context<Self>) {
        if self.php.is_none()
            && self
                .buffers
                .iter()
                .any(|buffer| buffer.language == Language::Php)
        {
            let _ = self.ensure_php_backend(c);
        }
        if self.clients.is_empty() && self.php.is_none() {
            self.status = "Откройте Go или PHP файл".into();
            c.notify();
            return;
        }
        self.ask_text(Prompt::Symbol, w, c)
    }
    pub(super) fn search_symbols(&mut self, query: String, w: &mut Window, c: &mut Context<Self>) {
        let clients = self
            .clients
            .values()
            .filter_map(|slot| {
                if let ClientSlot::Ready { client, .. } = slot {
                    Some(client.clone())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        let php_engine = self.php.as_ref().map(|php| php.engine.clone());
        let generation = self.project_generation;
        let view = c.weak_entity();
        let map = self.path_map.clone();
        w.spawn(c, async move |c| {
            let rows = smol::unblock(move || {
                let mut rows = vec![];
                for client in clients {
                    let Ok(result) = client
                        .request_value("workspace/symbol", serde_json::json!({"query":query}))
                    else {
                        continue;
                    };
                    for item in result.as_array().into_iter().flatten().take(500) {
                        if let Ok(location) =
                            serde_json::from_value::<lsp_types::Location>(item["location"].clone())
                            && let Some(path) = target_path(&map, &location.uri)
                        {
                            rows.push((
                                format!(
                                    "{}  ·  {}:{}",
                                    item["name"].as_str().unwrap_or("?"),
                                    path.display(),
                                    location.range.start.line + 1
                                ),
                                Choice::Location(path, location.range.start),
                            ));
                        }
                    }
                }
                if let Some(engine) = php_engine {
                    for item in engine.workspace_symbols(&query).into_iter().take(500) {
                        if let Some(path) = target_path(&map, &item.location.uri) {
                            rows.push((
                                format!(
                                    "{}  ·  {}:{}",
                                    item.name,
                                    path.display(),
                                    item.location.range.start.line + 1
                                ),
                                Choice::Location(path, item.location.range.start),
                            ));
                        }
                    }
                }
                rows
            })
            .await;
            let _ = c.update(|w, c| {
                let _ = view.update(c, |a, c| {
                    if a.project_generation == generation {
                        a.picker(Some(rows), w, c)
                    }
                });
            });
        })
        .detach()
    }
    pub(super) fn inline_prompt(&mut self, w: &mut Window, c: &mut Context<Self>) {
        if self.model.is_none() {
            self.oc_attach(None, true, w, c);
            return;
        }
        let Some(b) = self.buffers.iter().find(|b| Some(b.id) == self.active) else {
            return;
        };
        let range = b.editor.read(c).selected_range();
        if range.is_empty() || range.len() > 32000 || opencode::sensitive(&b.path) {
            self.status = "Выделите фрагмент кода до 32 КБ в обычном исходном файле".into();
            c.notify();
            return;
        }
        self.ask_text(Prompt::Inline(b.id, b.version, range), w, c)
    }
    pub(super) fn inline_edit(
        &mut self,
        id: u64,
        version: i64,
        range: Range<usize>,
        instruction: String,
        c: &mut Context<Self>,
    ) {
        let Some(model) = self.model.clone() else {
            return;
        };
        let Some(b) = self
            .buffers
            .iter()
            .find(|b| b.id == id && b.version == version && !opencode::sensitive(&b.path))
        else {
            return;
        };
        let before = b.editor.read(c).text().to_string();
        let path = b.path.clone();
        let Some(snippet) = before.get(range.clone()) else {
            return;
        };
        let messages = [
            ChatMessage::system(
                "Edit the selected source. Return only replacement code, preserving indentation and surrounding newlines.",
            ),
            ChatMessage::user(format!("{instruction}\n\n{snippet}")),
        ];
        self.status = "AI · Готовлю предложение…".into();
        c.notify();
        let started = std::time::Instant::now();
        c.spawn(async move |v, c| {
            let answer = smol::unblock(move || model.chat(&messages)).await;
            let elapsed = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
            let _ = v.update(c, |a, c| {
                let result = answer.as_ref().map(|_| ()).map_err(|err| err.to_string());
                a.record_ai_response(elapsed, result);
                if !a
                    .buffers
                    .iter()
                    .any(|b| b.id == id && b.version == version && b.path == path)
                {
                    return;
                }
                match answer {
                    Ok(reply) if !reply.trim().is_empty() => {
                        let mut after = before.clone();
                        let result = if reply.trim_start().starts_with("```") {
                            strip_code_fences(&reply)
                        } else {
                            reply
                        };
                        after.replace_range(range, &result);
                        a.offer(path, before, after, c);
                        a.refresh_status()
                    }
                    Ok(_) => {
                        a.status = "AI · Пустой ответ модели".into();
                        c.notify()
                    }
                    Err(_) => a.refresh_status(),
                }
            });
        })
        .detach()
    }
}
#[cfg(test)]
mod tests {
    use super::{line_edit, marks};
    #[test]
    fn moving_lines() {
        assert_eq!(
            line_edit("ab\nю", 0..0, 1, "//").unwrap(),
            ("ю\nab".into(), 3..5)
        );
        assert_eq!(line_edit("ab\nю", 3..3, -1, "//").unwrap().0, "ю\nab");
        assert_eq!(
            line_edit("  x\n  y", 0..7, 0, "//").unwrap().0,
            "  // x\n  // y"
        );
        assert_eq!(
            line_edit("  // x\n  // y", 0..13, 0, "//").unwrap().0,
            "  x\n  y"
        )
    }
    #[test]
    fn marker_byte_ranges() {
        assert_eq!(marks("я\nx", "я\ny")[0].0, 3..4);
        assert_eq!(marks("я\nx", "я\n")[0].0, 3..3)
    }
}

fn laravel_target(line: &str, index: &[String]) -> Option<String> {
    for call in ["view(", "@include(", "@extends("] {
        if let Some((_, tail)) = line.split_once(call) {
            let tail = tail.trim_start();
            let quote = tail.chars().next()?;
            if !matches!(quote, '\'' | '"') {
                continue;
            }
            let name = tail[1..].split_once(quote)?.0;
            if name.split('.').all(|part| {
                !part.is_empty()
                    && part
                        .chars()
                        .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_'))
            }) {
                let path = format!("resources/views/{}.blade.php", name.replace('.', "/"));
                return index.iter().find(|s| **s == path).cloned();
            }
        }
    }
    let head = line.split_once("::class")?.0;
    let name = head
        .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
        .next()?;
    if !name.ends_with("Controller") {
        return None;
    }
    let suffix = format!("/{name}.php");
    let mut paths = index
        .iter()
        .filter(|s| s.starts_with("app/Http/Controllers/") && s.ends_with(&suffix));
    let path = paths.next()?.clone();
    paths.next().is_none().then_some(path)
}
fn test_name(text: &str, line: usize, go: bool) -> Option<String> {
    let declaration = text
        .lines()
        .take(line + 1)
        .filter_map(|s| {
            let s = s.trim_start();
            if go {
                s.strip_prefix("func ")
            } else {
                s.strip_prefix("public function ")
                    .or_else(|| s.strip_prefix("function "))
            }
        })
        .last()?;
    let name = declaration.split_once('(')?.0.trim();
    if name.chars().all(|c| c.is_alphanumeric() || c == '_')
        && (if go {
            name.starts_with("Test")
        } else {
            name.starts_with("test")
        })
    {
        Some(name.into())
    } else {
        None
    }
}
impl IdeApp {
    pub(super) fn laravel_jump(&mut self, w: &mut Window, c: &mut Context<Self>) {
        let (Some(e), Some(root), Some(index)) = (self.active_editor(), &self.root, &self.index)
        else {
            return;
        };
        let s = e.read(c);
        let pos = s.cursor_position();
        let line = s.text().slice_line(pos.line as usize).to_string();
        if let Some((path, line)) = self.laravel.lookup(&line) {
            self.load_file(
                root.join(path),
                Some(Jump::Cursor(Position::new(line, 0))),
                w,
                c,
            )
        } else if let Some(path) = laravel_target(&line, index) {
            self.open_file(root.join(path), w, c)
        } else {
            self.status = "Не удалось однозначно определить шаблон или контроллер".into();
            c.notify()
        }
    }
    pub(super) fn nearest_test(&mut self, w: &mut Window, c: &mut Context<Self>) {
        let (Some(root), Some(b)) = (
            &self.root,
            self.buffers.iter().find(|b| Some(b.id) == self.active),
        ) else {
            return;
        };
        if b.dirty {
            self.status = "Сохраните файл теста перед запуском".into();
            c.notify();
            return;
        }
        let Ok(file) = b.path.strip_prefix(root) else {
            return;
        };
        let go = b.language == Language::Go;
        let editor = b.editor.read(c);
        let Some(name) = test_name(
            &editor.text().to_string(),
            editor.cursor_position().line as usize,
            go,
        ) else {
            self.status = "Установите курсор внутри функции Test… или метода test…".into();
            c.notify();
            return;
        };
        let args = if go {
            let parent = file
                .parent()
                .unwrap_or(Path::new(""))
                .to_string_lossy()
                .replace('\\', "/");
            vec![
                "go".into(),
                "test".into(),
                format!("./{parent}"),
                "-run".into(),
                format!("^{name}$"),
                "-v".into(),
            ]
        } else {
            vec![
                "php".into(),
                "vendor/bin/phpunit".into(),
                "--filter".into(),
                format!("::{name}$"),
                format!("./{}", file.to_string_lossy().replace('\\', "/")),
            ]
        };
        self.task(args, w, c)
    }
}
#[cfg(test)]
mod language_tests {
    use super::{laravel_target, test_name};
    #[test]
    fn blade_and_controllers() {
        let files = vec![
            "resources/views/users/show.blade.php".into(),
            "app/Http/Controllers/UserController.php".into(),
        ];
        assert_eq!(
            laravel_target("return view('users.show', $a);", &files).as_ref(),
            Some(&files[0])
        );
        assert_eq!(
            laravel_target("[UserController::class, 'index']", &files).as_ref(),
            Some(&files[1])
        );
        assert_eq!(laravel_target("view('../x')", &files), None);
    }
    #[test]
    fn tests_under_cursor() {
        assert_eq!(
            test_name("func TestA(t *testing.T){\n}\nfunc other(){", 1, true).as_deref(),
            Some("TestA")
        );
        assert_eq!(test_name("func TestA(){\n}\nfunc other(){", 2, true), None);
        assert_eq!(
            test_name("public function test_example(): void", 0, false).as_deref(),
            Some("test_example")
        )
    }
}
