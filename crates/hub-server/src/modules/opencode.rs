//! opencode module: OpenCode v2 servers per side through the hub (`/api/opencode/*`).
//! Targets resolve under the hub lock; the OpenCode call runs after it is released.
use super::{App, HubModule};
use crate::{require_action, ApiResult, Shared};
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    routing::{get, post},
    Json, Router,
};
use hub_core::{
    model::Side,
    modules::{self, ModuleInfo},
    opencode::{Decision, Oc, OverviewCache},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};

pub struct OpenCode {
    hub: Shared,
}

pub fn module(app: &App) -> Arc<dyn HubModule> {
    Arc::new(OpenCode {
        hub: app.hub.clone(),
    })
}

impl HubModule for OpenCode {
    fn info(&self) -> &'static ModuleInfo {
        &modules::OPENCODE
    }

    fn routes(&self) -> Router {
        Router::new()
            .route("/api/opencode/status", get(oc_status))
            .route("/api/opencode/overview", get(oc_overview))
            .route("/api/opencode/ensure", post(oc_ensure))
            .route("/api/opencode/sessions", get(oc_sessions).post(oc_new))
            .route("/api/opencode/sessions/{id}", get(oc_session))
            .route("/api/opencode/sessions/{id}/messages", get(oc_messages))
            .route("/api/opencode/sessions/{id}/prompt", post(oc_prompt))
            .route("/api/opencode/sessions/{id}/wait", post(oc_wait))
            .route("/api/opencode/sessions/{id}/interrupt", post(oc_interrupt))
            .route("/api/opencode/sessions/{id}/diff", get(oc_session_diff))
            .route("/api/opencode/sessions/{id}/attach", get(oc_attach_cmd))
            .route("/api/opencode/sessions/{id}/open-pc", post(oc_open_pc))
            .route("/api/opencode/vcs", get(oc_vcs))
            .route("/api/opencode/permissions", get(oc_permissions))
            .route("/api/opencode/permissions/{rid}/reply", post(oc_reply))
            .with_state(self.hub.clone())
    }
}

#[derive(Deserialize, Default)]
struct OcQ {
    project: Option<String>,
    sel: Option<String>,
    side: Option<Side>,
    dir: Option<String>,
    n: Option<usize>,
    max: Option<usize>,
    mode: Option<String>,
}

/// Target resolved under the hub lock; the OpenCode call (curl, maybe over
/// ssh, maybe a long wait) runs after the lock is released.
async fn oc_run<F, T>(h: Shared, q: OcQ, f: F) -> ApiResult
where
    F: FnOnce(&Oc, &OcQ) -> anyhow::Result<T> + Send + 'static,
    T: serde::Serialize + Send + 'static,
{
    let v = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let oc = {
            let hub = h.lock().map_err(|_| anyhow::anyhow!("hub lock poisoned"))?;
            hub.oc(
                q.project.as_deref(),
                q.sel.as_deref(),
                q.side,
                q.dir.as_deref(),
            )?
        };
        Ok(serde_json::to_value(f(&oc, &q)?)?)
    })
    .await??;
    Ok(Json(v))
}

async fn oc_status(State(h): State<Shared>, Query(q): Query<OcQ>) -> ApiResult {
    oc_run(h, q, |oc, _| Ok(oc.status())).await
}
async fn oc_ensure(State(h): State<Shared>, Query(q): Query<OcQ>) -> ApiResult {
    oc_run(h, q, |oc, _| oc.ensure()).await
}
async fn oc_sessions(State(h): State<Shared>, Query(q): Query<OcQ>) -> ApiResult {
    oc_run(h, q, |oc, _| {
        Ok(json!({ "target": oc.target, "sessions": oc.sessions()?, "permissions": oc.permissions()? }))
    })
    .await
}

#[derive(Deserialize, Default)]
struct OcNew {
    title: Option<String>,
    prompt: Option<String>,
    model: Option<String>,
    agent: Option<String>,
}
async fn oc_new(State(h): State<Shared>, Query(q): Query<OcQ>, Json(r): Json<OcNew>) -> ApiResult {
    oc_run(h, q, move |oc, _| {
        oc.create(
            r.title.as_deref(),
            r.prompt.as_deref(),
            r.model.as_deref(),
            r.agent.as_deref(),
        )
    })
    .await
}
async fn oc_session(
    State(h): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<OcQ>,
) -> ApiResult {
    oc_run(h, q, move |oc, q| {
        Ok(json!({ "session": oc.session(&id)?,
                   "messages": oc.messages(&id, q.n.unwrap_or(20), q.max.unwrap_or(4000))? }))
    })
    .await
}
async fn oc_messages(
    State(h): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<OcQ>,
) -> ApiResult {
    oc_run(h, q, move |oc, q| {
        oc.messages(&id, q.n.unwrap_or(10), q.max.unwrap_or(4000))
    })
    .await
}

#[derive(Deserialize)]
struct OcPrompt {
    text: String,
    /// seconds to wait for the run to finish (0/none = return at once)
    #[serde(default)]
    wait: Option<u32>,
}
async fn oc_prompt(
    State(h): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<OcQ>,
    Json(r): Json<OcPrompt>,
) -> ApiResult {
    oc_run(h, q, move |oc, q| {
        let mut v = json!({ "queued": oc.prompt(&id, &r.text)? });
        if let Some(w) = r.wait.filter(|w| *w > 0) {
            let done = oc.wait(&id, w)?;
            v["done"] = json!(done);
            v["messages"] = json!(oc.messages(&id, q.n.unwrap_or(4), q.max.unwrap_or(4000))?);
        }
        Ok(v)
    })
    .await
}

