//! Codex desktop app bridge (PERSONAL feature, `[codex]`, `/api/codex/*`).
//!
//! One shared Codex app-server on the Windows PC is used by the desktop app
//! and by hub-server (JSON-RPC over WebSocket, reached through an enishi
//! forward). This module is the synchronous, unit-tested half: config, the
//! live state rebuilt from the wire (threads, pending approvals, rate limits,
//! per-thread event ring), normalization of items/turns for the API and the
//! payloads we answer server requests with. The transport lives in
//! `hub-server` (`codex.rs`). Independent from projects/worktrees on purpose.
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

// ── config ──────────────────────────────────────────────────────────────────

/// `[codex]` (absent = feature off; every endpoint answers `not_configured`).
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CodexCfg {
    /// app-server WebSocket as seen from the server (the enishi forward)
    #[serde(default = "default_ws")]
    pub ws_url: String,
    /// enishi peer name of the PC (presence check + focus)
    #[serde(default = "default_device")]
    pub device: String,
    /// enishi binary (absolute or `~/…`: the hub-server unit has no PATH)
    #[serde(default = "default_enishi")]
    pub enishi_bin: String,
    /// defaults for threads/turns started by the hub
    #[serde(default = "default_sandbox")]
    pub sandbox: String,
    #[serde(default = "default_approval")]
    pub approval_policy: String,
    #[serde(default = "default_reviewer")]
    pub approvals_reviewer: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    /// personal project alias → absolute Windows path (`project=` in the API)
    #[serde(default)]
    pub projects: BTreeMap<String, String>,
    /// upper bound for every `wait` (seconds)
    #[serde(default = "default_wait")]
    pub max_wait_secs: u64,
    /// model/effort presets of the web's new-thread sheet (`[[codex.presets]]`).
    /// Private config only: model names never live in the public repo.
    #[serde(default)]
    pub presets: Vec<Preset>,
}

/// One `[[codex.presets]]` entry: a big touch target in the new-thread sheet.
/// `model`/`effort` absent = the `[codex]` default for that field.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
}

/// Max `[[codex.presets]]` entries.
pub const MAX_PRESETS: usize = 12;

fn valid_model(m: &str) -> bool {
    is_name(m, "-_./:", 80)
}

fn valid_effort(e: &str) -> bool {
    is_name(e, "", 16)
}

fn default_ws() -> String {
    "ws://127.0.0.1:4501".into()
}
fn default_device() -> String {
    "windows-home".into()
}
fn default_enishi() -> String {
    "~/.local/bin/enishi".into()
}
fn default_sandbox() -> String {
    "workspace-write".into()
}
fn default_approval() -> String {
    "on-request".into()
}
fn default_reviewer() -> String {
    "user".into()
}
fn default_wait() -> u64 {
    600
}

pub const SANDBOXES: &[&str] = &["workspace-write", "read-only"];
const APPROVALS: &[&str] = &["on-request", "untrusted", "on-failure", "never"];
const REVIEWERS: &[&str] = &["user", "auto_review"];

fn is_name(s: &str, extra: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

/// `X:\…` absolute Windows path without control or reserved characters.
pub fn is_win_abs(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 3
        && b.len() <= 260
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && b[2] == b'\\'
        && !p.chars().any(|c| c.is_control() || "\"<>|?*".contains(c))
        && !p[2..].contains(':')
}

impl CodexCfg {
    pub fn validate(&self) -> Result<()> {
        if !self.ws_url.starts_with("ws://") {
            bail!("codex: ws_url must be ws://host:port (the enishi forward; no TLS)");
        }
        if !is_name(&self.device, "-_.", 64) {
            bail!("codex: device must be [A-Za-z0-9._-]");
        }
        if self.enishi_bin.trim().is_empty() {
            bail!("codex: enishi_bin is empty");
        }
        if !SANDBOXES.contains(&self.sandbox.as_str()) {
            bail!("codex: sandbox must be one of {SANDBOXES:?}");
        }
        if !APPROVALS.contains(&self.approval_policy.as_str()) {
            bail!("codex: approval_policy must be one of {APPROVALS:?}");
        }
        if !REVIEWERS.contains(&self.approvals_reviewer.as_str()) {
            bail!("codex: approvals_reviewer must be one of {REVIEWERS:?}");
        }
        if let Some(m) = &self.model {
            if !valid_model(m) {
                bail!("codex: invalid model name");
            }
        }
        if let Some(e) = &self.effort {
            if !valid_effort(e) {
                bail!("codex: invalid effort");
            }
        }
        if self.presets.len() > MAX_PRESETS {
            bail!("codex: at most {MAX_PRESETS} presets");
        }
        let mut seen = std::collections::HashSet::new();
        for p in &self.presets {
            if !is_name(&p.id, "-_", 40) {
                bail!("codex: preset id '{}' must be [A-Za-z0-9_-] (≤ 40)", p.id);
            }
            if !seen.insert(p.id.as_str()) {
                bail!("codex: duplicate preset id '{}'", p.id);
            }
            let label = p.label.trim();
            if label.is_empty()
                || p.label.chars().count() > 40
                || p.label.chars().any(char::is_control)
            {
                bail!("codex: preset '{}' needs a label of 1-40 characters", p.id);
            }
            if p.model.as_deref().is_some_and(|m| !valid_model(m)) {
                bail!("codex: preset '{}' has an invalid model name", p.id);
            }
            if p.effort.as_deref().is_some_and(|e| !valid_effort(e)) {
                bail!("codex: preset '{}' has an invalid effort", p.id);
            }
        }
        for (k, v) in &self.projects {
            if !is_name(k, "-_", 40) {
                bail!("codex: project alias '{k}' must be [A-Za-z0-9_-]");
            }
            if !is_win_abs(v) {
                bail!("codex: project '{k}' must map to an absolute Windows path");
            }
        }
        if !(1..=3600).contains(&self.max_wait_secs) {
            bail!("codex: max_wait_secs must be 1..=3600");
        }
        Ok(())
    }

    /// `~/` expanded with `$HOME`.
    pub fn enishi_path(&self) -> String {
        match self.enishi_bin.strip_prefix("~/") {
            Some(rest) => format!("{}/{rest}", std::env::var("HOME").unwrap_or_default()),
            None => self.enishi_bin.clone(),
        }
    }

    /// Working directory from `project` (alias) or `cwd` (absolute Windows path).
    pub fn resolve_cwd(&self, cwd: Option<&str>, project: Option<&str>) -> Result<String> {
        match (
            project.filter(|p| !p.is_empty()),
            cwd.filter(|c| !c.is_empty()),
        ) {
            (Some(p), _) => match self.projects.get(p) {
                Some(path) => Ok(path.clone()),
                None => bail!("unknown codex project '{p}'"),
            },
            (None, Some(c)) if is_win_abs(c) => Ok(c.to_string()),
            (None, Some(_)) => bail!("cwd must be an absolute Windows path (C:\\...)"),
            (None, None) => bail!("cwd or project is required"),
        }
    }

    /// Project alias whose path contains `cwd` (equal, or a parent folder of it;
    /// case-insensitive, `/` = `\`; the longest path wins). `None` = outside
    /// every configured project.
    pub fn alias_for(&self, cwd: &str) -> Option<String> {
        let norm = |p: &str| p.replace('/', "\\").trim_end_matches('\\').to_lowercase();
        let c = norm(cwd);
        if c.is_empty() {
            return None;
        }
        self.projects
            .iter()
            .filter_map(|(alias, path)| {
                let p = norm(path);
                let inside = !p.is_empty()
                    && (c == p || (c.starts_with(&p) && c[p.len()..].starts_with('\\')));
                inside.then_some((p.len(), alias))
            })
            .max_by_key(|(len, _)| *len)
            .map(|(_, a)| a.clone())
    }

    /// `GET /api/codex/config`: what the web's new-thread sheet offers (aliases with
    /// their path as subtitle, defaults, sandboxes, presets). No connection data.
    pub fn web_config(&self) -> Value {
        json!({
            "configured": true,
            "projects": self.projects.iter().map(|(a, p)| json!({ "alias": a, "path": p })).collect::<Vec<_>>(),
            "defaults": { "model": self.model, "effort": self.effort, "sandbox": self.sandbox },
            "sandboxes": SANDBOXES,
            "presets": self.presets,
        })
    }

    /// Fields whose change requires a new connection.
    pub fn conn_key(&self) -> (String, String, String) {
        (
            self.ws_url.clone(),
            self.device.clone(),
            self.enishi_bin.clone(),
        )
    }
}

/// `turn/start` sandboxPolicy for a sandbox mode name.
pub fn sandbox_policy(sandbox: &str, cwd: Option<&str>) -> Value {
    if sandbox == "read-only" {
        json!({ "type": "readOnly" })
    } else {
        json!({
            "type": "workspaceWrite",
            "writableRoots": cwd.map(|c| vec![c.to_string()]).unwrap_or_default(),
            "networkAccess": false,
        })
    }
}

/// Codex thread ids are UUIDv7; accept the UUID charset only (they end up in
/// a PowerShell command line for "focus").
pub fn is_thread_id(s: &str) -> bool {
    (8..=64).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// Server request ids as they appear in URLs (`String` or integer ids).
pub fn is_request_key(s: &str) -> bool {
    is_name(s, "-_.:", 80)
}

/// JSON-RPC id (string or number) → map key / URL segment.
pub fn id_key(id: &Value) -> Option<String> {
    match id {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// `enishi status -d <dev>` → Some(online?) when the device row is present.
pub fn parse_presence(out: &str, device: &str) -> Option<bool> {
    out.lines().find_map(|l| {
        let mut w = l.split_whitespace();
        (w.next() == Some(device))
            .then(|| w.next())
            .flatten()
            .and_then(|st| match st {
                "online" => Some(true),
                "offline" => Some(false),
                _ => None,
            })
    })
}

/// Reconnect backoff: 1, 2, 4 … capped at 60 s (`failures` ≥ 1).
pub fn backoff_secs(failures: u32) -> u64 {
    if failures == 0 {
        return 0;
    }
    1u64.checked_shl(failures - 1).unwrap_or(u64::MAX).min(60)
}

/// Short default thread title from the prompt (the app shows the cwd otherwise).
pub fn default_name(prompt: &str) -> String {
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let words = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if words.is_empty() {
        return "hub-work".into();
    }
    let max = 48;
    if words.chars().count() <= max {
        words
    } else {
        let cut: String = words.chars().take(max - 1).collect();
        format!("{}…", cut.trim_end())
    }
}

/// Max chars of a thread name in the injected `codex.live` context (D6).
pub const CONTEXT_NAME_MAX: usize = 40;

/// One-line name for the injected context: whitespace and control characters
/// collapsed to single spaces, at most `max` chars (char-safe, `…` when cut).
pub fn short_name(s: &str, max: usize) -> String {
    let flat = s
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let cut: String = flat.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

pub fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… [+{} bytes]", &s[..end], s.len() - end)
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ── connection state ────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConnState {
    NotConfigured,
    PcOffline,
    Connecting,
    Connected,
    BridgeDown,
}

impl ConnState {
    pub fn as_str(self) -> &'static str {
        match self {
            ConnState::NotConfigured => "not_configured",
            ConnState::PcOffline => "pc_offline",
            ConnState::Connecting => "connecting",
            ConnState::Connected => "connected",
            ConnState::BridgeDown => "bridge_down",
        }
    }
}

// ── decisions ───────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Decision {
    Accept,
    AcceptForSession,
    Decline,
    Cancel,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Decision::Accept => "accept",
            Decision::AcceptForSession => "acceptForSession",
            Decision::Decline => "decline",
            Decision::Cancel => "cancel",
        }
    }
    /// accept* = human action (`X-Hub-Action: 1`)
    pub fn is_accept(self) -> bool {
        matches!(self, Decision::Accept | Decision::AcceptForSession)
    }
}

// ── pending approvals ───────────────────────────────────────────────────────

/// A server→client request waiting for an answer (approval, elicitation, input).
#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct Pending {
    /// request id as text (URL key)
    pub rid: String,
    /// original JSON-RPC id (echoed back verbatim)
    #[serde(skip)]
    pub id: Value,
    pub method: String,
    /// command | file_change | permissions | elicitation | user_input | other
    pub kind: String,
    pub thread_id: String,
    pub turn_id: Option<String>,
    pub item_id: Option<String>,
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub reason: Option<String>,
    pub grant_root: Option<String>,
    /// files of the fileChange item (when its `item/started` was seen)
    pub files: Vec<String>,
    /// same files with kind and +/- counts (`GET approvals/{rid}` adds the patches)
    pub file_changes: Vec<FileChange>,
    /// decisions the client may send (empty = the kind's defaults)
    pub available_decisions: Vec<String>,
    pub received_at: i64,
    /// requested permission profile (echoed back on accept)
    #[serde(skip)]
    pub permissions: Option<Value>,
}

