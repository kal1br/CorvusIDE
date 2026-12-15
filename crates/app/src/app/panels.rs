//! Preferred panel sizes survive restarts. A small window only constrains the
//! displayed sizes, so maximizing restores the user's layout.
use super::{IdeApp, SidebarView};
use gpui_kit::{
    base::InteractiveElementExt as _,
    component::resizable::{HandleEdge, resize_handle},
    *,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub(super) const ACTIVITY_WIDTH: f32 = 44.;
const MIN_EDITOR: f32 = 260.;
const MIN_LEFT: f32 = 170.;
const MIN_CHAT: f32 = 300.;
const MIN_TERMINAL: f32 = 112.;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Panel {
    Files,
    Results,
    Chat,
    Terminal,
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Sizes {
    files: f32,
    results: f32,
    chat: f32,
    terminal: f32,
}

impl Default for Sizes {
    fn default() -> Self {
        Self {
            files: 300.,
            results: 360.,
            chat: 412.,
            terminal: 320.,
        }
    }
}

impl Sizes {
    fn get(&self, panel: Panel) -> f32 {
        match panel {
            Panel::Files => self.files,
            Panel::Results => self.results,
            Panel::Chat => self.chat,
            Panel::Terminal => self.terminal,
        }
    }

    fn set(&mut self, panel: Panel, size: f32) {
        match panel {
            Panel::Files => self.files = size,
            Panel::Results => self.results = size,
            Panel::Chat => self.chat = size,
            Panel::Terminal => self.terminal = size,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Layout {
    pub left: f32,
    pub chat: f32,
    pub terminal: f32,
    pub terminal_width: f32,
    side_budget: f32,
    max_terminal: f32,
}

impl Layout {
    fn fit(width: f32, height: f32, left: Option<f32>, chat: Option<f32>, terminal: f32) -> Self {
        let available = (width - 2. * ACTIVITY_WIDTH).max(0.);
        let min_left = if left.is_some() { MIN_LEFT } else { 0. };
        let min_chat = if chat.is_some() { MIN_CHAT } else { 0. };
        // At narrow widths give the editor at least a quarter of the workspace.
        let side_budget = available - MIN_EDITOR.min(available * 0.25);
        let min_left = if side_budget < min_left + min_chat {
            side_budget * min_left / (min_left + min_chat)
        } else {
            min_left
        };
        let chat = chat.unwrap_or(0.).max(min_chat).min(side_budget - min_left);
        let left = left.unwrap_or(0.).max(min_left).min(side_budget - chat);
        // Reserve room for the title/status bars, and editor.
        let max_terminal = (height - 220.).max(height * 0.32);
        Self {
            left,
            chat,
            // The terminal spans the left strip, sidebar and editor.
            terminal_width: (width - ACTIVITY_WIDTH - chat).max(0.),
            terminal: terminal.max(MIN_TERMINAL).min(max_terminal),
            side_budget,
            max_terminal,
        }
    }

    fn limit(&self, panel: Panel, value: f32) -> f32 {
        match panel {
            Panel::Files | Panel::Results => value.max(MIN_LEFT).min(self.side_budget - self.chat),
            Panel::Chat => value.max(MIN_CHAT).min(self.side_budget - self.left),
            Panel::Terminal => value.max(MIN_TERMINAL).min(self.max_terminal),
        }
    }
}

impl IdeApp {
    pub(super) fn left_panel(&self) -> Panel {
        match self.sidebar_view {
            SidebarView::Files => Panel::Files,
            _ => Panel::Results,
        }
    }

    pub(super) fn panel_layout(&self, window: &Window) -> Layout {
        let viewport = window.viewport_size();
        let sizes = self.preferences.panels;
        Layout::fit(
            viewport.width.as_f32(),
            viewport.height.as_f32(),
            self.sidebar_visible.then(|| sizes.get(self.left_panel())),
            self.oc_visible().then_some(sizes.chat),
            sizes.terminal,
        )
    }

    pub(super) fn set_panel_size(&mut self, panel: Panel, size: f32, cx: &mut Context<Self>) {
        if self.preferences.panels.get(panel) == size {
            return;
        }
        self.preferences.panels.set(panel, size);
        // Avoid writing session.json for every mouse movement.
        self.panel_save = Some(cx.spawn(async move |view, cx| {
            smol::Timer::after(Duration::from_millis(350)).await;
            let _ = view.update(cx, |this, cx| this.persist(cx));
        }));
        cx.notify();
    }

    pub(super) fn resizable_panel(
        &self,
        panel: Panel,
        layout: Layout,
        content: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let base = div().relative().flex_shrink_0().overflow_hidden();
        let (container, axis, edge, id) = match panel {
            Panel::Files | Panel::Results => (
                base.h_full().w(px(layout.left)),
                Axis::Horizontal,
                HandleEdge::Trailing,
                "sidebar-edge",
            ),
            Panel::Chat => (
                base.h_full().w(px(layout.chat)),
                Axis::Horizontal,
                HandleEdge::Leading,
                "chat-edge",
            ),
            Panel::Terminal => (
                base.w_full().h(px(layout.terminal)),
                Axis::Vertical,
                HandleEdge::Leading,
                "terminal-edge",
            ),
        };
        let handle = resize_handle(id, axis)
            .inside(edge)
            .on_drag(panel, |panel, _, _, cx| cx.new(|_| *panel))
            .on_double_click(cx.listener(move |this, _, _, cx| {
                this.set_panel_size(panel, Sizes::default().get(panel), cx);
            }));
        container
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<Panel>, _, cx| {
                    if *event.drag(cx) != panel {
                        return;
                    }
                    let pos = event.event.position;
                    let bounds = event.bounds;
                    let size = match panel {
                        Panel::Files | Panel::Results => pos.x - bounds.left(),
                        Panel::Chat => bounds.right() - pos.x,
                        Panel::Terminal => bounds.bottom() - pos.y,
                    };
                    this.set_panel_size(panel, layout.limit(panel, size.as_f32().round()), cx);
                }),
            )
            .child(content)
            .child(handle)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ACTIVITY_WIDTH, Layout, MIN_CHAT, MIN_EDITOR, MIN_LEFT, MIN_TERMINAL, Panel, Sizes,
    };

    #[test]
    fn drag_limits_protect_the_editor_and_other_visible_panels() {
        let layout = Layout::fit(1400., 900., Some(300.), Some(412.), 320.);
        assert_eq!(layout.left, 300.);
        assert_eq!(layout.chat, 412.);
        assert_eq!(layout.terminal, 320.);
        assert_eq!(layout.terminal_width, 1400. - ACTIVITY_WIDTH - layout.chat);
        assert_eq!(layout.limit(Panel::Files, -10.), MIN_LEFT);
        assert_eq!(layout.limit(Panel::Chat, 10.), MIN_CHAT);
        assert_eq!(layout.limit(Panel::Terminal, 0.), MIN_TERMINAL);
        let space = 1400. - 2. * ACTIVITY_WIDTH - MIN_EDITOR;
        assert_eq!(layout.limit(Panel::Results, 1500.), space - layout.chat);
        assert_eq!(layout.limit(Panel::Chat, 1500.), space - layout.left);
        assert_eq!(layout.limit(Panel::Terminal, 1500.), 680.);
        let hidden = Layout::fit(1400., 900., None, None, 1500.);
        assert_eq!(hidden.left + hidden.chat, 0.);
        assert_eq!(hidden.terminal_width, 1400. - ACTIVITY_WIDTH);
        assert_eq!(hidden.terminal, layout.max_terminal);
    }

    #[test]
    fn narrow_windows_keep_all_three_panels_inside_the_viewport() {
        for width in [44., 88., 360., 640., 800., 1024., 1920.] {
            for left in [None, Some(900.)] {
                for chat in [None, Some(1000.)] {
                    let layout = Layout::fit(width, 420., left, chat, 800.);
                    assert!(layout.left >= 0. && layout.chat >= 0.);
                    let available = (width - 2. * ACTIVITY_WIDTH).max(0.);
                    let remaining = available - layout.left - layout.chat;
                    assert!(remaining + 0.01 >= MIN_EDITOR.min(available * 0.25));
                    assert!(layout.terminal < 420.);
                    if available > 0. {
                        assert_eq!(layout.left > 0., left.is_some());
                        assert_eq!(layout.chat > 0., chat.is_some());
                    }
                }
            }
        }
    }

    #[test]
    fn panel_preferences_load_legacy_sessions_and_round_trip_independent_sizes() {
        use super::super::session::Preferences;
        let mut prefs: Preferences = serde_json::from_str(r#"{"wrap":true}"#).unwrap();
        assert_eq!(prefs.panels, Sizes::default());
        prefs.panels.set(Panel::Chat, 530.);
        prefs.panels.set(Panel::Files, 245.);
        prefs.panels.set(Panel::Terminal, 173.);
        assert_eq!(prefs.panels.get(Panel::Results), 360.);
        let loaded: Preferences =
            serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
        assert_eq!(loaded, prefs);
    }
}
