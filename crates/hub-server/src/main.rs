//! HTTP API over hub-core. Binds to loopback; expose with `tailscale serve` if needed.
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use hub_core::{
    config::Config,
    hub::Hub,
    model::{Origin, Side},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

mod proxy;

type Shared = Arc<Mutex<Hub>>;

struct ApiError(anyhow::Error);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{:#}", self.0) })),
        )
            .into_response()
    }
}

impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        ApiError(e.into())
    }
}

type ApiResult = Result<Json<Value>, ApiError>;

/// Hub work runs git over ssh: keep it off the async workers.
async fn blocking<F, T>(hub: Shared, f: F) -> ApiResult
where
    F: FnOnce(&Hub) -> anyhow::Result<T> + Send + 'static,
    T: serde::Serialize + Send + 'static,
{
    let v = tokio::task::spawn_blocking(move || {
        let h = hub
            .lock()
            .map_err(|_| anyhow::anyhow!("hub lock poisoned"))?;
        f(&h).and_then(|t| Ok(serde_json::to_value(t)?))
    })
    .await??;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct NewReq {
    branch: String,
    side: Side,
    #[serde(default = "default_origin")]
    origin: Origin,
}
fn default_origin() -> Origin {
    Origin::Raul
}

#[derive(Deserialize)]
struct SelReq {
    sel: String,
}

#[derive(Deserialize)]
struct RmQuery {
    #[serde(default)]
    force: bool,
    #[serde(default)]
    discard: bool,
}

async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") }))
}
async fn projects(State(h): State<Shared>) -> ApiResult {
    blocking(h, |h| Ok(h.cfg.projects.iter().map(|(k, p)| json!({"name": k, "max_worktrees": p.max_worktrees, "sides": Side::ALL.iter().filter(|s| p.side(**s).is_some()).collect::<Vec<_>>()})).collect::<Vec<_>>())).await
}
async fn ls(State(h): State<Shared>, Path(p): Path<String>) -> ApiResult {
    blocking(h, move |h| h.ls(Some(&p))).await
}
async fn sync(State(h): State<Shared>, Path(p): Path<String>) -> ApiResult {
    blocking(h, move |h| h.sync(Some(&p))).await
}
async fn create(
    State(h): State<Shared>,
    Path(p): Path<String>,
    Json(r): Json<NewReq>,
) -> ApiResult {
    blocking(h, move |h| h.create(Some(&p), &r.branch, r.side, r.origin)).await
}
async fn use_(State(h): State<Shared>, Path(p): Path<String>, Json(r): Json<SelReq>) -> ApiResult {
    blocking(h, move |h| h.use_(Some(&p), &r.sel)).await
}
async fn adopt(State(h): State<Shared>, Path(p): Path<String>, Json(r): Json<SelReq>) -> ApiResult {
    blocking(h, move |h| h.adopt(Some(&p), &r.sel)).await
}
async fn rm(
    State(h): State<Shared>,
    Path((p, sel)): Path<(String, String)>,
    Query(q): Query<RmQuery>,
) -> ApiResult {
    blocking(h, move |h| {
        h.rm(Some(&p), &sel, q.force, q.discard)
            .map(|m| json!({ "message": m }))
    })
    .await
}
#[derive(Deserialize)]
struct LogQuery {
    #[serde(default = "default_lines")]
    lines: usize,
}
fn default_lines() -> usize {
    200
}