fn kind_of(method: &str) -> &'static str {
    match method {
        "item/commandExecution/requestApproval" => "command",
        "item/fileChange/requestApproval" => "file_change",
        "item/permissions/requestApproval" => "permissions",
        "mcpServer/elicitation/request" => "elicitation",
        "item/tool/requestUserInput" => "user_input",
        _ => "other",
    }
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

impl Pending {
    pub fn from_request(id: &Value, method: &str, p: &Value) -> Option<Pending> {
        let rid = id_key(id)?;
        let kind = kind_of(method).to_string();
        let avail = p
            .get("availableDecisions")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|d| match d {
                        Value::String(s) => Some(s.clone()),
                        Value::Object(o) => o.keys().next().cloned(),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Pending {
            rid,
            id: id.clone(),
            method: method.to_string(),
            thread_id: s(p, "threadId").unwrap_or_default(),
            turn_id: s(p, "turnId"),
            item_id: s(p, "itemId"),
            command: s(p, "command").map(|c| clip(&c, 2000)),
            cwd: s(p, "cwd"),
            reason: s(p, "reason")
                .or_else(|| s(p, "message"))
                .map(|r| clip(&r, 1000)),
            grant_root: s(p, "grantRoot"),
            files: vec![],
            file_changes: vec![],
            available_decisions: avail,
            received_at: now_ms(),
            permissions: p.get("permissions").cloned(),
            kind,
        })
    }

    /// JSON-RPC `result` for our answer. Commands/file changes take
    /// `{decision}`; permissions grant the requested profile (or nothing);
    /// elicitations and user-input requests can only be declined/cancelled
    /// from the hub (answer those in the app).
    pub fn reply_result(&self, d: Decision) -> Result<Value> {
        match self.kind.as_str() {
            "command" | "file_change" => {
                if !self.available_decisions.is_empty()
                    && !self.available_decisions.iter().any(|a| a == d.as_str())
                {
                    bail!(
                        "decision '{}' not offered for this request ({})",
                        d.as_str(),
                        self.available_decisions.join(", ")
                    );
                }
                Ok(json!({ "decision": d.as_str() }))
            }
            "permissions" => Ok(match d {
                Decision::Accept | Decision::AcceptForSession => json!({
                    "permissions": self.permissions.clone().unwrap_or_else(|| json!({})),
                    "scope": if d == Decision::Accept { "turn" } else { "session" },
                }),
                _ => json!({ "permissions": {}, "scope": "turn" }),
            }),
            "elicitation" => match d {
                Decision::Decline | Decision::Cancel => {
                    Ok(json!({ "action": d.as_str(), "content": null }))
                }
                _ => bail!(
                    "MCP elicitations can only be declined from the hub; answer in the Codex app"
                ),
            },
            "user_input" => match d {
                Decision::Decline | Decision::Cancel => Ok(json!({ "answers": {} })),
                _ => bail!("questions can only be dismissed from the hub; answer in the Codex app"),
            },
            _ => bail!(
                "unsupported request '{}': answer in the Codex app",
                self.method
            ),
        }
    }
}

// ── live state ──────────────────────────────────────────────────────────────

pub const RING: usize = 300;
const MAX_THREADS: usize = 200;
const MAX_MSG: usize = 64 * 1024;

/// Normalized live event (SSE + per-thread ring).
#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct Event {
    pub seq: u64,
    pub at: i64,
    pub thread: Option<String>,
    pub kind: String,
    pub data: Value,
}

#[derive(Debug, Serialize, Clone, Default, PartialEq)]
pub struct TurnInfo {
    pub id: String,
    /// inProgress | completed | interrupted | failed
    pub status: String,
    pub error: Option<String>,
}

impl TurnInfo {
    pub fn active(&self) -> bool {
        self.status == "inProgress"
    }
}

#[derive(Debug, Serialize, Clone, Default)]
pub struct ThreadLive {
    pub id: String,
    pub name: Option<String>,
    pub cwd: Option<String>,
    /// idle | active | notLoaded | systemError
    pub status: String,
    pub active_flags: Vec<String>,
    pub turn: Option<TurnInfo>,
    /// latest `turn/diff/updated` (turn id, unified diff)
    #[serde(skip)]
    pub diff: Option<(String, String)>,
    pub token_usage: Option<Value>,
    /// text of the latest agent message (deltas aggregated)
    pub last_agent_message: String,
    pub updated_at: i64,
    /// (turn id, ms when it was first seen in progress): age of a running turn
    #[serde(skip)]
    pub turn_seen: Option<(String, i64)>,
    #[serde(skip)]
    agent_item: Option<String>,
    #[serde(skip)]
    file_items: VecDeque<(String, Vec<FileChange>)>,
    #[serde(skip)]
    pub events: VecDeque<Event>,
}

impl ThreadLive {
    pub fn summary(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "cwd": self.cwd,
            "status": self.status,
            "active_flags": self.active_flags,
            "turn": self.turn,
            "has_diff": self.diff.is_some(),
            "token_usage": self.token_usage,
            "last_agent_message": clip(&self.last_agent_message, 4000),
            "updated_at": self.updated_at,
        })
    }
}

