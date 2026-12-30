//! HTTP API over hub-core. Binds to loopback; expose with `tailscale serve` if needed.
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use hub_core::{
    base::Secret,
    config::Config,
    hub::{Hub, PromoteJob, ValidateJob, ValidateStart},
    model::{Origin, Side},
    monitor::{HookEnd, HookStart, ScanResult, SliceUsage},
    opencode::{Decision, Oc, OverviewCache},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

mod codex;
mod host;
mod pizarra;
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
    #[serde(default)]
    from: Option<String>,
}

#[derive(Deserialize, Default)]
struct PromoteReq {
    #[serde(default)]
    at_base: bool,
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
    blocking(h, |h| {
        let act = h.active_project();
        Ok(h.cfg
            .projects
            .iter()
            .map(|(k, p)| {
                json!({
                    "name": k,
                    "max_worktrees": p.max_worktrees,
                    "sides": p.sides(),
                    "server_clone": p.server_clone.as_str(),
                    "active": Some(k) == act.as_ref(),
                })
            })
            .collect::<Vec<_>>())
    })
    .await
}
#[derive(Deserialize)]
struct ProjectReq {
    project: String,
}
/// Active project (+ its active worktree): web switcher, plugin, Zellij bar.
async fn active_project(State(h): State<Shared>) -> ApiResult {
    blocking(h, |h| h.focus()).await
}
async fn set_active_project(State(h): State<Shared>, Json(r): Json<ProjectReq>) -> ApiResult {
    blocking(h, move |h| h.set_active_project(&r.project)).await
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
    blocking(h, move |h| {
        h.create_from(Some(&p), &r.branch, r.side, r.origin, r.from.as_deref())
    })
    .await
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
/// "Abrir en PC": prepared under the hub lock, the VS Code CLI (up to
/// OPEN_PC_TIMEOUT s over ssh) runs after the lock is released.
async fn open_pc(
    State(h): State<Shared>,
    headers: HeaderMap,
    Path((p, sel)): Path<(String, String)>,
) -> ApiResult {
    require_action(&headers)?;
    let msg = tokio::task::spawn_blocking(move || {
        let job = {
            let hub = h.lock().map_err(|_| anyhow::anyhow!("hub lock poisoned"))?;
            hub.open_on_pc_prepare(Some(&p), &sel)?
        };
        job.run()
    })
    .await??;
    Ok(Json(json!({ "message": msg })))
}

/// Runs a validation job on a blocking thread without holding the hub; when it
/// ends, the next queued validation (if any) takes the freed slot.
fn spawn_job(h: Shared, job: ValidateJob) {
    let id = job.report_id;
    std::thread::spawn(move || {
        if let Err(e) = job.run() {
            eprintln!("validate report {id}: {e:#}");
        }
        schedule(&h);
    });
}

/// Start queued validations while heavy-job slots are free.
fn schedule(h: &Shared) {
    loop {
        let next = match h.lock() {
            Ok(hub) => hub.next_queued(),
            Err(_) => return,
        };
        match next {
            Ok(Some(job)) => spawn_job(h.clone(), job),
            Ok(None) => return,
            Err(e) => {
                eprintln!("scheduler: {e:#}");
                return;
            }
        }
    }
}

/// Registers the report under the lock (running, or queued when the heavy-job
/// limit is reached), then runs the checks without holding the hub. Poll GET .../report.
async fn validate(State(h): State<Shared>, Path((p, sel)): Path<(String, String)>) -> ApiResult {
    let st = {
        let hub = h.clone();
        tokio::task::spawn_blocking(move || {
            let h = hub
                .lock()
                .map_err(|_| anyhow::anyhow!("hub lock poisoned"))?;
            h.validate_start(Some(&p), &sel)
        })
        .await??
    };
    match st {
        ValidateStart::Run(job) => {
            let id = job.report_id;
            spawn_job(h, *job);
            Ok(Json(json!({ "report_id": id, "status": "running" })))
        }
        ValidateStart::Queued {
            report_id,
            position,
        } => Ok(Json(
            json!({ "report_id": report_id, "status": "queued", "queue_position": position }),
        )),
    }
}

// ── activity monitor ────────────────────────────────────────────────────────

#[derive(Default)]
struct Mon {
    last_scan: Option<Instant>,
    last_get: Option<Instant>,
    scanned_at: Option<i64>,
    wsl_offline_until: Option<Instant>,
    offline: Vec<Side>,
    slices: Vec<SliceUsage>,
    cpu_prev: Vec<(Side, Instant, u64)>,
}

fn mon() -> &'static Mutex<Mon> {
    static M: OnceLock<Mutex<Mon>> = OnceLock::new();
    M.get_or_init(Default::default)
}

