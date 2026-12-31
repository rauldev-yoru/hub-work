//! codex module (personal): Codex desktop app-server bridge. Own connection
//! handle and supervisor task (`crate::codex`); no hub lock involved.
//! Context piece `codex.live` (Inline): pending approvals + running turns from
//! the live state; the event stream wakes the publisher (`ContextBus`).
use super::{App, HubModule};
use crate::codex::{Codex, Timing};
use crate::publisher::Inline;
use axum::Router;
use hub_core::{
    config::Config,
    modules::{self, ModuleInfo},
};
use std::sync::Arc;

pub struct CodexModule {
    cx: Codex,
}

pub fn module(app: &App) -> Arc<dyn HubModule> {
    let cfg = app.hub.lock().ok().and_then(|h| h.cfg.codex.clone());
    let cx = Codex::new(cfg, Timing::default());
    cx.set_bus(app.ctx_bus.clone());
    Arc::new(CodexModule { cx })
}

impl HubModule for CodexModule {
    fn info(&self) -> &'static ModuleInfo {
        &modules::CODEX
    }

    fn routes(&self) -> Router {
        crate::codex::router(self.cx.clone())
    }

    /// Connection supervisor (needs the tokio runtime).
    fn start(&self, _app: &App) {
        self.cx.spawn_supervisor();
    }

    /// A changed `[codex]` wakes the supervisor.
    fn on_config(&self, cfg: &Config) {
        self.cx.set_cfg(cfg.codex.clone());
    }

    /// `codex.live`: `{state, approvals:[{rid, thread, name, kind, age_s}],
    /// running:[{thread, name, age_s}]}` — ids, names ≤ 40 chars, kinds and ages
    /// only (never prompts, paths, commands or diffs). Empty lists when nothing is
    /// live: the plugin renderer then skips the line.
    fn context(&self, piece: &str) -> Option<Inline> {
        if piece != "codex.live" {
            return None;
        }
        let (at, data) = self.cx.live_context();
        Some(Inline { at, data })
    }
}

#[cfg(test)]
impl CodexModule {
    pub fn for_test(cx: Codex) -> CodexModule {
        CodexModule { cx }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::publisher::{self, ContextBus};
    use hub_core::codex::ConnState;
    use hub_core::profiles::{Loaded, Registry};
    use serde_json::{json, Value};

    fn loaded(toml: &str) -> Loaded {
        Loaded {
            reg: Arc::new(Registry::parse(toml).unwrap()),
            source: "file",
            load_error: None,
            publishable: true,
        }
    }

    fn live_module() -> Arc<dyn HubModule> {
        let cx = Codex::new(None, Timing::default());
        cx.test_live(ConnState::Connected, |l| {
            l.upsert_thread(&json!({"id": "019b0000-0000-7000-8000-000000000001", "name": "refactor parser"}));
            l.add_request(
                &json!(17),
                "item/fileChange/requestApproval",
                &json!({"threadId": "019b0000-0000-7000-8000-000000000001", "turnId": "t", "itemId": "i"}),
            );
        });
        Arc::new(CodexModule::for_test(cx))
    }

    fn piece<'a>(file: &'a Value, id: &str) -> Option<&'a Value> {
        file["pieces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
    }

    /// Inline data lands only in files of profiles that enable codex (§4.6 rule 4).
    #[test]
    fn publisher_writes_codex_live_only_for_profiles_with_codex() {
        let mods = vec![live_module()];
        let inline = |p: &'static hub_core::modules::PieceInfo| publisher::inline_from(&mods, p);
        let l = loaded(include_str!("../../../../contracts/profiles.sample.toml"));
        let files = publisher::files(&l, &inline);
        let personal = &files["personal"];
        assert_eq!(personal["modules"], json!(["codex", "island"]));
        let live = piece(personal, "codex.live").unwrap();
        assert_eq!(live["mode"], "always");
        assert_eq!(live["data"]["approvals"][0]["rid"], "17");
        assert_eq!(live["data"]["approvals"][0]["name"], "refactor parser");
        assert_eq!(live["data"]["approvals"][0]["kind"], "file_change");
        assert!(live["data_at"].is_u64());
        assert_eq!(
            piece(personal, "codex.tools").unwrap(),
            &json!({"id": "codex.tools", "mode": "always"})
        );
        for name in ["default", "reviewer", "lean", "_defaults"] {
            let text = files[name].to_string();
            assert!(
                !text.contains("codex") && !text.contains("refactor parser"),
                "{name}: {text}"
            );
        }
        // mode never → listed without data, the module is not asked
        let l = loaded(
            "version = 1\n[profiles.p]\nmodules = [\"codex\"]\n[profiles.p.pieces]\n\"codex.live\" = \"never\"\n",
        );
        let f = &publisher::files(&l, &inline)["p"];
        assert_eq!(
            piece(f, "codex.live").unwrap(),
            &json!({"id": "codex.live", "mode": "never"})
        );
    }

    #[test]
    fn context_only_answers_codex_live_and_is_empty_when_idle() {
        let m = live_module();
        assert!(m.context("codex.tools").is_none());
        assert!(m.context("work.active").is_none());
        let idle = CodexModule::for_test(Codex::new(None, Timing::default()));
        let i = idle.context("codex.live").unwrap();
        assert_eq!(
            i.data,
            json!({"state": "not_configured", "approvals": [], "running": []})
        );
        // stable `at` while idle: an idle hub never rewrites the file
        assert_eq!(idle.context("codex.live").unwrap().at, i.at);
    }

    /// A live event wakes the publisher, which rewrites the personal file.
    #[test]
    fn approval_event_republishes_the_personal_file() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("context");
        let (bus, rx) = ContextBus::new();
        let cx = Codex::new(None, Timing::default());
        cx.set_bus(bus.clone());
        cx.test_live(ConnState::Connected, |_| {});
        let mods: Vec<Arc<dyn HubModule>> = vec![Arc::new(CodexModule::for_test(cx.clone()))];
        let l = loaded(include_str!("../../../../contracts/profiles.sample.toml"));
        let src: publisher::Source =
            Box::new(move || Some(publisher::files(&l, &|p| publisher::inline_from(&mods, p))));
        let h = publisher::spawn(
            rx,
            out.clone(),
            src,
            publisher::Timing {
                debounce: std::time::Duration::from_millis(50),
                tick: std::time::Duration::from_secs(3600),
            },
        );
        let file = out.join("personal.json");
        let read = || std::fs::read_to_string(&file).unwrap_or_default();
        let wait = |f: &dyn Fn(&str) -> bool| {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < end {
                if f(&read()) {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            false
        };
        assert!(
            wait(&|t| t.contains("\"approvals\": []")),
            "initial publish"
        );
        let mut ev = None;
        cx.test_live(ConnState::Connected, |l| {
            ev = l.add_request(
                &json!("r-1"),
                "item/commandExecution/requestApproval",
                &json!({"threadId": "019b0000-0000-7000-8000-000000000001", "command": "npm test"}),
            );
        });
        cx.test_broadcast(ev.unwrap());
        assert!(
            wait(&|t| t.contains("\"rid\": \"r-1\"")),
            "republished on approval_requested"
        );
        assert!(!read().contains("npm test"));
        // the source closure keeps a bus sender alive (module → Codex → bus): the
        // thread is left to the test process instead of joined
        drop(h);
    }
}