/// Everything learned from the wire. Owned by hub-server behind a std Mutex
/// that is never held across an await.
#[derive(Debug, Default)]
pub struct Live {
    pub threads: HashMap<String, ThreadLive>,
    pub pending: HashMap<String, Pending>,
    pub rate_limits: Option<Value>,
    pub rate_limits_at: Option<Instant>,
    pub rate_limits_ms: Option<i64>,
    pub server: Option<Value>,
    seq: u64,
}

fn status_of(v: &Value) -> (String, Vec<String>) {
    let ty = v
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let flags = v
        .get("activeFlags")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|f| f.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    (ty, flags)
}

fn turn_info(t: &Value) -> Option<TurnInfo> {
    Some(TurnInfo {
        id: s(t, "id")?,
        status: s(t, "status").unwrap_or_else(|| "inProgress".into()),
        error: t
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .map(|m| clip(m, 2000)),
    })
}

impl Live {
    fn next_event(&mut self, thread: Option<&str>, kind: &str, data: Value) -> Event {
        self.seq += 1;
        Event {
            seq: self.seq,
            at: now_ms(),
            thread: thread.map(str::to_string),
            kind: kind.to_string(),
            data,
        }
    }

    pub fn thread_mut(&mut self, id: &str) -> &mut ThreadLive {
        if !self.threads.contains_key(id) && self.threads.len() >= MAX_THREADS {
            // forget the least recently updated idle thread
            if let Some(old) = self
                .threads
                .values()
                .filter(|t| t.status != "active")
                .min_by_key(|t| t.updated_at)
                .map(|t| t.id.clone())
            {
                self.threads.remove(&old);
            }
        }
        let t = self
            .threads
            .entry(id.to_string())
            .or_insert_with(|| ThreadLive {
                id: id.to_string(),
                status: "unknown".into(),
                ..Default::default()
            });
        t.updated_at = now_ms();
        t
    }

    /// Thread object (`thread/start`, `thread/resume`, `thread/started`).
    pub fn upsert_thread(&mut self, th: &Value) {
        let Some(id) = s(th, "id") else { return };
        let t = self.thread_mut(&id);
        if let Some(n) = s(th, "name") {
            t.name = Some(n);
        }
        if let Some(c) = s(th, "cwd") {
            t.cwd = Some(c);
        }
        if let Some(st) = th.get("status") {
            (t.status, t.active_flags) = status_of(st);
        }
        if let Some(last) = th
            .get("turns")
            .and_then(Value::as_array)
            .and_then(|a| a.last())
        {
            t.turn = turn_info(last);
        }
    }

    /// Connection lost / new connection: requests of the old connection are
    /// void (the server replays live ones on `thread/resume`).
    pub fn reset_pending(&mut self) -> usize {
        let n = self.pending.len();
        self.pending.clear();
        n
    }

    fn push_ring(&mut self, ev: &Event) {
        if let Some(id) = &ev.thread {
            if let Some(t) = self.threads.get_mut(id) {
                t.events.push_back(ev.clone());
                while t.events.len() > RING {
                    t.events.pop_front();
                }
            }
        }
    }

    /// Server→client request. Returns the event to broadcast.
    pub fn add_request(&mut self, id: &Value, method: &str, p: &Value) -> Option<Event> {
        let mut pend = Pending::from_request(id, method, p)?;
        if let (Some(item), Some(t)) = (&pend.item_id, self.threads.get(&pend.thread_id)) {
            if let Some((_, changes)) = t.file_items.iter().find(|(i, _)| i == item) {
                pend.set_changes(changes);
            }
        }
        let thread = pend.thread_id.clone();
        let data = json!({ "rid": pend.rid, "kind": pend.kind, "method": method });
        self.pending.insert(pend.rid.clone(), pend);
        if !thread.is_empty() {
            self.thread_mut(&thread);
        }
        let ev = self.next_event(
            Some(&thread).filter(|t| !t.is_empty()).map(|t| t.as_str()),
            "approval_requested",
            data,
        );
        self.push_ring(&ev);
        Some(ev)
    }

    /// Our own reply went out (or another client answered).
    pub fn resolve(&mut self, rid: &str, by: &str) -> Option<Event> {
        let p = self.pending.remove(rid)?;
        let thread = Some(p.thread_id.as_str()).filter(|t| !t.is_empty());
        let ev = self.next_event(
            thread,
            "approval_resolved",
            json!({ "rid": rid, "kind": p.kind, "by": by }),
        );
        self.push_ring(&ev);
        Some(ev)
    }

    pub fn pending_list(&self) -> Vec<Pending> {
        let mut v: Vec<Pending> = self.pending.values().cloned().collect();
        v.sort_by(|a, b| a.received_at.cmp(&b.received_at).then(a.rid.cmp(&b.rid)));
        v
    }

    pub fn active_threads(&self) -> usize {
        self.threads
            .values()
            .filter(|t| t.status == "active")
            .count()
    }

    pub fn set_rate_limits(&mut self, v: Value) {
        self.rate_limits = Some(v);
        self.rate_limits_at = Some(Instant::now());
        self.rate_limits_ms = Some(now_ms());
    }

    /// Notification → state update + normalized event (None = not forwarded).
    /// Deltas are aggregated into the live agent message and forwarded to SSE
    /// but never stored in the ring.
    pub fn apply(&mut self, method: &str, p: &Value) -> Option<Event> {
        let tid = s(p, "threadId");
        let (kind, data, ring) = match method {
            "thread/started" => {
                let th = p.get("thread")?;
                self.upsert_thread(th);
                let id = s(th, "id")?;
                return Some(self.ring_event(&id, "thread_started", json!({})));
            }
            "thread/status/changed" => {
                let tid = tid.clone()?;
                let (st, flags) = status_of(p.get("status")?);
                let t = self.thread_mut(&tid);
                t.status = st.clone();
                t.active_flags = flags.clone();
                (
                    "status",
                    json!({ "status": st, "active_flags": flags }),
                    true,
                )
            }
            "thread/name/updated" => {
                let tid = tid.clone()?;
                let n = s(p, "threadName").or_else(|| s(p, "name"));
                self.thread_mut(&tid).name = n.clone();
                ("name", json!({ "name": n }), true)
            }
            "thread/archived" | "thread/closed" | "thread/deleted" => {
                let tid = tid.clone()?;
                let k = method.trim_start_matches("thread/");
                let t = self.thread_mut(&tid);
                if k != "archived" {
                    t.status = "notLoaded".into();
                }
                ("thread", json!({ "event": k }), true)
            }
            "thread/tokenUsage/updated" => {
                let tid = tid.clone()?;
                let u = p.get("tokenUsage").cloned().unwrap_or(Value::Null);
                self.thread_mut(&tid).token_usage = Some(u.clone());
                ("tokens", u, false)
            }
            "turn/started" => {
                let tid = tid.clone()?;
                let ti = turn_info(p.get("turn")?)?;
                let t = self.thread_mut(&tid);
                t.turn = Some(TurnInfo {
                    status: "inProgress".into(),
                    ..ti.clone()
                });
                t.last_agent_message.clear();
                t.agent_item = None;
                t.turn_seen = Some((ti.id.clone(), now_ms()));
                ("turn_started", json!({ "turn": ti.id }), true)
            }
            "turn/completed" => {
                let tid = tid.clone()?;
                let ti = turn_info(p.get("turn")?)?;
                let t = self.thread_mut(&tid);
                // the final agent message may only exist in the turn items
                if let Some(items) = p
                    .get("turn")
                    .and_then(|t| t.get("items"))
                    .and_then(Value::as_array)
                {
                    if let Some(text) = items
                        .iter()
                        .rev()
                        .find(|i| i.get("type").and_then(Value::as_str) == Some("agentMessage"))
                        .and_then(|i| s(i, "text"))
                    {
                        t.last_agent_message = clip(&text, MAX_MSG);
                    }
                }
                t.turn = Some(ti.clone());
                (
                    "turn_completed",
                    json!({ "turn": ti.id, "status": ti.status, "error": ti.error }),
                    true,
                )
            }
            "turn/diff/updated" => {
                let tid = tid.clone()?;
                let turn = s(p, "turnId").unwrap_or_default();
                let diff = s(p, "diff").unwrap_or_default();
                self.thread_mut(&tid).diff = Some((turn.clone(), diff));
                ("diff", json!({ "turn": turn }), false)
            }
            "item/started" | "item/completed" => {
                let tid = tid.clone()?;
                let item = p.get("item")?;
                let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
                let iid = s(item, "id").unwrap_or_default();
                let t = self.thread_mut(&tid);
                if ty == "fileChange" {
                    let changes = file_changes(item);
                    t.file_items.retain(|(i, _)| *i != iid);
                    t.file_items.push_back((iid.clone(), changes.clone()));
                    while t.file_items.len() > FILE_ITEMS {
                        t.file_items.pop_front();
                    }
                    for pend in self.pending.values_mut() {
                        if pend.item_id.as_deref() == Some(&iid) && pend.files.is_empty() {
                            pend.set_changes(&changes);
                        }
                    }
                }
                let t = self.thread_mut(&tid);
                if ty == "agentMessage" {
                    if method == "item/started" {
                        t.agent_item = Some(iid.clone());
                        t.last_agent_message.clear();
                    } else if let Some(text) = s(item, "text") {
                        t.last_agent_message = clip(&text, MAX_MSG);
                    }
                }
                let k = if method == "item/started" {
                    "item_started"
                } else {
                    "item_completed"
                };
                // the ring keeps completed items only (started = SSE only)
                (k, norm_item(item, 2000), method == "item/completed")
            }
            "item/agentMessage/delta" => {
                let tid = tid.clone()?;
                let d = s(p, "delta").unwrap_or_default();
                let iid = s(p, "itemId");
                let t = self.thread_mut(&tid);
                if t.agent_item != iid {
                    t.agent_item = iid.clone();
                    t.last_agent_message.clear();
                }
                if t.last_agent_message.len() < MAX_MSG {
                    t.last_agent_message.push_str(&d);
                }
                ("agent_delta", json!({ "item": iid, "delta": d }), false)
            }
            "item/commandExecution/outputDelta" => {
                let tid = tid.clone()?;
                let d = s(p, "delta").unwrap_or_default();
                self.thread_mut(&tid);
                (
                    "command_output",
                    json!({ "item": s(p, "itemId"), "delta": clip(&d, 4096) }),
                    false,
                )
            }
            "serverRequest/resolved" => {
                let rid = p.get("requestId").and_then(id_key)?;
                return self.resolve(&rid, "other_client");
            }
            "account/rateLimits/updated" => {
                let rl = p.get("rateLimits").cloned().unwrap_or(Value::Null);
                self.set_rate_limits(json!({ "rateLimits": rl }));
                return Some(self.next_event(None, "rate_limits", json!({})));
            }
            "error" => {
                let msg = p
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .map(|m| clip(m, 1000));
                ("error", json!({ "message": msg }), true)
            }
            "warning" => {
                let msg = s(p, "message").map(|m| clip(&m, 1000));
                ("warning", json!({ "message": msg }), tid.is_some())
            }
            _ => return None,
        };
        let ev = self.next_event(tid.as_deref(), kind, data);
        if ring {
            self.push_ring(&ev);
        }
        Some(ev)
    }

