// Release builds on Windows are GUI apps: double-clicking the .exe should not
// open a console window. Debug builds keep the console for logs.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

// Allow `use gpui::...` in modules, mirroring the upstream examples.
extern crate gpui_kit as gpui;

mod app;
mod languages;
mod laravel;
mod palette;

mod providers;
mod terminal;
mod workspace;

use gpui_kit::assets::AllAssets;
use gpui_kit::component::TitleBar;

use gpui_kit::*;

fn main() {
    app::install_panic_log();
    gpui_kit::application()
        .with_assets(AllAssets)
        .run(move |cx| {
            // Must run before any component is used.
            gpui_kit::init(cx);
            languages::register();
            cx.bind_keys(
                [
                    "ctrl-alt-1",
                    "ctrl-alt-2",
                    "ctrl-alt-3",
                    "ctrl-alt-4",
                    "ctrl-alt-5",
                    "ctrl-alt-6",
                    "ctrl-alt-7",
                    "ctrl-alt-8",
                    "ctrl-alt-9",
                ]
                .into_iter()
                .enumerate()
                .map(|(i, key)| KeyBinding::new(key, app::Shortcut(i), None)),
            );
            // Same physical shortcuts on US and Russian ЙЦУКЕН layouts.
            cx.bind_keys([
                KeyBinding::new("ctrl-,", app::OpenSettings, None),
                KeyBinding::new("ctrl-б", app::OpenSettings, None),
                KeyBinding::new("ctrl-=", app::ZoomIn, None),
                KeyBinding::new("ctrl--", app::ZoomOut, None),
                KeyBinding::new("ctrl-0", app::ZoomReset, None),
                KeyBinding::new("f5", app::DebugStart, None),
                KeyBinding::new("shift-f5", app::DebugStop, None),
                KeyBinding::new("f10", app::DebugNext, None),
                KeyBinding::new("f11", app::DebugIn, None),
                KeyBinding::new("shift-f11", app::DebugOut, None),
                KeyBinding::new("f9", app::TogglePoint, None),
                KeyBinding::new("ctrl-t", app::ProjectSymbols, None),
                KeyBinding::new("ctrl-е", app::ProjectSymbols, None),
                KeyBinding::new("ctrl-/", app::CommentLines, None),
                KeyBinding::new("alt-up", app::LineUp, None),
                KeyBinding::new("alt-down", app::LineDown, None),
                KeyBinding::new("ctrl-shift-p", app::Palette, None),
                KeyBinding::new("ctrl-shift-з", app::Palette, None),
                KeyBinding::new("ctrl-\\", app::SplitPane, None),
                KeyBinding::new("ctrl-shift-g", app::SourceControl, None),
                KeyBinding::new("ctrl-shift-п", app::SourceControl, None),
                KeyBinding::new("ctrl-d", app::NextMatch, None),
                KeyBinding::new("ctrl-в", app::NextMatch, None),
                KeyBinding::new("ctrl-g", app::GoLine, None),
                KeyBinding::new("ctrl-п", app::GoLine, None),
                KeyBinding::new("ctrl-shift-o", app::Outline, None),
                KeyBinding::new("ctrl-shift-щ", app::Outline, None),
                KeyBinding::new("alt-left", app::BackJump, None),
                KeyBinding::new("alt-right", app::ForwardJump, None),
                KeyBinding::new("ctrl-k", app::InlineEdit, None),
                KeyBinding::new("ctrl-л", app::InlineEdit, None),
                KeyBinding::new("ctrl-shift-t", app::RunTests, None),
                KeyBinding::new("ctrl-shift-е", app::RunTests, None),
                KeyBinding::new("ctrl-shift-h", app::ReplaceProject, None),
                KeyBinding::new("ctrl-shift-р", app::ReplaceProject, None),
                KeyBinding::new("ctrl-l", app::ToggleOpenCode, None),
                KeyBinding::new("ctrl-д", app::ToggleOpenCode, None),
                KeyBinding::new("ctrl-shift-l", app::OpenCodeSelection, None),
                KeyBinding::new("ctrl-shift-д", app::OpenCodeSelection, None),
                KeyBinding::new("ctrl-i", app::OpenCodeEdit, None),
                KeyBinding::new("ctrl-ш", app::OpenCodeEdit, None),
                KeyBinding::new("ctrl-alt-n", app::NewOpenCode, None),
                KeyBinding::new("ctrl-alt-т", app::NewOpenCode, None),
                KeyBinding::new("ctrl-shift-m", app::ShowProblems, None),
                KeyBinding::new("ctrl-shift-ь", app::ShowProblems, None),
                KeyBinding::new("f8", app::NextProblem, None),
                KeyBinding::new("shift-f8", app::PrevProblem, None),
                KeyBinding::new("ctrl-f2", app::RenameSymbol, None),
                KeyBinding::new("shift-f12", app::FindReferences, None),
                KeyBinding::new("alt-shift-f", app::FormatFile, None),
                KeyBinding::new("alt-shift-а", app::FormatFile, None),
                KeyBinding::new("ctrl-shift-s", app::SaveAll, None),
                KeyBinding::new("ctrl-shift-ы", app::SaveAll, None),
                KeyBinding::new("f2", app::RenameFile, None),
                KeyBinding::new("ctrl-o", app::OpenProject, None),
                KeyBinding::new("ctrl-щ", app::OpenProject, None),
                KeyBinding::new("ctrl-p", app::QuickOpen, None),
                KeyBinding::new("ctrl-з", app::QuickOpen, None),
                KeyBinding::new("ctrl-shift-f", app::ProjectSearch, None),
                KeyBinding::new("ctrl-shift-а", app::ProjectSearch, None),
                KeyBinding::new("ctrl-s", app::SaveFile, None),
                KeyBinding::new("ctrl-ы", app::SaveFile, None),
                KeyBinding::new("ctrl-w", app::CloseTab, None),
                KeyBinding::new("ctrl-ц", app::CloseTab, None),
                KeyBinding::new("ctrl-tab", app::NextTab, None),
                KeyBinding::new("ctrl-shift-tab", app::PrevTab, None),
                KeyBinding::new("ctrl-b", app::ToggleSidebar, None),
                KeyBinding::new("ctrl-и", app::ToggleSidebar, None),
                KeyBinding::new("ctrl-`", app::ToggleTerminal, None),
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
