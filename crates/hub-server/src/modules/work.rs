//! work module: projects, worktrees, dev servers, validation queue, change sets +
//! "Promover a WSL", "Actualizar main", "Desbloquear firma", activity monitor and
//! AI labels. All of it shares the `Hub` (C5 frozen: no new fields or `impl Hub`).
use super::{App, HubModule};
use crate::{blocking, require_action, ApiError, ApiResult, Shared};
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    routing::{get, post},
    Json, Router,
};
use hub_core::{
    base::Secret,
    hub::{PromoteJob, ValidateJob, ValidateStart},
    model::{Origin, Side},
    modules::{self, ModuleInfo},
    monitor::{HookEnd, HookStart, ScanResult, SliceUsage},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

pub struct Work {
    hub: Shared,
}

pub fn module(app: &App) -> Arc<dyn HubModule> {
    Arc::new(Work {
        hub: app.hub.clone(),
    })
}

impl HubModule for Work {
    fn info(&self) -> &'static ModuleInfo {
        &modules::WORK
    }

    fn routes(&self) -> Router {
        Router::new()
            .route("/api/projects", get(projects))
            .route("/api/active", get(active))
            .route(
                "/api/active-project",
                get(active_project).post(set_active_project),
            )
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
            .with_state(self.hub.clone())
    }

    /// Validation scheduler, process scanner, unlock probe and AI label worker.
    fn start(&self, _app: &App) {
        // queued validations survive restarts: start them as slots allow
        {
            let h = self.hub.clone();
            tokio::task::spawn_blocking(move || loop {
                schedule(&h);
                std::thread::sleep(Duration::from_secs(5));
            });
        }
        // process scanner: every 5s while the web is watching, every 30s otherwise
        {
            let h = self.hub.clone();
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
            let h = self.hub.clone();
            tokio::task::spawn_blocking(move || loop {
                if let Err(e) = unlock_probe(&h, Duration::from_secs(240)) {
                    eprintln!("unlock status: {e:#}");
                }
                std::thread::sleep(Duration::from_secs(300));
            });
        }
        // AI labels (optional; idle unless [ai] enabled)
        {
            let h = self.hub.clone();
            std::thread::spawn(move || ai_worker(h));
        }
    }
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

async fn active(State(h): State<Shared>) -> ApiResult {
    blocking(h, |h| h.where_()).await
}
