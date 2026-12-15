//! Per-user preferences and the last ten project sessions. Never serialize buffer text.
use super::{IdeApp, Position, TabSize, find_source_file, workspace, write_atomic};
use corvus_core::ai::{AiConfig, ProviderKind};
use gpui_kit::{
    component::{
        Sizable,
        button::{Button, ButtonVariants},
        menu::{DropdownMenu, PopupMenuItem},
    },
    *,
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Tab {
    #[serde(default)]
    pinned: bool,
    path: PathBuf,
    line: u32,
    column: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Project {
    root: PathBuf,
    tabs: Vec<Tab>,
    active: Option<PathBuf>,
    expanded: Vec<PathBuf>,
    sidebar: bool,
    #[serde(default)]
    opencode_visible: bool,
}

/// AI settings saved from the settings window. `configured` distinguishes
/// "never configured in the UI" (fall back to `IDE_AI_*`) from an explicit
/// configuration, which may deliberately leave the endpoint/model empty to
/// disable the built-in AI.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub(super) struct AiPreferences {
    pub provider: ProviderKind,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub max_tokens: u32,
    pub temperature: f32,
    pub configured: bool,
}

impl Default for AiPreferences {
    fn default() -> Self {
        Self {
            provider: ProviderKind::OpenAiCompatible,
            base_url: String::new(),
            model: String::new(),
            api_key: String::new(),
            max_tokens: 256,
            temperature: 0.2,
            configured: false,
        }
    }
}

impl AiPreferences {
    /// Build a runtime config, or `None` when the saved settings leave the
    /// endpoint or model empty.
    pub(super) fn config(&self) -> Option<AiConfig> {
        let base_url = self.base_url.trim();
        let model = self.model.trim();
        if !self.configured || base_url.is_empty() || model.is_empty() {
            return None;
        }
        let api_key = self.api_key.trim();
        Some(AiConfig {
            kind: self.provider,
            base_url: base_url.to_string(),
            model: model.to_string(),
            api_key: (!api_key.is_empty()).then(|| api_key.to_string()),
            max_tokens: if self.max_tokens == 0 {
                256
            } else {
                self.max_tokens
            },
            temperature: self.temperature.clamp(0.0, 2.0),
        })
    }
}

/// UI settings win over environment variables. With no saved AI section the
/// legacy `IDE_AI_*` path is kept; with neither source AI stays disabled.
pub(super) fn resolve_ai_config(prefs: &AiPreferences, env: Option<AiConfig>) -> Option<AiConfig> {
    if prefs.configured {
        prefs.config()
    } else {
        env
    }
}

/// The legacy environment configuration, enabled only when at least one
/// `IDE_AI_*` endpoint variable is present.
pub(super) fn env_ai_config() -> Option<AiConfig> {
    ["IDE_AI_MODEL", "IDE_AI_BASE_URL", "IDE_AI_API_KEY"]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
        .then(AiConfig::from_env)
}

pub(super) fn current_ai_config(prefs: &AiPreferences) -> Option<AiConfig> {
    resolve_ai_config(prefs, env_ai_config())
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub(super) struct Preferences {
    pub light: bool,
    pub font_size: u8,
    pub font: String,
    pub autosave: bool,
    pub history: bool,
    pub shortcuts: [String; 9],
    pub restore: bool,
    pub wrap: bool,
    pub numbers: bool,
    pub guides: bool,
    pub two_spaces: bool,
    pub panels: super::panels::Sizes,
    pub ai: AiPreferences,
    recent: Vec<Project>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            light: false,
            font_size: 13,
            font: String::new(),
            autosave: false,
            history: false,
            shortcuts: Default::default(),
            restore: true,
            wrap: false,
            numbers: true,
            guides: true,
            two_spaces: false,
            panels: Default::default(),
            ai: AiPreferences::default(),
            recent: Vec::new(),
        }
    }
}

pub(super) fn config_dir() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
    };
    base.map(|path| path.join("CorvusIDE"))
}

pub(super) fn config_path() -> Option<PathBuf> {
    config_dir().map(|path| path.join("session.json"))
}