    fn ring_event(&mut self, tid: &str, kind: &str, data: Value) -> Event {
        let ev = self.next_event(Some(tid), kind, data);
        self.push_ring(&ev);
        ev
    }

    /// Connection-level event (state transitions) for SSE.
    pub fn conn_event(&mut self, state: ConnState, error: Option<&str>) -> Event {
        self.next_event(
            None,
            "connection",
            json!({ "state": state.as_str(), "error": error }),
        )
    }

    /// `codex.live` context data (docs/architecture.md §4.1, D6): pending approvals and
    /// running turns as ids, kind, thread name (≤ [`CONTEXT_NAME_MAX`] chars) and age —
    /// never prompts, paths, commands or diffs. Not connected → both lists empty
    /// (nothing live can be trusted). A thread waiting on an approval is listed only
    /// under `approvals`. `&mut`: the age of a turn whose `turn/started` was missed
    /// counts from the first time it is seen here.
    pub fn context(&mut self, state: ConnState, now: i64) -> Value {
        let age = |ms: i64| ((now - ms).max(0) / 1000) as u64;
        if state != ConnState::Connected {
            return json!({ "state": state.as_str(), "approvals": [], "running": [] });
        }
        let name_of = |t: Option<&ThreadLive>| {
            t.and_then(|t| t.name.as_deref())
                .map(|n| short_name(n, CONTEXT_NAME_MAX))
                .filter(|n| !n.is_empty())
        };
        let approvals: Vec<Value> = self
            .pending_list()
            .iter()
            .map(|p| {
                json!({
                    "rid": p.rid,
                    "thread": p.thread_id,
                    "name": name_of(self.threads.get(&p.thread_id)),
                    "kind": p.kind,
                    "age_s": age(p.received_at),
                })
            })
            .collect();
        let waiting: std::collections::HashSet<&str> = self
            .pending
            .values()
            .map(|p| p.thread_id.as_str())
            .collect();
        let mut running: Vec<(i64, String)> = vec![];
        for t in self.threads.values_mut() {
            let turn = t
                .turn
                .as_ref()
                .filter(|ti| ti.active())
                .map(|ti| ti.id.clone());
            if (turn.is_none() && t.status != "active") || waiting.contains(t.id.as_str()) {
                continue;
            }
            let key = turn.unwrap_or_default();
            if t.turn_seen.as_ref().is_none_or(|(id, _)| *id != key) {
                t.turn_seen = Some((key, now));
            }
            let since = t.turn_seen.as_ref().map_or(now, |(_, at)| *at);
            running.push((since, t.id.clone()));
        }
        running.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        let running: Vec<Value> = running
            .into_iter()
            .map(|(since, id)| {
                json!({ "thread": id, "name": name_of(self.threads.get(&id)), "age_s": age(since) })
            })
            .collect();
        json!({ "state": state.as_str(), "approvals": approvals, "running": running })
    }

    /// Island/web overview: ids, states and kinds only — never titles,
    /// prompts, paths or commands.
    pub fn overview(&self) -> Value {
        let mut threads: Vec<Value> = self
            .threads
            .values()
            .filter(|t| t.status == "active" || self.pending.values().any(|p| p.thread_id == t.id))
            .map(|t| {
                let waiting = t.active_flags.iter().any(|f| f.starts_with("waitingOn"))
                    || self.pending.values().any(|p| p.thread_id == t.id);
                json!({ "id": t.id, "state": if waiting { "waiting" } else { "running" } })
            })
            .collect();
        threads.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        let approvals: Vec<Value> = self
            .pending_list()
            .iter()
            .map(|p| {
                json!({
                    "id": p.rid,
                    "thread": p.thread_id,
                    "kind": p.kind,
                    "received_at": p.received_at,
                })
            })
            .collect();
        json!({ "threads": threads, "approvals": approvals })
    }
}

// ── normalization ───────────────────────────────────────────────────────────

/// fileChange items remembered per thread (their files fill approvals that
/// arrive after `item/started`).
const FILE_ITEMS: usize = 50;
/// Proposed patch kept per file of a fileChange item (the counts come from the
/// full text before clipping).
const PATCH_KEEP: usize = 64 * 1024;

/// One file of a fileChange item: path, kind (`add` | `update` | `delete` | …)
/// and +/- counts. The proposed patch is kept for `GET approvals/{rid}` only
/// (never in lists, events or the injected context).
#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct FileChange {
    pub path: String,
    pub kind: Option<String>,
    pub additions: usize,
    pub deletions: usize,
    /// secret file (`.env*`, `.npmrc`, keys): its patch is never shown
    pub redacted: bool,
    #[serde(skip)]
    pub patch: String,
}

/// +/- of one change. A unified diff counts its `+`/`-` lines; a plain body
/// (no hunk header: what an `add`/`delete` may carry) counts as all added /
/// all deleted lines.
fn change_counts(kind: Option<&str>, diff: &str) -> (usize, usize) {
    let hunks = diff.lines().any(|l| l.starts_with("@@"));
    let n = diff.lines().count();
    match kind {
        Some("add") if !hunks => (n, 0),
        Some("delete") if !hunks => (0, n),
        _ => count_lines(diff),
    }
}

