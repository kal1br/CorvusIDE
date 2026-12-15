use super::*;
use corvus_core::ai::{AiConfig, ProviderKind};
use gpui_kit::component::switch::Switch;

const TOOLS: &[(&str, &str, &str)] = &[
    ("OpenCode", "opencode", "https://opencode.ai/docs/"),
    ("Go", "go", "https://go.dev/dl/"),
    ("gopls", "gopls", "https://go.dev/gopls/"),
    ("PHP", "php", "https://www.php.net/downloads.php"),
    ("Composer", "composer", "https://getcomposer.org/download/"),
    ("Node.js", "node", "https://nodejs.org/en/download"),
    (
        "TS Server",
        "typescript-language-server",
        "https://github.com/typescript-language-server/typescript-language-server",
    ),
    ("Git", "git", "https://git-scm.com/downloads"),
    ("Python", "python3", "https://www.python.org/downloads/"),
];

fn missing_tools(root: Option<&Path>) -> Result<Vec<usize>, ()> {
    use corvus_core::project::{find_in_path, find_tool};
    if let Some(root) = root.filter(|r| workspace::WslPathMap::from_unc(r).is_some()) {
        let mut cmd = super::agent::command(root, "/bin/sh").map_err(|_| ())?;
        let script = r#"export PATH="$HOME/.opencode/bin:$PATH"
for tool do
    if command -v "$tool" >/dev/null; then echo found; else echo missing; fi
done"#;
        let opencode = std::env::var("CORVUS_WSL_OPENCODE").unwrap_or_else(|_| "opencode".into());
        let output = cmd
            .args(["-c", script, "corvus"])
            .args(TOOLS.iter().map(|t| {
                if t.1 == "opencode" {
                    opencode.as_str()
                } else {
                    t.1
                }
            }))
            .output()
            .map_err(|_| ())?;
        if !output.status.success() {
            return Err(());
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let rows: Vec<_> = stdout.lines().collect();
        if rows.len() != TOOLS.len() {
            return Err(());
        }
        return Ok((0..TOOLS.len()).filter(|&i| rows[i] == "missing").collect());
    }
    Ok((0..TOOLS.len())
        .filter(|&i| {
            let name = TOOLS[i].1;
            match name {
                "opencode" => super::opencode::local_executable().is_none(),
                "gopls" | "composer" | "typescript-language-server" => find_tool(name).is_none(),
                "python3" if cfg!(windows) => find_in_path("python.exe").is_none(),
                _ => find_in_path(&format!("{name}{}", std::env::consts::EXE_SUFFIX)).is_none(),
            }
        })
        .collect())
}

fn installer(tool: &str, windows: bool) -> Vec<String> {
    let args = if windows {
        match tool {
            "opencode" | "go" | "python3" | "composer" => {
                let script = if tool == "opencode" {
                    include_str!("install-opencode.ps1").to_owned()
                } else {
                    format!("$tool = '{tool}'\n{}", include_str!("install-runtime.ps1"))
                };
                return vec![
                    "powershell.exe".into(),
                    "-NoProfile".into(),
                    "-Command".into(),
                    script,
                ];
            }
            "typescript-language-server" => vec![
                "cmd.exe",
                "/d",
                "/c",
                "npm",
                "install",
                "-g",
                "typescript",
                "typescript-language-server",
            ],
            "gopls" => vec!["go.exe", "install", "golang.org/x/tools/gopls@latest"],
            "php" | "node" | "git" => vec![
                "winget.exe",
                "install",
                "--source",
                "winget",
                "--exact",
                "--id",
                match tool {
                    "node" => "OpenJS.NodeJS.LTS",
                    "git" => "Git.Git",

                    _ => "PHP.PHP.8.4",
                },
            ],
            _ => unreachable!(),
        }
    } else {
        let script = match tool {
            "opencode" => "curl -fsSL https://opencode.ai/v2/install | bash -s -- --no-modify-path",
            "typescript-language-server" => {
                r#"npm install -g --prefix "$HOME/.local" typescript typescript-language-server"#
            }
            "gopls" => "go install golang.org/x/tools/gopls@latest",
            "go" => "sudo apt-get install golang-go",
            "php" => "sudo apt-get install php-cli",
            "node" => "sudo apt-get install nodejs npm",
            "git" => "sudo apt-get install git",
            "composer" => "sudo apt-get install composer",
            "python3" => "sudo apt-get install python3",
            _ => unreachable!(),
        };
        vec!["/bin/bash", "-o", "pipefail", "-c", script]
    };
    args.into_iter().map(String::from).collect()
}

// Only identifiers from the built-in catalog reach these scripts. Never
// interpolate project paths, manifest contents or user-provided commands.
fn install_group(tools: &[&str], windows: bool) -> Vec<String> {
    let mut script = String::new();
    for &tool in tools {
        let args = installer(tool, windows);
        if windows {
            if args[0] == "powershell.exe" {
                script.push_str(&args[3]);
                script.push_str(
                    "\nif ($process.ExitCode -ne 0) { throw 'Installation cancelled or failed' }\n",
                );
                script.push_str("$env:Path = [Environment]::GetEnvironmentVariable('Path','Machine') + ';' + [Environment]::GetEnvironmentVariable('Path','User')\n");
            } else {
                script.push_str(&args.join(" "));
                script.push_str("\nif ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }\n");
                if args[0] == "winget.exe" {
                    script.push_str("$env:Path = [Environment]::GetEnvironmentVariable('Path','Machine') + ';' + [Environment]::GetEnvironmentVariable('Path','User')\n");
                }
            }
        } else {
            script.push_str(&args[4]);
            script.push('\n');
        }
    }
    if windows {
        vec![
            "powershell.exe".into(),
            "-NoProfile".into(),
            "-Command".into(),
            format!("$ErrorActionPreference='Stop'\n{script}"),
        ]
    } else {
        vec![
            "/bin/bash".into(),
            "-eo".into(),
            "pipefail".into(),
            "-c".into(),
            script,
        ]
    }
}

fn recommended(root: &Path) -> Vec<&'static str> {
    let mut tools = Vec::new();
    if root.join("go.mod").is_file() || root.join("go.work").is_file() {
        tools.extend(["go", "gopls"]);
    }
    if root.join("composer.json").is_file() || root.join("artisan").is_file() {
        tools.extend(["php", "composer"]);
    }
    if root.join("package.json").is_file() {
        tools.extend(["node", "typescript-language-server"]);
    }
    if root.join(".git").exists() {
        tools.push("git");
    }
    tools
}

