// Allow `use gpui::...` in modules, mirroring the upstream examples.
extern crate gpui_kit as gpui;

mod app;
mod languages;
mod providers;

use gpui_kit::assets::Assets;
use gpui_kit::*;

fn main() {
    gpui_kit::application().with_assets(Assets).run(move |cx| {
        // Must run before any component is used.
        gpui_kit::init(cx);
        cx.activate(true);

        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| app::IdeApp::new(window, cx))
        })
        .detach_and_log_err(cx);
    });
}
