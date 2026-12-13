use super::*;

#[derive(Default)]
pub(super) struct SessionTabs {
    // Keep titles even if refreshing the paginated history drops an older session.
    items: Vec<(String, String)>,
    scroll: ScrollHandle,
    active: String,
}

impl SessionTabs {
    pub(super) fn sync(&mut self, client: &Client) {
        if !client.ready() {
            return;
        }
        let id = &client.session;
        let title = client
            .sessions
            .iter()
            .find(|(key, _)| key == id)
            .map(|(_, title)| title);
        let index = match self.items.iter().position(|(key, _)| key == id) {
            Some(i) => {
                if let Some(title) = title {
                    self.items[i].1.clone_from(title);
                }
                i
            }
            None => {
                self.items.push((id.clone(), title.unwrap_or(id).clone()));
                self.items.len() - 1
            }
        };
        if self.active != *id {
            self.active.clone_from(id);
            self.scroll.scroll_to_item(index);
        }
    }

    pub(super) fn remember_child(&mut self, id: &str, title: &str) {
        if !self.items.iter().any(|(key, _)| key == id) {
            self.items.push((id.to_owned(), title.to_owned()));
        }
    }

    fn close(&mut self, id: &str) -> Option<String> {
        if self.items.len() <= 1 {
            return None;
        }
        let index = self.items.iter().position(|(key, _)| key == id)?;
        self.items.remove(index);
        if self.active == id {
            Some(self.items[index.min(self.items.len() - 1)].0.clone())
        } else {
            None
        }
    }
}

impl IdeApp {
    pub(super) fn session_tabs(&self, panel: &Panel, cx: &mut Context<Self>) -> AnyElement {
        let tabs = &panel.composer.tabs;
        let locked = !panel.can_switch_session();
        let mut row = h_flex()
            .id("oc-tabs")
            .flex_1()
            .min_w(px(0.))
            .overflow_x_scroll()
            .track_scroll(&tabs.scroll)
            .bg(rgb(cli::BG));
        for (i, (id, title)) in tabs.items.iter().enumerate() {
            let active = *id == panel.client.session;
            let key = id.clone();
            let mut tab = h_flex()
                .flex_shrink_0()
                .h(px(35.))
                .border_b_2()
                .border_color(rgb(if active { cli::PRIMARY } else { cli::BG }))
                .child(
                    Button::new(("oc-tab", i))
                        .small()
                        .ghost()
                        .label(compact(title, 32))
                        .tooltip(title.clone())
                        .disabled(locked)
                        .on_click(
                            cx.listener(move |a, _, w, c| a.oc_switch(Some(key.clone()), w, c)),
                        ),
                );
            if tabs.items.len() > 1 {
                let key = id.clone();
                tab = tab.child(
                    Button::new(("oc-close-tab", i))
                        .xsmall()
                        .ghost()
                        .icon(IconName::Close)
                        .tooltip("Закрыть вкладку")
                        .disabled(locked)
                        .on_click(cx.listener(move |a, _, w, c| {
                            let Some(p) = &mut a.opencode else { return };
                            if !p.can_switch_session() {
                                return;
                            }
                            if let Some(next) = p.composer.tabs.close(&key) {
                                a.oc_switch(Some(next), w, c);
                            }
                            c.notify();
                        })),
                );
            }
            row = row.child(tab);
        }
        row.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Client, SessionTabs};
    use serde_json::json;

    #[test]
    fn tabs_follow_loaded_sessions_and_close_without_deleting_history() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut client = Client::new("/project".into(), tx);
        let mut tabs = SessionTabs::default();
        client.receive(json!({"id":1,"result":{"protocolVersion":1}}));
        client.receive(json!({"id":2,"result":{"sessions":[{"sessionId":"a","title":"First"}]}}));
        tabs.sync(&client);
        assert!(tabs.items.is_empty());
        client.receive(json!({"id":3,"result":{}}));
        tabs.sync(&client);
        client.open(None);
        client.receive(json!({"id":4,"result":{"sessionId":"b"}}));
        tabs.sync(&client);
        assert_eq!(tabs.items.len(), 2);
        client.open(Some("a".into()));
        client.receive(json!({"id":5,"result":{}}));
        tabs.sync(&client);
        assert_eq!(tabs.items.len(), 2);
        assert_eq!(tabs.close("a").as_deref(), Some("b"));
        assert_eq!(tabs.close("b"), None);
        assert_eq!(tabs.items.len(), 1);
        assert_eq!(client.sessions.len(), 2);
    }

    #[test]
    fn closing_background_tab_does_not_switch_and_last_tab_selects_previous() {
        let mut tabs = SessionTabs::default();
        tabs.items = ["a", "b", "c"].map(|id| (id.into(), id.into())).into();
        tabs.active = "c".into();
        assert_eq!(tabs.close("b"), None);
        assert_eq!(tabs.close("c").as_deref(), Some("a"));
    }
}