/// Scan both sides (outside the hub lock) and merge. Throttled to `min_gap`.
fn scan(h: &Shared, min_gap: Duration) -> anyhow::Result<()> {
    let skip_wsl = {
        let mut m = mon().lock().map_err(|_| anyhow::anyhow!("mon poisoned"))?;
        if m.last_scan.is_some_and(|t| t.elapsed() < min_gap) {
            return Ok(());
        }
        m.last_scan = Some(Instant::now());
        m.wsl_offline_until.is_some_and(|t| Instant::now() < t)
    };
    let plan = {
        let hub = h.lock().map_err(|_| anyhow::anyhow!("hub lock poisoned"))?;
        hub.scan_plan()?
    };
    let plan = if skip_wsl {
        plan.without(Side::Wsl)
    } else {
        plan
    };
    let res: ScanResult = plan.run();
    {
        let hub = h.lock().map_err(|_| anyhow::anyhow!("hub lock poisoned"))?;
        hub.apply_scan(&res)?;
    }
    let mut m = mon().lock().map_err(|_| anyhow::anyhow!("mon poisoned"))?;
    m.scanned_at = Some(hub_core::state::now());
    let mut offline: Vec<Side> = vec![];
    let mut slices = vec![];
    for s in res.sides {
        if s.offline {
            offline.push(s.side);
            if s.side == Side::Wsl {
                m.wsl_offline_until = Some(Instant::now() + Duration::from_secs(60));
            }
            continue;
        }
        if let Some(mut u) = s.slice {
            let now = Instant::now();
            if let Some(cur) = u.cpu_usage_nsec {
                if let Some((_, t, prev)) = m.cpu_prev.iter().find(|(sd, _, _)| *sd == s.side) {
                    let dt = now.duration_since(*t).as_nanos() as f64;
                    if dt > 0.0 && cur >= *prev {
                        u.cpu_percent = Some((cur - prev) as f64 / dt * 100.0);
                    }
                }
                m.cpu_prev.retain(|(sd, _, _)| *sd != s.side);
                m.cpu_prev.push((s.side, now, cur));
            }
            slices.push(u);
        }
    }
    if skip_wsl {
        offline.push(Side::Wsl);
    }
    m.offline = offline;
    m.slices = slices;
    Ok(())
}

async fn activity(State(h): State<Shared>) -> ApiResult {
    let v = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        mon()
            .lock()
            .map_err(|_| anyhow::anyhow!("mon poisoned"))?
            .last_get = Some(Instant::now());
        if let Err(e) = scan(&h, Duration::from_secs(4)) {
            eprintln!("scan: {e:#}");
        }
        let mut snap = {
            let hub = h.lock().map_err(|_| anyhow::anyhow!("hub lock poisoned"))?;
            hub.activity_snapshot()?
        };
        let m = mon().lock().map_err(|_| anyhow::anyhow!("mon poisoned"))?;
        snap.offline = m.offline.clone();
        snap.slices = m.slices.clone();
        snap.scanned_at = m.scanned_at;
        Ok(serde_json::to_value(snap)?)
    })
    .await??;
    Ok(Json(v))
}