// Run only on an explicit request. Use the user's home, never a project directory.
fn versions(windows: bool) -> Vec<String> {
    if windows {
        vec!["powershell.exe".into(),"-NoProfile".into(),"-Command".into(),r#"
$env:Path = "$env:USERPROFILE\.opencode\bin;$env:USERPROFILE\go\bin;$env:APPDATA\Composer\vendor\bin;$env:Path"
foreach ($tool in 'opencode','go','gopls','php','composer','node','typescript-language-server','git','python') {
    $cmd = Get-Command $tool -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (!$cmd -or $cmd.Source -like '*WindowsApps\python.exe') {continue}
    $flag = if ($tool -in 'go','gopls') {'version'} else {'--version'}
    Write-Output "$tool  $(& $cmd.Source $flag 2>&1 | Select-Object -First 1)"
}"#.into()]
    } else {
        vec!["/bin/sh".into(),"-c".into(),r#"export PATH="$HOME/.opencode/bin:$HOME/go/bin:$HOME/.local/go/bin:$HOME/.config/composer/vendor/bin:$HOME/.local/bin:$PATH"
for tool in opencode go gopls php composer node typescript-language-server git python3; do
    command -v "$tool" >/dev/null || continue
    case "$tool" in go|gopls) flag=version;; *) flag=--version;; esac
    printf '%s  ' "$tool"
    "$tool" "$flag" 2>&1 | head -n 1
done"#.into()]
    }
}

struct AiForm {
    provider: ProviderKind,
    base_url: Entity<InputState>,
    model: Entity<InputState>,
    api_key: Entity<InputState>,
    max_tokens: Entity<InputState>,
    temperature: Entity<InputState>,
    message: Option<String>,
    testing: bool,
    task: Option<Task<()>>,
}

fn provider_label(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::OpenAiCompatible => "OpenAI-совместимый",
        ProviderKind::Ollama => "Ollama",
    }
}

fn base_placeholder(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::OpenAiCompatible => "https://api.openai.com/v1",
        ProviderKind::Ollama => "http://localhost:11434",
    }
}

pub(super) struct Settings {
    recommended: Vec<&'static str>,
    owner: WeakEntity<IdeApp>,
    editor: AnyWindowHandle,
    window: Option<AnyWindowHandle>,
    root: Option<PathBuf>,
    section: usize,
    fonts: Vec<String>,
    missing: Option<Result<Vec<usize>, ()>>,
    scan: Option<Task<()>>,
    terminal: Option<Entity<TerminalState>>,
    observer: Option<Subscription>,
    ai: AiForm,
}

