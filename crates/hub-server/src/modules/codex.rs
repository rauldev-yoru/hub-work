//! codex module (personal): Codex desktop app-server bridge. Own connection
//! handle and supervisor task (`crate::codex`); no hub lock involved.
use super::{App, HubModule};
use crate::codex::{Codex, Timing};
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
    Arc::new(CodexModule {
        cx: Codex::new(cfg, Timing::default()),
    })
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
}