async fn activity_roots(State(h): State<Shared>) -> ApiResult {
    blocking(h, |h| {
        Ok(json!({ "wsl_host": h.cfg.wsl_host, "roots": h.roots()? }))
    })
    .await
}
async fn hook_start(State(h): State<Shared>, Json(r): Json<HookStart>) -> ApiResult {
    blocking(h, move |h| h.hook_start(r).map(|id| json!({ "id": id }))).await
}
async fn hook_end(State(h): State<Shared>, Json(r): Json<HookEnd>) -> ApiResult {
    blocking(h, move |h| h.hook_end(r).map(|ok| json!({ "ok": ok }))).await
}
async fn report_log(
    State(h): State<Shared>,
    Path(id): Path<i64>,
    Query(q): Query<LogQuery>,
) -> ApiResult {
    blocking(h, move |h| {
        h.report_log(id, q.lines.min(2000))
            .map(|l| json!({ "log": l }))
    })
    .await
}
async fn report(State(h): State<Shared>, Path((p, sel)): Path<(String, String)>) -> ApiResult {
    blocking(h, move |h| h.report(Some(&p), &sel)).await
}
async fn capture(State(h): State<Shared>, Path((p, sel)): Path<(String, String)>) -> ApiResult {
    blocking(h, move |h| h.capture(Some(&p), &sel)).await
}
async fn changeset(State(h): State<Shared>, Path((p, sel)): Path<(String, String)>) -> ApiResult {
    blocking(h, move |h| h.changeset(Some(&p), &sel)).await
}
async fn changeset_diff(State(h): State<Shared>, Path(id): Path<i64>) -> ApiResult {
    blocking(h, move |h| {
        h.changeset_diff(id).map(|d| json!({ "diff": d }))
    })
    .await
}
/// Runs a promotion on its own thread (it may `npm ci` on WSL for minutes);
/// a freed heavy slot lets queued validations start.
fn spawn_promote(h: Shared, job: PromoteJob) {
    let id = job.changeset_id;
    std::thread::spawn(move || {
        if let Err(e) = job.run() {
            eprintln!("promote change set {id}: {e:#}");
        }
        schedule(&h);
    });
}

/// Starts "Promover a WSL" in the background; poll the worktree list
/// (`changeset.promote_status`) or /api/activity.
async fn promote(
    State(h): State<Shared>,
    Path((p, sel)): Path<(String, String)>,
    body: Option<Json<PromoteReq>>,
) -> ApiResult {
    let at_base = body.map(|b| b.at_base).unwrap_or(false);
    let hub = h.clone();
    let job = tokio::task::spawn_blocking(move || {
        let h = hub
            .lock()
            .map_err(|_| anyhow::anyhow!("hub lock poisoned"))?;
        h.promote_start(Some(&p), &sel, at_base)
    })
    .await??;
    let id = job.changeset_id;
    spawn_promote(h, job);
    Ok(Json(json!({ "changeset_id": id, "status": "running" })))
}

// ── "Actualizar main" (human-only: web button, not a plugin tool) ───────────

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

#[derive(Deserialize, Default)]
struct BaseUpdateReq {
    /// only when the side's ssh-agent has no identity; never logged or stored
    #[serde(default)]
    passphrase: Option<String>,
}

#[derive(Deserialize)]
struct BaseQuery {
    #[serde(default)]
    bases: String,
}

async fn base_status(
    State(h): State<Shared>,
    Path(p): Path<String>,
    Query(q): Query<BaseQuery>,
) -> ApiResult {
    let bases: Vec<String> = q
        .bases
        .split(',')
        .map(|b| b.trim().to_string())
        .filter(|b| !b.is_empty())
        .take(50)
        .collect();
    blocking(h, move |h| h.base_status(Some(&p), &bases)).await
}

