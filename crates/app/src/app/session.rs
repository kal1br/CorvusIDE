//! Per-user preferences and the last ten project sessions. Never serialize buffer text.
use super::{IdeApp, Position, TabSize, find_source_file, workspace, write_atomic};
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

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub(super) struct Preferences {
    pub restore: bool,
    pub wrap: bool,
    pub numbers: bool,
    pub guides: bool,
    pub two_spaces: bool,
    pub panels: super::panels::Sizes,
    recent: Vec<Project>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            restore: true,
            wrap: false,
            numbers: true,
            guides: true,
            two_spaces: false,
            panels: Default::default(),
            recent: Vec::new(),
        }
    }
}

pub(super) fn config_path() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
    };
    base.map(|path| path.join("CorvusIDE").join("session.json"))
}

impl Preferences {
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
        fs::create_dir_all(path.parent().unwrap())?;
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
                            this.jump_to(
                                super::Jump::Cursor(Position::new(tab.line, tab.column)),
                                window,
                                cx,
                            );
                        }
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

    fn update_component(&mut self, name: String, cx: &mut Context<Self>) {
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(format!("Установить доверенный пакет {name}.corvus").into()),
        });
        cx.spawn(async move |view, cx| {
            let Ok(Ok(Some(paths))) = selection.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = view.update(cx, |this, cx| {
                this.status = format!("Установка {name}…");
                cx.notify();
            });
            let tool = name.clone();
            let result = smol::unblock(move || crate::portable::update(&tool, &path)).await;
            let _ = view.update(cx, |this, cx| {
                this.status = match result {
                    Ok(version) => format!("{name} {version} установлен. Перезапустите CorvusIDE"),
                    Err(error) => format!("Ошибка установки {name}: {error}"),
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn settings_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let prefs = Preferences {
            recent: Vec::new(),
            ..self.preferences
        };
        Button::new("preferences")
            .small()
            .ghost()
            .label("Настройки")
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, window, cx| {
                let owner = view.clone();
                menu = menu
                    .submenu(
                        "Компоненты",
                        window,
                        cx,
                        move |mut tools, _, _| {
                            let components = crate::portable::components();
                            if components.is_empty() {
                                return tools.label("Используются системные инструменты");
                            }
                            tools = tools.label("Установлены · Windows / WSL").separator();
                            for component in components {
                                let owner = owner.clone();
                                let name = component.name.clone();
                                let label = format!("{} {} · Обновить…", name, component.version);
                                tools = tools.item(PopupMenuItem::new(label).on_click(
                                    move |_, _, cx| {
                                        let _ = owner.update(cx, |this, cx| {
                                            this.update_component(name.clone(), cx)
                                        });
                                    },
                                ));
                            }
                            tools
                        },
                    )
                    .separator();
                for (label, enabled, toggle) in [
                    (
                        "Восстанавливать сессию",
                        prefs.restore,
                        (|p: &mut Preferences| p.restore = !p.restore) as fn(&mut Preferences),
                    ),
                    ("Перенос строк", prefs.wrap, |p| {
                        p.wrap = !p.wrap
                    }),
                    ("Номера строк", prefs.numbers, |p| {
                        p.numbers = !p.numbers
                    }),
                    ("Линии отступов", prefs.guides, |p| {
                        p.guides = !p.guides
                    }),
                    (
                        "Отступ 2 пробела вместо 4",
                        prefs.two_spaces,
                        |p| p.two_spaces = !p.two_spaces,
                    ),
                ] {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(label).checked(enabled).on_click(
                        move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| {
                                toggle(&mut this.preferences);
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
                        },
                    ));
                }
                menu
            })
    }

    pub(super) fn recent_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
            .label("Недавние")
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
    use super::{Preferences, Project, Tab, read_tabs};
    use std::{fs, path::PathBuf};
    #[test]
    fn sessions_round_trip_without_file_contents_and_skip_deleted_files() {
        let root = super::super::tests::temp_dir("session");
        let path = root.join("файл.go");
        fs::write(&path, "private text").unwrap();
        let tab = Tab {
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
        let legacy: Preferences = serde_json::from_value(legacy).unwrap();
        assert!(!legacy.recent[0].opencode_visible);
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
}