type ShortcutFn = fn(&mut IdeApp, &mut Window, &mut Context<IdeApp>);
const SHORTCUTS: &[(&str, &str, ShortcutFn)] = &[
    ("", "Не назначено", |_, _, _| {}),
    ("palette", "Палитра команд", IdeApp::palette),
    ("settings", "Настройки", IdeApp::open_settings),
    ("terminal", "Терминал", IdeApp::toggle_terminal),
    ("files", "Открыть файл", IdeApp::open_quick_open),
    ("search", "Поиск по проекту", IdeApp::show_project_search),
    ("history", "Локальная история", IdeApp::local_history),
    ("undo", "Отмена многофайловой правки", IdeApp::undo_batch),
    ("git", "Граф Git", |a, _, c| a.git_history(false, c)),
    ("tests", "Запустить тесты", IdeApp::tests),
    ("sidebar", "Боковая панель", IdeApp::toggle_sidebar),
    ("sessions", "Сессии OpenCode", IdeApp::oc_sessions),
];
impl IdeApp {
    pub(super) fn run_shortcut(&mut self, slot: usize, w: &mut Window, c: &mut Context<Self>) {
        if let Some(key) = self.preferences.shortcuts.get(slot)
            && let Some((_, _, action)) = SHORTCUTS.iter().find(|t| t.0 == key)
        {
            action(self, w, c);
        }
    }

    pub(super) fn zoom(&mut self, delta: i8, cx: &mut Context<Self>) {
        self.preferences.font_size = if delta == 0 {
            13
        } else {
            self.preferences
                .font_size
                .saturating_add_signed(delta)
                .clamp(10, 28)
        };
        self.preferences.appearance(cx);
        self.persist(cx);
        if let Some(s) = &self.settings {
            App::notify(cx, s.entity_id());
        }
        cx.notify();
    }
    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let ai_prefs = self.preferences.ai.clone();
        let settings = self
            .settings
            .get_or_insert_with(|| {
                let provider = ai_prefs.provider;
                let base_value = ai_prefs.base_url.clone();
                let base_url = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(base_placeholder(provider))
                        .default_value(base_value)
                });
                let model_value = ai_prefs.model.clone();
                let model = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("gpt-4o-mini / qwen2.5-coder:7b")
                        .default_value(model_value)
                });
                let key_value = ai_prefs.api_key.clone();
                let api_key = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("sk-… (необязательно для Ollama)")
                        .default_value(key_value)
                        .masked(true)
                });
                let max_tokens = cx.new(|cx| {
                    InputState::new(window, cx).default_value(ai_prefs.max_tokens.to_string())
                });
                let temperature = cx.new(|cx| {
                    InputState::new(window, cx).default_value(ai_prefs.temperature.to_string())
                });
                let view = cx.new(|cx| Settings {
                    owner,
                    editor: window.window_handle(),
                    window: None,
                    root: self.root.clone(),
                    section: 0,
                    fonts: cx
                        .text_system()
                        .all_font_names()
                        .into_iter()
                        .filter(|n| {
                            let n = n.to_lowercase();
                            [
                                "mono",
                                "code",
                                "consolas",
                                "courier new",
                                "cascadia",
                                "menlo",
                                "fixed",
                            ]
                            .iter()
                            .any(|f| n.contains(f))
                        })
                        .collect(),
                    recommended: vec![],
                    missing: None,
                    scan: None,
                    terminal: None,
                    observer: None,
                    ai: AiForm {
                        provider,
                        base_url,
                        model,
                        api_key,
                        max_tokens,
                        temperature,
                        message: None,
                        testing: false,
                        task: None,
                    },
                });
                cx.on_release(|this, cx| {
                    if let Some(handle) = this.settings.as_ref().and_then(|s| s.read(cx).window) {
                        let _ = handle.update(cx, |_, w, _| w.remove_window());
                    }
                })
                .detach();
                view
            })
            .clone();
        if let Some(handle) = settings.read(cx).window
            && handle.update(cx, |_, w, _| w.activate_window()).is_ok()
        {
            return;
        }
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(720.), px(670.)),
                cx,
            ))),
            window_min_size: Some(size(px(560.), px(460.))),
            titlebar: Some(TitlebarOptions {
                title: Some("Настройки — CorvusIDE".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, move |w, cx| {
            settings.update(cx, |s, cx| {
                s.window = Some(w.window_handle());
                s.refresh(cx);
            });
            settings
        })
        .detach_and_log_err(cx);
    }
}