async fn base_update(
    State(h): State<Shared>,
    Path((p, side)): Path<(String, Side)>,
    headers: HeaderMap,
    body: Option<Json<BaseUpdateReq>>,
) -> ApiResult {
    require_action(&headers)?;
    let pp = body
        .and_then(|Json(b)| b.passphrase)
        .filter(|s| !s.is_empty())
        .map(Secret::new);
    let hub = h.clone();
    let v = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let job = {
            let h = hub
                .lock()
                .map_err(|_| anyhow::anyhow!("hub lock poisoned"))?;
            h.base_job(Some(&p), side)?
        };
        // git fetch / ssh-add run without the hub lock
        Ok(serde_json::to_value(job.run(pp)?)?)
    })
    .await??;
    Ok(Json(v))
}

// ── "Desbloquear firma" (human-only: web sheet, never a plugin tool) ────────

/// Last WSL unlock status (single-flight: concurrent GETs wait for one probe).
fn unlock_cache() -> &'static Mutex<Option<(Instant, Value)>> {
    static C: OnceLock<Mutex<Option<(Instant, Value)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

/// Status file read by the Hermes plugin (no network in pre_llm_call).
fn unlock_publish(dir: &std::path::Path, v: &Value) {
    let tmp = dir.join("unlock_status.json.tmp");
    if std::fs::write(&tmp, v.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join("unlock_status.json"));
    }
}

/// Cached probe: `max_age` for a reachable PC, 30 s when offline (no ssh storms).
fn unlock_probe(h: &Shared, max_age: Duration) -> anyhow::Result<Value> {
    let mut c = unlock_cache()
        .lock()
        .map_err(|_| anyhow::anyhow!("unlock cache poisoned"))?;
    if let Some((t, v)) = c.as_ref() {
        let offline = v.get("offline").and_then(Value::as_bool) == Some(true);
        if t.elapsed()
            < if offline {
                max_age.max(Duration::from_secs(30))
            } else {
                max_age
            }
        {
            return Ok(v.clone());
        }
    }
    let (job, dir) = {
        let g = h.lock().map_err(|_| anyhow::anyhow!("hub lock poisoned"))?;
        (g.unlock_job(), g.state_dir.clone())
    };
    let v = serde_json::to_value(job.status())?;
    unlock_publish(&dir, &v);
    *c = Some((Instant::now(), v.clone()));
    Ok(v)
}

async fn unlock_status(State(h): State<Shared>) -> ApiResult {
    let v =
        tokio::task::spawn_blocking(move || unlock_probe(&h, Duration::from_secs(10))).await??;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct UnlockReq {
    /// GPG passphrase; never logged or stored
    passphrase: String,
    /// also load the ssh key if the agent has none
    #[serde(default)]
    ssh: bool,
    /// ssh key passphrase (empty = same as GPG)
    #[serde(default)]
    ssh_passphrase: Option<String>,
}

async fn unlock(
    State(h): State<Shared>,
    headers: HeaderMap,
    Json(r): Json<UnlockReq>,
) -> ApiResult {
    require_action(&headers)?;
    if r.passphrase.is_empty() {
        return Err(ApiError(anyhow::anyhow!("falta la passphrase")));
    }
    let pass = Secret::new(r.passphrase);
    let ssh = r
        .ssh
        .then(|| Secret::new(r.ssh_passphrase.unwrap_or_default()));
    let v = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        // serialize with status probes; ssh/gpg run without the hub lock
        let mut c = unlock_cache()
            .lock()
            .map_err(|_| anyhow::anyhow!("unlock cache poisoned"))?;
        let (job, dir) = {
            let g = h.lock().map_err(|_| anyhow::anyhow!("hub lock poisoned"))?;
            (g.unlock_job(), g.state_dir.clone())
        };
        let res = job.unlock(pass, ssh)?;
        let st = serde_json::to_value(&res.status)?;
        unlock_publish(&dir, &st);
        *c = Some((Instant::now(), st));
        Ok(serde_json::to_value(res)?)
    })
    .await??;
    Ok(Json(v))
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