async fn dev_start(State(h): State<Shared>, Path((p, sel)): Path<(String, String)>) -> ApiResult {
    blocking(h, move |h| {
        h.dev_start(Some(&p), &sel).map(|m| json!({ "message": m }))
    })
    .await
}
async fn dev_stop(State(h): State<Shared>, Path((p, sel)): Path<(String, String)>) -> ApiResult {
    blocking(h, move |h| {
        h.dev_stop(Some(&p), &sel).map(|m| json!({ "message": m }))
    })
    .await
}
async fn dev_log(
    State(h): State<Shared>,
    Path((p, sel)): Path<(String, String)>,
    Query(q): Query<LogQuery>,
) -> ApiResult {
    blocking(h, move |h| {
        h.dev_log(Some(&p), &sel, q.lines.min(2000))
            .map(|m| json!({ "log": m }))
    })
    .await
}
async fn update(State(h): State<Shared>, Path((p, sel)): Path<(String, String)>) -> ApiResult {
    blocking(h, move |h| {
        h.update(Some(&p), &sel).map(|m| json!({ "message": m }))
    })
    .await
}
/// Registers a `running` report under the lock, then runs the checks on a
/// blocking thread without holding the hub (they take minutes). Poll GET .../report.
async fn validate(State(h): State<Shared>, Path((p, sel)): Path<(String, String)>) -> ApiResult {
    let job = {
        let hub = h.clone();
        tokio::task::spawn_blocking(move || {
            let h = hub
                .lock()
                .map_err(|_| anyhow::anyhow!("hub lock poisoned"))?;
            h.validate_start(Some(&p), &sel)
        })
        .await??
    };
    let id = job.report_id;
    tokio::task::spawn_blocking(move || {
        if let Err(e) = job.run() {
            eprintln!("validate report {id}: {e:#}");
        }
    });
    Ok(Json(json!({ "report_id": id, "status": "running" })))
}
async fn report(State(h): State<Shared>, Path((p, sel)): Path<(String, String)>) -> ApiResult {
    blocking(h, move |h| h.report(Some(&p), &sel)).await
}
async fn active(State(h): State<Shared>) -> ApiResult {
    blocking(h, |h| h.where_()).await
}

pub fn router(hub: Hub) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/projects", get(projects))
        .route("/api/active", get(active))
        .route("/api/projects/{p}/worktrees", get(ls).post(create))
        .route("/api/projects/{p}/sync", post(sync))
        .route("/api/projects/{p}/use", post(use_))
        .route("/api/projects/{p}/adopt", post(adopt))
        .route(
            "/api/projects/{p}/worktrees/{sel}",
            axum::routing::delete(rm),
        )
        .route(
            "/api/projects/{p}/worktrees/{sel}/dev/start",
            post(dev_start),
        )
        .route("/api/projects/{p}/worktrees/{sel}/dev/stop", post(dev_stop))
        .route("/api/projects/{p}/worktrees/{sel}/dev/log", get(dev_log))
        .route("/api/projects/{p}/worktrees/{sel}/update", post(update))
        .route("/api/projects/{p}/worktrees/{sel}/validate", post(validate))
        .route("/api/projects/{p}/worktrees/{sel}/report", get(report))
        .with_state(Arc::new(Mutex::new(hub)))
        .merge(proxy::router(&proxy::upstream_from_env()))
        .fallback_service(tower_http::services::ServeDir::new(web_dir()).fallback(
            tower_http::services::ServeFile::new(web_dir().join("index.html")),
        ))
}

fn web_dir() -> PathBuf {
    std::env::var_os("HUB_WORK_WEB")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/share/hub-work/web"))
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cfg = std::env::var_os("HUB_WORK_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config/hub-work/config.toml"));
    let state = std::env::var_os("HUB_WORK_STATE")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/state/hub-work"));
    let addr = std::env::var("HUB_WORK_ADDR").unwrap_or_else(|_| "127.0.0.1:8795".into());
    let hub = Hub::new(Config::load(&cfg)?, &state)?;
    // runs live in this process: any left `running` died with the previous one
    let n = hub.state.interrupt_running()?;
    if n > 0 {
        eprintln!("marked {n} unfinished validation(s) as interrupted");
    }
    let app = router(hub);
    let l = tokio::net::TcpListener::bind(&addr).await?;
    eprintln!("hub-server listening on http://{addr}");
    axum::serve(l, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
