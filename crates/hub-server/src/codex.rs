//! Codex desktop app bridge (PERSONAL, `/api/codex/*`): one persistent,
//! presence-aware JSON-RPC WebSocket connection to the shared Codex
//! app-server on the PC (through the enishi forward) + the HTTP API.
//!
//! - Never touches the hub Mutex: config arrives through `set_cfg` (reload
//!   loop), live state sits in its own std Mutex that is never held across
//!   an await.
//! - Before every dial: `enishi status -d <device>` (local IPC, ~ms). While
//!   the PC is offline nothing is dialled (the forward accepts TCP and then
//!   resets, which made the old bridge loop ~200k times).
//! - Reconnect backoff 1 s → 60 s, reset after a healthy connection.
//! - Journal: state transitions and errors only — never deltas or prompts.
use crate::publisher::ContextBus;
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        sse::{Event as SseEvent, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use futures_util::{SinkExt, StreamExt};
use hub_core::codex::{self as cx, CodexCfg, ConnState, Decision, Event, Live};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    convert::Infallible,
    sync::{
        atomic::{AtomicBool, AtomicI64, Ordering},
        Arc, Mutex, MutexGuard, OnceLock, RwLock,
    },
    time::{Duration, Instant},
};
use tokio::sync::{broadcast, mpsc, oneshot, Notify};
use tokio_tungstenite::tungstenite::Message;

/// Timers (tests shrink them).
#[derive(Clone, Debug)]
pub struct Timing {
    /// presence re-check while the PC is offline
    pub presence_poll: Duration,
    /// one backoff "second" (1, 2, 4 … 60 units)
    pub backoff_unit: Duration,
    /// a connection that lived this long resets the backoff
    pub healthy_after: Duration,
    pub call_timeout: Duration,
    pub connect_timeout: Duration,
    /// config change check while connected
    pub cfg_poll: Duration,
    /// `GET usage` refreshes rate limits at most this often
    pub rate_limits_ttl: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            presence_poll: Duration::from_secs(20),
            backoff_unit: Duration::from_secs(1),
            healthy_after: Duration::from_secs(60),
            call_timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(10),
            cfg_poll: Duration::from_secs(3),
            rate_limits_ttl: Duration::from_secs(60),
        }
    }
}

#[derive(Debug, Clone)]
struct Conn {
    state: ConnState,
    since: i64,
    last_error: Option<String>,
    /// `initialize` result (userAgent, codexHome, platformFamily, platformOs)
    server: Option<Value>,
    connected_at: Option<i64>,
    /// dial attempts since start (tests + status)
    attempts: u64,
    presence_checks: u64,
    /// supervisor iterations that reached a verdict (`POST connect` waits on it)
    cycles: u64,
}

type CallTx = oneshot::Sender<Result<Value, String>>;

struct Inner {
    cfg: RwLock<Option<CodexCfg>>,
    timing: Timing,
    conn: Mutex<Conn>,
    live: Mutex<Live>,
    out: Mutex<Option<mpsc::UnboundedSender<Message>>>,
    calls: Mutex<HashMap<i64, CallTx>>,
    next_id: AtomicI64,
    events: broadcast::Sender<Arc<Event>>,
    wake: Notify,
    force: AtomicBool,
    rl_lock: tokio::sync::Mutex<()>,
    /// wakes the context publisher (`codex.live`) on live changes
    bus: OnceLock<ContextBus>,
}

/// Cheap handle shared by the supervisor task and the HTTP handlers.
#[derive(Clone)]
pub struct Codex(Arc<Inner>);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ── errors ──────────────────────────────────────────────────────────────────