impl Preferences {
    pub fn appearance(&self, cx: &mut App) {
        use gpui_kit::component::theme::{Theme, ThemeMode};
        Theme::change(
            if self.light {
                ThemeMode::Light
            } else {
                ThemeMode::Dark
            },
            None,
            cx,
        );
        Theme::update(cx, |t| {
            if !self.light {
                t.highlight_theme = crate::palette::islands_dark();
            }
            t.mono_font_size = px(self.font_size.clamp(10, 28) as f32);
            if !self.font.is_empty() {
                t.mono_font_family = self.font.clone().into();
            }
        });
        cx.refresh_windows();
    }

    pub fn load() -> Self {
        config_path()
            .and_then(|path| fs::read(path).ok())
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }

    pub fn last_root(&self) -> Option<PathBuf> {
        if self.restore {
            self.recent.first().map(|p| p.root.clone())
        } else {
            None
        }
    }

    fn remember(&mut self, project: Project) {
        self.recent.retain(|p| p.root != project.root);
        self.recent.insert(0, project);
        self.recent.truncate(10);
    }

    fn write(&self) -> io::Result<()> {
        let path = config_path().ok_or_else(|| io::Error::other("Не найдена папка настроек"))?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        write_atomic(&path, &serde_json::to_string_pretty(self)?)
    }

    pub fn tab_size(&self) -> TabSize {
        TabSize {
            tab_size: if self.two_spaces { 2 } else { 4 },
            hard_tabs: false,
        }
    }
}

fn read_tabs(
    root: &Path,
    project: Option<Project>,
    preferred: Option<PathBuf>,
) -> Vec<(Tab, String)> {
    let tabs = if let Some(file) = preferred
        .map(workspace::normalize_root)
        .filter(|p| p.is_file())
    {
        vec![Tab {
            pinned: false,
            path: file,
            line: 0,
            column: 0,
        }]
    } else if let Some(project) = project {
        project.tabs
    } else {
        find_source_file(root, if workspace::is_wsl_unc(root) { 1 } else { 4 })
            .into_iter()
            .map(|path| Tab {
                pinned: false,
                path,
                line: 0,
                column: 0,
            })
            .collect()
    };
    tabs.into_iter()
        .filter_map(|tab| {
            if !tab.path.is_file() {
                return None;
            }
            let text = fs::read_to_string(&tab.path).ok()?;
            Some((tab, text))
        })
        .collect()
}

impl IdeApp {
    pub(super) fn persist(&mut self, cx: &mut Context<Self>) {
        if let Some(root) = &self.root
            && !self.restoring
        {
            let tabs = self
                .buffers
                .iter()
                .map(|b| {
                    let pos = b.editor.read(cx).cursor_position();
                    Tab {
                        pinned: self.tools.pinned.contains(&b.id),
                        path: b.path.clone(),
                        line: pos.line,
                        column: pos.character,
                    }
                })
                .collect();
            let active = self
                .buffers
                .iter()
                .find(|b| Some(b.id) == self.active)
                .map(|b| b.path.clone());
            self.preferences.remember(Project {
                root: root.clone(),
                tabs,
                active,
                expanded: self.expanded.iter().cloned().collect(),
                sidebar: self.sidebar_visible,
                opencode_visible: self.oc_visible(),
            });
        }
        if let Err(err) = self.preferences.write() {
            self.status = format!("Не удалось сохранить настройки: {err}");
            cx.notify();
        }
    }

