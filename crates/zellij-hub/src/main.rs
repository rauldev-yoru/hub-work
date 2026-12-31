//! Zellij status plugin for hub-work. Logic lives in `lib.rs` (host-tested);
//! this file only wires Zellij events to it and performs its actions.
//! Permissions: ReadApplicationState (tabs/panes), ChangeApplicationState
//! (go_to_tab_name, set_selectable), WebAccess (GET status only — the plugin
//! never changes the hub's active worktree).
use std::collections::BTreeMap;
use zellij_hub::{hub_url_from, render_line, Action, Core, Status, NO_HUB_URL};
use zellij_tile::prelude::*;

const TICK: f64 = 1.0;

#[derive(Default)]
struct Plugin {
    core: Core,
    /// `None` = layout without `hub_url`: no polling, the bar says so
    hub_url: Option<String>,
    granted: bool,
    plugin_id: u32,
}

register_plugin!(Plugin);

impl Plugin {
    fn run(&mut self, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::FetchStatus => {
                    let Some(hub_url) = &self.hub_url else {
                        continue;
                    };
                    let mut ctx = BTreeMap::new();
                    ctx.insert("kind".into(), "status".into());
                    web_request(
                        format!("{hub_url}/api/zellij/status"),
                        HttpVerb::Get,
                        BTreeMap::new(),
                        vec![],
                        ctx,
                    );
                }
                Action::GoToTab(name) => go_to_tab_name(&name),
            }
        }
    }
}

impl ZellijPlugin for Plugin {
    fn load(&mut self, configuration: BTreeMap<String, String>) {
        self.hub_url = hub_url_from(&configuration);
        self.plugin_id = get_plugin_ids().plugin_id;
        request_permission(&[
            PermissionType::ReadApplicationState,
            PermissionType::ChangeApplicationState,
            PermissionType::WebAccess,
        ]);
        subscribe(&[
            EventType::PermissionRequestResult,
            EventType::TabUpdate,
            EventType::PaneUpdate,
            EventType::Timer,
            EventType::WebRequestResult,
        ]);
    }

    fn update(&mut self, event: Event) -> bool {
        match event {
            Event::PermissionRequestResult(PermissionStatus::Granted) => {
                if !self.granted {
                    self.granted = true;
                    set_selectable(false);
                    set_timeout(TICK);
                }
                true
            }
            Event::PermissionRequestResult(PermissionStatus::Denied) => true,
            Event::TabUpdate(tabs) => {
                let t: Vec<(usize, String, bool)> = tabs
                    .into_iter()
                    .map(|t| (t.position, t.name, t.active))
                    .collect();
                self.core.on_tabs(&t);
                true
            }
            Event::PaneUpdate(m) => {
                let pos = m.panes.iter().find_map(|(pos, panes)| {
                    panes
                        .iter()
                        .any(|p| p.is_plugin && p.id == self.plugin_id)
                        .then_some(*pos)
                });
                if pos != self.core.my_tab {
                    self.core.on_my_tab(pos);
                }
                false
            }
            Event::Timer(_) => {
                // instances in hidden tabs get no TabUpdate: ask who is focused
                if let Ok((tab, _)) = get_focused_pane_info() {
                    self.core.on_focused_pos(tab);
                }
                let now = self.core.now + TICK;
                let a = self.core.on_tick(now);
                self.run(a);
                set_timeout(TICK);
                false
            }
            Event::WebRequestResult(code, _h, body, ctx) => {
                let ok = (200..300).contains(&code);
                if ctx.get("kind").map(String::as_str) == Some("status") {
                    let st = ok
                        .then(|| serde_json::from_slice::<Status>(&body).ok())
                        .flatten();
                    let a = self.core.on_status(st);
                    self.run(a);
                }
                true
            }
            _ => false,
        }
    }

    fn render(&mut self, _rows: usize, cols: usize) {
        if !self.granted {
            print!("hub: concede permisos (y)");
            return;
        }
        if self.hub_url.is_none() {
            print!("{}", NO_HUB_URL.chars().take(cols).collect::<String>());
            return;
        }
        print!("{}", render_line(&self.core, cols));
    }
}
