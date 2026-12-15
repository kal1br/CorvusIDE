use super::*;
use gpui_kit::component::WindowExt;
use std::cell::Cell;

#[derive(Default)]
pub(super) struct Tools {
    pub(super) index_ms: u128,
    pub(super) read_ms: u128,
    pub(super) edit_us: u128,
    pub(super) input: super::ai_runtime::SampleWindow,
    back: Vec<(PathBuf, Position)>,
    forward: Vec<(PathBuf, Position)>,
    travelling: bool,
    pub(super) pinned: HashSet<u64>,
    pub(super) split: Option<u64>,
    right_active: bool,
    pub(super) other_terminal: Option<Entity<TerminalState>>,
    pub(super) task_active: bool,
}
impl Tools {
    pub(super) fn select(&mut self, old: Option<u64>, id: u64) {
        if self.split == Some(id) && old != Some(id) {
            self.split = old;
            self.right_active = !self.right_active
        }
    }
    pub(super) fn forget(&mut self, id: u64) {
        self.pinned.remove(&id);
        if self.split == Some(id) {
            self.split = None
        }
    }
}
#[derive(Clone)]
pub(super) enum Choice {
    Action(fn(&mut IdeApp, &mut Window, &mut Context<IdeApp>)),
    Revision(u64, Arc<String>),
    Syntax(u64, Option<SharedString>),
    Task(&'static str),
    Location(PathBuf, lsp_types::Position),
    Line(u32),
    Ai(&'static str),
    Session(String),
    Branch(String),
    RemoteBranch(String),
}
#[derive(Clone)]
pub(super) enum Prompt {
    Line,
    Inline(u64, i64, std::ops::Range<usize>),
    Symbol,
    Find,
    Replace(String),
    Commit,
    Branch,
    Http,
    Ssh,
    Sql(String),
    Database,
}
const TASKS: &[(&str, &str)] = &[
    ("Docker · Контейнеры", "docker ps -a"),
    ("Docker · Образы", "docker images"),
    ("Docker Compose · Сервисы", "docker compose ps"),
    ("Docker Compose · Журнал", "docker compose logs --tail 200"),
    ("Docker Compose · Запустить сервисы", "docker compose up -d"),
    ("Docker Compose · Остановить сервисы", "docker compose stop"),
    (
        "Git · Список отложенных изменений",
        "git --no-pager stash list",
    ),
    ("npm · Скрипты", "npm run"),
    ("npm · Запустить dev-сервер", "npm run dev"),
    ("npm · Сборка", "npm run build"),
    ("npm · Тесты", "npm test"),
    ("npm · Проверка кода", "npm run lint"),
    ("Laravel · Статус миграций", "php artisan migrate:status"),
    ("Laravel · Сведения о проекте", "php artisan about"),
    ("Go · Все тесты", "go test ./..."),
    ("Go · Проверить код", "go vet ./..."),
    ("Go · golangci-lint", "golangci-lint run"),
    ("Go · Delve", "dlv debug"),
    ("Go · Запуск", "go run ."),
    ("Laravel · Тесты", "php artisan test"),
    ("Laravel · Маршруты", "php artisan route:list"),
    ("Laravel · Artisan", "php artisan list"),
    ("Laravel · Pint — проверка", "php vendor/bin/pint --test"),
    ("PHP · PHPUnit", "php vendor/bin/phpunit"),
    ("PHP · Pest", "php vendor/bin/pest"),
    ("PHP · PHPStan", "php vendor/bin/phpstan analyse"),
    ("PHP · Проверить Xdebug", "php --ri xdebug"),
    ("Composer · Пакеты", "composer show"),
    ("Composer · Проверка", "composer validate"),
    ("База данных · PostgreSQL", "psql"),
    ("База данных · MySQL", "mysql"),
];

fn metric_text(summary: Option<super::ai_runtime::Summary>, unit: &str) -> String {
    match summary {
        Some(s) => format!("p50 {} / p95 {} / посл. {} {unit}", s.p50, s.p95, s.last),
        None => "нет замеров".into(),
    }
}

fn valid_ssh_host(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "@.-_:[]".contains(ch))
}

fn symbols(text: &str) -> Vec<(String, Choice)> {
    text.lines()
        .enumerate()
        .filter_map(|(i, l)| {
            let mut line = l.trim_start();
            while let Some((head, rest)) = line.split_once(' ') {
                if !matches!(
                    head,
                    "public"
                        | "protected"
                        | "private"
                        | "final"
                        | "abstract"
                        | "static"
                        | "readonly"
                        | "async"
                        | "export"
                        | "pub"
                ) {
                    break;
                }
                line = rest.trim_start();
            }
            [
                "func ",
                "function ",
                "class ",
                "trait ",
                "interface ",
                "enum ",
                "type ",
                "fn ",
                "struct ",
                "impl ",
                "# ",
            ]
            .iter()
            .any(|prefix| line.starts_with(prefix))
            .then(|| {
                (
                    format!(
                        "{}   ·   {}",
                        line.split('{')
                            .next()
                            .unwrap_or(line)
                            .trim()
                            .chars()
                            .take(100)
                            .collect::<String>(),
                        i + 1
                    ),
                    Choice::Line(i as u32),
                )
            })
        })
        .collect()
}
fn outline_symbols(
    symbols: &[lsp_types::DocumentSymbol],
    path: &Path,
    depth: usize,
) -> Vec<(String, Choice)> {
    let mut rows = Vec::new();
    for symbol in symbols {
        let indent = "  ".repeat(depth);
        rows.push((
            format!(
                "{indent}{}   ·   {}",
                symbol.name,
                symbol.selection_range.start.line.saturating_add(1)
            ),
            Choice::Location(path.to_path_buf(), symbol.selection_range.start),
        ));
        if let Some(children) = &symbol.children {
            rows.extend(outline_symbols(children, path, depth + 1));
        }
    }
    rows
}

fn next_range(
    text: &str,
    mut range: std::ops::Range<usize>,
    other: &[(std::ops::Range<usize>, bool)],
) -> Option<std::ops::Range<usize>> {
    if range.is_empty() {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        range.start = text[..range.start].trim_end_matches(word).len();
        range.end = text.len() - text[range.end..].trim_start_matches(word).len();
        return (!range.is_empty()).then_some(range);
    }
    let needle = &text[range.clone()];
    text.match_indices(needle)
        .map(|(i, _)| i..i + needle.len())
        .filter(|r| {
            !other
                .iter()
                .any(|(s, _)| r.start < s.end && s.start < r.end)
        })
        .min_by_key(|r| (r.start < range.end, r.start))
}
impl IdeApp {
    pub(super) fn pick_syntax(&mut self, w: &mut Window, c: &mut Context<Self>) {
        let Some(id) = self.active else { return };
        let mut rows = vec![("Определить автоматически".into(), Choice::Syntax(id, None))];
        rows.extend(crate::languages::choices().into_iter().map(|name| {
            (
                crate::languages::caption(&name),
                Choice::Syntax(id, Some(name)),
            )
        }));
        self.picker(Some(rows), w, c);
    }