    pub(super) fn restore_tabs(
        &mut self,
        root: PathBuf,
        preferred: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self
            .preferences
            .recent
            .iter()
            .find(|p| p.root == root && preferred.is_none() && self.preferences.restore)
            .cloned();
        if let Some(p) = &project {
            self.sidebar_visible = p.sidebar;
            if p.opencode_visible {
                self.oc_connect(window, cx);
            }
            self.expanded.extend(
                p.expanded
                    .iter()
                    .filter(|path| path.starts_with(&root))
                    .cloned(),
            );
        }
        let active = project.as_ref().and_then(|p| p.active.clone());
        let generation = self.project_generation;
        let epoch = self.file_epoch;
        self.restoring = true;
        self.status = "Открытие проекта…".into();
        cx.notify();
        let view = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let tabs = smol::unblock(move || read_tabs(&root, project, preferred)).await;
                let _ = cx.update(|window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this.project_generation != generation {
                            return;
                        }
                        this.restoring = false;
                        if epoch != this.file_epoch {
                            return;
                        }
                        let previous = this.active;
                        for (tab, text) in tabs {
                            if this.buffers.iter().any(|b| b.path == tab.path) {
                                continue;
                            }
                            this.install_file(tab.path, text, window, cx);
                            if tab.pinned && let Some(id) = this.active {this.tools.pinned.insert(id);}
                            this.jump_to(
                                super::Jump::Cursor(Position::new(tab.line, tab.column)),
                                window,
                                cx,
                            );
                        }
                        this.order_tabs();
                        let recovered = this.restore_drafts(window, cx);
                        if let Some(id) = previous.or_else(|| {
                            this.buffers
                                .iter()
                                .find(|b| Some(&b.path) == active.as_ref())
                                .map(|b| b.id)
                        }) {
                            this.activate_buffer(id, window, cx);
                        }
                        this.refresh_status();
                        if recovered>0 {
                            this.status = format!("Восстановлены черновики: {recovered}. Проверьте изменения перед сохранением");
                        }
                        this.persist(cx);
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    pub(super) fn main_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let focus = self.menu_focus.clone();
        Button::new("main-menu")
            .small()
            .ghost()
            .label("☰")
            .tooltip("Главное меню")
            .dropdown_menu(move |menu, window, cx| {
                let view = view.clone();
                menu.action_context(focus.clone())
                    .submenu("Файл", window, cx, |menu, _, _| {
                        menu.menu("Открыть проект…", Box::new(super::OpenProject))
                            .menu("Быстрое открытие…", Box::new(super::QuickOpen))
                            .menu("Сохранить", Box::new(super::SaveFile))
                            .menu("Сохранить все", Box::new(super::SaveAll))
                            .menu("Переименовать…", Box::new(super::RenameFile))
                            .menu("Закрыть вкладку", Box::new(super::CloseTab))
                    })
                    .submenu("Код", window, cx, {
                        let view = view.clone();
                        move |menu, _, _| {
                            menu.menu("Запустить тесты", Box::new(super::RunTests))
                                .menu("Следующее совпадение", Box::new(super::NextMatch))
                                .menu("Замена по проекту…", Box::new(super::ReplaceProject))
                                .item(
                                    PopupMenuItem::new("Отменить многофайловую правку").on_click({
                                        let view = view.clone();
                                        move |_, w, c| {
                                            let _ = view.update(c, |a, c| a.undo_batch(w, c));
                                        }
                                    }),
                                )
                                .menu("Добавить в OpenCode", Box::new(super::OpenCodeSelection))
                                .menu("Изменить через OpenCode…", Box::new(super::OpenCodeEdit))
                                .menu("Новая сессия OpenCode", Box::new(super::NewOpenCode))
                                .menu("Найти использования", Box::new(super::FindReferences))
                                .menu("Переименовать символ…", Box::new(super::RenameSymbol))
                                .menu("Форматировать документ", Box::new(super::FormatFile))
                                .item(PopupMenuItem::new("Упорядочить импорты").on_click({
                                    let view = view.clone();
                                    move |_, w, c| {
                                        let _ = view.update(c, |a, c| {
                                            a.run_command(
                                                super::intelligence::Command::Imports,
                                                w,
                                                c,
                                            )
                                        });
                                    }
                                }))
                                .item(PopupMenuItem::new("Исправить все проблемы (LSP)").on_click(
                                    {
                                        let view = view.clone();
                                        move |_, w, c| {
                                            let _ = view.update(c, |a, c| {
                                                a.run_command(
                                                    super::intelligence::Command::FixAll,
                                                    w,
                                                    c,
                                                )
                                            });
                                        }
                                    },
                                ))
                                .item(PopupMenuItem::new("Перезапустить LSP").on_click({
                                    let view = view.clone();
                                    move |_, _, c| {
                                        let _ = view.update(c, |a, c| a.restart_lsp(None, c));
                                    }
                                }))
                                .item(
                                    PopupMenuItem::new("PHP · Переиндексировать проект").on_click(
                                        {
                                            let view = view.clone();
                                            move |_, _, c| {
                                                let _ = view.update(c, |a, c| a.restart_php(c));
                                            }
                                        },
                                    ),
                                )
                                .menu("Следующая проблема", Box::new(super::NextProblem))
                                .menu("Предыдущая проблема", Box::new(super::PrevProblem))
                        }
                    })
                    .submenu("Отладка", window, cx, |menu, _, _| {
                        menu.menu("Запуск или продолжение", Box::new(super::DebugStart))
                            .menu("Точка останова", Box::new(super::TogglePoint))
                            .menu("Шаг", Box::new(super::DebugNext))
                            .menu("Войти", Box::new(super::DebugIn))
                            .menu("Выйти", Box::new(super::DebugOut))
                            .menu("Остановить", Box::new(super::DebugStop))
                    })
                    .submenu("Вид", window, cx, |menu, _, _| {
                        menu.menu("Палитра команд…", Box::new(super::Palette))
                            .menu("Git и проверка правок", Box::new(super::SourceControl))
                            .menu("Разделить редактор", Box::new(super::SplitPane))
                            .menu("Структура файла", Box::new(super::Outline))
                            .menu("OpenCode", Box::new(super::ToggleOpenCode))
                            .menu("Проблемы", Box::new(super::ShowProblems))
                            .menu("Проводник", Box::new(super::ToggleSidebar))
                            .menu("Поиск по проекту…", Box::new(super::ProjectSearch))
                            .menu("Терминал", Box::new(super::ToggleTerminal))
                    })
                    .separator()
                    .item(
                        PopupMenuItem::new("Настройки…").on_click(move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| this.open_settings(window, cx));
                        }),
                    )
            })
    }

    pub(super) fn recent_button(
        &self,
        project: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let view = cx.weak_entity();
        let paths: Vec<_> = self
            .preferences
            .recent
            .iter()
            .map(|p| p.root.clone())
            .collect();
        Button::new("recent")
            .small()
            .ghost()
            .label(project)
            .tooltip("Недавние проекты")
            .dropdown_menu(move |mut menu, _, _| {
                if paths.is_empty() {
                    return menu.label("Нет недавних проектов");
                }
                for root in &paths {
                    let path = root.clone();
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(root.display().to_string()).on_click(
                        move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.open_project(path.clone(), None, window, cx)
                            });
                        },
                    ));
                }
                menu
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{AiPreferences, Preferences, Project, Tab, read_tabs, resolve_ai_config};
    use corvus_core::ai::{AiConfig, ProviderKind};
    use std::{fs, path::PathBuf};
    #[test]
    fn sessions_round_trip_without_file_contents_and_skip_deleted_files() {
        let root = super::super::tests::temp_dir("session");
        let path = root.join("файл.go");
        fs::write(&path, "private text").unwrap();
        let tab = Tab {
            pinned: true,
            path: path.clone(),
            line: 2,
            column: 3,
        };
        let mut prefs = Preferences::default();
        prefs.remember(Project {
            root: root.clone(),
            tabs: vec![
                tab.clone(),
                Tab {
                    pinned: false,
                    path: root.join("gone"),
                    line: 0,
                    column: 0,
                },
            ],
            active: Some(path),
            expanded: vec![root.clone()],
            sidebar: false,
            opencode_visible: true,
        });
        let data = serde_json::to_string(&prefs).unwrap();
        assert!(!data.contains("private text"));
        let loaded: Preferences = serde_json::from_str(&data).unwrap();
        assert_eq!(loaded, prefs);
        let mut legacy = serde_json::to_value(&prefs).unwrap();
        legacy["recent"][0]
            .as_object_mut()
            .unwrap()
            .remove("opencode_visible");
        legacy["recent"][0]["tabs"][0]
            .as_object_mut()
            .unwrap()
            .remove("pinned");
        let legacy: Preferences = serde_json::from_value(legacy).unwrap();
        assert!(!legacy.recent[0].opencode_visible);
        assert!(!legacy.recent[0].tabs[0].pinned);
        assert_eq!(
            read_tabs(&root, loaded.recent.first().cloned(), None),
            vec![(tab, "private text".to_owned())]
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn recent_projects_are_unique_bounded_and_optional() {
        let mut prefs = Preferences::default();
        for n in (0..15).chain([7]) {
            prefs.remember(Project {
                root: PathBuf::from(n.to_string()),
                tabs: vec![],
                active: None,
                expanded: vec![],
                sidebar: true,
                opencode_visible: false,
            });
        }
        assert_eq!(prefs.last_root(), Some("7".into()));
        assert_eq!(prefs.recent.len(), 10);
        assert_eq!(
            prefs
                .recent
                .iter()
                .filter(|p| p.root == std::path::Path::new("7"))
                .count(),
            1
        );
        prefs.restore = false;
        assert_eq!(prefs.last_root(), None);
    }

    #[test]
    fn ai_preferences_round_trip_and_legacy_defaults() {
        let mut prefs = Preferences::default();
        prefs.ai = AiPreferences {
            provider: ProviderKind::Ollama,
            base_url: "http://localhost:11434".into(),
            model: "qwen2.5-coder:7b".into(),
            api_key: "sk-secret".into(),
            max_tokens: 512,
            temperature: 0.5,
            configured: true,
        };
        let data = serde_json::to_string(&prefs).unwrap();
        let loaded: Preferences = serde_json::from_str(&data).unwrap();
        assert_eq!(loaded.ai, prefs.ai);

        // Legacy session.json without an `ai` section keeps defaults.
        let mut legacy = serde_json::to_value(&prefs).unwrap();
        legacy.as_object_mut().unwrap().remove("ai");
        let loaded: Preferences = serde_json::from_value(legacy).unwrap();
        assert_eq!(loaded.ai, AiPreferences::default());
        assert!(!loaded.ai.configured);

        // Partial AI sections from future/older builds also fill defaults.
        let mut partial = serde_json::to_value(&prefs).unwrap();
        partial["ai"] = serde_json::json!({ "model": "partial-model" });
        let loaded: Preferences = serde_json::from_value(partial).unwrap();
        assert_eq!(loaded.ai.model, "partial-model");
        assert!(!loaded.ai.configured);
    }

    #[test]
    fn ui_ai_settings_override_env_and_empty_config_disables_ai() {
        let env = AiConfig {
            kind: ProviderKind::OpenAiCompatible,
            base_url: "https://env.example/v1".into(),
            model: "env-model".into(),
            api_key: Some("env-key".into()),
            max_tokens: 10,
            temperature: 0.1,
        };
        let default = AiPreferences::default();
        assert_eq!(
            resolve_ai_config(&default, Some(env.clone())),
            Some(env.clone())
        );
        assert_eq!(resolve_ai_config(&default, None), None);

        let saved = AiPreferences {
            provider: ProviderKind::OpenAiCompatible,
            base_url: "https://ui.example/v1".into(),
            model: "ui-model".into(),
            api_key: String::new(),
            max_tokens: 128,
            temperature: 0.3,
            configured: true,
        };
        let resolved = resolve_ai_config(&saved, Some(env.clone())).unwrap();
        assert_eq!(resolved.base_url, "https://ui.example/v1");
        assert_eq!(resolved.model, "ui-model");
        assert_eq!(resolved.api_key, None);
        assert_eq!(resolved.max_tokens, 128);
        assert_eq!(resolved.temperature, 0.3);

        // Saved UI config with empty base URL/model explicitly turns AI off
        // even if the environment still has IDE_AI_*.
        let empty = AiPreferences {
            configured: true,
            ..AiPreferences::default()
        };
        assert_eq!(resolve_ai_config(&empty, Some(env)), None);
        let blank = AiPreferences {
            base_url: "   ".into(),
            model: "   ".into(),
            configured: true,
            ..AiPreferences::default()
        };
        assert_eq!(resolve_ai_config(&blank, None), None);
    }
}
