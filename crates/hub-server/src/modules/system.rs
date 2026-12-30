//! system module: same-origin proxy to homelab-hub (`/api/homelab/*`, web
//! sections Sistema / Servicios). Routes in `crate::proxy`.
use super::{App, HubModule};
use axum::Router;
use hub_core::modules::{self, ModuleInfo};
use std::sync::Arc;

pub struct System {
    upstream: String,
}

pub fn module(app: &App) -> Arc<dyn HubModule> {
    Arc::new(System {
        upstream: app.homelab_upstream.clone(),
    })
}

impl HubModule for System {
    fn info(&self) -> &'static ModuleInfo {
        &modules::SYSTEM
    }

    fn routes(&self) -> Router {
        crate::proxy::router(&self.upstream)
    }
}