    pub(super) fn palette(&mut self, w: &mut Window, c: &mut Context<Self>) {
        use Choice::Action;
        let mut rows: Vec<(&str, Choice)> = vec![
            ("OpenCode · Найти сессию", Action(Self::oc_sessions)),
            (
                "Открыть файл   Ctrl+P",
                Action(|a, w, c| a.open_quick_open(w, c)),
            ),
            (
                "Git · Изменения и проверка правок   Ctrl+Shift+G",
                Action(|a, _, c| a.show_changes(c)),
            ),
            (
                "Git · Коммит подготовленных изменений",
                Action(|a, w, c| a.ask_text(Prompt::Commit, w, c)),
            ),
            (
                "Git · Переключить ветку",
                Action(|a, w, c| a.branches(w, c)),
            ),
            (
                "Git · Создать ветку",
                Action(|a, w, c| a.ask_text(Prompt::Branch, w, c)),
            ),
            (
                "Git · Fetch",
                Action(|a, _, c| a.git_mutate(vec!["fetch".into(), "--all".into()], c)),
            ),
            (
                "Git · Pull",
                Action(|a, _, c| a.git_mutate(vec!["pull".into(), "--ff-only".into()], c)),
            ),
            (
                "Git · Push",
                Action(|a, _, c| a.git_mutate(vec!["push".into()], c)),
            ),
            (
                "Git · Граф коммитов",
                Action(|a, _, c| a.git_history(false, c)),
            ),
            (
                "Git · История текущего файла",
                Action(|a, _, c| a.git_history(true, c)),
            ),
            (
                "SSH · Открыть терминал…",
                Action(|a, w, c| a.ask_text(Prompt::Ssh, w, c)),
            ),
            ("Git · Blame текущей строки", Action(|a, _, c| a.blame(c))),
            ("Свернуть все блоки", Action(|a, _, c| a.fold(true, c))),
            ("Развернуть все блоки", Action(|a, _, c| a.fold(false, c))),
            ("Символ в проекте   Ctrl+T", Action(Self::workspace_symbols)),
            (
                "Закрепить или открепить вкладку",
                Action(|a, _, c| {
                    if let Some(id) = a.active {
                        if !a.tools.pinned.remove(&id) {
                            a.tools.pinned.insert(id);
                        }
                        a.order_tabs();
                        a.persist(c);
                        c.notify()
                    }
                }),
            ),
            ("Настройки   Ctrl+,", Action(Self::open_settings)),
            ("Отменить многофайловую правку", Action(Self::undo_batch)),
            ("Подсветка синтаксиса…", Action(Self::pick_syntax)),
            ("Локальная история файла", Action(Self::local_history)),
            (
                "Упорядочить импорты",
                Action(|a, w, c| a.run_command(intelligence::Command::Imports, w, c)),
            ),
            (
                "Исправить все проблемы (LSP)",
                Action(|a, w, c| a.run_command(intelligence::Command::FixAll, w, c)),
            ),
            (
                "LSP · Перезапустить сервер",
                Action(|a, _, c| a.restart_lsp(None, c)),
            ),
            (
                "PHP · Переиндексировать проект",
                Action(|a, _, c| a.restart_php(c)),
            ),
            (
                "Laravel · Перейти к Blade, маршруту, конфигурации или контроллеру",
                Action(Self::laravel_jump),
            ),
            ("Запустить тест под курсором", Action(Self::nearest_test)),
            (
                "Производительность · Последние замеры",
                Action(|a, _, c| {
                    a.status = format!(
                        "Индекс · {} файлов за {} мс   |   Открытие · {} мс   |   Ввод · {}   |   {}",
                        a.index.as_ref().map_or(0, |i| i.len()),
                        a.tools.index_ms,
                        a.tools.read_ms,
                        metric_text(a.tools.input.summary(), "мкс"),
                        a.ai_summary()
                    );
                    c.notify()
                }),
            ),
            ("Структура файла   Ctrl+Shift+O", Action(Self::outline)),
            (
                "Перейти к строке   Ctrl+G",
                Action(|a, w, c| a.ask_text(Prompt::Line, w, c)),
            ),
            ("Разделить редактор   Ctrl+\\", Action(Self::split)),
            ("Следующее совпадение   Ctrl+D", Action(Self::next_match)),
            (
                "Замена по проекту   Ctrl+Shift+H",
                Action(|a, w, c| a.ask_text(Prompt::Find, w, c)),
            ),
            (
                "Поиск по проекту   Ctrl+Shift+F",
                Action(Self::show_project_search),
            ),
            (
                "Сохранить все   Ctrl+Shift+S",
                Action(|a, w, c| a.request_action(ActionAfterSave::SaveAll, w, c)),
            ),
            (
                "Проблемы   Ctrl+Shift+M",
                Action(|a, _, c| a.show_problems(c)),
            ),
            (
                "Форматировать   Shift+Alt+F",
                Action(|a, w, c| a.run_command(intelligence::Command::Format, w, c)),
            ),
            (
                "Переименовать символ   Ctrl+F2",
                Action(Self::rename_dialog),
            ),
            (
                "Найти использования   Shift+F12",
                Action(|a, w, c| a.run_command(intelligence::Command::References, w, c)),
            ),
            ("Терминал", Action(Self::toggle_terminal)),
            ("Запустить тесты   Ctrl+Shift+T", Action(Self::tests)),
            (
                "HTTP · GET",
                Action(|a, w, c| a.ask_text(Prompt::Http, w, c)),
            ),
            (
                "База данных · SQLite",
                Action(|a, w, c| a.ask_text(Prompt::Database, w, c)),
            ),
            (
                "AI · Изменить выделение   Ctrl+K",
                Action(Self::inline_prompt),
            ),
            (
                "OpenCode · Изменить выделение   Ctrl+I",
                Action(|a, w, c| a.oc_attach(None, true, w, c)),
            ),
            (
                "OpenCode · Приложить контекст AI (буферы, символы, поиск)",
                Action(Self::oc_attach_context),
            ),
            (
                "OpenCode · Сообщение коммита",
                Action(|a, w, c| {
                    a.ai_prompt("Предложи сообщение коммита по git diff --cached. Не меняй файлы и не делай коммит.",false,w,c)
                }),
            ),
        ];
        for t in [
            "Объясни код",
            "Найди ошибки",
            "Напиши тесты",
            "Оптимизируй код",
            "Добавь документацию",
            "Исправь ошибки LSP",
        ] {
            rows.push((t, Choice::Ai(t)))
        }
        rows.extend(TASKS.iter().map(|&(name, cmd)| (name, Choice::Task(cmd))));
        self.picker(
            Some(rows.into_iter().map(|(k, v)| (k.to_string(), v)).collect()),
            w,
            c,
        )
    }
    pub(super) fn execute_choice(&mut self, choice: Choice, w: &mut Window, c: &mut Context<Self>) {
        match choice {
            Choice::Location(path, pos) => self.load_file(path, Some(Jump::Lsp(pos)), w, c),
            Choice::Syntax(id, name) => {
                if let Some(b) = self.buffers.iter().find(|b| b.id == id) {
                    b.editor.update(c, |state, c| {
                        let name = name.unwrap_or_else(|| {
                            let text: String = state.text().chars().take(4096).collect();
                            Language::from_source(&b.path, &text)
                                .highlighter_name()
                                .into()
                        });
                        state.set_highlighter(name, c);
                    });
                    c.notify();
                }
            }
            Choice::Revision(id, text) => self.restore_version(id, text, c),
            Choice::Action(f) => f(self, w, c),
            Choice::Line(n) => self.go_line(n, w, c),
            Choice::Task(cmd) => {
                let mut args: Vec<_> = cmd.split_whitespace().map(str::to_owned).collect();
                if cfg!(windows)
                    && self.path_map.is_none()
                    && matches!(args[0].as_str(), "npm" | "composer")
                {
                    args.splice(..0, ["cmd.exe".into(), "/d".into(), "/c".into()]);
                }
                self.task(args, w, c)
            }
            Choice::Ai(s) => self.ai_prompt(s, true, w, c),
            Choice::Session(id) => self.oc_switch(Some(id), w, c),
            Choice::RemoteBranch(name) => self.git_mutate(
                vec!["switch".into(), "--track".into(), "--".into(), name],
                c,
            ),
            Choice::Branch(name) => self.git_mutate(vec!["switch".into(), "--".into(), name], c),
        }
    }
    pub(super) fn ask_text(&mut self, p: Prompt, w: &mut Window, c: &mut Context<Self>) {
        if self.root.is_none() {
            return;
        }
        let title = match p {
            Prompt::Sql(_) => "SQLite · Запрос SELECT",
            Prompt::Inline(..) => "AI · Как изменить выделенный код?",
            Prompt::Symbol => "Имя символа в проекте",
            Prompt::Line => "Номер строки",
            Prompt::Find => "Найти в проекте с учётом регистра",
            Prompt::Replace(_) => "Заменить на (проверка перед применением)",
            Prompt::Commit => "Git · Сообщение коммита",
            Prompt::Branch => "Git · Имя новой ветки",
            Prompt::Http => "HTTP GET · URL",
            Prompt::Ssh => "SSH · пользователь@сервер или имя из конфигурации",
            Prompt::Database => "SQLite · Путь к базе (только чтение)",
        };
        let input = c.new(|c| {
            InputState::new(w, c).default_value(if let Prompt::Sql(query) = &p {
                query.clone()
            } else {
                String::new()
            })
        });
        let view = c.weak_entity();
        let first = Cell::new(true);
        w.open_alert_dialog(c, move |dialog, w, c| {
            if first.replace(false) {
                input.focus_handle(c).focus(w, c)
            }
            let (input, view, p) = (input.clone(), view.clone(), p.clone());
            dialog
                .confirm()
                .title(title)
                .child(Input::new(&input))
                .ok_text("Продолжить")
                .cancel_text("Отмена")
                .on_ok(move |_, w, c| {
                    let s = input.read(c).value().to_string();
                    if s.trim().is_empty() && !matches!(p, Prompt::Replace(_)) {
                        return false;
                    }
                    let view = view.clone();
                    let p = p.clone();
                    w.defer(c, move |w, c| {
                        let _ = view.update(c, |a, c| a.submit_prompt(p, s, w, c));
                    });
                    true
                })
        });
    }
    fn submit_prompt(&mut self, p: Prompt, s: String, w: &mut Window, c: &mut Context<Self>) {
        match p {
            Prompt::Inline(id, version, range) => self.inline_edit(id, version, range, s, c),
            Prompt::Symbol => self.search_symbols(s, w, c),
            Prompt::Line => {
                if let Ok(n) = s.parse::<u32>() {
                    self.go_line(n.saturating_sub(1), w, c)
                }
            }
            Prompt::Find => self.ask_text(Prompt::Replace(s), w, c),
            Prompt::Replace(find) => self.replace_project_text(find, s, c),
            Prompt::Commit => self.git_mutate(vec!["commit".into(), "-m".into(), s], c),
            Prompt::Branch => self.git_mutate(vec!["switch".into(), "-c".into(), s], c),
            Prompt::Ssh => {
                let host = s.trim();
                if valid_ssh_host(host) {
                    self.task(vec!["ssh".into(), host.into()], w, c);
                } else {
                    self.status = "Укажите имя хоста без параметров SSH".into();
                    c.notify();
                }
            }
            Prompt::Http => {
                if matches!(url::Url::parse(&s),Ok(u) if matches!(u.scheme(),"http"|"https")) {
                    self.task(
                        vec![
                            "curl".into(),
                            "-q".into(),
                            "-i".into(),
                            "-g".into(),
                            "--".into(),
                            s,
                        ],
                        w,
                        c,
                    )
                } else {
                    self.status = "Нужен URL http или https".into();
                    c.notify()
                }
            }
            Prompt::Database => self.open_db(s, c),
            Prompt::Sql(_) => self.db_query(s, 0, c),
        }
    }
    pub(super) fn tests(&mut self, w: &mut Window, c: &mut Context<Self>) {
        let cmd = if self
            .buffers
            .iter()
            .any(|b| Some(b.id) == self.active && b.language == Language::Go)
        {
            "go test ./..."
        } else if self
            .index
            .as_ref()
            .is_some_and(|i| i.iter().any(|p| p == "artisan"))
        {
            "php artisan test"
        } else {
            "php vendor/bin/phpunit"
        };
        self.execute_choice(Choice::Task(cmd), w, c)
    }
    pub(super) fn task(&mut self, args: Vec<String>, w: &mut Window, c: &mut Context<Self>) {
        let Some(root) = &self.root else { return };
        let task = if self.tools.task_active {
            &self.terminal
        } else {
            &self.tools.other_terminal
        };
        if task.as_ref().is_some_and(|t| t.read(c).running()) {
            self.status = "Задача ещё работает. Завершите её в терминале".into();
            c.notify();
            return;
        }
        if !self.tools.task_active {
            self.tools.other_terminal = self.terminal.take()
        }
        self.tools.task_active = true;
        let launch = TerminalLaunch::task(root, self.path_map.as_ref(), args);
        let term = c.new(|c| TerminalState::new(launch, c));
        term.update(c, |t, c| t.focus(w, c));
        self.terminal = Some(term);
        self.terminal_visible = true;
        c.notify();
    }
    pub(super) fn swap_terminal(&mut self, w: &mut Window, c: &mut Context<Self>) {
        std::mem::swap(&mut self.terminal, &mut self.tools.other_terminal);
        self.tools.task_active = !self.tools.task_active;
        if let Some(t) = self.ensure_terminal(c) {
            t.update(c, |t, c| t.focus(w, c))
        }
        c.notify();
    }
    pub(super) fn next_match(&mut self, w: &mut Window, c: &mut Context<Self>) {
        if let Some(e) = self.active_editor() {
            if !e.focus_handle(c).is_focused(w) {
                c.propagate();
                return;
            }
            e.update(c, |s, c| {
                let range = s.selected_range();
                if let Some(next) =
                    next_range(&s.text().to_string(), range.clone(), &s.selections())
                {
                    if range.is_empty() {
                        s.set_selected_range(next, c)
                    } else {
                        s.add_selection(next, c)
                    }
                    s.focus(w, c);
                }
            })
        }
    }
    fn location(&self, c: &App) -> Option<(PathBuf, Position)> {
        let b = self.buffers.iter().find(|b| Some(b.id) == self.active)?;
        Some((b.path.clone(), b.editor.read(c).cursor_position()))
    }
    pub(super) fn remember_jump(&mut self, file: &Path, force: bool, c: &App) {
        if !self.tools.travelling
            && let Some(at) = self.location(c)
            && (force || at.0 != file)
            && self.tools.back.last() != Some(&at)
        {
            if self.tools.back.len() >= 200 {
                self.tools.back.remove(0);
            }
            self.tools.back.push(at);
            self.tools.forward.clear()
        }
    }
    pub(super) fn travel(&mut self, forward: bool, w: &mut Window, c: &mut Context<Self>) {
        let at = self.location(c);
        let t = &mut self.tools;
        let (from, to) = if forward {
            (&mut t.forward, &mut t.back)
        } else {
            (&mut t.back, &mut t.forward)
        };
        if let Some((file, pos)) = from.pop() {
            if let Some(at) = at {
                to.push(at)
            }
            self.tools.travelling = true;
            self.load_file(file, Some(Jump::Cursor(pos)), w, c);
            self.tools.travelling = false
        }
    }
    fn go_line(&mut self, n: u32, w: &mut Window, c: &mut Context<Self>) {
        if let Some((path, _)) = self.location(c) {
            self.remember_jump(&path, true, c);
            self.jump_to(Jump::Cursor(Position::new(n, 0)), w, c)
        }
    }
    pub(super) fn outline(&mut self, w: &mut Window, c: &mut Context<Self>) {
        if let Some(buffer) = self
            .buffers
            .iter()
            .find(|b| Some(b.id) == self.active)
            .filter(|b| b.language == Language::Php)
            && let Some(php) = &self.php
        {
            let path = buffer.path.clone();
            let rows = outline_symbols(&php.engine.document_symbols(&path), &path, 0);
            self.picker(Some(rows), w, c);
            return;
        }
        if let Some(e) = self.active_editor() {
            self.picker(Some(symbols(&e.read(c).text().to_string())), w, c)
        }
    }
    pub(super) fn split(&mut self, w: &mut Window, c: &mut Context<Self>) {
        self.tools.right_active = false;
        if self.tools.split.take().is_none() {
            if self.buffers.len() > 1 {
                self.tools.split = self
                    .buffers
                    .iter()
                    .find(|b| Some(b.id) != self.active)
                    .map(|b| b.id);
            } else {
                self.tools.split = self.active;
                self.open_quick_open(w, c)
            }
        }
        if self.quick_open.is_none()
            && let Some(e) = self.active_editor()
        {
            focus_editor(&e, w, c)
        }
        c.notify()
    }
    pub(super) fn with_split(&self, pane: AnyElement, c: &mut Context<Self>) -> AnyElement {
        let Some(other) = self
            .buffers
            .iter()
            .find(|b| Some(b.id) == self.tools.split && Some(b.id) != self.active)
        else {
            return pane;
        };
        let Some(active) = self.buffers.iter().find(|b| Some(b.id) == self.active) else {
            return pane;
        };
        let secondary = div()
            .flex_1()
            .min_h(px(0.))
            .child(
                Editor::new(&other.editor)
                    .h(relative(1.))
                    .font_family(c.theme().mono_font_family.clone())
                    .text_size(c.theme().mono_font_size),
            )
            .into_any_element();
        let column = |b: &Buffer, body: AnyElement, c: &mut Context<Self>| {
            let id = b.id;
            let name = format!(
                "{}{}",
                b.path.file_name().unwrap_or_default().to_string_lossy(),
                if b.dirty { "  ●" } else { "" }
            );
            v_flex()
                .id(("pane", id))
                .flex_1()
                .min_w(px(0.))
                .border_l_1()
                .border_color(c.theme().border)
                .child(
                    h_flex()
                        .px_2()
                        .bg(c.theme().tab_bar)
                        .child(
                            div()
                                .id(("pane-select", id))
                                .flex_1()
                                .cursor_pointer()
                                .text_xs()
                                .truncate()
                                .text_color(if self.active == Some(id) {
                                    c.theme().blue
                                } else {
                                    c.theme().muted_foreground
                                })
                                .child(name)
                                .on_click(
                                    c.listener(move |a, _, w, c| a.activate_buffer(id, w, c)),
                                ),
                        )
                        .child(
                            Button::new(("pane-swap", id))
                                .small()
                                .ghost()
                                .label("⇄")
                                .tooltip("Поменять области местами")
                                .on_click(c.listener(|a, _, _, c| {
                                    a.tools.right_active = !a.tools.right_active;
                                    c.notify()
                                })),
                        )
                        .child(
                            Button::new(("pane-collapse", id))
                                .small()
                                .ghost()
                                .label("×")
                                .tooltip("Оставить эту область")
                                .on_click(c.listener(move |a, _, w, c| {
                                    a.tools.split = None;
                                    a.activate_buffer(id, w, c)
                                })),
                        ),
                )
                .child(body)
        };
        let (a, b) = (column(active, pane, c), column(other, secondary, c));
        let pair = if self.tools.right_active {
            [b, a]
        } else {
            [a, b]
        };
        h_flex()
            .flex_1()
            .min_h(px(0.))
            .items_stretch()
            .children(pair)
            .into_any_element()
    }
    pub(super) fn breadcrumb(&self, c: &mut Context<Self>) -> Option<AnyElement> {
        if self.changes.preview.is_some() {
            return None;
        }
        let (path, pos) = self.location(c)?;
        let name = path
            .strip_prefix(self.root.as_ref()?)
            .unwrap_or(&path)
            .components()
            .map(|s| s.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("  ›  ");
        Some(
            h_flex()
                .px_2()
                .gap_2()
                .text_xs()
                .text_color(c.theme().muted_foreground)
                .child(div().flex_1().truncate().child(name))
                .child(format!("{}:{}", pos.line + 1, pos.character + 1))
                .when(
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.ends_with("_test.go") || n.ends_with("Test.php")),
                    |bar| {
                        bar.child(
                            Button::new("run-one")
                                .small()
                                .ghost()
                                .label("▷ Тест")
                                .on_click(c.listener(|a, _, w, c| a.nearest_test(w, c))),
                        )
                    },
                )
                .child(
                    Button::new("outline")
                        .ghost()
                        .small()
                        .label("Структура")
                        .on_click(c.listener(|a, _, w, c| a.outline(w, c))),
                )
                .child(
                    Button::new("commands")
                        .ghost()
                        .small()
                        .label("Ctrl+Shift+P")
                        .on_click(c.listener(|a, _, w, c| a.palette(w, c))),
                )
                .into_any_element(),
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn ssh_accepts_destinations_only() {
        for value in ["work", "user@my-server", "dev@192.0.2.1", "::1"] {
            assert!(valid_ssh_host(value));
        }
        for value in ["", "-V", "-p22", "host cmd", "host;foo"] {
            assert!(!valid_ssh_host(value));
        }
    }
    #[::core::prelude::v1::test]
    fn next_unicode() {
        assert_eq!(next_range("ёж ёж", 2..2, &[]), Some(0..4));
        assert_eq!(next_range("ёж ёж", 0..4, &[(0..4, false)]), Some(5..9))
    }
    #[::core::prelude::v1::test]
    fn split_tracks_focus_without_moving_panes() {
        let mut t = Tools {
            split: Some(2),
            ..Default::default()
        };
        t.select(Some(1), 2);
        assert_eq!(t.split, Some(1));
        assert!(t.right_active);
        t.select(Some(2), 3);
        assert_eq!(t.split, Some(1));
        assert!(t.right_active);
        t.select(Some(3), 1);
        assert_eq!(t.split, Some(3));
        assert!(!t.right_active);
    }
    #[::core::prelude::v1::test]
    fn methods() {
        assert_eq!(
            symbols("public static function test() {\nfunc (a *A) B() {").len(),
            2
        )
    }
}