#[derive(Debug)]
pub enum CxError {
    NotConfigured,
    Unavailable(ConnState),
    Timeout(String),
    Rpc(String),
    Conflict(&'static str, String),
    NotFound(String),
    Bad(String),
    Action,
    Pc(StatusCode, &'static str, String),
}

impl IntoResponse for CxError {
    fn into_response(self) -> Response {
        let (st, code, msg) = match self {
            CxError::NotConfigured => {
                return Json(json!({ "configured": false, "error": "not_configured" }))
                    .into_response()
            }
            CxError::Unavailable(s) => (
                StatusCode::SERVICE_UNAVAILABLE,
                s.as_str(),
                format!("Codex no disponible ({})", s.as_str()),
            ),
            CxError::Timeout(m) => (StatusCode::GATEWAY_TIMEOUT, "timeout", m),
            CxError::Rpc(m) => (StatusCode::BAD_GATEWAY, "codex_error", m),
            CxError::Conflict(c, m) => (StatusCode::CONFLICT, c, m),
            CxError::NotFound(m) => (StatusCode::NOT_FOUND, "not_found", m),
            CxError::Bad(m) => (StatusCode::BAD_REQUEST, "bad_request", m),
            CxError::Action => (
                StatusCode::BAD_REQUEST,
                "action_required",
                "acción humana requerida: falta la cabecera X-Hub-Action".into(),
            ),
            CxError::Pc(st, c, m) => (st, c, m),
        };
        (st, Json(json!({ "error": msg, "code": code }))).into_response()
    }
}

type CxResult = Result<Json<Value>, CxError>;

/// Live events that change the `codex.live` context piece.
const NOTIFY_KINDS: &[&str] = &[
    "approval_requested",
    "approval_resolved",
    "turn_started",
    "turn_completed",
    "connection",
];

// ── connection manager ──────────────────────────────────────────────────────

impl Codex {
    /// Handle without a supervisor (tests, or before the runtime exists).
    pub fn new(cfg: Option<CodexCfg>, timing: Timing) -> Codex {
        let (events, _) = broadcast::channel(1024);
        let state = if cfg.is_some() {
            ConnState::Connecting
        } else {
            ConnState::NotConfigured
        };
        Codex(Arc::new(Inner {
            cfg: RwLock::new(cfg),
            timing,
            conn: Mutex::new(Conn {
                state,
                since: cx::now_ms(),
                last_error: None,
                server: None,
                connected_at: None,
                attempts: 0,
                presence_checks: 0,
                cycles: 0,
            }),
            live: Mutex::new(Live::default()),
            out: Mutex::new(None),
            calls: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(1),
            events,
            wake: Notify::new(),
            force: AtomicBool::new(false),
            rl_lock: tokio::sync::Mutex::new(()),
            bus: OnceLock::new(),
        }))
    }

    /// Supervisor task of this handle (needs a tokio runtime).
    pub fn spawn_supervisor(&self) {
        tokio::spawn(self.clone().supervise());
    }

    /// Handle + supervisor task.
    #[cfg(test)]
    pub fn start(cfg: Option<CodexCfg>, timing: Timing) -> Codex {
        let c = Codex::new(cfg, timing);
        c.spawn_supervisor();
        c
    }

    /// Hot reload: a changed `[codex]` wakes the supervisor.
    pub fn set_cfg(&self, cfg: Option<CodexCfg>) {
        let mut g = self.0.cfg.write().unwrap_or_else(|e| e.into_inner());
        if *g != cfg {
            *g = cfg;
            drop(g);
            self.0.wake.notify_one();
        }
    }

    fn cfg(&self) -> Option<CodexCfg> {
        self.0.cfg.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn need_cfg(&self) -> Result<CodexCfg, CxError> {
        self.cfg().ok_or(CxError::NotConfigured)
    }

    fn state(&self) -> ConnState {
        lock(&self.0.conn).state
    }

    fn broadcast(&self, ev: Event) {
        if NOTIFY_KINDS.contains(&ev.kind.as_str()) {
            if let Some(bus) = self.0.bus.get() {
                bus.notify("codex"); // debounced by the publisher
            }
        }
        // no receivers = nobody watching; never blocks the reader
        let _ = self.0.events.send(Arc::new(ev));
    }

    /// Tests: force a connection state and edit the live state directly.
    #[cfg(test)]
    pub fn test_live(&self, st: ConnState, f: impl FnOnce(&mut Live)) {
        lock(&self.0.conn).state = st;
        f(&mut lock(&self.0.live));
    }

    /// Tests: emit a live event as the reader would.
    #[cfg(test)]
    pub fn test_broadcast(&self, ev: Event) {
        self.broadcast(ev);
    }

    /// Context publisher hook (set once by the codex module).
    pub fn set_bus(&self, bus: ContextBus) {
        let _ = self.0.bus.set(bus);
    }

    /// `codex.live` data: `(at, data)` in seconds. Answers from memory (the
    /// publisher thread calls it). While something is pending/running `at` = now
    /// (the plugin drops data older than 90 s; the publisher's 30 s tick keeps it
    /// fresh); when both lists are empty `at` = the connection state's `since`, so
    /// an idle hub never rewrites the context file.
    pub fn live_context(&self) -> (u64, Value) {
        let (state, since) = {
            let c = lock(&self.0.conn);
            (c.state, c.since)
        };
        let now = cx::now_ms();
        let data = lock(&self.0.live).context(state, now);
        let empty = data["approvals"].as_array().is_none_or(|a| a.is_empty())
            && data["running"].as_array().is_none_or(|a| a.is_empty());
        let at = if empty { since } else { now };
        ((at.max(0) / 1000) as u64, data)
    }

    /// Journal + SSE only when the state or the error text changes.
    fn set_state(&self, st: ConnState, err: Option<String>) {
        let changed = {
            let mut c = lock(&self.0.conn);
            let changed = c.state != st || c.last_error != err;
            if c.state != st {
                c.since = cx::now_ms();
            }
            c.state = st;
            c.last_error = err.clone();
            if st != ConnState::Connected {
                c.connected_at = None;
            }
            changed
        };
        if changed {
            match &err {
                Some(e) => eprintln!("codex: {} ({e})", st.as_str()),
                None => eprintln!("codex: {}", st.as_str()),
            }
            let ev = lock(&self.0.live).conn_event(st, err.as_deref());
            self.broadcast(ev);
        }
    }

    /// `set_state` that concludes one supervisor attempt.
    fn settle(&self, st: ConnState, err: Option<String>) {
        self.set_state(st, err);
        lock(&self.0.conn).cycles += 1;
    }

    async fn sleep_or_wake(&self, d: Duration) {
        tokio::select! {
            _ = tokio::time::sleep(d) => {}
            _ = self.0.wake.notified() => {}
        }
    }

    /// `enishi status -d <device>` → online?
    async fn presence(&self, cfg: &CodexCfg) -> Result<bool, String> {
        lock(&self.0.conn).presence_checks += 1;
        let fut = tokio::process::Command::new(cfg.enishi_path())
            .args(["status", "-d", &cfg.device])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output();
        let out = tokio::time::timeout(Duration::from_secs(5), fut)
            .await
            .map_err(|_| "enishi status: timeout".to_string())?
            .map_err(|e| format!("enishi status: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "enishi status: exit {} {}",
                out.status.code().unwrap_or(-1),
                cx::clip(err.lines().next().unwrap_or("").trim(), 200)
            ));
        }
        cx::parse_presence(&String::from_utf8_lossy(&out.stdout), &cfg.device)
            .ok_or_else(|| format!("enishi status: device '{}' not listed", cfg.device))
    }

    async fn supervise(self) {
        let t = self.0.timing.clone();
        let mut failures: u32 = 0;
        loop {
            if self.0.force.swap(false, Ordering::SeqCst) {
                failures = 0;
            }
            let Some(cfg) = self.cfg() else {
                self.set_state(ConnState::NotConfigured, None);
                self.sleep_or_wake(Duration::from_secs(3600)).await;
                continue;
            };
            match self.presence(&cfg).await {
                Ok(true) => {}
                Ok(false) => {
                    self.settle(ConnState::PcOffline, None);
                    self.sleep_or_wake(t.presence_poll).await;
                    continue;
                }
                Err(e) => {
                    self.settle(ConnState::PcOffline, Some(e));
                    self.sleep_or_wake(t.presence_poll).await;
                    continue;
                }
            }
            if self.state() != ConnState::BridgeDown {
                self.set_state(ConnState::Connecting, None);
            }
            lock(&self.0.conn).attempts += 1;
            let res = self.session(&cfg).await;
            let err = match res {
                Ok((lived, cfg_changed)) => {
                    if cfg_changed {
                        failures = 0;
                        continue;
                    }
                    failures = if lived >= t.healthy_after {
                        1
                    } else {
                        failures + 1
                    };
                    "conexión cerrada".to_string()
                }
                Err(e) => {
                    failures += 1;
                    e
                }
            };
            // the forward resets when the PC drops: tell offline from bridge down
            match self.presence(&cfg).await {
                Ok(false) => {
                    self.settle(ConnState::PcOffline, None);
                    self.sleep_or_wake(t.presence_poll).await;
                }
                _ => {
                    self.settle(ConnState::BridgeDown, Some(err));
                    let wait = t.backoff_unit * cx::backoff_secs(failures) as u32;
                    self.sleep_or_wake(wait).await;
                }
            }
        }
    }

    /// One connection: dial, initialize, rebuild, run until closed.
    /// Ok((connected time, closed because the config changed)).
    async fn session(&self, cfg: &CodexCfg) -> Result<(Duration, bool), String> {
        let t = self.0.timing.clone();
        let (ws, _) = tokio::time::timeout(
            t.connect_timeout,
            tokio_tungstenite::connect_async(cfg.ws_url.as_str()),
        )
        .await
        .map_err(|_| "conexión: timeout".to_string())?
        .map_err(|e| format!("conexión: {e}"))?;
        let (mut sink, mut stream) = ws.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
        *lock(&self.0.out) = Some(tx);
        tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                if sink.send(m).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });
        let me = self.clone();
        let mut reader = tokio::spawn(async move {
            while let Some(msg) = stream.next().await {
                match msg {
                    Ok(Message::Text(t)) => me.dispatch(t.as_str()),
                    Ok(Message::Close(_)) | Err(_) => break,
                    _ => {}
                }
            }
            me.closed();
        });
        let init = self
            .call_t(
                "initialize",
                json!({
                    "clientInfo": {
                        "name": "hub_work",
                        "title": "hub-work",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "capabilities": { "experimentalApi": true },
                }),
                t.connect_timeout,
            )
            .await
            .and_then(|v| self.notify("initialized", json!({})).map(|_| v));
        let init = match init {
            Ok(v) => v,
            Err(e) => {
                reader.abort();
                self.closed();
                return Err(format!("initialize: {}", err_text(&e)));
            }
        };
        {
            let mut c = lock(&self.0.conn);
            c.server = Some(json!({
                "userAgent": init.get("userAgent"),
                "codexHome": init.get("codexHome"),
                "platformFamily": init.get("platformFamily"),
                "platformOs": init.get("platformOs"),
            }));
            c.connected_at = Some(cx::now_ms());
        }
        let since = Instant::now();
        self.rebuild().await;
        self.settle(ConnState::Connected, None);
        let key = cfg.conn_key();
        let mut cfg_changed = false;
        loop {
            tokio::select! {
                _ = &mut reader => break,
                _ = tokio::time::sleep(t.cfg_poll) => {
                    if self.cfg().map(|c| c.conn_key()) != Some(key.clone()) {
                        cfg_changed = true;
                        reader.abort();
                        break;
                    }
                }
            }
        }
        self.closed();
        Ok((since.elapsed(), cfg_changed))
    }

    /// Connection gone: stop the writer, fail in-flight calls, void pending
    /// requests (live ones are replayed by `thread/resume` on reconnect).
    fn closed(&self) {
        lock(&self.0.out).take();
        let calls: Vec<CallTx> = lock(&self.0.calls).drain().map(|(_, v)| v).collect();
        for c in calls {
            let _ = c.send(Err("conexión cerrada".into()));
        }
        lock(&self.0.live).reset_pending();
    }

    /// Re-subscribe to loaded threads so their pending requests are replayed.
    async fn rebuild(&self) {
        lock(&self.0.live).reset_pending();
        let loaded = match self.call("thread/loaded/list", json!({})).await {
            Ok(v) => v
                .get("data")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
            Err(e) => {
                eprintln!("codex: thread/loaded/list: {}", err_text(&e));
                vec![]
            }
        };
        let mut failed = 0;
        for tid in &loaded {
            match self
                .call(
                    "thread/resume",
                    json!({ "threadId": tid, "excludeTurns": true }),
                )
                .await
            {
                Ok(r) => {
                    if let Some(th) = r.get("thread") {
                        lock(&self.0.live).upsert_thread(th);
                    }
                }
                Err(_) => failed += 1,
            }
        }
        if failed > 0 {
            eprintln!("codex: thread/resume failed for {failed} loaded thread(s)");
        }
        let _ = self.refresh_rate_limits(true).await;
    }

    fn dispatch(&self, text: &str) {
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            return;
        };
        let method = v.get("method").and_then(Value::as_str);
        let params = v.get("params").cloned().unwrap_or(Value::Null);
        match (method, v.get("id")) {
            (None, Some(id)) => {
                let Some(i) = id.as_i64() else { return };
                if let Some(tx) = lock(&self.0.calls).remove(&i) {
                    let r = match v.get("error") {
                        Some(e) => Err(e
                            .get("message")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| e.to_string())),
                        None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                    };
                    let _ = tx.send(r);
                }
            }
            (Some(m), Some(id)) => {
                let ev = lock(&self.0.live).add_request(id, m, &params);
                match ev {
                    Some(ev) => self.broadcast(ev),
                    // unusable id: refuse instead of leaving the server waiting
                    None => {
                        let _ = self.send(json!({
                            "jsonrpc": "2.0", "id": id,
                            "error": { "code": -32600, "message": "invalid request id" },
                        }));
                    }
                }
            }
            (Some(m), None) => {
                let ev = lock(&self.0.live).apply(m, &params);
                if let Some(ev) = ev {
                    self.broadcast(ev);
                }
            }
            _ => {}
        }
    }

    fn send(&self, v: Value) -> Result<(), CxError> {
        let tx = lock(&self.0.out).clone();
        match tx {
            Some(tx) => tx
                .send(Message::text(v.to_string()))
                .map_err(|_| CxError::Unavailable(self.state())),
            None => Err(CxError::Unavailable(self.state())),
        }
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), CxError> {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }))
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value, CxError> {
        self.call_t(method, params, self.0.timing.call_timeout)
            .await
    }

    async fn call_t(&self, method: &str, params: Value, to: Duration) -> Result<Value, CxError> {
        let id = self.0.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        lock(&self.0.calls).insert(id, tx);
        if let Err(e) =
            self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
        {
            lock(&self.0.calls).remove(&id);
            return Err(e);
        }
        match tokio::time::timeout(to, rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) if e == "conexión cerrada" => Err(CxError::Unavailable(self.state())),
            Ok(Ok(Err(e))) => Err(CxError::Rpc(format!("{method}: {}", cx::clip(&e, 500)))),
            Ok(Err(_)) => Err(CxError::Unavailable(self.state())),
            Err(_) => {
                lock(&self.0.calls).remove(&id);
                Err(CxError::Timeout(format!(
                    "{method}: sin respuesta de Codex"
                )))
            }
        }
    }

    /// Cached `account/rateLimits/read` (at most every `rate_limits_ttl`).
    async fn refresh_rate_limits(&self, force: bool) -> Result<(), CxError> {
        let _g = self.0.rl_lock.lock().await;
        let fresh = lock(&self.0.live)
            .rate_limits_at
            .is_some_and(|t| t.elapsed() < self.0.timing.rate_limits_ttl);
        if fresh && !force {
            return Ok(());
        }
        let v = self.call("account/rateLimits/read", json!({})).await?;
        lock(&self.0.live).set_rate_limits(v);
        Ok(())
    }

    fn status_json(&self, configured: bool) -> Value {
        let c = lock(&self.0.conn).clone();
        let l = lock(&self.0.live);
        let cfg = self.cfg();
        json!({
            "configured": configured,
            "state": c.state.as_str(),
            "since": c.since,
            "last_error": c.last_error,
            "connected_at": c.connected_at,
            "server": c.server,
            "ws_url": cfg.as_ref().map(|c| c.ws_url.clone()),
            "device": cfg.as_ref().map(|c| c.device.clone()),
            "pending_approvals": l.pending.len(),
            "active_threads": l.active_threads(),
            "known_threads": l.threads.len(),
            "attempts": c.attempts,
        })
    }

    fn connected(&self) -> Result<(), CxError> {
        match self.state() {
            ConnState::Connected => Ok(()),
            s => Err(CxError::Unavailable(s)),
        }
    }

    /// Done when the thread's (given) turn is no longer in progress.
    fn turn_done(&self, tid: &str, turn: Option<&str>) -> Option<Value> {
        let l = lock(&self.0.live);
        let t = l.threads.get(tid)?;
        let ti = t.turn.as_ref()?;
        if turn.is_some_and(|x| x != ti.id) || ti.active() {
            return None;
        }
        Some(json!({
            "done": true,
            "turn": ti,
            "message": cx::clip(&t.last_agent_message, 32 * 1024),
        }))
    }

    /// Last turn from history (after a hub restart / reconnect the live
    /// state may not know it).
    async fn refresh_turn(&self, tid: &str) -> Result<(), CxError> {
        let r = self
            .call(
                "thread/turns/list",
                json!({ "threadId": tid, "limit": 1, "sortDirection": "desc", "itemsView": "full" }),
            )
            .await?;
        let turns = r
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let Some(last) = turns.first() else {
            return Ok(());
        };
        let mut l = lock(&self.0.live);
        let t = l.thread_mut(tid);
        let id = last.get("id").and_then(Value::as_str).unwrap_or_default();
        // live notifications win over history for the same turn
        if t.turn.as_ref().is_some_and(|x| x.id == id && !x.active()) {
            return Ok(());
        }
        t.turn = Some(cx::TurnInfo {
            id: id.to_string(),
            status: last
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("completed")
                .to_string(),
            error: last
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .map(str::to_string),
        });
        if let Some(m) = cx::last_agent_text(&turns) {
            t.last_agent_message = m;
        }
        Ok(())
    }

    /// Block until the turn completes or `secs` pass (`done:false`).
    pub async fn wait_turn(
        &self,
        tid: &str,
        turn: Option<&str>,
        secs: u64,
    ) -> Result<Value, CxError> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
        let mut rx = self.0.events.subscribe();
        let known = lock(&self.0.live)
            .threads
            .get(tid)
            .is_some_and(|t| t.turn.is_some());
        if !known {
            self.refresh_turn(tid).await?;
            if turn.is_none() && self.turn_done(tid, None).is_none() {
                let active = lock(&self.0.live)
                    .threads
                    .get(tid)
                    .and_then(|t| t.turn.clone())
                    .is_some_and(|t| t.active());
                if !active {
                    return Ok(json!({ "done": true, "turn": null, "message": "" }));
                }
            }
        }
        loop {
            if let Some(d) = self.turn_done(tid, turn) {
                return Ok(d);
            }
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Err(_) => {
                    let l = lock(&self.0.live);
                    let t = l.threads.get(tid);
                    return Ok(json!({
                        "done": false,
                        "turn": t.and_then(|t| t.turn.clone()),
                        "message": t.map(|t| cx::clip(&t.last_agent_message, 32 * 1024)),
                    }));
                }
                Ok(Ok(ev)) => {
                    // turn/completed may have happened while disconnected
                    if ev.kind == "connection" && ev.data["state"] == "connected" {
                        let _ = self.refresh_turn(tid).await;
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    return Err(CxError::Unavailable(self.state()))
                }
            }
        }
    }

    /// Make sure our connection is subscribed to the thread (loads it).
    async fn ensure_loaded(&self, tid: &str) -> Result<(), CxError> {
        let known = lock(&self.0.live)
            .threads
            .get(tid)
            .is_some_and(|t| !matches!(t.status.as_str(), "notLoaded" | "unknown"));
        if known {
            return Ok(());
        }
        let r = self
            .call(
                "thread/resume",
                json!({ "threadId": tid, "excludeTurns": true }),
            )
            .await?;
        if let Some(th) = r.get("thread") {
            lock(&self.0.live).upsert_thread(th);
        }
        Ok(())
    }

    async fn start_turn(&self, cfg: &CodexCfg, tid: &str, o: &TurnOpts) -> Result<String, CxError> {
        let cwd = lock(&self.0.live)
            .threads
            .get(tid)
            .and_then(|t| t.cwd.clone());
        let sandbox = o.sandbox.as_deref().unwrap_or(&cfg.sandbox);
        let mut p = json!({
            "threadId": tid,
            "input": [{ "type": "text", "text": o.text }],
            "approvalPolicy": cfg.approval_policy,
            "approvalsReviewer": cfg.approvals_reviewer,
            "sandboxPolicy": cx::sandbox_policy(sandbox, cwd.as_deref()),
        });
        if let Some(m) = o.model.as_ref().or(cfg.model.as_ref()) {
            p["model"] = json!(m);
        }
        if let Some(e) = o.effort.as_ref().or(cfg.effort.as_ref()) {
            p["effort"] = json!(e);
        }
        let r = self.call("turn/start", p).await?;
        let turn = r
            .get("turn")
            .and_then(|t| t.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| CxError::Rpc("turn/start: respuesta sin turn.id".into()))?
            .to_string();
        let mut l = lock(&self.0.live);
        let t = l.thread_mut(tid);
        // turn/started (or even turn/completed) may already be here
        if t.turn.as_ref().map(|x| x.id.as_str()) != Some(turn.as_str()) {
            t.turn = Some(cx::TurnInfo {
                id: turn.clone(),
                status: "inProgress".into(),
                error: None,
            });
            t.last_agent_message.clear();
        }
        Ok(turn)
    }
}

