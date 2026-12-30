//! zellij module: layouts (KDL as text/plain), Alt+p picker rows and the status
//! bar the wasm plugin polls (`crates/zellij-hub`). Read-only toward the active worktree.
use super::{App, HubModule};
use crate::{blocking, ApiError, ApiResult, Shared};
use axum::{
    extract::{Path, Query, State},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use hub_core::{
    model::Side,
    modules::{self, ModuleInfo},
};
use serde::Deserialize;
use std::sync::Arc;

pub struct Zellij {
    hub: Shared,
}

pub fn module(app: &App) -> Arc<dyn HubModule> {
    Arc::new(Zellij {
        hub: app.hub.clone(),
    })
}

impl HubModule for Zellij {
    fn info(&self) -> &'static ModuleInfo {
        &modules::ZELLIJ
    }

    fn routes(&self) -> Router {
        Router::new()
            .route("/api/zellij/picker", get(zellij_picker))
            .route("/api/zellij/layout/base", get(layout_base))
            .route("/api/zellij/status", get(zellij_status))
            .route("/api/zellij/layout", get(layout_all))
            .route("/api/projects/{p}/layout", get(layout_project))
            .route("/api/projects/{p}/worktrees/{sel}/layout", get(layout_one))
            .with_state(self.hub.clone())
    }
}

/// Alt+p picker rows (all projects, active first; live health via git status).
async fn zellij_picker(State(h): State<Shared>) -> ApiResult {
    blocking(h, |h| h.picker()).await
}
async fn layout_base(State(h): State<Shared>) -> Response {
    let r = tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
        let hub = h.lock().map_err(|_| anyhow::anyhow!("hub lock poisoned"))?;
        Ok(hub.layout_base())
    })
    .await
    .map_err(anyhow::Error::from)
    .and_then(|r| r);
    match r {
        Ok(l) => ([("content-type", "text/plain; charset=utf-8")], l).into_response(),
        Err(e) => ApiError(e).into_response(),
    }
}
#[derive(Deserialize, Default)]
struct LayoutQuery {
    #[serde(default)]
    viewer: Option<Side>,
}

/// KDL as text/plain so `curl … > hub.kdl` works.
async fn layout_text(
    h: Shared,
    p: Option<String>,
    sel: Option<String>,
    viewer: Option<Side>,
) -> Response {
    let r = tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
        let hub = h.lock().map_err(|_| anyhow::anyhow!("hub lock poisoned"))?;
        hub.layout(p.as_deref(), sel.as_deref(), viewer)
    })
    .await
    .map_err(anyhow::Error::from)
    .and_then(|r| r);
    match r {
        Ok(l) => ([("content-type", "text/plain; charset=utf-8")], l).into_response(),
        Err(e) => ApiError(e).into_response(),
    }
}
async fn layout_one(
    State(h): State<Shared>,
    Path((p, sel)): Path<(String, String)>,
    Query(q): Query<LayoutQuery>,
) -> Response {
    layout_text(h, Some(p), Some(sel), q.viewer).await
}
async fn layout_project(
    State(h): State<Shared>,
    Path(p): Path<String>,
    Query(q): Query<LayoutQuery>,
) -> Response {
    layout_text(h, Some(p), None, q.viewer).await
}
async fn layout_all(State(h): State<Shared>, Query(q): Query<LayoutQuery>) -> Response {
    layout_text(h, None, None, q.viewer).await
}
/// Polled by the Zellij plugin every ~5 s: DB + /proc only.
async fn zellij_status(State(h): State<Shared>) -> ApiResult {
    blocking(h, |h| h.zellij_status()).await
}
