// Release builds on Windows are GUI apps: double-clicking the .exe should not
// open a console window. Debug builds keep the console for logs.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

// Allow `use gpui::...` in modules, mirroring the upstream examples.
extern crate gpui_kit as gpui;

mod app;
mod languages;
mod providers;
mod terminal;
mod workspace;

use gpui_kit::assets::AllAssets;
use gpui_kit::component::TitleBar;
use gpui_kit::component::global_state::GlobalState;
use gpui_kit::*;

fn main() {
    gpui_kit::application()
        .with_assets(AllAssets)
        .run(move |cx| {
            // Must run before any component is used.
            gpui_kit::init(cx);
            gpui_kit::component::theme::Theme::change(
                gpui_kit::component::theme::ThemeMode::Dark,
                None,
                cx,
            );

            let menus = vec![
                Menu::new("Файл").items([
                    MenuItem::action("Открыть проект…", app::OpenProject),
                    MenuItem::action("Быстрое открытие…", app::QuickOpen),
                    MenuItem::action("Сохранить", app::SaveFile),
                    MenuItem::action("Закрыть вкладку", app::CloseTab),
                ]),
                Menu::new("Вид").items([
                    MenuItem::action("Проводник", app::ToggleSidebar),
                    MenuItem::action("Поиск по проекту…", app::ProjectSearch),
                    MenuItem::action("Терминал", app::ToggleTerminal),
                ]),
            ];
            GlobalState::global_mut(cx).set_app_menus(menus.into_iter().map(Menu::owned).collect());
            cx.bind_keys([
                KeyBinding::new("ctrl-o", app::OpenProject, None),
                KeyBinding::new("ctrl-p", app::QuickOpen, None),
                // Russian layout: the same physical key types `п`.
                KeyBinding::new("ctrl-п", app::QuickOpen, None),
                KeyBinding::new("ctrl-shift-f", app::ProjectSearch, None),
                // Russian layout: the same physical key types `п` on some layouts.
                KeyBinding::new("ctrl-shift-п", app::ProjectSearch, None),
                KeyBinding::new("ctrl-s", app::SaveFile, None),
                KeyBinding::new("ctrl-w", app::CloseTab, None),
                KeyBinding::new("ctrl-tab", app::NextTab, None),
                KeyBinding::new("ctrl-shift-tab", app::PrevTab, None),
                KeyBinding::new("ctrl-b", app::ToggleSidebar, None),
                // Russian layout: the same physical key types `б`.
                KeyBinding::new("ctrl-б", app::ToggleSidebar, None),
                KeyBinding::new("ctrl-`", app::ToggleTerminal, None),
                // Russian layout: the same physical key types `ё`.
                KeyBinding::new("ctrl-ё", app::ToggleTerminal, None),
            ]);

            cx.activate(true);

            // A custom title bar painted by the app (menu, project title and
            // window controls), like VS Code or PHPStorm, instead of the
            // native OS title bar.
            let mut options = TitleBar::window_options();
            options.window_bounds = Some(WindowBounds::Maximized(Bounds::maximized(None, cx)));
            if let Some(titlebar) = options.titlebar.as_mut() {
                titlebar.title = Some("CorvusIDE".into());
            }
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| app::IdeApp::new(window, cx))
            })
            .detach_and_log_err(cx);
        });
}