fn err_text(e: &CxError) -> String {
    match e {
        CxError::Rpc(m) | CxError::Timeout(m) | CxError::Bad(m) | CxError::NotFound(m) => m.clone(),
        CxError::Unavailable(s) => format!("connection {}", s.as_str()),
        other => format!("{other:?}"),
    }
}

struct TurnOpts {
    text: String,
    sandbox: Option<String>,
    model: Option<String>,
    effort: Option<String>,
}

fn check_opts(o: &TurnOpts) -> Result<(), CxError> {
    if o.text.trim().is_empty() {
        return Err(CxError::Bad("el prompt está vacío".into()));
    }
    if o.text.len() > 256 * 1024 {
        return Err(CxError::Bad("prompt demasiado largo (máx. 256 KB)".into()));
    }
    if let Some(s) = &o.sandbox {
        if !cx::SANDBOXES.contains(&s.as_str()) {
            return Err(CxError::Bad(format!(
                "sandbox debe ser uno de {:?}",
                cx::SANDBOXES
            )));
        }
    }
    let ok = |v: &Option<String>, extra: &str| {
        v.as_ref().is_none_or(|m| {
            !m.is_empty()
                && m.len() <= 80
                && m.chars()
                    .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
        })
    };
    if !ok(&o.model, "-_./:") || !ok(&o.effort, "") {
        return Err(CxError::Bad("model/effort inválido".into()));
    }
    Ok(())
}

fn thread_id(id: &str) -> Result<(), CxError> {
    if cx::is_thread_id(id) {
        Ok(())
    } else {
        Err(CxError::Bad("id de hilo inválido".into()))
    }
}

fn human(h: &HeaderMap) -> Result<(), CxError> {
    crate::require_action(h).map_err(|_| CxError::Action)
}

fn wait_secs(cfg: &CodexCfg, t: Option<u64>) -> u64 {
    t.unwrap_or(cfg.max_wait_secs).clamp(1, cfg.max_wait_secs)
}

// ── handlers ────────────────────────────────────────────────────────────────

async fn status(State(c): State<Codex>) -> Response {
    match c.cfg() {
        None => Json(
            json!({ "configured": false, "state": "not_configured", "error": "not_configured" }),
        )
        .into_response(),
        Some(_) => Json(c.status_json(true)).into_response(),
    }
}

/// Skip the backoff and try now (still presence-aware); waits up to 10 s
/// for the attempt to settle and returns the status.
async fn connect(State(c): State<Codex>) -> CxResult {
    c.need_cfg()?;
    if c.state() != ConnState::Connected {
        let before = lock(&c.0.conn).cycles;
        c.0.force.store(true, Ordering::SeqCst);
        c.0.wake.notify_one();
        let deadline = Instant::now() + c.0.timing.connect_timeout + Duration::from_secs(10);
        while lock(&c.0.conn).cycles == before && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    Ok(Json(c.status_json(true)))
}

#[derive(Deserialize, Default)]
struct ListQ {
    cwd: Option<String>,
    project: Option<String>,
    limit: Option<u32>,
    cursor: Option<String>,
}

async fn threads(State(c): State<Codex>, Query(q): Query<ListQ>) -> CxResult {
    let cfg = c.need_cfg()?;
    c.connected()?;
    let mut p = json!({ "limit": q.limit.unwrap_or(25).clamp(1, 100) });
    if q.cwd.is_some() || q.project.is_some() {
        p["cwd"] = json!(cfg
            .resolve_cwd(q.cwd.as_deref(), q.project.as_deref())
            .map_err(|e| CxError::Bad(e.to_string()))?);
    }
    if let Some(cur) = q.cursor.filter(|s| !s.is_empty()) {
        p["cursor"] = json!(cur);
    }
    let r = c.call("thread/list", p).await?;
    let l = lock(&c.0.live);
    let rows: Vec<Value> = r
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|th| {
            let id = th.get("id").and_then(Value::as_str).unwrap_or_default();
            let pend = l.pending.values().filter(|p| p.thread_id == id).count();
            with_project(&cfg, cx::list_row(th, l.threads.get(id), pend))
        })
        .collect();
    Ok(Json(json!({
        "threads": rows,
        "next_cursor": r.get("nextCursor").cloned().unwrap_or(Value::Null),
    })))
}

/// Adds `project`: alias of the configured project containing the row's
/// `cwd` (`null` outside every project), so clients show aliases, not paths.
fn with_project(cfg: &CodexCfg, mut row: Value) -> Value {
    let alias = row
        .get("cwd")
        .and_then(Value::as_str)
        .and_then(|c| cfg.alias_for(c));
    if let Some(m) = row.as_object_mut() {
        m.insert("project".into(), json!(alias));
    }
    row
}

/// New-thread sheet data: project aliases (+ path), defaults, sandboxes and the
/// private `[[codex.presets]]`. Answers without a connection.
async fn web_config(State(c): State<Codex>) -> CxResult {
    Ok(Json(c.need_cfg()?.web_config()))
}

#[derive(Deserialize)]
struct NewReq {
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    project: Option<String>,
    prompt: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    sandbox: Option<String>,
    #[serde(default)]
    wait: bool,
    #[serde(default)]
    timeout: Option<u64>,
}

fn check_name(n: &str) -> Result<String, CxError> {
    let n = n.trim();
    if n.is_empty() || n.chars().count() > 120 || n.chars().any(char::is_control) {
        return Err(CxError::Bad("nombre inválido (1-120 caracteres)".into()));
    }
    Ok(n.to_string())
}

/// thread/start + thread/name/set + turn/start (+ wait).
async fn new_thread(State(c): State<Codex>, Json(r): Json<NewReq>) -> CxResult {
    let cfg = c.need_cfg()?;
    let opts = TurnOpts {
        text: r.prompt,
        sandbox: r.sandbox,
        model: r.model,
        effort: r.effort,
    };
    check_opts(&opts)?;
    let cwd = cfg
        .resolve_cwd(r.cwd.as_deref(), r.project.as_deref())
        .map_err(|e| CxError::Bad(e.to_string()))?;
    let name = match r.name {
        Some(n) => check_name(&n)?,
        None => cx::default_name(&opts.text),
    };
    c.connected()?;
    let mut p = json!({
        "cwd": cwd,
        "approvalPolicy": cfg.approval_policy,
        "approvalsReviewer": cfg.approvals_reviewer,
        "sandbox": opts.sandbox.as_deref().unwrap_or(&cfg.sandbox),
        "serviceName": "hub_work",
    });
    if let Some(m) = opts.model.as_ref().or(cfg.model.as_ref()) {
        p["model"] = json!(m);
    }
    let th = c.call("thread/start", p).await?;
    let thread = th.get("thread").cloned().unwrap_or(Value::Null);
    let tid = thread
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| CxError::Rpc("thread/start: respuesta sin thread.id".into()))?
        .to_string();
    {
        let mut l = lock(&c.0.live);
        l.upsert_thread(&thread);
        let t = l.thread_mut(&tid);
        if t.cwd.is_none() {
            t.cwd = Some(cwd.clone());
        }
        t.name = Some(name.clone());
    }
    c.call("thread/name/set", json!({ "threadId": tid, "name": name }))
        .await?;
    let turn = c.start_turn(&cfg, &tid, &opts).await?;
    let mut v = json!({ "thread_id": tid, "name": name, "cwd": cwd, "turn_id": turn });
    if r.wait {
        let w = c
            .wait_turn(&tid, Some(&turn), wait_secs(&cfg, r.timeout))
            .await?;
        v["wait"] = w;
    }
    Ok(Json(v))
}

#[derive(Deserialize, Default)]
struct DetailQ {
    events: Option<usize>,
}

async fn thread_get(
    State(c): State<Codex>,
    Path(id): Path<String>,
    Query(q): Query<DetailQ>,
) -> CxResult {
    let cfg = c.need_cfg()?;
    thread_id(&id)?;
    c.connected()?;
    let th = c
        .call("thread/read", json!({ "threadId": id }))
        .await?
        .get("thread")
        .cloned()
        .unwrap_or(Value::Null);
    let l = lock(&c.0.live);
    let live = l.threads.get(&id);
    let n = q.events.unwrap_or(20).min(cx::RING);
    let events: Vec<&Event> = live
        .map(|t| t.events.iter().rev().take(n).collect())
        .unwrap_or_default();
    let pending: Vec<_> = l
        .pending_list()
        .into_iter()
        .filter(|p| p.thread_id == id)
        .collect();
    let pend = pending.len();
    Ok(Json(json!({
        "thread": with_project(&cfg, cx::list_row(&th, live, pend)),
        "live": live.map(|t| t.summary()),
        "approvals": pending,
        "events": events,
    })))
}

