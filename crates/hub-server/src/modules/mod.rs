//! Hub modules (docs/architecture.md §2.1): behaviour per feature. The catalog
//! (metadata) is `hub_core::modules::CATALOG`; `build()` is the one registration
//! point, and a test keeps both lists in step.
use crate::publisher::{ContextBus, Inline};
use crate::Shared;
use axum::Router;
use hub_core::{config::Config, modules::ModuleInfo};
use std::sync::Arc;

pub mod codex;
pub mod opencode;
pub mod pizarra;
pub mod system;
pub mod work;
pub mod zellij;

/// Platform handle passed to modules.
pub struct App {
    /// work state (`Arc<Mutex<Hub>>`) until C5 is unwound
    pub hub: Shared,
    /// homelab-hub base URL for the `/api/homelab/*` proxy
    pub homelab_upstream: String,
    /// wakes the context publisher when a module's inline data changes
    #[allow(dead_code)] // first caller: the codex module (phase 3b)
    pub ctx_bus: ContextBus,
}

pub trait HubModule: Send + Sync + 'static {
    /// Catalog entry (parity test, inline-data lookup of the publisher).
    fn info(&self) -> &'static ModuleInfo;
    /// Router fragment with its state already applied (`Router<()>`), so the
    /// platform merges fragments without one shared state type.
    fn routes(&self) -> Router {
        Router::new()
    }
    /// Background tasks (supervisors, workers). Called once after bind.
    fn start(&self, _app: &App) {}
    /// Hot reload: called by the platform reload loop with the new config.
    fn on_config(&self, _cfg: &Config) {}
    /// Data of an `Inline` piece of this module (`None` = empty → not rendered).
    /// Called by the publisher thread: answer from memory, never block on I/O.
    fn context(&self, _piece: &str) -> Option<Inline> {
        None
    }
}

/// THE registration point: one line per module (catalog order).
pub fn build(app: &App) -> Vec<Arc<dyn HubModule>> {
    vec![
        work::module(app),
        opencode::module(app),
        codex::module(app),
        pizarra::module(app),
        zellij::module(app),
        system::module(app),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use hub_core::{hub::Hub, modules::CATALOG};
    use std::sync::Mutex;

    #[test]
    fn build_matches_the_catalog() {
        let d = std::env::temp_dir().join(format!("hub-modules-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let cfg = Config::parse(&format!(
            "[projects.x.server]\nrepo_path = \"/r\"\nworktree_root = {:?}\nport_base = 1\n",
            d.join("wt")
        ))
        .unwrap();
        let app = App {
            hub: Arc::new(Mutex::new(Hub::new(cfg, &d).unwrap())),
            homelab_upstream: "http://127.0.0.1:9".into(),
            ctx_bus: crate::publisher::ContextBus::new().0,
        };
        let built: Vec<&str> = build(&app).iter().map(|m| m.info().id).collect();
        let server: Vec<&str> = CATALOG.iter().filter(|m| m.server).map(|m| m.id).collect();
        assert_eq!(built, server, "build() and CATALOG (server modules) differ");
        let _ = std::fs::remove_dir_all(&d);
    }
}