fn file_changes(item: &Value) -> Vec<FileChange> {
    item.get("changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let path = s(c, "path")?;
            let kind = c.get("kind").and_then(|k| match k {
                Value::String(s) => Some(s.clone()),
                other => other
                    .get("type")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
            let diff = s(c, "diff").unwrap_or_default();
            let (additions, deletions) = change_counts(kind.as_deref(), &diff);
            let redacted = crate::opencode::is_secret(&path.replace('\\', "/"));
            Some(FileChange {
                patch: if redacted {
                    String::new()
                } else {
                    clip(&diff, PATCH_KEEP)
                },
                path,
                kind,
                additions,
                deletions,
                redacted,
            })
        })
        .collect()
}

impl Pending {
    fn set_changes(&mut self, changes: &[FileChange]) {
        self.files = changes.iter().map(|c| c.path.clone()).collect();
        self.file_changes = changes.to_vec();
    }

    /// `GET approvals/{rid}`: the request plus, for file changes, every file with
    /// its proposed patch — secret files replaced by the lock note, the rest
    /// clipped to `max` bytes (the same rules as the thread diff).
    pub fn detail(&self, max: usize) -> Value {
        let files: Vec<Value> = self
            .file_changes
            .iter()
            .map(|f| {
                json!({
                    "path": f.path,
                    "kind": f.kind,
                    "additions": f.additions,
                    "deletions": f.deletions,
                    "redacted": f.redacted,
                    "patch": if f.redacted { SECRET_NOTE.to_string() } else { clip(&f.patch, max) },
                })
            })
            .collect();
        json!({ "approval": self, "files": files })
    }
}

fn text_of_content(v: Option<&Value>) -> String {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|c| match c.get("type").and_then(Value::as_str) {
                    Some("text") => s(c, "text"),
                    Some(other) => Some(format!("[{other}]")),
                    None => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn strings_joined(v: Option<&Value>) -> String {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// One thread item → compact API shape (long outputs clipped to `max`).
pub fn norm_item(item: &Value, max: usize) -> Value {
    let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
    let id = s(item, "id");
    match ty {
        "userMessage" => json!({
            "type": "user", "id": id,
            "text": clip(&text_of_content(item.get("content")), max),
        }),
        "agentMessage" => json!({
            "type": "agent", "id": id,
            "text": clip(&s(item, "text").unwrap_or_default(), max),
        }),
        "reasoning" => json!({
            "type": "reasoning", "id": id,
            "summary": clip(&strings_joined(item.get("summary")), max),
        }),
        "plan" => json!({
            "type": "plan", "id": id,
            "text": clip(&s(item, "text").unwrap_or_default(), max),
        }),
        "commandExecution" => json!({
            "type": "command", "id": id,
            "command": s(item, "command").map(|c| clip(&c, max)),
            "cwd": s(item, "cwd"),
            "status": s(item, "status"),
            "exit_code": item.get("exitCode").cloned().unwrap_or(Value::Null),
            "duration_ms": item.get("durationMs").cloned().unwrap_or(Value::Null),
            "output": s(item, "aggregatedOutput").map(|o| clip(&o, max)),
        }),
        "fileChange" => json!({
            "type": "file_change", "id": id,
            "status": s(item, "status"),
            "files": item.get("changes").and_then(Value::as_array).map(|a| a.iter().map(|c| json!({
                "path": s(c, "path"),
                "kind": c.get("kind").map(|k| k.get("type").cloned().unwrap_or_else(|| k.clone())),
            })).collect::<Vec<_>>()).unwrap_or_default(),
        }),
        "mcpToolCall" => json!({
            "type": "mcp_tool", "id": id,
            "server": s(item, "server"),
            "tool": s(item, "tool"),
            "status": s(item, "status"),
            "error": item.get("error").and_then(|e| e.get("message")).and_then(Value::as_str).map(|m| clip(m, max)),
        }),
        "dynamicToolCall" => json!({
            "type": "tool", "id": id,
            "tool": s(item, "tool"),
            "status": s(item, "status"),
        }),
        other => json!({ "type": other, "id": id }),
    }
}

/// `thread/turns/list` (desc, full items) → messages NEWEST FIRST: for each
/// turn its outcome, then its items from last to first. Cut to `n` entries.
pub fn messages_from_turns(turns: &[Value], n: usize, max: usize) -> Vec<Value> {
    let mut out = vec![];
    for t in turns {
        if out.len() >= n {
            break;
        }
        if let Some(ti) = turn_info(t) {
            out.push(json!({
                "type": "turn", "id": ti.id, "status": ti.status, "error": ti.error,
                "started_at": t.get("startedAt").cloned().unwrap_or(Value::Null),
                "completed_at": t.get("completedAt").cloned().unwrap_or(Value::Null),
            }));
        }
        if let Some(items) = t.get("items").and_then(Value::as_array) {
            for it in items.iter().rev() {
                if out.len() >= n {
                    break;
                }
                out.push(norm_item(it, max));
            }
        }
    }
    out.truncate(n);
    out
}

/// Last agent message text of the newest turn that has one.
pub fn last_agent_text(turns: &[Value]) -> Option<String> {
    turns.iter().find_map(|t| {
        t.get("items")?
            .as_array()?
            .iter()
            .rev()
            .find(|i| i.get("type").and_then(Value::as_str) == Some("agentMessage"))
            .and_then(|i| s(i, "text"))
    })
}

// ── diffs ───────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct DiffFile {
    pub path: String,
    pub additions: usize,
    pub deletions: usize,
    pub redacted: bool,
    /// None when not requested / too long; secrets are always replaced
    pub patch: Option<String>,
}

const SECRET_NOTE: &str = "[contenido oculto: archivo de secretos]";

fn count_lines(patch: &str) -> (usize, usize) {
    patch.lines().fold((0, 0), |(a, d), l| {
        if l.starts_with('+') && !l.starts_with("+++") {
            (a + 1, d)
        } else if l.starts_with('-') && !l.starts_with("---") {
            (a, d + 1)
        } else {
            (a, d)
        }
    })
}

fn path_from_header(h: &str) -> String {
    // "diff --git a/x b/x" → x (b/ side, survives renames)
    h.rsplit_once(" b/")
        .map(|(_, p)| p.to_string())
        .unwrap_or_else(|| h.trim_start_matches("diff --git ").to_string())
}

/// Unified multi-file diff (`turn/diff/updated`) → per-file view with secret
/// files (`.env*`, `.npmrc`, keys) redacted, plus the redacted full text.
pub fn diff_view(diff: &str, max: usize) -> (Vec<DiffFile>, String) {
    let mut files: Vec<DiffFile> = vec![];
    let mut chunks: Vec<(String, String)> = vec![];
    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            chunks.push((path_from_header(line.trim_end()), String::new()));
        }
        match chunks.last_mut() {
            Some((_, body)) => body.push_str(line),
            None => chunks.push((String::new(), line.to_string())),
        }
    }
    let mut text = String::new();
    for (path, body) in chunks {
        let win = path.replace('\\', "/");
        let secret = !path.is_empty() && crate::opencode::is_secret(&win);
        let (a, d) = count_lines(&body);
        if secret {
            let header = body.lines().next().unwrap_or_default();
            text.push_str(&format!("{header}\n{SECRET_NOTE}\n"));
        } else {
            text.push_str(&body);
        }
        if !path.is_empty() {
            files.push(DiffFile {
                path,
                additions: a,
                deletions: d,
                redacted: secret,
                patch: Some(if secret {
                    SECRET_NOTE.to_string()
                } else {
                    clip(&body, max)
                }),
            });
        }
    }
    (files, clip(&text, max.saturating_mul(4)))
}

/// Fallback when no live diff exists: fileChange items of the newest turn
/// that changed files (`changes[].diff` per path).
pub fn diff_from_turns(turns: &[Value], max: usize) -> Option<(String, Vec<DiffFile>)> {
    for t in turns {
        let items = t.get("items").and_then(Value::as_array)?;
        let mut files = vec![];
        for it in items {
            if it.get("type").and_then(Value::as_str) != Some("fileChange") {
                continue;
            }
            for c in it
                .get("changes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let path = s(c, "path").unwrap_or_default();
                let patch = s(c, "diff").unwrap_or_default();
                let secret = crate::opencode::is_secret(&path.replace('\\', "/"));
                let (a, d) = count_lines(&patch);
                files.push(DiffFile {
                    path,
                    additions: a,
                    deletions: d,
                    redacted: secret,
                    patch: Some(if secret {
                        SECRET_NOTE.into()
                    } else {
                        clip(&patch, max)
                    }),
                });
            }
        }
        if !files.is_empty() {
            return Some((s(t, "id").unwrap_or_default(), files));
        }
    }
    None
}

/// Thread from `thread/list` merged with live state (no turns/paths beyond cwd).
pub fn list_row(th: &Value, live: Option<&ThreadLive>, pending: usize) -> Value {
    let (mut status, mut flags) = th.get("status").map(status_of).unwrap_or_default();
    let mut name = s(th, "name");
    let mut turn = Value::Null;
    if let Some(l) = live {
        if l.status != "unknown" {
            status = l.status.clone();
            flags = l.active_flags.clone();
        }
        if l.name.is_some() {
            name = l.name.clone();
        }
        turn = serde_json::to_value(&l.turn).unwrap_or(Value::Null);
    }
    let mut m = Map::new();
    m.insert("id".into(), json!(s(th, "id")));
    m.insert("name".into(), json!(name));
    m.insert(
        "preview".into(),
        json!(s(th, "preview").map(|p| clip(&p, 200))),
    );
    m.insert("cwd".into(), json!(s(th, "cwd")));
    m.insert(
        "model".into(),
        th.get("model").cloned().unwrap_or(Value::Null),
    );
    m.insert(
        "effort".into(),
        th.get("reasoningEffort").cloned().unwrap_or(Value::Null),
    );
    // client that started the thread (`clientInfo.name`: "hub_work" for the
    // hub, "Codex Desktop" for the app): the web's "Del hub" filter
    m.insert(
        "originator".into(),
        json!(s(th, "originator").map(|o| clip(&o, 80))),
    );
    m.insert(
        "created_at".into(),
        th.get("createdAt").cloned().unwrap_or(Value::Null),
    );
    m.insert(
        "updated_at".into(),
        th.get("updatedAt").cloned().unwrap_or(Value::Null),
    );
    m.insert("status".into(), json!(status));
    m.insert("active_flags".into(), json!(flags));
    m.insert("turn".into(), turn);
    m.insert("pending_approvals".into(), json!(pending));
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> CodexCfg {
        toml::from_str::<CodexCfg>("[projects]\nnotes = 'C:\\Users\\you\\Projects\\notes'\n")
            .unwrap()
    }

    #[test]
    fn config_defaults_and_validation() {
        let c = cfg();
        assert_eq!(c.ws_url, "ws://127.0.0.1:4501");
        assert_eq!(c.device, "windows-home");
        assert_eq!(c.sandbox, "workspace-write");
        assert_eq!(c.approval_policy, "on-request");
        assert_eq!(c.approvals_reviewer, "user");
        assert_eq!(c.max_wait_secs, 600);
        c.validate().unwrap();
        let mut bad = c.clone();
        bad.sandbox = "danger-full-access".into();
        assert!(bad.validate().is_err());
        let mut bad = c.clone();
        bad.projects.insert("x".into(), "/home/x".into());
        assert!(bad.validate().is_err());
        let mut bad = c.clone();
        bad.device = "a b".into();
        assert!(bad.validate().is_err());
        assert!(toml::from_str::<CodexCfg>("nope = 1").is_err());
    }

    #[test]
    fn example_config_has_a_valid_codex_block() {
        let c =
            crate::config::Config::parse(include_str!("../../../examples/config.toml")).unwrap();
        let cx = c.codex.expect("[codex] in examples/config.toml");
        assert_eq!(cx.ws_url, "ws://127.0.0.1:4501");
        assert!(cx.projects.contains_key("notes"));
        assert_eq!(
            cx.presets.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["fast", "deep"]
        );
        assert!(crate::config::Config::parse("[codex]\nws_url = \"wss://x\"\n").is_err());
        assert!(crate::config::Config::parse("").unwrap().codex.is_none());
    }

    #[test]
    fn cwd_resolution() {
        let c = cfg();
        assert_eq!(
            c.resolve_cwd(None, Some("notes")).unwrap(),
            "C:\\Users\\you\\Projects\\notes"
        );
        assert!(c.resolve_cwd(None, Some("nope")).is_err());
        assert_eq!(c.resolve_cwd(Some("D:\\x"), None).unwrap(), "D:\\x");
        assert!(c.resolve_cwd(Some("/home/x"), None).is_err());
        assert!(c.resolve_cwd(None, None).is_err());
    }

    #[test]
    fn presence_and_backoff() {
        let out = "server abc (enishi 0.1.3)\nPEER          STATE       SINCE  LAST SEEN       RTT\nwindows-home  online     55m21s   1.1s ago    0.6 ms\n";
        assert_eq!(parse_presence(out, "windows-home"), Some(true));
        assert_eq!(
            parse_presence(&out.replace("online", "offline"), "windows-home"),
            Some(false)
        );
        assert_eq!(parse_presence(out, "other"), None);
        assert_eq!(
            (1..=8).map(backoff_secs).collect::<Vec<_>>(),
            vec![1, 2, 4, 8, 16, 32, 60, 60]
        );
        assert_eq!(backoff_secs(200), 60);
    }

    #[test]
    fn ids_and_names() {
        assert!(is_thread_id("019a3c4e-1f2b-7c3d-8e9f-0123456789ab"));
        assert!(!is_thread_id("x'; rm"));
        assert!(!is_thread_id("019a3c4e 1f2b"));
        assert!(!is_thread_id("abc"));
        assert!(is_request_key("42") && is_request_key("req-1:a"));
        assert!(!is_request_key("a/b"));
        assert_eq!(id_key(&json!(5)).as_deref(), Some("5"));
        assert_eq!(id_key(&json!("r1")).as_deref(), Some("r1"));
        assert_eq!(
            default_name("\n  fix   the\tlogin bug\nmore"),
            "fix the login bug"
        );
        let long = default_name(&"palabra ".repeat(20));
        assert!(long.ends_with('…') && long.chars().count() <= 48);
        assert_eq!(default_name("   "), "hub-work");
    }

    fn req(live: &mut Live, id: Value, method: &str, p: Value) -> Event {
        live.add_request(&id, method, &p).unwrap()
    }

    #[test]
    fn presets_parse_validate_and_default_empty() {
        assert!(cfg().presets.is_empty());
        let c = toml::from_str::<CodexCfg>(
            "[[presets]]\nid = 'fast'\nlabel = 'Rápido'\nmodel = 'model-a'\neffort = 'low'\n\
             [[presets]]\nid = 'deep'\nlabel = 'A fondo'\neffort = 'high'\n",
        )
        .unwrap();
        c.validate().unwrap();
        assert_eq!(c.presets.len(), 2);
        assert_eq!(c.presets[1].model, None);
        let bad = |t: &str| {
            toml::from_str::<CodexCfg>(t)
                .map(|c| c.validate().is_err())
                .unwrap_or(true)
        };
        assert!(bad("[[presets]]\nid = 'a b'\nlabel = 'x'\n"));
        assert!(bad("[[presets]]\nid = 'a'\nlabel = ''\n"));
        assert!(bad(
            "[[presets]]\nid = 'a'\nlabel = 'x'\nmodel = 'bad model'\n"
        ));
        assert!(bad(
            "[[presets]]\nid = 'a'\nlabel = 'x'\neffort = 'very-high'\n"
        ));
        assert!(bad(
            "[[presets]]\nid = 'a'\nlabel = 'x'\n[[presets]]\nid = 'a'\nlabel = 'y'\n"
        ));
        assert!(bad("[[presets]]\nid = 'a'\nlabel = 'x'\nnope = 1\n"));
        let many: String = (0..=MAX_PRESETS)
            .map(|i| format!("[[presets]]\nid = 'p{i}'\nlabel = 'x'\n"))
            .collect();
        assert!(bad(&many));
    }

    #[test]
    fn alias_for_cwd() {
        let mut c = cfg();
        c.projects.insert(
            "notes-sub".into(),
            "C:\\Users\\you\\Projects\\notes\\sub".into(),
        );
        c.projects
            .insert("proj".into(), "C:\\Users\\you\\Projects".into());
        assert_eq!(
            c.alias_for("C:\\Users\\you\\Projects\\notes").as_deref(),
            Some("notes")
        );
        assert_eq!(
            c.alias_for("c:/users/YOU/projects/notes/src/").as_deref(),
            Some("notes")
        );
        assert_eq!(
            c.alias_for("C:\\Users\\you\\Projects\\notes\\sub\\x")
                .as_deref(),
            Some("notes-sub")
        );
        assert_eq!(
            c.alias_for("C:\\Users\\you\\Projects\\notesX").as_deref(),
            Some("proj")
        );
        assert_eq!(c.alias_for("D:\\other"), None);
        assert_eq!(c.alias_for(""), None);
    }

    #[test]
    fn web_config_shape() {
        let mut c = cfg();
        c.model = Some("model-a".into());
        c.presets.push(Preset {
            id: "fast".into(),
            label: "Rápido".into(),
            model: None,
            effort: Some("low".into()),
        });
        assert_eq!(
            c.web_config(),
            json!({
                "configured": true,
                "projects": [{"alias": "notes", "path": "C:\\Users\\you\\Projects\\notes"}],
                "defaults": {"model": "model-a", "effort": null, "sandbox": "workspace-write"},
                "sandboxes": ["workspace-write", "read-only"],
                "presets": [{"id": "fast", "label": "Rápido", "model": null, "effort": "low"}],
            })
        );
    }

    #[test]
    fn file_change_approval_detail_counts_and_redacts() {
        let mut l = Live::default();
        let big = format!("@@ -1 +1,2 @@\n-a\n+b\n+{}\n", "x".repeat(300));
        l.apply(
            "item/started",
            &json!({"threadId":"t1","turnId":"u1","item":{"type":"fileChange","id":"i1","changes":[
                {"path":"src\\a.rs","kind":{"type":"update"},"diff":big},
                {"path":"new.txt","kind":{"type":"add"},"diff":"one\ntwo\nthree\n"},
                {"path":"old.txt","kind":"delete","diff":"gone\n"},
                {"path":"C:\\p\\.env.local","kind":{"type":"update"},"diff":"@@ -1 +1 @@\n-K=1\n+K=supersecret\n"}
            ]}}),
        );
        l.add_request(
            &json!("r9"),
            "item/fileChange/requestApproval",
            &json!({"threadId":"t1","turnId":"u1","itemId":"i1","reason":"write"}),
        )
        .unwrap();
        let p = l.pending_list().remove(0);
        // the F2/3b field stays a list of paths
        assert_eq!(
            p.files,
            vec!["src\\a.rs", "new.txt", "old.txt", "C:\\p\\.env.local"]
        );
        let list = serde_json::to_value(&p).unwrap();
        assert_eq!(
            list["file_changes"][0],
            json!({"path":"src\\a.rs","kind":"update","additions":2,"deletions":1,"redacted":false})
        );
        assert_eq!(list["file_changes"][1]["additions"], 3);
        assert_eq!(list["file_changes"][2]["kind"], "delete");
        assert_eq!(list["file_changes"][2]["deletions"], 1);
        assert_eq!(list["file_changes"][3]["redacted"], true);
        assert!(
            !list.to_string().contains("supersecret"),
            "no patches in lists"
        );
        assert!(!list.to_string().contains("@@"), "no patches in lists");
        let d = p.detail(100);
        assert_eq!(d["approval"]["rid"], "r9");
        let a = d["files"][0]["patch"].as_str().unwrap();
        assert!(a.starts_with("@@ -1 +1,2 @@") && a.contains("… [+"), "{a}");
        assert_eq!(d["files"][1]["patch"], "one\ntwo\nthree\n");
        assert_eq!(d["files"][3]["patch"], SECRET_NOTE);
        assert!(!d.to_string().contains("supersecret"));
        // approval first, item/started later: filled then
        let mut l = Live::default();
        l.add_request(
            &json!(3),
            "item/fileChange/requestApproval",
            &json!({"threadId":"t2","itemId":"i2"}),
        );
        l.apply(
            "item/started",
            &json!({"threadId":"t2","item":{"type":"fileChange","id":"i2","changes":[{"path":"b.rs","kind":{"type":"update"},"diff":"@@ -0,0 +1 @@\n+z\n"}]}}),
        );
        let p = l.pending_list().remove(0);
        assert_eq!(p.files, vec!["b.rs"]);
        assert_eq!(p.file_changes[0].additions, 1);
    }

    #[test]
    fn approvals_bookkeeping() {
        let mut l = Live::default();
        l.apply(
            "item/started",
            &json!({"threadId":"t1","turnId":"u1","item":{"type":"fileChange","id":"i9","status":"inProgress","changes":[{"path":"src/a.rs","kind":{"type":"update"},"diff":"+x"}]}}),
        );
        let ev = req(
            &mut l,
            json!(7),
            "item/fileChange/requestApproval",
            json!({"threadId":"t1","turnId":"u1","itemId":"i9","reason":"write"}),
        );
        assert_eq!(ev.kind, "approval_requested");
        req(
            &mut l,
            json!("r-2"),
            "item/commandExecution/requestApproval",
            json!({"threadId":"t1","turnId":"u1","itemId":"c1","command":"npm test","cwd":"C:\\p","availableDecisions":["accept","decline",{"acceptWithExecpolicyAmendment":{}}]}),
        );
        let list = l.pending_list();
        assert_eq!(list.len(), 2);
        let fc = list.iter().find(|p| p.rid == "7").unwrap();
        assert_eq!(fc.kind, "file_change");
        assert_eq!(fc.files, vec!["src/a.rs"]);
        let cmd = &l.pending["r-2"];
        assert_eq!(cmd.command.as_deref(), Some("npm test"));
        assert_eq!(
            cmd.available_decisions,
            vec!["accept", "decline", "acceptWithExecpolicyAmendment"]
        );
        assert!(cmd.reply_result(Decision::AcceptForSession).is_err());
        assert_eq!(
            cmd.reply_result(Decision::Accept).unwrap(),
            json!({"decision":"accept"})
        );
        // overview: ids/kinds only, the thread is waiting
        let ov = l.overview().to_string();
        assert!(!ov.contains("npm test") && !ov.contains("C:\\\\p") && !ov.contains("src/a.rs"));
        assert_eq!(l.overview()["threads"][0]["state"], "waiting");
        // another client answered
        let ev = l
            .apply(
                "serverRequest/resolved",
                &json!({"threadId":"t1","requestId":7}),
            )
            .unwrap();
        assert_eq!(ev.kind, "approval_resolved");
        assert_eq!(ev.data["by"], "other_client");
        assert!(!l.pending.contains_key("7"));
        assert!(l.resolve("r-2", "hub").is_some());
        assert!(l.resolve("r-2", "hub").is_none());
        req(
            &mut l,
            json!(9),
            "item/fileChange/requestApproval",
            json!({"threadId":"t1"}),
        );
        assert_eq!(l.reset_pending(), 1);
        assert!(l.pending_list().is_empty());
    }

    #[test]
    fn reply_payloads_per_kind() {
        let p = |m: &str, params: Value| Pending::from_request(&json!(1), m, &params).unwrap();
        let fc = p("item/fileChange/requestApproval", json!({"threadId":"t"}));
        assert_eq!(
            fc.reply_result(Decision::AcceptForSession).unwrap(),
            json!({"decision":"acceptForSession"})
        );
        let perm = p(
            "item/permissions/requestApproval",
            json!({"threadId":"t","permissions":{"network":{"enabled":true}}}),
        );
        assert_eq!(
            perm.reply_result(Decision::Accept).unwrap(),
            json!({"permissions":{"network":{"enabled":true}},"scope":"turn"})
        );
        assert_eq!(
            perm.reply_result(Decision::Decline).unwrap(),
            json!({"permissions":{},"scope":"turn"})
        );
        let el = p(
            "mcpServer/elicitation/request",
            json!({"threadId":"t","message":"ok?"}),
        );
        assert_eq!(el.reason.as_deref(), Some("ok?"));
        assert!(el.reply_result(Decision::Accept).is_err());
        assert_eq!(
            el.reply_result(Decision::Cancel).unwrap(),
            json!({"action":"cancel","content":null})
        );
        let ui = p("item/tool/requestUserInput", json!({"threadId":"t"}));
        assert_eq!(
            ui.reply_result(Decision::Decline).unwrap(),
            json!({"answers":{}})
        );
        let other = p("x/unknown", json!({}));
        assert!(other.reply_result(Decision::Decline).is_err());
        assert!(Decision::Accept.is_accept() && !Decision::Cancel.is_accept());
        assert_eq!(
            serde_json::from_value::<Decision>(json!("acceptForSession")).unwrap(),
            Decision::AcceptForSession
        );
    }

    #[test]
    fn live_turn_lifecycle_and_ring() {
        let mut l = Live::default();
        l.upsert_thread(&json!({"id":"t1","cwd":"C:\\p","status":{"type":"idle"},"name":null}));
        l.apply(
            "thread/status/changed",
            &json!({"threadId":"t1","status":{"type":"active","activeFlags":[]}}),
        );
        l.apply(
            "turn/started",
            &json!({"threadId":"t1","turn":{"id":"u1","status":"inProgress","items":[]}}),
        );
        assert!(l.threads["t1"].turn.as_ref().unwrap().active());
        l.apply(
            "item/started",
            &json!({"threadId":"t1","item":{"type":"agentMessage","id":"a1","text":""}}),
        );
        for d in ["Hel", "lo"] {
            let ev = l
                .apply(
                    "item/agentMessage/delta",
                    &json!({"threadId":"t1","turnId":"u1","itemId":"a1","delta":d}),
                )
                .unwrap();
            assert_eq!(ev.kind, "agent_delta");
        }
        assert_eq!(l.threads["t1"].last_agent_message, "Hello");
        l.apply(
            "turn/diff/updated",
            &json!({"threadId":"t1","turnId":"u1","diff":"diff --git a/x b/x\n+1\n"}),
        );
        l.apply(
            "thread/tokenUsage/updated",
            &json!({"threadId":"t1","turnId":"u1","tokenUsage":{"total":{"totalTokens":5}}}),
        );
        l.apply("turn/completed", &json!({"threadId":"t1","turn":{"id":"u1","status":"completed","items":[{"type":"agentMessage","id":"a1","text":"Hello!"}]}}));
        let t = &l.threads["t1"];
        assert_eq!(t.turn.as_ref().unwrap().status, "completed");
        assert_eq!(t.last_agent_message, "Hello!");
        assert_eq!(t.diff.as_ref().unwrap().0, "u1");
        assert_eq!(t.token_usage.as_ref().unwrap()["total"]["totalTokens"], 5);
        // deltas, diffs and token usage never enter the ring
        let kinds: Vec<&str> = t.events.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, vec!["status", "turn_started", "turn_completed"]);
        assert_eq!(l.active_threads(), 1);
        for i in 0..(RING + 20) {
            l.apply(
                "thread/name/updated",
                &json!({"threadId":"t1","threadName":format!("n{i}")}),
            );
        }
        assert_eq!(l.threads["t1"].events.len(), RING);
        assert_eq!(
            l.threads["t1"].name.as_deref(),
            Some(&*format!("n{}", RING + 19))
        );
        // seq strictly increasing
        let seqs: Vec<u64> = l.threads["t1"].events.iter().map(|e| e.seq).collect();
        assert!(seqs.windows(2).all(|w| w[0] < w[1]));
        l.apply(
            "account/rateLimits/updated",
            &json!({"rateLimits":{"primary":{"usedPercent":3}}}),
        );
        assert_eq!(
            l.rate_limits.as_ref().unwrap()["rateLimits"]["primary"]["usedPercent"],
            3
        );
        assert!(l
            .apply("item/reasoning/textDelta", &json!({"threadId":"t1"}))
            .is_none());
    }

    #[test]
    fn normalization_newest_first() {
        let turns = vec![
            json!({"id":"u2","status":"failed","error":{"message":"boom"},"items":[
                {"type":"userMessage","id":"m1","content":[{"type":"text","text":"hola"},{"type":"image","url":"x"}]},
                {"type":"reasoning","id":"r1","summary":["think"],"content":["secret"]},
                {"type":"commandExecution","id":"c1","command":"ls","cwd":"C:\\p","status":"completed","exitCode":0,"aggregatedOutput":"x".repeat(60)},
                {"type":"fileChange","id":"f1","status":"completed","changes":[{"path":"a.txt","kind":{"type":"add"},"diff":"+a\n"}]},
                {"type":"mcpToolCall","id":"t1","server":"s","tool":"t","status":"failed","error":{"message":"nope"}},
                {"type":"agentMessage","id":"a1","text":"done"}
            ]}),
            json!({"id":"u1","status":"completed","items":[{"type":"agentMessage","id":"a0","text":"first"}]}),
        ];
        let m = messages_from_turns(&turns, 50, 20);
        let kinds: Vec<&str> = m.iter().map(|x| x["type"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            vec![
                "turn",
                "agent",
                "mcp_tool",
                "file_change",
                "command",
                "reasoning",
                "user",
                "turn",
                "agent"
            ]
        );
        assert_eq!(m[0]["error"], "boom");
        assert_eq!(m[3]["files"][0], json!({"path":"a.txt","kind":"add"}));
        assert_eq!(m[4]["exit_code"], 0);
        assert!(m[4]["output"].as_str().unwrap().contains("[+40 bytes]"));
        assert_eq!(m[5]["summary"], "think");
        assert_eq!(m[6]["text"], "hola\n[image]");
        assert_eq!(messages_from_turns(&turns, 3, 10).len(), 3);
        assert_eq!(last_agent_text(&turns).as_deref(), Some("done"));
    }

    #[test]
    fn diffs_redact_secrets() {
        let d = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@\n-old\n+new\n+more\ndiff --git a/.env.local b/.env.local\n+TOKEN=abc\n";
        let (files, text) = diff_view(d, 10_000);
        assert_eq!(files.len(), 2);
        assert_eq!((files[0].additions, files[0].deletions), (2, 1));
        assert_eq!(files[0].path, "src/a.rs");
        assert!(files[1].redacted);
        assert!(!text.contains("TOKEN=abc"));
        assert!(text.contains("+new"));
        assert!(!files[1].patch.as_ref().unwrap().contains("abc"));
        let turns = vec![json!({"id":"u1","items":[{"type":"fileChange","changes":[
            {"path":"C:\\p\\.npmrc","diff":"+//reg:_authToken=x"},{"path":"C:\\p\\b.txt","diff":"+b\n"}]}]})];
        let (turn, f) = diff_from_turns(&turns, 100).unwrap();
        assert_eq!(turn, "u1");
        assert!(f[0].redacted && !f[0].patch.as_ref().unwrap().contains("authToken"));
        assert_eq!(f[1].additions, 1);
    }

    #[test]
    fn list_rows_merge_live_status() {
        let mut l = Live::default();
        l.upsert_thread(
            &json!({"id":"t1","status":{"type":"active","activeFlags":["waitingOnApproval"]}}),
        );
        let row = list_row(
            &json!({"id":"t1","name":"x","preview":"p","cwd":"C:\\p","status":{"type":"notLoaded"},"createdAt":1,"updatedAt":2,
                "originator":"hub_work","reasoningEffort":"low","model":"m"}),
            l.threads.get("t1"),
            1,
        );
        assert_eq!(row["originator"], "hub_work");
        assert_eq!(row["effort"], "low");
        assert_eq!(row["status"], "active");
        assert_eq!(row["active_flags"][0], "waitingOnApproval");
        assert_eq!(row["pending_approvals"], 1);
        assert_eq!(row["updated_at"], 2);
        let row = list_row(&json!({"id":"t2","status":{"type":"idle"}}), None, 0);
        assert_eq!(row["status"], "idle");
    }

    #[test]
    fn sandbox_policies() {
        assert_eq!(
            sandbox_policy("read-only", Some("C:\\p")),
            json!({"type":"readOnly"})
        );
        assert_eq!(
            sandbox_policy("workspace-write", Some("C:\\p")),
            json!({"type":"workspaceWrite","writableRoots":["C:\\p"],"networkAccess":false})
        );
    }

    #[test]
    fn short_names_are_one_line_and_char_safe() {
        assert_eq!(short_name("  refactor\n parser\t", 40), "refactor parser");
        let long = "ñ".repeat(50);
        let n = short_name(&long, CONTEXT_NAME_MAX);
        assert_eq!(n.chars().count(), 40);
        assert!(n.ends_with('…') && n.starts_with("ñññ"));
        assert_eq!(short_name(&"a".repeat(40), 40), "a".repeat(40));
        assert_eq!(short_name("界".repeat(41).as_str(), 40).chars().count(), 40);
        assert_eq!(short_name("word ".repeat(20).as_str(), 12), "word word w…");
        assert_eq!(short_name("\u{7}\r\n", 40), "");
    }

    #[test]
    fn context_lists_ids_names_kinds_and_ages_only() {
        let mut l = Live::default();
        let a = "019b0000-0000-7000-8000-000000000001";
        let b = "019c0000-0000-7000-8000-000000000002";
        l.upsert_thread(&json!({"id": a, "name": format!("refactor parser {}", "x".repeat(60)), "cwd": "C:\\secret\\path"}));
        l.apply(
            "turn/started",
            &json!({"threadId": a, "turn": {"id": "t1"}}),
        );
        l.upsert_thread(&json!({"id": b, "name": "tests"}));
        l.apply(
            "turn/started",
            &json!({"threadId": b, "turn": {"id": "t2"}}),
        );
        req(
            &mut l,
            json!(17),
            "item/commandExecution/requestApproval",
            json!({"threadId": a, "turnId": "t1", "itemId": "i", "command": "rm -rf C:\\x", "cwd": "C:\\secret\\path", "reason": "PROMPT TEXT"}),
        );
        let now = now_ms() + 61_000;
        let v = l.context(ConnState::Connected, now);
        assert_eq!(v["state"], "connected");
        let ap = &v["approvals"][0];
        assert_eq!(ap["rid"], "17");
        assert_eq!(ap["thread"], a);
        assert_eq!(ap["kind"], "command");
        assert_eq!(ap["name"].as_str().unwrap().chars().count(), 40);
        assert!(ap["name"].as_str().unwrap().ends_with('…'));
        assert!((60..=62).contains(&ap["age_s"].as_u64().unwrap()));
        assert_eq!(ap.as_object().unwrap().len(), 5);
        // the thread waiting on the approval is not listed again as running
        assert_eq!(v["running"].as_array().unwrap().len(), 1);
        assert_eq!(v["running"][0]["thread"], b);
        assert_eq!(v["running"][0]["name"], "tests");
        assert_eq!(v["running"][0].as_object().unwrap().len(), 3);
        let text = v.to_string();
        for leak in ["rm -rf", "secret", "PROMPT", "t1", "t2"] {
            assert!(!text.contains(leak), "{leak} leaked: {text}");
        }
        // not connected → nothing live
        let off = l.context(ConnState::PcOffline, now);
        assert_eq!(
            off,
            json!({"state": "pc_offline", "approvals": [], "running": []})
        );
        // completed turn + resolved approval → empty lists
        l.resolve("17", "hub");
        l.apply(
            "turn/completed",
            &json!({"threadId": a, "turn": {"id": "t1", "status": "completed"}}),
        );
        l.apply(
            "turn/completed",
            &json!({"threadId": b, "turn": {"id": "t2", "status": "completed"}}),
        );
        assert_eq!(
            l.context(ConnState::Connected, now),
            json!({"state": "connected", "approvals": [], "running": []})
        );
        // a turn whose turn/started was missed ages from the first time it is seen
        l.upsert_thread(&json!({"id": b, "turns": [{"id": "t3", "status": "inProgress"}]}));
        let v = l.context(ConnState::Connected, now);
        assert_eq!(v["running"][0]["age_s"], 0);
        let v = l.context(ConnState::Connected, now + 5_000);
        assert_eq!(v["running"][0]["age_s"], 5);
        // unnamed thread → name null
        let c = "019d0000-0000-7000-8000-000000000003";
        l.apply(
            "turn/started",
            &json!({"threadId": c, "turn": {"id": "t4"}}),
        );
        let v = l.context(ConnState::Connected, now + 5_000);
        let row = v["running"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["thread"] == c)
            .unwrap()
            .clone();
        assert_eq!(row["name"], Value::Null);
    }
}