#[derive(Deserialize, Default)]
struct MsgQ {
    n: Option<usize>,
    max: Option<usize>,
}

/// Normalized history, NEWEST FIRST (turn outcome, then its items last→first).
async fn messages(
    State(c): State<Codex>,
    Path(id): Path<String>,
    Query(q): Query<MsgQ>,
) -> CxResult {
    c.need_cfg()?;
    thread_id(&id)?;
    c.connected()?;
    let n = q.n.unwrap_or(20).clamp(1, 200);
    let r = c
        .call(
            "thread/turns/list",
            json!({ "threadId": id, "limit": n.min(50), "sortDirection": "desc", "itemsView": "full" }),
        )
        .await?;
    let turns = r
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(Json(json!({
        "order": "newest_first",
        "messages": cx::messages_from_turns(&turns, n, q.max.unwrap_or(4000).clamp(200, 64 * 1024)),
    })))
}

#[derive(Deserialize)]
struct PromptReq {
    text: String,
    #[serde(default)]
    steer: bool,
    #[serde(default)]
    wait: bool,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default)]
    sandbox: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
}

/// steer=true + active turn → turn/steer; no active turn → turn/start;
/// active turn without steer → 409 turn_active.
async fn prompt(
    State(c): State<Codex>,
    Path(id): Path<String>,
    Json(r): Json<PromptReq>,
) -> CxResult {
    let cfg = c.need_cfg()?;
    thread_id(&id)?;
    let opts = TurnOpts {
        text: r.text,
        sandbox: r.sandbox,
        model: r.model,
        effort: r.effort,
    };
    check_opts(&opts)?;
    c.connected()?;
    c.ensure_loaded(&id).await?;
    let active = lock(&c.0.live)
        .threads
        .get(&id)
        .and_then(|t| t.turn.clone())
        .filter(|t| t.active());
    let (mode, turn) = match (active, r.steer) {
        (Some(t), true) => {
            let res = c
                .call(
                    "turn/steer",
                    json!({
                        "threadId": id,
                        "input": [{ "type": "text", "text": opts.text }],
                        "expectedTurnId": t.id,
                    }),
                )
                .await?;
            let turn = res
                .get("turnId")
                .and_then(Value::as_str)
                .unwrap_or(&t.id)
                .to_string();
            ("steer", turn)
        }
        (Some(t), false) => {
            return Err(CxError::Conflict(
                "turn_active",
                format!(
                    "el hilo tiene un turno activo ({}): usa steer o interrupt",
                    t.id
                ),
            ))
        }
        (None, _) => ("start", c.start_turn(&cfg, &id, &opts).await?),
    };
    let mut v = json!({ "thread_id": id, "mode": mode, "turn_id": turn });
    if r.wait {
        v["wait"] = c
            .wait_turn(&id, Some(&turn), wait_secs(&cfg, r.timeout))
            .await?;
    }
    Ok(Json(v))
}

#[derive(Deserialize, Default)]
struct WaitQ {
    timeout: Option<u64>,
}

async fn wait(State(c): State<Codex>, Path(id): Path<String>, Query(q): Query<WaitQ>) -> CxResult {
    let cfg = c.need_cfg()?;
    thread_id(&id)?;
    c.connected()?;
    Ok(Json(
        c.wait_turn(&id, None, wait_secs(&cfg, q.timeout.or(Some(120))))
            .await?,
    ))
}

async fn interrupt(State(c): State<Codex>, Path(id): Path<String>) -> CxResult {
    c.need_cfg()?;
    thread_id(&id)?;
    c.connected()?;
    let mut active = lock(&c.0.live)
        .threads
        .get(&id)
        .and_then(|t| t.turn.clone())
        .filter(|t| t.active());
    if active.is_none() {
        c.refresh_turn(&id).await?;
        active = lock(&c.0.live)
            .threads
            .get(&id)
            .and_then(|t| t.turn.clone())
            .filter(|t| t.active());
    }
    let Some(t) = active else {
        return Err(CxError::Conflict(
            "no_active_turn",
            "el hilo no tiene un turno activo".into(),
        ));
    };
    c.call("turn/interrupt", json!({ "threadId": id, "turnId": t.id }))
        .await?;
    Ok(Json(
        json!({ "thread_id": id, "turn_id": t.id, "interrupted": true }),
    ))
}

#[derive(Deserialize, Default)]
struct DiffQ {
    max: Option<usize>,
}

/// Latest turn diff (live `turn/diff/updated`, else fileChange items of the
/// newest turn); `.env*`, `.npmrc` and keys redacted.
async fn diff(State(c): State<Codex>, Path(id): Path<String>, Query(q): Query<DiffQ>) -> CxResult {
    c.need_cfg()?;
    thread_id(&id)?;
    let max = q.max.unwrap_or(20_000).clamp(500, 200_000);
    let live = lock(&c.0.live)
        .threads
        .get(&id)
        .and_then(|t| t.diff.clone());
    if let Some((turn, d)) = live {
        let (files, text) = cx::diff_view(&d, max);
        return Ok(Json(
            json!({ "source": "live", "turn_id": turn, "files": files, "diff": text }),
        ));
    }
    c.connected()?;
    let r = c
        .call(
            "thread/turns/list",
            json!({ "threadId": id, "limit": 5, "sortDirection": "desc", "itemsView": "full" }),
        )
        .await?;
    let turns = r
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(Json(match cx::diff_from_turns(&turns, max) {
        Some((turn, files)) => {
            json!({ "source": "history", "turn_id": turn, "files": files, "diff": null })
        }
        None => json!({ "source": "none", "turn_id": null, "files": [], "diff": null }),
    }))
}

#[derive(Deserialize)]
struct NameReq {
    name: String,
}

async fn rename(
    State(c): State<Codex>,
    Path(id): Path<String>,
    Json(r): Json<NameReq>,
) -> CxResult {
    c.need_cfg()?;
    thread_id(&id)?;
    let name = check_name(&r.name)?;
    c.connected()?;
    c.call("thread/name/set", json!({ "threadId": id, "name": name }))
        .await?;
    lock(&c.0.live).thread_mut(&id).name = Some(name.clone());
    Ok(Json(json!({ "thread_id": id, "name": name })))
}

async fn archive(State(c): State<Codex>, Path(id): Path<String>) -> CxResult {
    c.need_cfg()?;
    thread_id(&id)?;
    c.connected()?;
    c.call("thread/archive", json!({ "threadId": id })).await?;
    Ok(Json(json!({ "thread_id": id, "archived": true })))
}

async fn approvals(State(c): State<Codex>) -> CxResult {
    c.need_cfg()?;
    let state = c.state();
    let pending = lock(&c.0.live).pending_list();
    Ok(Json(
        json!({ "state": state.as_str(), "approvals": pending }),
    ))
}

#[derive(Deserialize, Default)]
struct ApprovalQ {
    max: Option<usize>,
}

/// One pending request with the full detail: for file changes every file with
/// kind, +/- and the proposed patch (secret files redacted, patches clipped to
/// `max`, like `diff`). 404 = no longer pending.
async fn approval_get(
    State(c): State<Codex>,
    Path(rid): Path<String>,
    Query(q): Query<ApprovalQ>,
) -> CxResult {
    c.need_cfg()?;
    if !cx::is_request_key(&rid) {
        return Err(CxError::Bad("id de solicitud inválido".into()));
    }
    let max = q.max.unwrap_or(20_000).clamp(500, 200_000);
    let state = c.state();
    let p = lock(&c.0.live).pending.get(&rid).cloned().ok_or_else(|| {
        CxError::NotFound(format!(
            "solicitud '{rid}' no pendiente (ya respondida o expirada)"
        ))
    })?;
    let mut v = p.detail(max);
    v["state"] = json!(state.as_str());
    Ok(Json(v))
}

#[derive(Deserialize)]
struct ReplyReq {
    decision: Decision,
}

/// accept / acceptForSession = human action (`X-Hub-Action: 1`; the plugin
/// sends it only for an explicit OK from Raul); decline / cancel are free.
async fn reply(
    State(c): State<Codex>,
    headers: HeaderMap,
    Path(rid): Path<String>,
    Json(r): Json<ReplyReq>,
) -> CxResult {
    c.need_cfg()?;
    if r.decision.is_accept() {
        human(&headers)?;
    }
    if !cx::is_request_key(&rid) {
        return Err(CxError::Bad("id de solicitud inválido".into()));
    }
    c.connected()?;
    let p = lock(&c.0.live).pending.get(&rid).cloned().ok_or_else(|| {
        CxError::NotFound(format!(
            "solicitud '{rid}' no pendiente (ya respondida o expirada)"
        ))
    })?;
    let result = p
        .reply_result(r.decision)
        .map_err(|e| CxError::Bad(e.to_string()))?;
    c.send(json!({ "jsonrpc": "2.0", "id": p.id, "result": result }))?;
    let ev = lock(&c.0.live).resolve(&rid, "hub");
    if let Some(ev) = ev {
        c.broadcast(ev);
    }
    Ok(Json(
        json!({ "rid": rid, "decision": r.decision.as_str(), "kind": p.kind }),
    ))
}

/// Selects the thread in the PC app (`codex://threads/<id>`; does not raise
/// the window). Human action.
async fn focus(State(c): State<Codex>, headers: HeaderMap, Path(id): Path<String>) -> CxResult {
    let cfg = c.need_cfg()?;
    human(&headers)?;
    thread_id(&id)?;
    let ps = format!("Start-Process 'codex://threads/{id}'");
    let fut = tokio::process::Command::new(cfg.enishi_path())
        .args([
            "-d",
            &cfg.device,
            "exec",
            "--raw",
            "--timeout",
            "20",
            "--",
            "powershell",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &ps,
        ])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(30), fut)
        .await
        .map_err(|_| CxError::Timeout("focus: timeout".into()))?
        .map_err(|e| {
            CxError::Pc(
                StatusCode::BAD_GATEWAY,
                "enishi_down",
                format!("enishi: {e}"),
            )
        })?;
    match out.status.code() {
        Some(0) => Ok(Json(json!({ "thread_id": id, "focused": true }))),
        Some(255) => Err(CxError::Pc(
            StatusCode::SERVICE_UNAVAILABLE,
            "pc_offline",
            "PC apagada o sin enishi".into(),
        )),
        Some(252) => Err(CxError::Pc(
            StatusCode::SERVICE_UNAVAILABLE,
            "enishi_down",
            "el daemon de enishi no está corriendo".into(),
        )),
        Some(254) => Err(CxError::Pc(
            StatusCode::FORBIDDEN,
            "enishi_denied",
            "enishi: exec no permitido en el PC".into(),
        )),
        Some(124) => Err(CxError::Timeout("focus: timeout en el PC".into())),
        code => Err(CxError::Pc(
            StatusCode::BAD_GATEWAY,
            "pc_error",
            format!(
                "focus: exit {} {}",
                code.unwrap_or(-1),
                cx::clip(String::from_utf8_lossy(&out.stderr).trim(), 300)
            ),
        )),
    }
}