#[derive(Deserialize, Default)]
struct OcWait {
    #[serde(default)]
    timeout: Option<u32>,
}
async fn oc_wait(
    State(h): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<OcQ>,
    Json(r): Json<OcWait>,
) -> ApiResult {
    oc_run(h, q, move |oc, _| {
        Ok(json!({ "done": oc.wait(&id, r.timeout.unwrap_or(120))? }))
    })
    .await
}
async fn oc_interrupt(
    State(h): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<OcQ>,
) -> ApiResult {
    oc_run(h, q, move |oc, _| oc.interrupt(&id)).await
}
async fn oc_session_diff(
    State(h): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<OcQ>,
) -> ApiResult {
    oc_run(h, q, move |oc, q| {
        oc.session_diff(&id, q.max.unwrap_or(20000))
    })
    .await
}
async fn oc_vcs(State(h): State<Shared>, Query(q): Query<OcQ>) -> ApiResult {
    oc_run(h, q, |oc, q| {
        Ok(json!({ "target": oc.target,
                   "files": oc.vcs(q.mode.as_deref().unwrap_or("working"), q.max.unwrap_or(20000))? }))
    })
    .await
}
async fn oc_permissions(State(h): State<Shared>, Query(q): Query<OcQ>) -> ApiResult {
    oc_run(h, q, |oc, _| oc.permissions()).await
}

#[derive(Deserialize)]
struct OcReply {
    decision: Decision,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    session: Option<String>,
}
/// "always" saves a rule on the OpenCode server: only a human click (web,
/// X-Hub-Action) or an agent relaying Raul's explicit OK may send it.
async fn oc_reply(
    State(h): State<Shared>,
    headers: HeaderMap,
    Path(rid): Path<String>,
    Query(q): Query<OcQ>,
    Json(r): Json<OcReply>,
) -> ApiResult {
    if r.decision == Decision::Always {
        require_action(&headers)?;
    }
    oc_run(h, q, move |oc, _| {
        oc.reply(&rid, r.decision, r.message.as_deref(), r.session.as_deref())
    })
    .await
}
async fn oc_attach_cmd(
    State(h): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<OcQ>,
) -> ApiResult {
    oc_run(h, q, move |oc, _| {
        Ok(json!({ "command": oc.attach_cmd(&id)? }))
    })
    .await
}
async fn oc_open_pc(
    State(h): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<OcQ>,
) -> ApiResult {
    require_action(&headers)?;
    oc_run(h, q, move |oc, _| {
        Ok(json!({ "message": oc.open_pc(&id)? }))
    })
    .await
}

/// Process-wide overview cache (TTL 5 s, single flight, 30 s offline backoff).
fn ov() -> &'static OverviewCache {
    static C: OnceLock<OverviewCache> = OnceLock::new();
    C.get_or_init(OverviewCache::default)
}

#[derive(Deserialize, Default)]
struct OvQ {
    #[serde(default)]
    fresh: Option<String>,
}

/// Every active OpenCode session of every side, mapped to hub worktrees
/// (island / homelab-hub). Read-only, no titles/paths/resources: no auth,
/// like the rest of the hub. `?fresh=1` skips the 5 s cache, but never one
/// younger than 2 s (rate limit: the route is open to the tailnet).
async fn oc_overview(State(h): State<Shared>, Query(q): Query<OvQ>) -> ApiResult {
    let fresh = matches!(q.fresh.as_deref(), Some("1" | "true"));
    let v = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let o = ov().get(fresh, || {
            let hub = h.lock().map_err(|_| anyhow::anyhow!("hub lock poisoned"))?;
            hub.oc_overview_prepare()
        })?;
        Ok(serde_json::to_value(o)?)
    })
    .await??;
    Ok(Json(v))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hub_core::{config::Config, hub::Hub};
    use std::sync::Mutex;

    #[tokio::test]
    async fn overview_without_opencode_config_answers_not_configured() {
        let d = std::env::temp_dir().join(format!("hub-ov-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let cfg = Config::parse(&format!(
            "[projects.x.server]\nrepo_path = \"/r\"\nworktree_root = {:?}\nport_base = 1\n",
            d.join("wt")
        ))
        .unwrap();
        let hub: Shared = Arc::new(Mutex::new(Hub::new(cfg, &d).unwrap()));
        let Json(v) = oc_overview(
            State(hub),
            Query(OvQ {
                fresh: Some("1".into()),
            }),
        )
        .await
        .map_err(|e| e.0)
        .unwrap();
        let _ = std::fs::remove_dir_all(&d);
        let sides = v["sides"].as_array().unwrap();
        assert_eq!(sides.len(), 2);
        for s in sides {
            assert_eq!(s["configured"], false);
            assert_eq!(s["error"], "not_configured");
            assert_eq!(s["partial"], false, "contract: always present");
        }
        assert_eq!(v["sessions"], json!([]));
        assert_eq!(v["permissions"], json!([]));
        assert_eq!(v["cached"], false);
    }
}
