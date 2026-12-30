//! HTTP API over hub-core. Binds to loopback; expose with `tailscale serve` if needed.
//! Platform only (config + hot reload, Host guard, `X-Hub-Action`, static web);
//! feature routes and tasks live in `modules/` (docs/architecture.md §2.1).
use axum::{
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use hub_core::{config::Config, hub::Hub};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

mod codex;
mod host;
mod modules;
mod pizarra;
mod platform;
mod proxy;
mod publisher;
#[cfg(test)]
mod route_table;

use modules::{App, HubModule};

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

async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") }))
}
/// Custom header the web sends on human actions: cross-site forms can't set it
/// and there is no CORS, so a foreign page cannot trigger these endpoints.
fn require_action(headers: &HeaderMap) -> Result<(), ApiError> {
    if headers.get("x-hub-action").and_then(|v| v.to_str().ok()) == Some("1") {
        Ok(())
    } else {
        Err(ApiError(anyhow::anyhow!(
            "acción humana requerida: falta la cabecera X-Hub-Action"
        )))
    }
}

/// Every module router + the platform's own routes, without the static web
/// fallback and the Host guard: what `router()` serves under `/api`.
fn api(platform: &Arc<platform::Platform>, modules: &[Arc<dyn HubModule>]) -> Router {
    modules.iter().fold(
        Router::new()
            .route("/api/health", get(health))
            .merge(platform.routes()),
        |r, m| r.merge(m.routes()),
    )
}

/// Every route (API, proxy, Pizarra, static web) sits behind the Host allowlist.
pub fn router(
    platform: &Arc<platform::Platform>,
    modules: &[Arc<dyn HubModule>],
    hosts: host::HostGuard,
) -> Router {
    with_web(api(platform, modules), hosts, web_dir())
}

fn with_web(api: Router, hosts: host::HostGuard, web: PathBuf) -> Router {
    api.fallback_service(
        tower_http::services::ServeDir::new(&web)
            .fallback(tower_http::services::ServeFile::new(web.join("index.html"))),
    )
    .layer(axum::middleware::from_fn_with_state(hosts, host::check))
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
    // profile registry: hub-owned file next to config.toml (§3.2)
    let profiles_path = std::env::var_os("HUB_WORK_PROFILES")
        .map(PathBuf::from)
        .unwrap_or_else(|| cfg.with_file_name("profiles.toml"));
    let hub = Hub::new(Config::load(&cfg)?, &state)?;
    // bind first: the Host allowlist derives its loopback names from the real port
    let l = tokio::net::TcpListener::bind(&addr).await?;
    let hosts = host::HostGuard::new(l.local_addr()?.port(), &hub.cfg.allowed_hosts);
    // runs live in this process: any left `running` died with the previous one
    let n = hub.state.interrupt_running()?;
    if n > 0 {
        eprintln!("marked {n} unfinished validation(s) as interrupted");
        // their check scopes survive the restart: stop the orphans (server side)
        let _ = std::process::Command::new("systemctl")
            .args(["--user", "stop", "hub-val-*.scope"])
            .status();
    }
    let n = hub.state.interrupt_promotes()?;
    if n > 0 {
        eprintln!("marked {n} unfinished promotion(s) as interrupted");
    }
    match hub.prune_changesets() {
        Ok(g) if !g.is_empty() => eprintln!("pruned {} old change set(s)", g.len()),
        Err(e) => eprintln!("change-set pruning: {e:#}"),
        _ => {}
    }
    let store = Arc::new(hub_core::profiles::Store::open(&profiles_path));
    if let Some(e) = store.get().load_error {
        eprintln!("profiles registry invalid at start (seed served, context files kept): {e}");
    }
    let (bus, bus_rx) = publisher::ContextBus::new();
    let plat = Arc::new(platform::Platform::new(store.clone(), &hub.cfg, {
        let bus = bus.clone();
        Box::new(move || bus.registry_changed())
    }));
    let shared: Shared = Arc::new(Mutex::new(hub));
    let platform = App {
        hub: shared.clone(),
        homelab_upstream: proxy::upstream_from_env(),
        ctx_bus: bus.clone(),
    };
    let modules = modules::build(&platform);
    // context files for the plugin: <state>/context/<profile>.json (§4.2)
    {
        let store = store.clone();
        let mods = modules.clone();
        publisher::spawn(
            bus_rx,
            state.join("context"),
            Box::new(move || {
                let l = store.get();
                l.publishable
                    .then(|| publisher::files(&l, &|p| publisher::inline_from(&mods, p)))
            }),
            publisher::Timing::default(),
        );
    }
    // config.toml is re-read when it changes (`hw project add/rm`, hand edits);
    // an invalid file is reported and the running config kept. Same loop for
    // profiles.toml (invalid hand edit = old registry kept + `load_error`).
    {
        let h = shared.clone();
        let path = cfg.clone();
        let hosts = hosts.clone();
        let modules = modules.clone();
        let plat = plat.clone();
        tokio::task::spawn_blocking(move || {
            let mtime = |p: &PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
            let mut last = mtime(&path);
            loop {
                std::thread::sleep(Duration::from_secs(3));
                match plat.store.reload_if_changed() {
                    Some(true) => {
                        eprintln!("profiles reloaded from {}", plat.store.path().display());
                        bus.registry_changed();
                    }
                    Some(false) => {
                        if let Some(e) = plat.store.get().load_error {
                            eprintln!("profiles reload skipped (invalid): {e}");
                        }
                    }
                    None => {}
                }
                let now = mtime(&path);
                if now == last {
                    continue;
                }
                last = now;
                match Config::load(&path) {
                    Ok(c) => {
                        hosts.set(&c.allowed_hosts);
                        plat.set_config(&c);
                        for m in &modules {
                            m.on_config(&c);
                        }
                        if let Ok(mut hub) = h.lock() {
                            hub.cfg = c;
                            eprintln!("config reloaded from {}", path.display());
                        }
                    }
                    Err(e) => eprintln!("config reload skipped (invalid): {e:#}"),
                }
            }
        });
    }
    // background tasks: validation scheduler, process scanner, unlock probe,
    // AI labels (work); Codex supervisor
    for m in &modules {
        m.start(&platform);
    }
    let app = router(&plat, &modules, hosts);
    eprintln!("hub-server listening on http://{addr}");
    axum::serve(l, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_actions_need_the_custom_header() {
        let mut h = HeaderMap::new();
        assert!(require_action(&h).is_err());
        h.insert("x-hub-action", "0".parse().unwrap());
        assert!(require_action(&h).is_err());
        h.insert("x-hub-action", "1".parse().unwrap());
        assert!(require_action(&h).is_ok());
    }
}