/// Cached rate limits (refreshed at most every 60 s while connected).
async fn usage(State(c): State<Codex>) -> CxResult {
    c.need_cfg()?;
    let mut error = None;
    if c.state() == ConnState::Connected {
        if let Err(e) = c.refresh_rate_limits(false).await {
            error = Some(err_text(&e));
        }
    }
    let state = c.state();
    let l = lock(&c.0.live);
    Ok(Json(json!({
        "state": state.as_str(),
        "rate_limits": l.rate_limits.as_ref().and_then(|v| v.get("rateLimits")).cloned(),
        "raw": l.rate_limits,
        "fetched_at": l.rate_limits_ms,
        "stale": state != ConnState::Connected || error.is_some(),
        "error": error,
    })))
}

/// Island/web: ids, states and kinds only (no titles, prompts, paths, commands).
async fn overview(State(c): State<Codex>) -> CxResult {
    let cfg = c.need_cfg()?;
    let state = c.state();
    let mut v = {
        let l = lock(&c.0.live);
        let mut v = l.overview();
        // + the project ALIAS per thread (never the path)
        if let Some(ts) = v["threads"].as_array_mut() {
            for t in ts {
                let cwd = t["id"]
                    .as_str()
                    .and_then(|id| l.threads.get(id))
                    .and_then(|th| th.cwd.as_deref());
                t["project"] = json!(cwd.and_then(|c| cfg.alias_for(c)));
            }
        }
        v
    };
    v["configured"] = json!(true);
    v["state"] = json!(state.as_str());
    if state != ConnState::Connected {
        // nothing live can be trusted while disconnected
        v["threads"] = json!([]);
    }
    Ok(Json(v))
}

#[derive(Deserialize, Default)]
struct EventsQ {
    thread: Option<String>,
}

/// SSE of normalized live events (incl. agent deltas). Bounded broadcast:
/// a client that falls behind is dropped, the reader never waits.
async fn events(State(c): State<Codex>, Query(q): Query<EventsQ>) -> Response {
    if c.cfg().is_none() {
        return CxError::NotConfigured.into_response();
    }
    if let Some(t) = &q.thread {
        if !cx::is_thread_id(t) {
            return CxError::Bad("id de hilo inválido".into()).into_response();
        }
    }
    let rx = c.0.events.subscribe();
    let hello = SseEvent::default()
        .event("hello")
        .json_data(c.status_json(true))
        .unwrap_or_default();
    let filter = q.thread;
    let live = futures_util::stream::unfold(rx, move |mut rx| {
        let filter = filter.clone();
        async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        let pass = match &filter {
                            None => true,
                            // connection events go to every client
                            Some(f) => ev.thread.as_deref() == Some(f) || ev.thread.is_none(),
                        };
                        if pass {
                            let e = SseEvent::default()
                                .event(ev.kind.clone())
                                .id(ev.seq.to_string())
                                .json_data(&*ev)
                                .unwrap_or_default();
                            return Some((Ok::<_, Infallible>(e), rx));
                        }
                    }
                    Err(_) => return None,
                }
            }
        }
    });
    let stream = futures_util::stream::once(async move { Ok::<_, Infallible>(hello) }).chain(live);
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

