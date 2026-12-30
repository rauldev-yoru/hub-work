//! pizarra module: whiteboard ↔ Windows PC through enishi (routes in `crate::pizarra`).
use super::{App, HubModule};
use crate::Shared;
use axum::Router;
use hub_core::modules::{self, ModuleInfo};
use std::sync::Arc;

pub struct Pizarra {
    hub: Shared,
}

pub fn module(app: &App) -> Arc<dyn HubModule> {
    Arc::new(Pizarra {
        hub: app.hub.clone(),
    })
}

impl HubModule for Pizarra {
    fn info(&self) -> &'static ModuleInfo {
        &modules::PIZARRA
    }

    fn routes(&self) -> Router {
        crate::pizarra::router().with_state(self.hub.clone())
    }
}