#[derive(Deserialize)]
struct LabelReq {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    summary: Option<String>,
}
/// Manual label (wins over AI); empty fields clear it.
async fn set_label(
    State(h): State<Shared>,
    Path((p, sel)): Path<(String, String)>,
    Json(r): Json<LabelReq>,
) -> ApiResult {
    blocking(h, move |h| {
        h.set_label(Some(&p), &sel, r.title.as_deref(), r.summary.as_deref())
    })
    .await
}
async fn regen_label(State(h): State<Shared>, Path((p, sel)): Path<(String, String)>) -> ApiResult {
    let v = blocking(h, move |h| h.regen_label(Some(&p), &sel)).await?;
    AI_WAKE.store(true, std::sync::atomic::Ordering::SeqCst);
    Ok(v)
}

static AI_WAKE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// AI label worker: sequential, one model call at a time, only for branches
/// whose head changed; exponential backoff when Ollama fails (no retry storm).
fn ai_worker(h: Shared) {
    use std::sync::atomic::Ordering;
    let mut failures: u32 = 0;
    let mut last = Instant::now() - Duration::from_secs(3600);
    loop {
        std::thread::sleep(Duration::from_secs(2));
        let Some(cfg) = h.lock().ok().map(|h| h.cfg.ai.clone()) else {
            continue;
        };
        if !cfg.enabled {
            continue;
        }
        let wait = if failures > 0 {
            hub_core::ai::backoff_secs(failures)
        } else {
            cfg.interval_s
        };
        let woken = AI_WAKE.swap(false, Ordering::SeqCst) && failures == 0;
        if !woken && last.elapsed() < Duration::from_secs(wait) {
            continue;
        }
        last = Instant::now();
        let jobs = match h.lock().map_err(|_| anyhow::anyhow!("poisoned")) {
            Ok(g) => g.label_jobs(),
            Err(e) => Err(e),
        };
        let jobs = match jobs {
            Ok(j) => j,
            Err(e) => {
                eprintln!("ai labels: {e:#}");
                continue;
            }
        };
        let mut offline: Vec<Side> = vec![];
        for j in jobs {
            if offline.contains(&j.side) {
                continue;
            }
            match j.run(&cfg) {
                Ok(None) => {}
                Err(e) => {
                    // WSL asleep / ssh failure: skip that side this pass
                    eprintln!("ai labels: {} {}: {e:#}", j.project, j.key);
                    offline.push(j.side);
                }
                Ok(Some((head, Ok((t, s, ms))))) => {
                    failures = 0;
                    eprintln!("ai label {} {} ({ms} ms): {t}", j.project, j.key);
                    if let Ok(g) = h.lock() {
                        let _ = g
                            .state
                            .label_ai_set(&j.project, &j.key, &head, &t, &s, &cfg.model, ms);
                    }
                }
                Ok(Some((_, Err(e)))) => {
                    failures += 1;
                    eprintln!(
                        "ai labels: {e:#} (backoff {} s)",
                        hub_core::ai::backoff_secs(failures)
                    );
                    if let Ok(g) = h.lock() {
                        let _ = g
                            .state
                            .label_ai_error(&j.project, &j.key, &format!("{e:#}"));
                    }
                    break;
                }
            }
        }
    }
}

// ---------- OpenCode (hub-native v2) ----------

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

async fn active(State(h): State<Shared>) -> ApiResult {
    blocking(h, |h| h.where_()).await
}