pub fn router<S: Clone + Send + Sync + 'static>(c: Codex) -> Router<S> {
    Router::new()
        .route("/api/codex/status", get(status))
        .route("/api/codex/config", get(web_config))
        .route("/api/codex/connect", post(connect))
        .route("/api/codex/threads", get(threads).post(new_thread))
        .route("/api/codex/threads/{id}", get(thread_get))
        .route("/api/codex/threads/{id}/messages", get(messages))
        .route("/api/codex/threads/{id}/prompt", post(prompt))
        .route("/api/codex/threads/{id}/wait", post(wait))
        .route("/api/codex/threads/{id}/interrupt", post(interrupt))
        .route("/api/codex/threads/{id}/diff", get(diff))
        .route("/api/codex/threads/{id}/name", post(rename))
        .route("/api/codex/threads/{id}/archive", post(archive))
        .route("/api/codex/threads/{id}/focus", post(focus))
        .route("/api/codex/approvals", get(approvals))
        .route("/api/codex/approvals/{rid}", get(approval_get))
        .route("/api/codex/approvals/{rid}/reply", post(reply))
        .route("/api/codex/usage", get(usage))
        .route("/api/codex/overview", get(overview))
        .route("/api/codex/events", get(events))
        .with_state(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn fast() -> Timing {
        Timing {
            presence_poll: ms(40),
            backoff_unit: ms(20),
            healthy_after: Duration::from_secs(30),
            call_timeout: Duration::from_secs(3),
            connect_timeout: Duration::from_secs(2),
            cfg_poll: ms(40),
            rate_limits_ttl: Duration::from_secs(60),
        }
    }

    // ── fake enishi: presence from a file, every call logged ────────────────

    struct Env {
        dir: PathBuf,
    }

    const FAKE_ENISHI: &str = r#"#!/bin/sh
d="$(dirname "$0")"
echo "$*" >> "$d/calls.log"
if [ "$1" = status ]; then
  printf 'server x (enishi test)\nPEER  STATE  SINCE\n%s  %s  1s\n' "$3" "$(cat "$d/presence")"
fi
exit 0
"#;

    fn env(tag: &str) -> Env {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("hub-codex-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("enishi");
        std::fs::write(&bin, FAKE_ENISHI).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.join("presence"), "online").unwrap();
        // a fork in another test thread may briefly hold the write fd (ETXTBSY)
        for _ in 0..100 {
            let r = std::process::Command::new(&bin)
                .arg("probe")
                .stdout(std::process::Stdio::null())
                .status();
            if r.is_ok() {
                break;
            }
            std::thread::sleep(ms(20));
        }
        let _ = std::fs::remove_file(dir.join("calls.log"));
        Env { dir }
    }

    impl Env {
        fn presence(&self, s: &str) {
            std::fs::write(self.dir.join("presence"), s).unwrap();
        }
        fn calls(&self) -> String {
            std::fs::read_to_string(self.dir.join("calls.log")).unwrap_or_default()
        }
        fn cfg(&self, ws: &str) -> CodexCfg {
            let mut c: CodexCfg = serde_json::from_value(json!({})).unwrap();
            c.ws_url = ws.into();
            c.enishi_bin = self.dir.join("enishi").display().to_string();
            c.max_wait_secs = 10;
            c
        }
    }

    impl Drop for Env {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    // ── fake app-server (tokio-tungstenite) ──────────────────────────────────

    #[derive(Default)]
    struct FakeSt {
        received: Vec<Value>,
        loaded: Vec<String>,
        threads: u32,
        turns: u32,
        last_status: String,
        replay: Option<Value>,
        push: Option<mpsc::UnboundedSender<Value>>,
    }

    struct Fake {
        url: String,
        st: Arc<Mutex<FakeSt>>,
        conns: Arc<AtomicUsize>,
        kill: tokio::sync::watch::Sender<u32>,
    }

    fn tid(n: u32) -> String {
        format!("019a0000-0000-7000-8000-{n:012}")
    }

    async fn fake() -> Fake {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", l.local_addr().unwrap());
        let st: Arc<Mutex<FakeSt>> = Default::default();
        let conns = Arc::new(AtomicUsize::new(0));
        let (kill, _) = tokio::sync::watch::channel(0u32);
        let (st2, n2, k2) = (st.clone(), conns.clone(), kill.clone());
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                n2.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(fake_conn(s, st2.clone(), k2.subscribe()));
            }
        });
        Fake {
            url,
            st,
            conns,
            kill,
        }
    }

    impl Fake {
        fn push(&self, v: Value) {
            let tx = lock(&self.st).push.clone().unwrap();
            tx.send(v).unwrap();
        }
        /// params of every client message with that method
        fn received(&self, method: &str) -> Vec<Value> {
            lock(&self.st)
                .received
                .iter()
                .filter(|v| v["method"] == method)
                .map(|v| v["params"].clone())
                .collect()
        }
        /// client answers to server requests
        fn answers(&self) -> Vec<Value> {
            lock(&self.st)
                .received
                .iter()
                .filter(|v| v.get("method").is_none() && v.get("result").is_some())
                .cloned()
                .collect()
        }
        fn drop_conn(&self) {
            self.kill.send_modify(|n| *n += 1);
        }
    }

    async fn fake_conn(
        s: tokio::net::TcpStream,
        st: Arc<Mutex<FakeSt>>,
        mut kill: tokio::sync::watch::Receiver<u32>,
    ) {
        let Ok(ws) = tokio_tungstenite::accept_async(s).await else {
            return;
        };
        let (mut sink, mut src) = ws.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        lock(&st).push = Some(tx.clone());
        loop {
            tokio::select! {
                m = src.next() => match m {
                    Some(Ok(Message::Text(t))) => {
                        let v: Value = serde_json::from_str(t.as_str()).unwrap();
                        handle(&st, &tx, v);
                    }
                    Some(Ok(_)) => {}
                    _ => break,
                },
                Some(out) = rx.recv() => {
                    if sink.send(Message::text(out.to_string())).await.is_err() {
                        break;
                    }
                }
                _ = kill.changed() => break,
            }
        }
    }

    fn complete(st: &mut FakeSt, note: &dyn Fn(&str, Value), t: &str, turn: &str, status: &str) {
        if status == "completed" {
            let item = format!("a-{turn}");
            note(
                "item/started",
                json!({"threadId":t,"turnId":turn,"item":{"type":"agentMessage","id":item,"text":""}}),
            );
            for d in ["Hel", "lo"] {
                note(
                    "item/agentMessage/delta",
                    json!({"threadId":t,"turnId":turn,"itemId":item,"delta":d}),
                );
            }
            note(
                "item/completed",
                json!({"threadId":t,"turnId":turn,"item":{"type":"agentMessage","id":item,"text":"Hello"}}),
            );
            note(
                "turn/diff/updated",
                json!({"threadId":t,"turnId":turn,"diff":"diff --git a/a.txt b/a.txt\n+hola\ndiff --git a/.env b/.env\n+TOKEN=zzz\n"}),
            );
        }
        st.last_status = status.into();
        note(
            "turn/completed",
            json!({"threadId":t,"turn":{"id":turn,"status":status,"items":[]}}),
        );
        note(
            "thread/status/changed",
            json!({"threadId":t,"status":{"type":"idle"}}),
        );
    }

    fn handle(st: &Mutex<FakeSt>, tx: &mpsc::UnboundedSender<Value>, v: Value) {
        let mut s = lock(st);
        s.received.push(v.clone());
        let id = v.get("id").cloned();
        let p = v.get("params").cloned().unwrap_or(Value::Null);
        let reply = |r: Value| {
            let _ = tx.send(json!({"jsonrpc":"2.0","id":id,"result":r}));
        };
        let note = |m: &str, p: Value| {
            let _ = tx.send(json!({"jsonrpc":"2.0","method":m,"params":p}));
        };
        let Some(m) = v.get("method").and_then(Value::as_str) else {
            // our answer to a server request: the turn goes on and ends
            if let Some(r) = s.replay.take() {
                let t = r["params"]["threadId"].as_str().unwrap().to_string();
                let turn = r["params"]["turnId"].as_str().unwrap().to_string();
                complete(&mut s, &note, &t, &turn, "completed");
            }
            return;
        };
        match m {
            "initialize" => reply(json!({
                "userAgent": "fake-codex/0.0.1",
                "codexHome": "C:\\Users\\you\\.codex",
                "platformFamily": "windows",
                "platformOs": "windows",
            })),
            "initialized" => {}
            "thread/start" => {
                s.threads += 1;
                let t = tid(s.threads);
                s.loaded.push(t.clone());
                let th = json!({"id":t,"cwd":p["cwd"],"status":{"type":"idle"},"name":null,"preview":""});
                reply(json!({ "thread": th }));
                note("thread/started", json!({ "thread": th }));
            }
            "thread/name/set" => {
                reply(json!({}));
                note(
                    "thread/name/updated",
                    json!({"threadId":p["threadId"],"threadName":p["name"]}),
                );
            }
            "turn/start" => {
                s.turns += 1;
                let turn = format!("turn-{}", s.turns);
                let t = p["threadId"].as_str().unwrap().to_string();
                s.last_status = "inProgress".into();
                reply(json!({"turn":{"id":turn,"status":"inProgress","items":[]}}));
                note(
                    "thread/status/changed",
                    json!({"threadId":t,"status":{"type":"active","activeFlags":[]}}),
                );
                note(
                    "turn/started",
                    json!({"threadId":t,"turn":{"id":turn,"status":"inProgress","items":[]}}),
                );
                let text = p["input"][0]["text"].as_str().unwrap_or("");
                if text.contains("APPROVE") {
                    let req = json!({"jsonrpc":"2.0","id": 900 + s.turns,
                        "method":"item/commandExecution/requestApproval",
                        "params":{"threadId":t,"turnId":turn,"itemId":"cmd-1","command":"npm test","cwd":"C:\\p","reason":"run tests"}});
                    s.replay = Some(req.clone());
                    let _ = tx.send(req);
                    note(
                        "thread/status/changed",
                        json!({"threadId":t,"status":{"type":"active","activeFlags":["waitingOnApproval"]}}),
                    );
                } else if !text.contains("HOLD") {
                    complete(&mut s, &note, &t, &turn, "completed");
                }
            }
            "turn/steer" => reply(json!({ "turnId": p["expectedTurnId"] })),
            "turn/interrupt" => {
                reply(json!({}));
                let t = p["threadId"].as_str().unwrap().to_string();
                let turn = p["turnId"].as_str().unwrap().to_string();
                complete(&mut s, &note, &t, &turn, "interrupted");
            }
            "thread/loaded/list" => reply(json!({"data": s.loaded, "nextCursor": null})),
            "thread/resume" => {
                let t = p["threadId"].clone();
                let waiting = s
                    .replay
                    .as_ref()
                    .is_some_and(|r| r["params"]["threadId"] == t);
                let status = if waiting {
                    json!({"type":"active","activeFlags":["waitingOnApproval"]})
                } else {
                    json!({"type":"idle"})
                };
                reply(json!({"thread":{"id":t,"cwd":"C:\\p","status":status}}));
                if waiting {
                    let _ = tx.send(s.replay.clone().unwrap());
                }
            }
            "thread/list" => {
                let data: Vec<Value> = s
                    .loaded
                    .iter()
                    .map(|t| json!({"id":t,"name":"fake","preview":"hola","cwd":"C:\\p","status":{"type":"notLoaded"},"createdAt":1,"updatedAt":2}))
                    .collect();
                reply(json!({"data": data, "nextCursor": null}));
            }
            "thread/read" => reply(
                json!({"thread":{"id":p["threadId"],"name":"fake","cwd":"C:\\p","status":{"type":"idle"}}}),
            ),
            "thread/turns/list" => {
                let turn = format!("turn-{}", s.turns);
                reply(json!({"data":[{"id":turn,"status":s.last_status,"items":[
                    {"type":"userMessage","id":"u","content":[{"type":"text","text":"hello world"}]},
                    {"type":"agentMessage","id":"a","text":"Hello"}]}]}))
            }
            "account/rateLimits/read" => reply(json!({"rateLimits":{
                "primary":{"usedPercent":12.5,"windowDurationMins":300,"resetsAt":1},"planType":"plus"}})),
            "thread/archive" => reply(json!({})),
            _ => {
                let _ = tx.send(
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"unknown"}}),
                );
            }
        }
    }

    // ── helpers ──────────────────────────────────────────────────────────────

    async fn http(
        c: &Codex,
        method: &str,
        uri: &str,
        body: Option<Value>,
        action: bool,
    ) -> (u16, Value) {
        let mut b = Request::builder().method(method).uri(uri);
        if action {
            b = b.header("x-hub-action", "1");
        }
        let req = match body {
            Some(v) => b
                .header("content-type", "application/json")
                .body(Body::from(v.to_string())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let r = router::<()>(c.clone()).oneshot(req).await.unwrap();
        let st = r.status().as_u16();
        let bytes = axum::body::to_bytes(r.into_body(), usize::MAX)
            .await
            .unwrap();
        (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn until(f: impl Fn() -> bool, secs: u64) -> bool {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if f() {
                return true;
            }
            tokio::time::sleep(ms(20)).await;
        }
        f()
    }

    async fn up(e: &Env, f: &Fake) -> Codex {
        let c = Codex::start(Some(e.cfg(&f.url)), fast());
        assert!(
            until(|| c.state() == ConnState::Connected, 5).await,
            "never connected"
        );
        c
    }

    async fn approvals_of(c: &Codex) -> Vec<Value> {
        http(c, "GET", "/api/codex/approvals", None, false).await.1["approvals"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    // ── tests ────────────────────────────────────────────────────────────────

    /// Phase 4.4: `GET config` (aliases, defaults, presets), `project` alias on
    /// rows / detail / overview, and file-change approval detail with patches.
    #[tokio::test]
    async fn web_config_aliases_and_file_approval_detail() {
        // not configured → 200 configured:false, like every other route
        let off = Codex::new(None, fast());
        let (st, v) = http(&off, "GET", "/api/codex/config", None, false).await;
        assert_eq!((st, &v["configured"]), (200, &json!(false)));
        let (st, _) = http(&off, "GET", "/api/codex/approvals/r1", None, false).await;
        assert_eq!(st, 200);

        let e = env("cfg");
        let f = fake().await;
        let mut cfg = e.cfg(&f.url);
        cfg.projects.insert("p".into(), "C:\\p".into());
        cfg.projects.insert("other".into(), "D:\\other".into());
        cfg.presets = serde_json::from_value(json!([
            {"id": "fast", "label": "Rápido", "model": "model-a", "effort": "low"},
            {"id": "deep", "label": "A fondo", "effort": "high"}
        ]))
        .unwrap();
        let c = Codex::start(Some(cfg), fast());
        assert!(until(|| c.state() == ConnState::Connected, 5).await);

        let (st, v) = http(&c, "GET", "/api/codex/config", None, false).await;
        assert_eq!(st, 200);
        assert_eq!(
            v["projects"],
            json!([{"alias": "other", "path": "D:\\other"}, {"alias": "p", "path": "C:\\p"}])
        );
        assert_eq!(
            v["presets"][0],
            json!({"id": "fast", "label": "Rápido", "model": "model-a", "effort": "low"})
        );
        assert_eq!(v["presets"][1]["model"], Value::Null);
        assert_eq!(v["defaults"]["sandbox"], "workspace-write");
        assert_eq!(v["sandboxes"], json!(["workspace-write", "read-only"]));
        assert!(v.get("ws_url").is_none());

        // project alias on rows, detail and overview
        let (st, v) = http(
            &c,
            "POST",
            "/api/codex/threads",
            Some(json!({"project": "p", "prompt": "HOLD please"})),
            false,
        )
        .await;
        assert_eq!(st, 200, "{v}");
        let t = v["thread_id"].as_str().unwrap().to_string();
        let (_, v) = http(&c, "GET", "/api/codex/threads", None, false).await;
        assert_eq!(v["threads"][0]["project"], "p");
        let (_, v) = http(&c, "GET", &format!("/api/codex/threads/{t}"), None, false).await;
        assert_eq!(v["thread"]["project"], "p");
        let (_, v) = http(&c, "GET", "/api/codex/overview", None, false).await;
        assert_eq!(
            v["threads"][0],
            json!({"id": t, "state": "running", "project": "p"})
        );
        assert!(
            !v.to_string().contains("C:\\\\p"),
            "overview never carries paths: {v}"
        );

        // file change: item/started (changes with diffs) then the approval request
        f.push(json!({"jsonrpc":"2.0","method":"item/started","params":{"threadId":t,"turnId":"turn-1","item":{
            "type":"fileChange","id":"fc-1","status":"inProgress","changes":[
                {"path":"C:\\p\\src\\a.rs","kind":{"type":"update"},"diff":"@@ -1 +1,2 @@\n-old\n+new\n+more\n"},
                {"path":"C:\\p\\.env","kind":{"type":"add"},"diff":"TOKEN=zzz\n"}]}}}));
        f.push(
            json!({"jsonrpc":"2.0","id":"fc-req","method":"item/fileChange/requestApproval",
            "params":{"threadId":t,"turnId":"turn-1","itemId":"fc-1","reason":"write files"}}),
        );
        assert!(until(|| lock(&c.0.live).pending.contains_key("fc-req"), 5).await);
        let list = approvals_of(&c).await;
        assert_eq!(list[0]["files"], json!(["C:\\p\\src\\a.rs", "C:\\p\\.env"]));
        assert_eq!(
            list[0]["file_changes"][0],
            json!({"path":"C:\\p\\src\\a.rs","kind":"update","additions":2,"deletions":1,"redacted":false})
        );
        assert_eq!(list[0]["file_changes"][1]["redacted"], true);
        let text = serde_json::to_string(&list).unwrap();
        assert!(
            !text.contains("zzz") && !text.contains("+new"),
            "no patches in the list"
        );

        let (st, v) = http(&c, "GET", "/api/codex/approvals/fc-req", None, false).await;
        assert_eq!(st, 200, "{v}");
        assert_eq!(v["state"], "connected");
        assert_eq!(v["approval"]["kind"], "file_change");
        assert_eq!(v["approval"]["reason"], "write files");
        assert_eq!(v["files"][0]["patch"], "@@ -1 +1,2 @@\n-old\n+new\n+more\n");
        assert_eq!(v["files"][1]["additions"], 1);
        assert_eq!(
            v["files"][1]["patch"],
            "[contenido oculto: archivo de secretos]"
        );
        assert!(!v.to_string().contains("zzz"));
        let (st, v) = http(&c, "GET", "/api/codex/approvals/fc-req?max=1", None, false).await;
        assert_eq!(st, 200);
        assert_eq!(
            v["files"][0]["patch"], "@@ -1 +1,2 @@\n-old\n+new\n+more\n",
            "max floor 500"
        );
        let (st, v) = http(&c, "GET", "/api/codex/approvals/nope", None, false).await;
        assert_eq!((st, v["code"].as_str()), (404, Some("not_found")));
        let (st, _) = http(&c, "GET", "/api/codex/approvals/a%20b", None, false).await;
        assert_eq!(st, 400);
        // answering still works and removes it from the detail route
        let (st, _) = http(
            &c,
            "POST",
            "/api/codex/approvals/fc-req/reply",
            Some(json!({"decision": "decline"})),
            false,
        )
        .await;
        assert_eq!(st, 200);
        let (st, _) = http(&c, "GET", "/api/codex/approvals/fc-req", None, false).await;
        assert_eq!(st, 404);
    }

    #[tokio::test]
    async fn handshake_new_thread_wait_and_reads() {
        let e = env("flow");
        let f = fake().await;
        let c = up(&e, &f).await;
        let init = &f.received("initialize")[0];
        assert_eq!(init["clientInfo"]["name"], "hub_work");
        assert_eq!(init["clientInfo"]["title"], "hub-work");
        assert_eq!(init["clientInfo"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(init["capabilities"]["experimentalApi"], true);
        assert_eq!(f.received("initialized").len(), 1);

        let (st, v) = http(
            &c,
            "POST",
            "/api/codex/threads",
            Some(json!({"cwd":"C:\\p","prompt":"  hello world\nsecond line","wait":true,"timeout":5})),
            false,
        )
        .await;
        assert_eq!(st, 200, "{v}");
        assert_eq!(v["name"], "hello world");
        assert_eq!(v["wait"]["done"], true);
        assert_eq!(v["wait"]["turn"]["status"], "completed");
        assert_eq!(v["wait"]["message"], "Hello");
        let id = v["thread_id"].as_str().unwrap().to_string();
        let ts = &f.received("thread/start")[0];
        assert_eq!(
            (
                ts["sandbox"].as_str(),
                ts["serviceName"].as_str(),
                ts["approvalPolicy"].as_str()
            ),
            (
                Some("workspace-write"),
                Some("hub_work"),
                Some("on-request")
            )
        );
        assert_eq!(f.received("thread/name/set")[0]["name"], "hello world");
        let turn = &f.received("turn/start")[0];
        assert_eq!(
            turn["sandboxPolicy"],
            json!({"type":"workspaceWrite","writableRoots":["C:\\p"],"networkAccess":false})
        );
        assert_eq!(turn["approvalsReviewer"], "user");
        assert_eq!(turn["input"][0]["text"], "  hello world\nsecond line");

        let (st, v) = http(&c, "GET", &format!("/api/codex/threads/{id}"), None, false).await;
        assert_eq!(st, 200);
        assert_eq!(v["live"]["last_agent_message"], "Hello");
        assert_eq!(v["live"]["turn"]["status"], "completed");
        assert!(!v["events"].as_array().unwrap().is_empty());

        let (_, v) = http(
            &c,
            "GET",
            &format!("/api/codex/threads/{id}/messages?n=5"),
            None,
            false,
        )
        .await;
        assert_eq!(v["order"], "newest_first");
        assert_eq!(v["messages"][0]["type"], "turn");
        assert_eq!(
            v["messages"][1],
            json!({"type":"agent","id":"a","text":"Hello"})
        );

        let (_, v) = http(
            &c,
            "GET",
            &format!("/api/codex/threads/{id}/diff"),
            None,
            false,
        )
        .await;
        assert_eq!(v["source"], "live");
        assert_eq!(v["files"].as_array().unwrap().len(), 2);
        assert_eq!(v["files"][1]["redacted"], true);
        assert!(!v.to_string().contains("TOKEN=zzz"));

        let (_, v) = http(
            &c,
            "GET",
            "/api/codex/threads?cwd=C:%5Cp&limit=5",
            None,
            false,
        )
        .await;
        assert_eq!(v["threads"][0]["id"], id);
        assert_eq!(
            v["threads"][0]["status"], "idle",
            "live status wins over notLoaded"
        );
        assert_eq!(
            f.received("thread/list")[0],
            json!({"limit":5,"cwd":"C:\\p"})
        );

        let (_, v) = http(&c, "GET", "/api/codex/usage", None, false).await;
        assert_eq!(v["rate_limits"]["primary"]["usedPercent"], 12.5);
        assert_eq!(v["stale"], false);
        let (_, v) = http(&c, "GET", "/api/codex/overview", None, false).await;
        assert_eq!(
            v,
            json!({"configured":true,"state":"connected","threads":[],"approvals":[]})
        );
        let (_, v) = http(&c, "GET", "/api/codex/status", None, false).await;
        assert_eq!(v["state"], "connected");
        assert_eq!(v["server"]["userAgent"], "fake-codex/0.0.1");

        let (st, v) = http(
            &c,
            "POST",
            "/api/codex/threads",
            Some(json!({"cwd":"/home/x","prompt":"x"})),
            false,
        )
        .await;
        assert_eq!((st, v["code"].as_str()), (400, Some("bad_request")));
        let (st, _) = http(
            &c,
            "GET",
            "/api/codex/threads/not-a-uuid!/messages",
            None,
            false,
        )
        .await;
        assert_eq!(st, 400);
        // name + archive reach the server
        let (st, _) = http(
            &c,
            "POST",
            &format!("/api/codex/threads/{id}/name"),
            Some(json!({"name":"nuevo"})),
            false,
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(f.received("thread/name/set")[1]["name"], "nuevo");
        let (st, _) = http(
            &c,
            "POST",
            &format!("/api/codex/threads/{id}/archive"),
            None,
            false,
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(f.received("thread/archive").len(), 1);
    }

    #[tokio::test]
    async fn approvals_header_rule_and_resolution() {
        let e = env("appr");
        let f = fake().await;
        let c = up(&e, &f).await;
        let (_, v) = http(
            &c,
            "POST",
            "/api/codex/threads",
            Some(json!({"cwd":"C:\\p","prompt":"APPROVE run"})),
            false,
        )
        .await;
        let id = v["thread_id"].as_str().unwrap().to_string();
        let c2 = c.clone();
        assert!(until(move || lock(&c2.0.live).pending.len() == 1, 5).await);
        let a = approvals_of(&c).await;
        assert_eq!(a[0]["kind"], "command");
        assert_eq!(a[0]["command"], "npm test");
        assert_eq!(a[0]["thread_id"], id);
        let rid = a[0]["rid"].as_str().unwrap().to_string();
        let (_, ov) = http(&c, "GET", "/api/codex/overview", None, false).await;
        assert_eq!(ov["approvals"][0]["kind"], "command");
        // `project`: additive (4.4); no alias configured in this test
        assert_eq!(
            ov["threads"][0],
            json!({"id": id, "state": "waiting", "project": null})
        );
        let ovs = ov.to_string();
        assert!(
            !ovs.contains("npm test") && !ovs.contains("C:\\\\p") && !ovs.contains("run tests")
        );

        let uri = format!("/api/codex/approvals/{rid}/reply");
        let (st, v) = http(&c, "POST", &uri, Some(json!({"decision":"accept"})), false).await;
        assert_eq!((st, v["code"].as_str()), (400, Some("action_required")));
        let (st, _) = http(
            &c,
            "POST",
            &uri,
            Some(json!({"decision":"acceptForSession"})),
            false,
        )
        .await;
        assert_eq!(st, 400);
        assert_eq!(
            approvals_of(&c).await.len(),
            1,
            "refused replies leave it pending"
        );
        let (st, v) = http(&c, "POST", &uri, Some(json!({"decision":"accept"})), true).await;
        assert_eq!(st, 200, "{v}");
        assert!(approvals_of(&c).await.is_empty());
        let f2 = &f;
        assert!(until(|| !f2.answers().is_empty(), 5).await);
        assert_eq!(f.answers()[0]["id"], json!(rid.parse::<i64>().unwrap()));
        assert_eq!(f.answers()[0]["result"], json!({"decision":"accept"}));
        let (_, w) = http(
            &c,
            "POST",
            &format!("/api/codex/threads/{id}/wait?timeout=5"),
            None,
            false,
        )
        .await;
        assert_eq!(w["done"], true);

        // another client answers first → serverRequest/resolved removes it
        let (_, v) = http(
            &c,
            "POST",
            &format!("/api/codex/threads/{id}/prompt"),
            Some(json!({"text":"APPROVE again"})),
            false,
        )
        .await;
        assert_eq!(v["mode"], "start");
        let c2 = c.clone();
        assert!(until(move || lock(&c2.0.live).pending.len() == 1, 5).await);
        let rid2 = approvals_of(&c).await[0]["rid"]
            .as_str()
            .unwrap()
            .to_string();
        f.push(json!({"jsonrpc":"2.0","method":"serverRequest/resolved","params":{"threadId":id,"requestId":rid2.parse::<i64>().unwrap()}}));
        let c2 = c.clone();
        assert!(until(move || lock(&c2.0.live).pending.is_empty(), 5).await);
        let (st, v) = http(
            &c,
            "POST",
            &format!("/api/codex/approvals/{rid2}/reply"),
            Some(json!({"decision":"decline"})),
            false,
        )
        .await;
        assert_eq!((st, v["code"].as_str()), (404, Some("not_found")));

        // decline needs no header
        lock(&f.st).replay = None;
        let (_, v) = http(
            &c,
            "POST",
            &format!("/api/codex/threads/{id}/interrupt"),
            None,
            false,
        )
        .await;
        assert_eq!(v["interrupted"], true);
        http(
            &c,
            "POST",
            &format!("/api/codex/threads/{id}/wait?timeout=5"),
            None,
            false,
        )
        .await;
        http(
            &c,
            "POST",
            &format!("/api/codex/threads/{id}/prompt"),
            Some(json!({"text":"APPROVE third"})),
            false,
        )
        .await;
        let c2 = c.clone();
        assert!(until(move || lock(&c2.0.live).pending.len() == 1, 5).await);
        let rid3 = approvals_of(&c).await[0]["rid"]
            .as_str()
            .unwrap()
            .to_string();
        let (st, _) = http(
            &c,
            "POST",
            &format!("/api/codex/approvals/{rid3}/reply"),
            Some(json!({"decision":"decline"})),
            false,
        )
        .await;
        assert_eq!(st, 200);
        assert!(
            until(
                || f2
                    .answers()
                    .iter()
                    .any(|a| a["result"]["decision"] == "decline"),
                5
            )
            .await
        );
    }

    #[tokio::test]
    async fn reconnect_with_backoff_replays_pending() {
        let e = env("recon");
        let f = fake().await;
        let c = up(&e, &f).await;
        let (_, v) = http(
            &c,
            "POST",
            "/api/codex/threads",
            Some(json!({"cwd":"C:\\p","prompt":"APPROVE x"})),
            false,
        )
        .await;
        let id = v["thread_id"].as_str().unwrap().to_string();
        let c2 = c.clone();
        assert!(until(move || lock(&c2.0.live).pending.len() == 1, 5).await);
        let rid = approvals_of(&c).await[0]["rid"].clone();
        assert_eq!(f.received("thread/loaded/list").len(), 1);
        f.drop_conn();
        let c2 = c.clone();
        assert!(until(move || c2.state() != ConnState::Connected, 5).await);
        let fr = &f;
        let c2 = c.clone();
        assert!(
            until(
                move || c2.state() == ConnState::Connected && lock(&c2.0.live).pending.len() == 1,
                5
            )
            .await,
            "pending approval replayed after reconnect"
        );
        assert!(until(|| fr.conns.load(Ordering::SeqCst) == 2, 2).await);
        assert_eq!(f.received("initialize").len(), 2);
        assert_eq!(f.received("thread/loaded/list").len(), 2);
        assert!(f
            .received("thread/resume")
            .iter()
            .any(|p| p["threadId"] == id && p["excludeTurns"] == true));
        assert_eq!(approvals_of(&c).await[0]["rid"], rid);
    }

    #[tokio::test]
    async fn presence_offline_never_dials() {
        let e = env("off");
        e.presence("offline");
        let f = fake().await;
        let c = Codex::start(Some(e.cfg(&f.url)), fast());
        assert!(until(|| c.state() == ConnState::PcOffline, 5).await);
        tokio::time::sleep(ms(300)).await;
        assert_eq!(f.conns.load(Ordering::SeqCst), 0, "no dial while offline");
        assert!(e.calls().matches("status -d windows-home").count() >= 3);
        let (st, v) = http(&c, "POST", "/api/codex/connect", None, false).await;
        assert_eq!((st, v["state"].as_str()), (200, Some("pc_offline")));
        assert_eq!(
            f.conns.load(Ordering::SeqCst),
            0,
            "forced connect is presence-aware"
        );
        let (st, v) = http(&c, "GET", "/api/codex/threads", None, false).await;
        assert_eq!((st, v["code"].as_str()), (503, Some("pc_offline")));
        let (_, v) = http(&c, "GET", "/api/codex/usage", None, false).await;
        assert_eq!(v["stale"], true);
        e.presence("online");
        let (st, v) = http(&c, "POST", "/api/codex/connect", None, false).await;
        assert_eq!((st, v["state"].as_str()), (200, Some("connected")), "{v}");
        assert_eq!(f.conns.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn bridge_down_backs_off_and_config_reload() {
        let e = env("down");
        // the enishi forward accepts TCP and then resets when the far end is gone
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", l.local_addr().unwrap());
        let accepts = Arc::new(AtomicUsize::new(0));
        let a2 = accepts.clone();
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                a2.fetch_add(1, Ordering::SeqCst);
                drop(s);
            }
        });
        let c = Codex::start(Some(e.cfg(&url)), fast());
        tokio::time::sleep(ms(1000)).await;
        let (_, v) = http(&c, "GET", "/api/codex/status", None, false).await;
        assert_eq!(v["state"], "bridge_down");
        assert!(v["last_error"].as_str().is_some());
        // backoff 20, 40, 80, 160, 320, 640 ms → ~6 attempts in 1 s, not hundreds
        let n = accepts.load(Ordering::SeqCst);
        assert!((3..=9).contains(&n), "attempts in 1 s: {n}");
        // hot reload: section removed → not_configured
        c.set_cfg(None);
        assert!(until(|| c.state() == ConnState::NotConfigured, 5).await);
        let (st, v) = http(&c, "GET", "/api/codex/approvals", None, false).await;
        assert_eq!((st, v["error"].as_str()), (200, Some("not_configured")));
    }

    #[tokio::test]
    async fn steer_vs_start() {
        let e = env("steer");
        let f = fake().await;
        let c = up(&e, &f).await;
        let (_, v) = http(
            &c,
            "POST",
            "/api/codex/threads",
            Some(json!({"project":"none","prompt":"x"})),
            false,
        )
        .await;
        assert_eq!(v["code"], "bad_request", "unknown project alias");
        let (_, v) = http(
            &c,
            "POST",
            "/api/codex/threads",
            Some(json!({"cwd":"C:\\p","prompt":"HOLD this","name":"largo"})),
            false,
        )
        .await;
        let id = v["thread_id"].as_str().unwrap().to_string();
        let t1 = v["turn_id"].as_str().unwrap().to_string();
        let p = format!("/api/codex/threads/{id}/prompt");
        let (st, v) = http(&c, "POST", &p, Some(json!({"text":"more"})), false).await;
        assert_eq!((st, v["code"].as_str()), (409, Some("turn_active")));
        let (st, v) = http(
            &c,
            "POST",
            &p,
            Some(json!({"text":"more","steer":true})),
            false,
        )
        .await;
        assert_eq!(st, 200, "{v}");
        assert_eq!(
            (v["mode"].as_str(), v["turn_id"].as_str()),
            (Some("steer"), Some(t1.as_str()))
        );
        assert_eq!(f.received("turn/steer")[0]["expectedTurnId"], t1);
        assert_eq!(f.received("turn/start").len(), 1);
        let (_, v) = http(
            &c,
            "POST",
            &format!("/api/codex/threads/{id}/interrupt"),
            None,
            false,
        )
        .await;
        assert_eq!(v["turn_id"], t1);
        let (_, w) = http(
            &c,
            "POST",
            &format!("/api/codex/threads/{id}/wait?timeout=5"),
            None,
            false,
        )
        .await;
        assert_eq!(w["turn"]["status"], "interrupted");
        let (_, v) = http(
            &c,
            "POST",
            &p,
            Some(json!({"text":"again","steer":true,"wait":true,"timeout":5})),
            false,
        )
        .await;
        assert_eq!(
            v["mode"], "start",
            "steer without an active turn starts one"
        );
        assert_eq!(v["wait"]["done"], true);
        assert_eq!(f.received("turn/start").len(), 2);
        let (st, v) = http(
            &c,
            "POST",
            &format!("/api/codex/threads/{id}/interrupt"),
            None,
            false,
        )
        .await;
        assert_eq!((st, v["code"].as_str()), (409, Some("no_active_turn")));
        let (st, _) = http(
            &c,
            "POST",
            &p,
            Some(json!({"text":"x","sandbox":"danger-full-access"})),
            false,
        )
        .await;
        assert_eq!(st, 400);
    }

    #[tokio::test]
    async fn sse_streams_live_events() {
        let e = env("sse");
        let f = fake().await;
        let c = up(&e, &f).await;
        let req = Request::get("/api/codex/events")
            .body(Body::empty())
            .unwrap();
        let r = router::<()>(c.clone()).oneshot(req).await.unwrap();
        assert_eq!(r.status(), 200);
        assert!(r.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream"));
        let mut body = r.into_body().into_data_stream();
        let c2 = c.clone();
        tokio::spawn(async move {
            tokio::time::sleep(ms(100)).await;
            http(
                &c2,
                "POST",
                "/api/codex/threads",
                Some(json!({"cwd":"C:\\p","prompt":"hola"})),
                false,
            )
            .await;
        });
        let mut seen = String::new();
        let got = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(Ok(chunk)) = body.next().await {
                seen.push_str(&String::from_utf8_lossy(&chunk));
                if seen.contains("event: turn_completed") {
                    return true;
                }
            }
            false
        })
        .await;
        assert_eq!(got, Ok(true), "{seen}");
        assert!(seen.starts_with("event: hello"));
        assert!(seen.contains("event: agent_delta"));
        assert!(seen.contains("\"delta\":\"Hel\""));
        let (st, _) = http(&c, "GET", "/api/codex/events?thread=bad;id", None, false).await;
        assert_eq!(st, 400);
    }

    #[tokio::test]
    async fn not_configured_and_focus() {
        let c = Codex::new(None, fast());
        let (st, v) = http(&c, "GET", "/api/codex/status", None, false).await;
        assert_eq!((st, v["configured"].as_bool()), (200, Some(false)));
        for (m, u) in [
            ("GET", "/api/codex/approvals"),
            ("GET", "/api/codex/overview"),
            ("GET", "/api/codex/threads"),
            ("GET", "/api/codex/usage"),
            ("GET", "/api/codex/events"),
        ] {
            let (st, v) = http(&c, m, u, None, false).await;
            assert_eq!(
                (st, v["error"].as_str()),
                (200, Some("not_configured")),
                "{u}"
            );
        }
        let (st, v) = http(
            &c,
            "POST",
            "/api/codex/threads",
            Some(json!({"cwd":"C:\\p","prompt":"x"})),
            false,
        )
        .await;
        assert_eq!((st, v["error"].as_str()), (200, Some("not_configured")));

        let e = env("focus");
        let c = Codex::new(Some(e.cfg("ws://127.0.0.1:9")), fast());
        let id = tid(7);
        let u = format!("/api/codex/threads/{id}/focus");
        let (st, v) = http(&c, "POST", &u, None, false).await;
        assert_eq!((st, v["code"].as_str()), (400, Some("action_required")));
        let (st, _) = http(&c, "POST", "/api/codex/threads/abc'x/focus", None, true).await;
        assert_eq!(st, 400);
        let (st, v) = http(&c, "POST", &u, None, true).await;
        assert_eq!((st, v["focused"].as_bool()), (200, Some(true)), "{v}");
        assert!(e.calls().contains(&format!(
            "-d windows-home exec --raw --timeout 20 -- powershell -NoProfile -NonInteractive -Command Start-Process 'codex://threads/{id}'"
        )));
        // nothing to talk to: 503 with the state as code
        let (st, v) = http(&c, "GET", "/api/codex/threads", None, false).await;
        assert_eq!((st, v["code"].as_str()), (503, Some("connecting")));
    }

    fn notified(rx: &std::sync::mpsc::Receiver<crate::publisher::Msg>) -> usize {
        rx.try_iter()
            .filter(|m| matches!(m, crate::publisher::Msg::Notify("codex")))
            .count()
    }

    #[test]
    fn notify_only_on_context_relevant_events() {
        let c = Codex::new(None, fast());
        let (bus, rx) = ContextBus::new();
        c.set_bus(bus);
        for kind in NOTIFY_KINDS {
            c.test_broadcast(Event {
                seq: 1,
                at: 0,
                thread: None,
                kind: kind.to_string(),
                data: json!({}),
            });
            assert_eq!(notified(&rx), 1, "{kind}");
        }
        for kind in [
            "agent_delta",
            "command_output",
            "diff",
            "tokens",
            "item_completed",
            "rate_limits",
        ] {
            c.test_broadcast(Event {
                seq: 1,
                at: 0,
                thread: None,
                kind: kind.into(),
                data: json!({}),
            });
            assert_eq!(notified(&rx), 0, "{kind}");
        }
    }

    #[tokio::test]
    async fn live_context_follows_the_wire() {
        let e = env("ctx");
        let f = fake().await;
        let c = Codex::new(Some(e.cfg(&f.url)), fast());
        let (bus, rx) = ContextBus::new();
        c.set_bus(bus);
        // not connected yet: empty lists, stable `at`
        let (at0, v) = c.live_context();
        assert_eq!(v["approvals"], json!([]));
        assert_eq!(c.live_context().0, at0);
        c.spawn_supervisor();
        assert!(until(|| c.state() == ConnState::Connected, 5).await);
        assert!(notified(&rx) >= 1, "connection change notifies");
        let (_, v) = http(
            &c,
            "POST",
            "/api/codex/threads",
            Some(json!({"cwd":"C:\\p","prompt":"APPROVE run the whole test suite please"})),
            false,
        )
        .await;
        let id = v["thread_id"].as_str().unwrap().to_string();
        let c2 = c.clone();
        assert!(until(move || lock(&c2.0.live).pending.len() == 1, 5).await);
        let (at, v) = c.live_context();
        assert!(
            at.abs_diff(cx::now_ms() as u64 / 1000) <= 1,
            "fresh while pending"
        );
        assert_eq!(v["state"], "connected");
        let ap = &v["approvals"][0];
        assert_eq!(
            (ap["thread"].as_str(), ap["kind"].as_str()),
            (Some(id.as_str()), Some("command"))
        );
        assert_eq!(ap["name"], "APPROVE run the whole test suite please");
        assert_eq!(v["running"], json!([]), "waiting thread listed once");
        let text = v.to_string();
        assert!(
            !text.contains("npm test") && !text.contains("C:\\\\p"),
            "{text}"
        );
        assert!(notified(&rx) >= 1, "approval_requested notifies");
        let rid = ap["rid"].as_str().unwrap().to_string();
        let (st, _) = http(
            &c,
            "POST",
            &format!("/api/codex/approvals/{rid}/reply"),
            Some(json!({"decision":"accept"})),
            true,
        )
        .await;
        assert_eq!(st, 200);
        assert!(notified(&rx) >= 1, "approval_resolved notifies");
        http(
            &c,
            "POST",
            &format!("/api/codex/threads/{id}/wait?timeout=5"),
            None,
            false,
        )
        .await;
        let (_, v) = c.live_context();
        assert_eq!(v["approvals"], json!([]));
        assert_eq!(v["running"], json!([]));
    }
}