impl Settings {
    pub(super) fn set_root(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        self.root = root;
        self.refresh(cx);
    }
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let root = self.root.clone();
        self.missing = None;
        self.recommended.clear();
        self.scan = Some(cx.spawn(async move |view, cx| {
            let (result, tools) = smol::unblock(move || {
                (
                    missing_tools(root.as_deref()),
                    root.as_deref().map(recommended).unwrap_or_default(),
                )
            })
            .await;
            let _ = view.update(cx, |this, cx| {
                this.missing = Some(result);
                this.recommended = tools;
                cx.notify()
            });
        }));
        cx.notify();
    }
    fn distro(&self) -> Option<String> {
        self.root
            .as_deref()
            .and_then(workspace::WslPathMap::from_unc)
            .map(|map| map.distro)
    }
    fn busy(&self, cx: &App) -> bool {
        self.terminal.as_ref().is_some_and(|t| t.read(cx).running())
    }
    fn install(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy(cx) || !matches!(&self.missing, Some(Ok(list)) if list.contains(&index)) {
            return;
        }
        let (name, tool, _) = TOOLS[index];
        let distro = self.distro();
        let args = installer(tool, cfg!(windows) && distro.is_none());
        self.launch(name, args, w, cx);
    }
    fn launch(&mut self, name: &str, args: Vec<String>, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy(cx) {
            return;
        }
        let launch = TerminalLaunch::installer(name, self.distro(), args);
        let term = cx.new(|cx| TerminalState::new(launch, cx));
        term.update(cx, |t, cx| t.focus(w, cx));
        self.observer = Some(cx.observe(&term, |this, term, cx| {
            if !term.read(cx).running() {
                this.observer = None;
                this.refresh(cx);
            }
        }));
        self.terminal = Some(term);
        cx.notify();
    }
    fn style(&self, cx: &mut Context<Self>) -> AnyElement {
        use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
        let Some(owner) = self.owner.upgrade() else {
            return div().into_any_element();
        };
        let p = &owner.read(cx).preferences;
        let fonts = self.fonts.clone();
        let view = cx.weak_entity();
        let selected = p.font.clone();
        let mut content = v_flex()
            .gap_4()
            .child(h_flex().justify_between().child("Светлая тема").child(
                Switch::new("light").checked(p.light).on_change(cx.listener(
                    |s, light: &bool, _, cx| {
                        s.appearance(cx, |p| p.light = *light);
                    },
                )),
            ))
            .child(
                h_flex()
                    .justify_between()
                    .child("Шрифт кода и терминала")
                    .child(
                        Button::new("font")
                            .label(if p.font.is_empty() {
                                "Системный".to_string()
                            } else {
                                p.font.clone()
                            })
                            .dropdown_menu(move |mut menu, _, _| {
                                for name in
                                    std::iter::once(String::new()).chain(fonts.iter().cloned())
                                {
                                    let view = view.clone();
                                    menu =
                                        menu.item(
                                            PopupMenuItem::new(if name.is_empty() {
                                                "Системный".to_string()
                                            } else {
                                                name.clone()
                                            })
                                            .checked(name == selected)
                                            .on_click(move |_, _, cx| {
                                                let _ = view.update(cx, |s, cx| {
                                                    s.appearance(cx, |p| p.font = name.clone())
                                                });
                                            }),
                                        );
                                }
                                menu
                            }),
                    ),
            );
        let mut controls = h_flex().gap_2();
        for (i, (label, delta)) in [("−", -1), ("+", 1), ("Сбросить", 0)]
            .into_iter()
            .enumerate()
        {
            controls = controls.child(Button::new(("font-size", i)).label(label).on_click(
                cx.listener(move |s, _, _, cx| {
                    let _ = s.owner.update(cx, |a, cx| a.zoom(delta, cx));
                    cx.notify();
                }),
            ));
        }
        content = content
            .child(
                h_flex()
                    .justify_between()
                    .child(format!("Размер шрифта · {} px", p.font_size))
                    .child(controls),
            )
            .child(
                div()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().background)
                    .p_4()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(cx.theme().mono_font_size)
                    .child("func main() { println(123) }"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "Ctrl + =   увеличить      Ctrl + −   уменьшить      Ctrl + 0   сбросить",
                    ),
            );
        content.into_any_element()
    }
    fn appearance(&self, cx: &mut Context<Self>, edit: impl FnOnce(&mut session::Preferences)) {
        let _ = self.owner.update(cx, |a, cx| {
            edit(&mut a.preferences);
            a.preferences.appearance(cx);
            a.persist(cx);
            cx.notify();
        });
        cx.notify();
    }
    fn shortcuts(&self, cx: &mut Context<Self>) -> AnyElement {
        use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
        let Some(owner) = self.owner.upgrade() else {
            return div().into_any_element();
        };
        let mut list = v_flex()
            .gap_3()
            .child("Дополнительные сочетания для частых команд");
        for (i, key) in owner.read(cx).preferences.shortcuts.iter().enumerate() {
            let view = cx.weak_entity();
            let label = SHORTCUTS
                .iter()
                .find(|t| t.0 == key)
                .unwrap_or(&SHORTCUTS[0])
                .1;
            list = list.child(
                h_flex()
                    .justify_between()
                    .child(format!("Ctrl + Alt + {}", i + 1))
                    .child(Button::new(("shortcut", i)).label(label).dropdown_menu(
                        move |mut menu, _, _| {
                            for &(id, name, _) in SHORTCUTS {
                                let view = view.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(name).checked(name == label).on_click(
                                        move |_, _, c| {
                                            let _ = view.update(c, |s, c| {
                                                let _ = s.owner.update(c, |app, c| {
                                                    app.preferences.shortcuts[i] = id.into();
                                                    app.persist(c);
                                                });
                                                c.notify();
                                            });
                                        },
                                    ),
                                );
                            }
                            menu
                        },
                    )),
            );
        }
        list.into_any_element()
    }
    fn general(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(owner) = self.owner.upgrade() else {
            return div().into_any_element();
        };
        let p = &owner.read(cx).preferences;
        let editor = self.editor;
        let mut list = v_flex().gap_2();
        for (i, (label, checked, field)) in [
            (
                "Восстанавливать сессию",
                p.restore,
                (|p: &mut session::Preferences| &mut p.restore)
                    as fn(&mut session::Preferences) -> &mut bool,
            ),
            (
                "Автосохранение через 3 секунды после правки",
                p.autosave,
                |p| &mut p.autosave,
            ),
            (
                "Хранить историю на диске без шифрования",
                p.history,
                |p| &mut p.history,
            ),
            ("Перенос строк", p.wrap, |p| &mut p.wrap),
            ("Номера строк", p.numbers, |p| &mut p.numbers),
            ("Линии отступов", p.guides, |p| &mut p.guides),
            (
                "Отступ 2 пробела вместо 4",
                p.two_spaces,
                |p| &mut p.two_spaces,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let owner = self.owner.clone();
            list = list.child(
                h_flex().justify_between().py_2().child(label).child(
                    Switch::new(("pref", i))
                        .checked(checked)
                        .on_change(cx.listener(move |_, value: &bool, _, cx| {
                            let _ = editor.update(cx, |_, window, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    *field(&mut this.preferences) = *value;
                                    if !this.preferences.autosave {
                                        for b in &mut this.buffers {
                                            b.autosave_at = None;
                                        }
                                    }
                                    let prefs = &this.preferences;
                                    for b in &this.buffers {
                                        b.editor.update(cx, |state, cx| {
                                            state.set_soft_wrap(prefs.wrap, window, cx);
                                            state.set_line_number(prefs.numbers, window, cx);
                                            state.set_indent_guides(prefs.guides, window, cx);
                                            state.set_tab_size(prefs.tab_size(), cx);
                                        });
                                    }
                                    this.persist(cx);
                                    cx.notify();
                                });
                            });
                            cx.notify();
                        })),
                ),
            );
        }
        list.into_any_element()
    }
    fn ai_config_from_form(&self, cx: &App) -> Result<AiConfig, String> {
        let base_url = self.ai.base_url.read(cx).value().trim().to_string();
        let model = self.ai.model.read(cx).value().trim().to_string();
        if base_url.is_empty() {
            return Err("Укажите base URL".into());
        }
        if model.is_empty() {
            return Err("Укажите модель".into());
        }
        let max_tokens_text = self.ai.max_tokens.read(cx).value().trim().to_string();
        let max_tokens = max_tokens_text
            .parse::<u32>()
            .map_err(|_| "max_tokens должен быть целым числом".to_string())?;
        if max_tokens == 0 || max_tokens > 8192 {
            return Err("max_tokens должен быть от 1 до 8192".into());
        }
        let temperature_text = self.ai.temperature.read(cx).value().trim().to_string();
        let temperature = temperature_text
            .parse::<f32>()
            .map_err(|_| "temperature должна быть числом".to_string())?;
        if !temperature.is_finite() || !(0.0..=2.0).contains(&temperature) {
            return Err("temperature должна быть от 0 до 2".into());
        }
        let api_key = self.ai.api_key.read(cx).value().trim().to_string();
        Ok(AiConfig {
            kind: self.ai.provider,
            base_url,
            model,
            api_key: (!api_key.is_empty()).then_some(api_key),
            max_tokens,
            temperature,
        })
    }
    fn save_ai(&mut self, cx: &mut Context<Self>) {
        let base_url = self.ai.base_url.read(cx).value().trim().to_string();
        let model = self.ai.model.read(cx).value().trim().to_string();
        let api_key = self.ai.api_key.read(cx).value().trim().to_string();
        let (max_tokens, temperature) = if base_url.is_empty() || model.is_empty() {
            (
                self.ai
                    .max_tokens
                    .read(cx)
                    .value()
                    .trim()
                    .parse::<u32>()
                    .unwrap_or(256),
                self.ai
                    .temperature
                    .read(cx)
                    .value()
                    .trim()
                    .parse::<f32>()
                    .unwrap_or(0.2),
            )
        } else {
            match self.ai_config_from_form(cx) {
                Ok(config) => (config.max_tokens, config.temperature),
                Err(message) => {
                    self.ai.message = Some(message);
                    cx.notify();
                    return;
                }
            }
        };
        let provider = self.ai.provider;
        let message = if base_url.is_empty() || model.is_empty() {
            "Сохранено: AI выключен (нужны base URL и модель)".to_string()
        } else {
            format!("Сохранено: {} / {model}", provider_label(provider))
        };
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let _ = owner.update(cx, |app, cx| {
            app.preferences.ai.provider = provider;
            app.preferences.ai.base_url = base_url;
            app.preferences.ai.model = model;
            app.preferences.ai.api_key = api_key;
            app.preferences.ai.max_tokens = max_tokens;
            app.preferences.ai.temperature = temperature;
            app.preferences.ai.configured = true;
            app.persist(cx);
            app.apply_ai_config(cx);
        });
        self.ai.message = Some(message);
        cx.notify();
    }
    fn clear_ai_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.ai.api_key.clone();
        input.update(cx, |state, cx| state.set_value("", window, cx));
        self.ai.message = Some("Ключ очищен в форме — нажмите «Сохранить», чтобы применить".into());
        cx.notify();
    }
    fn test_ai(&mut self, cx: &mut Context<Self>) {
        if self.ai.testing {
            return;
        }
        let config = match self.ai_config_from_form(cx) {
            Ok(config) => config,
            Err(message) => {
                self.ai.message = Some(message);
                cx.notify();
                return;
            }
        };
        let secret = config.api_key.clone();
        self.ai.testing = true;
        self.ai.message = Some("Проверка подключения…".into());
        cx.notify();
        self.ai.task = Some(cx.spawn(async move |view, cx| {
            let started = std::time::Instant::now();
            let result = smol::unblock(move || {
                corvus_core::ai::test_connection(&config, std::time::Duration::from_secs(8))
            })
            .await;
            let ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
            let _ = view.update(cx, |s, cx| {
                s.ai.testing = false;
                let message = match &result {
                    Ok(_) => format!("Подключение OK · {ms} мс"),
                    Err(err) => format!(
                        "Ошибка подключения · {ms} мс: {}",
                        super::ai_runtime::redact_secret(&err.to_string(), secret.as_deref())
                    ),
                };
                s.ai.message = Some(message.clone());
                if let Some(owner) = s.owner.upgrade() {
                    let _ = owner.update(cx, |app, cx| {
                        app.status = format!("AI · {message}");
                        cx.notify();
                    });
                }
                cx.notify();
            });
        }));
    }
    fn ai(&self, cx: &mut Context<Self>) -> AnyElement {
        use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
        let Some(owner) = self.owner.upgrade() else {
            return div().into_any_element();
        };
        let status = owner.read(cx).ai_status_detail();
        let provider = self.ai.provider;
        let view = cx.weak_entity();
        let provider_button = Button::new("ai-provider")
            .label(provider_label(provider))
            .dropdown_menu(move |mut menu, _, _| {
                for kind in [ProviderKind::OpenAiCompatible, ProviderKind::Ollama] {
                    let view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(provider_label(kind))
                            .checked(kind == provider)
                            .on_click(move |_, _, cx| {
                                let _ = view.update(cx, |s, cx| {
                                    s.ai.provider = kind;
                                    s.ai.message = Some(format!(
                                        "Провайдер: {}. Проверьте base URL и модель.",
                                        provider_label(kind)
                                    ));
                                    cx.notify();
                                });
                            }),
                    );
                }
                menu
            });
        let mut content = v_flex()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("Текущее состояние: {status}")),
            )
            .child(
                h_flex()
                    .justify_between()
                    .child("Провайдер")
                    .child(provider_button),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child("Base URL")
                    .child(
                        Input::new(&self.ai.base_url).cleanable(true),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child("Модель")
                    .child(Input::new(&self.ai.model).cleanable(true)),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child("API-ключ (хранится локально, показывается маскированно)")
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div().flex_1().child(
                                    Input::new(&self.ai.api_key)
                                        .cleanable(true)
                                        .mask_toggle(),
                                ),
                            )
                            .child(
                                Button::new("ai-key-clear")
                                    .small()
                                    .label("Очистить")
                                    .on_click(cx.listener(|s, _, w, c| s.clear_ai_key(w, c))),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .gap_1()
                            .child("max_tokens")
                            .child(Input::new(&self.ai.max_tokens).cleanable(true)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .gap_1()
                            .child("temperature")
                            .child(Input::new(&self.ai.temperature).cleanable(true)),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("ai-save")
                            .label("Сохранить и применить")
                            .on_click(cx.listener(|s, _, _, c| s.save_ai(c))),
                    )
                    .child(
                        Button::new("ai-test")
                            .label(if self.ai.testing {
                                "Проверка…"
                            } else {
                                "Проверить подключение"
                            })
                            .disabled(self.ai.testing)
                            .on_click(cx.listener(|s, _, _, c| s.test_ai(c))),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Без настроек окна используются переменные IDE_AI_*. Пустые base URL или модель отключают встроенный AI. Изменения применяются сразу, без перезапуска."),
            );
        if let Some(message) = &self.ai.message {
            content = content.child(div().text_sm().child(message.clone()));
        }
        content.into_any_element()
    }
    fn tools(&self, w: &Window, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy(cx);
        let target = self
            .distro()
            .map(|d| format!("WSL · {d}"))
            .unwrap_or_else(|| {
                if cfg!(windows) {
                    "Windows".into()
                } else {
                    "Локальная система".into()
                }
            });
        let native = cfg!(windows) && self.distro().is_none();
        let mut list = v_flex().gap_2().child(
            h_flex()
                .gap_2()
                .child(div().flex_1().child(target))
                .child(
                    Button::new("versions")
                        .small()
                        .label("Показать версии")
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, w, c| {
                            s.launch(
                                "Версии",
                                versions(cfg!(windows) && s.distro().is_none()),
                                w,
                                c,
                            );
                        })),
                )
                .child(
                    Button::new("scan")
                        .small()
                        .label("Проверить")
                        .disabled(busy || self.missing.is_none())
                        .on_click(cx.listener(|s, _, _, cx| s.refresh(cx))),
                ),
        );
        if matches!(self.missing, Some(Err(_))) {
            list = list.child("Не удалось проверить WSL. Проверьте доступность дистрибутива.");
        }
        if let Some(Ok(indices)) = &self.missing {
            let plan: Vec<_> = self
                .recommended
                .iter()
                .copied()
                .filter(|t| indices.iter().any(|&i| TOOLS[i].1 == *t))
                .collect();
            if plan.len() > 1 {
                list = list.child(
                    Button::new("install-group")
                        .small()
                        .disabled(busy)
                        .label(format!("Установить для проекта · {}", plan.join(", ")))
                        .on_click(cx.listener(move |s, _, w, c| {
                            s.launch("Инструменты проекта", install_group(&plan, native), w, c);
                        })),
                );
            }
        }
        let mut rows: Vec<_> = TOOLS.iter().enumerate().collect();
        rows.sort_by_key(|(_, (_, tool, _))| {
            self.recommended
                .iter()
                .position(|t| t == tool)
                .unwrap_or(usize::MAX)
        });
        for (pos, (i, &(name, tool, url))) in rows.into_iter().enumerate() {
            if !self.recommended.is_empty() && (pos == 0 || pos == self.recommended.len()) {
                list = list.child(
                    div()
                        .pt_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(if pos == 0 {
                            "ДЛЯ ПРОЕКТА"
                        } else {
                            "ОСТАЛЬНЫЕ КОМПОНЕНТЫ"
                        }),
                );
            }
            let status = match &self.missing {
                None => "Проверка…",
                Some(Err(_)) => "Нет данных",
                Some(Ok(indices)) if !indices.contains(&i) => "Найден",
                _ => match tool {
                    "typescript-language-server" => "Нужен npm",
                    "gopls" => "Нужен Go",
                    "opencode" if native => "GitHub Releases",
                    "opencode" => "curl и bash",
                    "php" | "git" | "node" if native => "WinGet",
                    _ if native => "Установщик x64",
                    _ => "apt-get · sudo",
                },
            };
            let missing = matches!(&self.missing, Some(Ok(indices)) if indices.contains(&i));
            let update = tool == "opencode"
                && matches!(&self.missing, Some(Ok(_)))
                && !missing
                && if native {
                    std::env::var_os("CORVUS_OPENCODE").is_none()
                        && std::env::var_os("USERPROFILE").is_some_and(|p| {
                            PathBuf::from(p)
                                .join(".opencode/bin/opencode.exe")
                                .is_file()
                        })
                } else {
                    false
                };
            list = list.child(
                h_flex()
                    .gap_2()
                    .min_h(px(36.))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(div().w(px(100.)).child(name))
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(status),
                    )
                    .when(update, |row| {
                        row.child(
                            Button::new("update-oc")
                                .small()
                                .disabled(busy)
                                .label("Обновить")
                                .on_click(cx.listener(|s, _, w, c| {
                                    s.launch("OpenCode", installer("opencode", true), w, c);
                                })),
                        )
                    })
                    .when(missing, |row| {
                        row.child(
                            Button::new(("install", i))
                                .small()
                                .label("Установить")
                                .disabled(busy)
                                .on_click(cx.listener(move |s, _, w, cx| s.install(i, w, cx))),
                        )
                    })
                    .child(
                        Button::new(("site", i))
                            .small()
                            .ghost()
                            .label("Сайт ↗")
                            .on_click(move |_, _, cx| cx.open_url(url)),
                    ),
            );
        }
        if native {
            list = list.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Если изменился PATH, перезапустите IDE."),
            );
        }
        if let Some(term) = &self.terminal {
            let panel = size(
                w.viewport_size().width - px(52.),
                px(190.) + px(HEADER_HEIGHT),
            );
            if term.read(cx).panel_size != panel {
                term.update(cx, |t, _| t.panel_size = panel);
            }
            list = list
                .child(
                    h_flex()
                        .justify_between()
                        .child(term.read(cx).shell_label().to_owned())
                        .when(!busy, |row| {
                            row.child(
                                Button::new("hide-log")
                                    .small()
                                    .ghost()
                                    .label("Скрыть")
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.terminal = None;
                                        cx.notify()
                                    })),
                            )
                        }),
                )
                .child(div().h(px(190.)).flex_shrink_0().child(term.clone()));
        }
        list.into_any_element()
    }
}