/// Every route (API, proxy, Pizarra, static web) sits behind the Host allowlist.
pub fn router(hub: Shared, hosts: host::HostGuard, cx: codex::Codex) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/projects", get(projects))
        .route("/api/active", get(active))
        .route(
            "/api/active-project",
            get(active_project).post(set_active_project),
        )
        .route("/api/zellij/picker", get(zellij_picker))
        .route("/api/zellij/layout/base", get(layout_base))
        .route("/api/zellij/status", get(zellij_status))
        .route("/api/zellij/layout", get(layout_all))
        .route("/api/projects/{p}/layout", get(layout_project))
        .route("/api/projects/{p}/worktrees/{sel}/layout", get(layout_one))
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
        .route("/api/projects/{p}/worktrees/{sel}/open-pc", post(open_pc))
        .route("/api/projects/{p}/worktrees/{sel}/validate", post(validate))
        .route("/api/projects/{p}/worktrees/{sel}/report", get(report))
        .route("/api/projects/{p}/worktrees/{sel}/capture", post(capture))
        .route(
            "/api/projects/{p}/worktrees/{sel}/changeset",
            get(changeset),
        )
        .route("/api/projects/{p}/worktrees/{sel}/promote", post(promote))
        .route(
            "/api/projects/{p}/worktrees/{sel}/label",
            axum::routing::put(set_label).post(set_label),
        )
        .route(
            "/api/projects/{p}/worktrees/{sel}/label/regenerate",
            post(regen_label),
        )
        .route("/api/changesets/{id}/diff", get(changeset_diff))
        .route("/api/projects/{p}/base", get(base_status))
        .route("/api/projects/{p}/base/{side}/update", post(base_update))
        .route("/api/wsl/unlock", get(unlock_status).post(unlock))
        .route("/api/activity", get(activity))
        .route("/api/activity/roots", get(activity_roots))
        .route("/api/activity/hook/start", post(hook_start))
        .route("/api/activity/hook/end", post(hook_end))
        .route("/api/activity/reports/{id}/log", get(report_log))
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
        .merge(pizarra::router())
        .merge(codex::router(cx))
        .with_state(hub)
        .merge(proxy::router(&proxy::upstream_from_env()))
        .fallback_service(tower_http::services::ServeDir::new(web_dir()).fallback(
            tower_http::services::ServeFile::new(web_dir().join("index.html")),
        ))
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
    // Codex bridge (personal): its own connection task; no hub lock involved
    let cx = codex::Codex::start(hub.cfg.codex.clone(), codex::Timing::default());
    let shared: Shared = Arc::new(Mutex::new(hub));
    // config.toml is re-read when it changes (`hw project add/rm`, hand edits);
    // an invalid file is reported and the running config kept
    {
        let h = shared.clone();
        let path = cfg.clone();
        let hosts = hosts.clone();
        let cx = cx.clone();
        tokio::task::spawn_blocking(move || {
            let mtime = |p: &PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
            let mut last = mtime(&path);
            loop {
                std::thread::sleep(Duration::from_secs(3));
                let now = mtime(&path);
                if now == last {
                    continue;
                }
                last = now;
                match Config::load(&path) {
                    Ok(c) => {
                        hosts.set(&c.allowed_hosts);
                        cx.set_cfg(c.codex.clone());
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
    // queued validations survive restarts: start them as slots allow
    {
        let h = shared.clone();
        tokio::task::spawn_blocking(move || loop {
            schedule(&h);
            std::thread::sleep(Duration::from_secs(5));
        });
    }
    // process scanner: every 5s while the web is watching, every 30s otherwise
    {
        let h = shared.clone();
        tokio::task::spawn_blocking(move || loop {
            let watched = mon()
                .lock()
                .ok()
                .and_then(|m| m.last_get)
                .is_some_and(|t| t.elapsed() < Duration::from_secs(60));
            let gap = if watched { 5 } else { 30 };
            if let Err(e) = scan(&h, Duration::from_secs(gap - 1)) {
                eprintln!("scan: {e:#}");
            }
            std::thread::sleep(Duration::from_secs(gap));
        });
    }
    // WSL signing status for the plugin context: one cheap probe every 5 min
    {
        let h = shared.clone();
        tokio::task::spawn_blocking(move || loop {
            if let Err(e) = unlock_probe(&h, Duration::from_secs(240)) {
                eprintln!("unlock status: {e:#}");
            }
            std::thread::sleep(Duration::from_secs(300));
        });
    }
    // AI labels (optional; idle unless [ai] enabled)
    {
        let h = shared.clone();
        std::thread::spawn(move || ai_worker(h));
    }
    let app = router(shared, hosts, cx);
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