impl Render for Settings {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.section {
            1 => self.style(cx),
            2 => self.tools(w, cx),
            3 => self.shortcuts(cx),
            4 => self.ai(cx),
            _ => self.general(cx),
        };
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                h_flex()
                    .px_5()
                    .py_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .children(
                        ["Общие", "Внешний вид", "Компоненты", "Клавиши", "AI"]
                            .into_iter()
                            .enumerate()
                            .map(|(i, label)| {
                                Button::new(("section", i))
                                    .label(label)
                                    .selected(self.section == i)
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.section = i;
                                        cx.notify()
                                    }))
                            }),
                    ),
            )
            .child(
                div()
                    .id("settings-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_5()
                    .py_3()
                    .child(content),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{TOOLS, installer};
    #[test]
    fn each_component_has_a_platform_installer() {
        for &(_, tool, _) in TOOLS {
            let win = installer(tool, true);
            assert!(win[0].ends_with(".exe"));
            let unix = installer(tool, false);
            assert_eq!(unix[0], "/bin/bash");
            assert!(
                std::process::Command::new("/bin/bash")
                    .args(["-n", "-c", &unix[4]])
                    .status()
                    .unwrap()
                    .success()
            );
        }
    }

    #[test]
    fn project_recommendations_order_dependencies_before_servers() {
        let dir = tempfile::tempdir().unwrap();
        assert!(super::recommended(dir.path()).is_empty());
        for name in ["go.mod", "composer.json", "package.json", "artisan", ".git"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        assert_eq!(
            super::recommended(dir.path()),
            [
                "go",
                "gopls",
                "php",
                "composer",
                "node",
                "typescript-language-server",
                "git"
            ]
        );
    }
    #[test]
    fn components_exclude_removed_php_server() {
        let tools: Vec<_> = TOOLS.iter().map(|(_, tool, _)| *tool).collect();
        assert_eq!(
            tools,
            [
                "opencode",
                "go",
                "gopls",
                "php",
                "composer",
                "node",
                "typescript-language-server",
                "git",
                "python3"
            ]
        );
        let recommended = super::recommended(&std::env::temp_dir());
        assert!(!recommended.iter().any(|tool| tool.ends_with("actor")));
    }
    #[test]
    fn group_stops_on_failure_and_preserves_dependency_order() {
        let args = super::install_group(&["go", "gopls", "php", "composer"], false);
        assert!(args[1].contains('e'));
        assert!(args[4].find("golang-go").unwrap() < args[4].find("go install").unwrap());
        assert!(
            args[4].find("install php-cli").unwrap() < args[4].find("install composer").unwrap()
        );
    }
    #[test]
    fn opencode_checks_the_archive_before_extraction() {
        let args = installer("opencode", true);
        let script = args.last().unwrap();
        assert!(script.find("Get-FileHash").unwrap() < script.find("Expand-Archive").unwrap());
        assert!(script.contains(".opencode\\bin"));
    }
}
