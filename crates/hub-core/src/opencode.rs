//! Hub-native OpenCode v2 integration (replaces the third-party v1 MCP).
//!
//! Transport: every API call is ONE `curl` run on the side that hosts the
//! OpenCode server (`LocalExec` on the server, `ssh wsl-pc` for WSL) — the same
//! on-demand, offline-tolerant path the rest of the hub uses: no tunnel, no
//! persistent connection, nothing retrying while the PC sleeps (ssh exit 255 =
//! "PC apagada"). The password is read on that side from a 0600 file (or an
//! env var) by bash builtins and handed to curl through a `-K <(printf …)`
//! config fd, so it never appears in a process argument list, log or error.
//! Live updates are polled by the web (SSE would need a long-lived tunnel to
//! WSL, which is exactly what Raul doesn't want).
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::exec::{q, qp, Exec, ExecError};
use crate::model::Side;

/// `[opencode]` section: one optional server per side.
#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct OpenCodeCfg {
    pub server: Option<OcSide>,
    pub wsl: Option<OcSide>,
    /// Windows Terminal launcher (run on WSL through interop) for "OpenCode en PC"
    #[serde(default = "default_wt")]
    pub wt: String,
    /// WSL distro for `wsl.exe -d`
    #[serde(default = "default_distro")]
    pub wsl_distro: String,
    /// ssh alias, as seen from WSL, of the server (TUI of server-side sessions)
    #[serde(default = "default_server_ssh")]
    pub server_ssh: String,
}

/// One OpenCode v2 server, as seen FROM its own side.
#[derive(Debug, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct OcSide {
    /// base URL reachable from that side, e.g. http://127.0.0.1:4096
    pub url: String,
    /// file (on that side, mode 0600) holding OPENCODE_PASSWORD
    #[serde(default)]
    pub password_file: Option<String>,
    /// or: env var holding it in that side's (non-interactive) shell
    #[serde(default)]
    pub password_env: Option<String>,
    #[serde(default = "default_user")]
    pub username: String,
    /// "provider/model" for new sessions (default: the server's own default)
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub default_agent: Option<String>,
    /// opencode binary on that side (TUI attach)
    #[serde(default = "default_bin")]
    pub bin: String,
    /// command that starts the server when it's down (`oc_ensure`), e.g.
    /// `systemctl --user start opencode-serve`; none = report "down"
    #[serde(default)]
    pub start: Option<String>,
    /// TUI launcher script on that side (`scripts/oc-attach`)
    #[serde(default = "default_launcher")]
    pub launcher: String,
}

fn default_wt() -> String {
    // Resolved through the Windows PATH that WSL interop appends; set the full
    // `/mnt/c/Users/<user>/AppData/Local/Microsoft/WindowsApps/wt.exe` when the
    // WSL shell that runs the script (e.g. over ssh) lacks it.
    "wt.exe".into()
}
fn default_distro() -> String {
    "Ubuntu".into()
}
fn default_server_ssh() -> String {
    "homelab".into()
}
fn default_user() -> String {
    "opencode".into()
}
fn default_bin() -> String {
    "opencode".into()
}
fn default_launcher() -> String {
    "~/.local/bin/oc-attach".into()
}

impl OpenCodeCfg {
    pub fn side(&self, s: Side) -> Option<&OcSide> {
        match s {
            Side::Server => self.server.as_ref(),
            Side::Wsl => self.wsl.as_ref(),
        }
    }
}

/// Percent-encode a query component (RFC 3986 unreserved kept).
pub fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `?location[directory]=<dir>` (v2 location scoping).
pub fn loc_query(dir: &str) -> String {
    format!("location%5Bdirectory%5D={}", enc(dir))
}

/// API ids are opaque tokens (`ses_…`, `per_…`): refuse anything else so they
/// can be spliced into URL paths safely.
pub fn check_id(id: &str) -> Result<&str> {
    if id.is_empty()
        || id.len() > 80
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        bail!("id inválido: {id:?}");
    }
    Ok(id)
}

/// Shell fragment that sets `pw` from the configured source (bash builtins only).
fn pw_fragment(c: &OcSide) -> String {
    if let Some(f) = &c.password_file {
        format!("pw=\"$(<{})\" || exit 90", qp(f))
    } else if let Some(e) = &c.password_env {
        // indirect expansion of a validated name
        let n: String = e
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        format!("pw=\"${{{n}:-}}\"")
    } else {
        "pw=".into()
    }
}

/// The curl invocation for one request. Body (if any) arrives on stdin; the
/// password travels via a config on a process-substitution fd. Output: body,
/// then a last line with the HTTP status.
pub fn curl_script(c: &OcSide, method: &str, path: &str, body: bool, timeout: u32) -> String {
    let url = format!("{}{}", c.url.trim_end_matches('/'), path);
    format!(
        "{setup}; \
         exec curl -sS -m {timeout} -X {m} -K <(printf 'user = \"%s:%s\"\\n' {u} \"$pw\") \
         -H 'content-type: application/json' {data} -w '\\n%{{http_code}}' {url}",
        setup = pw_setup(c),
        m = q(method),
        u = q(&c.username),
        data = if body { "--data-binary @-" } else { "" },
        url = q(&url),
    )
}

/// What went wrong talking to OpenCode, in words Raul can act on.
pub fn curl_error(code: i32, side: Side, url: &str, stderr: &str) -> String {
    match code {
        7 => format!("OpenCode no está corriendo en {url} ({side}); usa oc_ensure / 'Iniciar'"),
        28 => format!("OpenCode no respondió a tiempo ({url})"),
        90 => "no se pudo leer el archivo de contraseña de OpenCode (password_file) o contiene saltos de línea".into(),
        127 => format!("curl no está instalado en el lado {side}"),
        _ => format!("curl falló (exit {code}): {}", stderr.trim()),
    }
}

/// Split curl output into (status, json body).
pub fn parse_response(stdout: &str) -> Result<(u16, Value)> {
    let (body, code) = stdout.rsplit_once('\n').unwrap_or(("", stdout));
    let status: u16 = code
        .trim()
        .parse()
        .context("respuesta de OpenCode sin status")?;
    let v = if body.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body)
            .unwrap_or_else(|_| Value::String(body.chars().take(500).collect()))
    };
    Ok((status, v))
}

pub struct Client {
    pub exec: Box<dyn Exec>,
    pub cfg: OcSide,
    pub side: Side,
}

impl Client {
    /// One request → (status, body). `Err` only for transport problems.
    pub fn raw(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        timeout: u32,
    ) -> Result<(u16, Value)> {
        let s = curl_script(&self.cfg, method, path, body.is_some(), timeout);
        let out = match body {
            Some(b) => self.exec.sh_input(&s, serde_json::to_string(b)?.as_bytes()),
            None => self.exec.sh(&s),
        };
        let out = match out {
            Err(ExecError::Offline(_)) => bail!("{}", crate::hub::PC_OFFLINE),
            Err(e) => return Err(e.into()),
            Ok(o) => o,
        };
        if !out.ok() {
            bail!(
                "{}",
                curl_error(out.code, self.side, &self.cfg.url, &out.stderr)
            );
        }
        parse_response(&out.stdout)
    }

    /// Request that must succeed (2xx); returns `data` when wrapped.
    pub fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let (st, v) = self.raw(method, path, body, 30)?;
        match st {
            200..=299 => Ok(v.get("data").cloned().unwrap_or(v)),
            401 => bail!("OpenCode rechazó la contraseña (401) en {}", self.cfg.url),
            _ => bail!("OpenCode {st} en {method} {path}: {}", err_text(&v)),
        }
    }
}

fn err_text(v: &Value) -> String {
    v.pointer("/error/message")
        .or_else(|| v.get("message"))
        .or_else(|| v.get("error"))
        .map(|m| {
            m.as_str()
                .map(str::to_string)
                .unwrap_or_else(|| m.to_string())
        })
        .unwrap_or_else(|| v.to_string())
        .chars()
        .take(400)
        .collect()
}

// ---------- condensed views ----------

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct SessionView {
    pub id: String,
    pub title: Option<String>,
    pub directory: Option<String>,
    /// busy | idle
    pub status: String,
    /// last run: succeeded | interrupted | failed …
    pub outcome: Option<String>,
    pub model: Option<String>,
    pub created: Option<i64>,
    pub updated: Option<i64>,
    /// pending permission requests of this session
    pub pending: usize,
}

fn model_name(v: &Value) -> Option<String> {
    let m = v.get("model")?;
    Some(format!(
        "{}/{}",
        m.get("providerID")?.as_str()?,
        m.get("id")?.as_str()?
    ))
}

/// One session: busy when `/session/active` lists it (authoritative), else
/// derived from time.busy > time.idle.
pub fn session_view(v: &Value, active: &Value, perms: &[Value]) -> SessionView {
    let id = v["id"].as_str().unwrap_or_default().to_string();
    let t = &v["time"];
    let busy = active.get(&id).is_some()
        || t["busy"].as_i64().unwrap_or(0) > t["idle"].as_i64().unwrap_or(i64::MAX);
    SessionView {
        title: v["title"].as_str().map(str::to_string),
        directory: v
            .pointer("/location/directory")
            .and_then(|d| d.as_str())
            .map(str::to_string),
        status: if busy { "busy" } else { "idle" }.into(),
        outcome: v["outcome"].as_str().map(str::to_string),
        model: model_name(v),
        created: t["created"].as_i64(),
        updated: t["updated"].as_i64(),
        pending: perms
            .iter()
            .filter(|p| p["sessionID"].as_str() == Some(id.as_str()))
            .count(),
        id,
    }
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct MsgView {
    pub id: String,
    /// user | assistant | idle | other
    pub role: String,
    pub at: Option<i64>,
    pub text: String,
    /// tool calls: "name status"
    pub tools: Vec<String>,
    pub agent: Option<String>,
    pub outcome: Option<String>,
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max).collect();
        t.push('…');
        t
    }
}

/// Newest-first API page → the last `n` messages, chronological, without
/// reasoning blobs; text clipped to `max` chars.
pub fn messages_view(data: &Value, n: usize, max: usize) -> Vec<MsgView> {
    let mut out: Vec<MsgView> = data
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .take(n)
        .map(|m| {
            let role = m["type"].as_str().unwrap_or("other").to_string();
            let mut text = m["text"].as_str().unwrap_or_default().to_string();
            if text.is_empty() {
                if let Some(t) = m.pointer("/payload/text").and_then(|t| t.as_str()) {
                    text = t.to_string();
                }
            }
            let mut tools = vec![];
            for c in m["content"]
                .as_array()
                .map(|a| a.as_slice())
                .unwrap_or_default()
            {
                match c["type"].as_str() {
                    Some("text") => {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(c["text"].as_str().unwrap_or_default());
                    }
                    Some("tool") => tools.push(format!(
                        "{} {}",
                        c["name"].as_str().unwrap_or("?"),
                        c.pointer("/state/status")
                            .and_then(|s| s.as_str())
                            .unwrap_or("?")
                    )),
                    _ => {}
                }
            }
            MsgView {
                id: m["id"].as_str().unwrap_or_default().to_string(),
                at: m.pointer("/time/created").and_then(|t| t.as_i64()),
                text: clip(&text, max),
                tools,
                agent: m["agent"].as_str().map(str::to_string),
                outcome: m["outcome"].as_str().map(str::to_string),
                role,
            }
        })
        .collect();
    out.reverse();
    out
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct PermView {
    pub id: String,
    pub session: String,
    pub action: String,
    pub resources: Vec<String>,
    /// patterns that "always" would save
    pub save: Vec<String>,
}

pub fn perms_view(data: &Value) -> Vec<PermView> {
    data.as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|p| {
            let strs = |k: &str| {
                p[k].as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            PermView {
                id: p["id"].as_str().unwrap_or_default().into(),
                session: p["sessionID"].as_str().unwrap_or_default().into(),
                action: p["action"].as_str().unwrap_or_default().into(),
                resources: strs("resources"),
                save: strs("save"),
            }
        })
        .collect()
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct FileDiff {
    pub file: String,
    pub status: Option<String>,
    pub additions: i64,
    pub deletions: i64,
    /// None when redacted (secrets) or not requested
    pub patch: Option<String>,
}

/// Secrets never leave the side through the hub: `.env*`, keys, npmrc.
pub fn is_secret(file: &str) -> bool {
    let base = file.rsplit('/').next().unwrap_or(file);
    base.starts_with(".env")
        || base == ".npmrc"
        || base.ends_with(".pem")
        || base.ends_with(".key")
        || base.starts_with("id_rsa")
        || base.starts_with("id_ed25519")
}

pub fn diff_view(data: &Value, max_patch: usize) -> Vec<FileDiff> {
    data.as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|f| {
            let file = f["file"].as_str().unwrap_or_default().to_string();
            let patch = f["patch"].as_str().map(|p| {
                if is_secret(&file) {
                    "[contenido oculto: archivo de secretos]".to_string()
                } else {
                    clip(p, max_patch)
                }
            });
            FileDiff {
                status: f["status"].as_str().map(str::to_string),
                additions: f["additions"].as_i64().unwrap_or(0),
                deletions: f["deletions"].as_i64().unwrap_or(0),
                patch,
                file,
            }
        })
        .collect()
}

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Once,
    Always,
    Reject,
}

impl std::str::FromStr for Decision {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "once" => Ok(Self::Once),
            "always" => Ok(Self::Always),
            "reject" => Ok(Self::Reject),
            _ => bail!("decision debe ser once|always|reject"),
        }
    }
}

/// Body for POST /session; `model` = "provider/model".
pub fn new_session_body(
    title: &str,
    dir: &str,
    model: Option<&str>,
    agent: Option<&str>,
) -> Result<Value> {
    let mut b = json!({ "title": title, "location": { "directory": dir } });
    if let Some(m) = model.filter(|m| !m.is_empty()) {
        let (p, id) = m
            .split_once('/')
            .context("model debe ser 'provider/model' (p.ej. opencode/big-pickle)")?;
        b["model"] = json!({ "providerID": p, "id": id });
    }
    if let Some(a) = agent.filter(|a| !a.is_empty()) {
        b["agent"] = json!(a);
    }
    Ok(b)
}

// ---------- "OpenCode en PC" ----------

/// Script run on WSL that opens a Windows Terminal tab with the TUI attached
/// to `session` in `dir`. The password never appears in args: the launcher
/// (`scripts/oc-attach`) reads it from the password file inside WSL/server.
/// `wt_side` = side whose server hosts the session.
pub fn attach_script(
    oc: &OpenCodeCfg,
    c: &OcSide,
    wt_side: Side,
    dir: &str,
    session: &str,
    title: &str,
) -> String {
    // launcher args: <url> <dir> <session> [password_file] (paths are not secrets)
    let pwf = c.password_file.as_deref().unwrap_or("");
    let launcher_args = format!("{} {} {} {}", q(&c.url), q(dir), q(session), q(pwf));
    let inner = match wt_side {
        Side::Wsl => format!(
            "{} -d {} --cd {} -- {} {}",
            "wsl.exe",
            q(&oc.wsl_distro),
            q(dir),
            // expanded by this (WSL) shell into an absolute path
            qp(&c.launcher),
            launcher_args
        ),
        // server-side sessions: the TUI runs on the server through ssh -t
        Side::Server => format!(
            "wsl.exe -d {} -- ssh -t {} {}",
            q(&oc.wsl_distro),
            q(&oc.server_ssh),
            q(&format!("{} {}", qp(&c.launcher), launcher_args))
        ),
    };
    format!(
        "wt={wt}; [ -x \"$wt\" ] || exit 127; cd /mnt/c 2>/dev/null || cd /; \
         timeout -k 2 15 \"$wt\" -w 0 nt --title {t} {inner} </dev/null",
        wt = q(&oc.wt),
        t = q(title),
    )
}

// ---------- global overview (island / homelab-hub) ----------
//
// `GET /api/opencode/overview`: every ACTIVE OpenCode session on every
// configured side, mapped to the hub worktree whose path is the session's
// directory. Two ssh rounds per side at most (`/session/active`, then one
// script with `/session/{id}` + `/session/{id}/permission` per id). Only ids,
// codes and numbers leave the side: never titles, directories, resources or
// messages (they can carry commands or paths).

/// Most active sessions inspected per side and refresh.
pub const OVERVIEW_MAX_SESSIONS: usize = 20;
/// curl timeout of each request inside an overview round (seconds).
const OVERVIEW_CURL_TIMEOUT: u32 = 5;
/// A refresh younger than this is served from the cache.
pub const OVERVIEW_TTL: std::time::Duration = std::time::Duration::from_secs(5);
/// `fresh` never bypasses a refresh younger than this (rate limit).
pub const OVERVIEW_FRESH_MIN: std::time::Duration = std::time::Duration::from_secs(2);
/// A side found offline (ssh 255) is not retried for this long.
pub const OVERVIEW_OFFLINE_BACKOFF: std::time::Duration = std::time::Duration::from_secs(30);

/// A worktree known to the hub (directory → worktree mapping).
#[derive(Debug, Clone, PartialEq)]
pub struct WtRef {
    pub project: String,
    pub id: i64,
    pub side: Side,
    pub path: String,
    pub managed: bool,
}

/// Why a side has no data: codes only, never free text (could leak paths).
#[derive(Debug, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OvError {
    Offline,
    Down,
    Timeout,
    Auth,
    NotConfigured,
    Error,
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct OvSide {
    pub side: Side,
    pub configured: bool,
    pub up: bool,
    pub error: Option<OvError>,
    /// epoch ms of the last real check (None = never checked)
    pub checked_at: Option<i64>,
    pub took_ms: i64,
    /// more than OVERVIEW_MAX_SESSIONS active sessions: the rest is not listed
    pub truncated: bool,
    /// up, but some listed session lacks its `/session/{id}` or
    /// `/session/{id}/permission` data (lookup failed or round 2 failed):
    /// its state/pending/permissions may be incomplete. Always present.
    pub partial: bool,
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct OvSession {
    pub side: Side,
    pub session: String,
    /// project of the worktree whose path is the session's directory
    pub project: Option<String>,
    /// only for MANAGED worktrees (link `#/opencode?project=&sel=&session=`)
    pub worktree_id: Option<i64>,
    pub managed: bool,
    /// running | waiting (pending permissions)
    pub state: &'static str,
    pub pending: usize,
    pub updated: Option<i64>,
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct OvPerm {
    pub side: Side,
    pub id: String,
    pub session: String,
    pub project: Option<String>,
    pub worktree_id: Option<i64>,
    /// tool kind (`bash`, `edit`…), never its resources
    pub action: String,
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct Overview {
    pub generated_at: i64,
    pub cached: bool,
    pub sides: Vec<OvSide>,
    pub sessions: Vec<OvSession>,
    pub permissions: Vec<OvPerm>,
}

/// Shell prefix that sets `pw` (escaped for curl's config syntax). A password
/// with an internal CR/LF would end the `user = "…"` line of the `-K` config
/// and inject further curl options: refused with exit 90 (same as unreadable).
fn pw_setup(c: &OcSide) -> String {
    format!(
        r#"{}; [[ $pw == *[$'\n\r']* ]] && exit 90; pw="${{pw//\\/\\\\}}"; pw="${{pw//\"/\\\"}}""#,
        pw_fragment(c)
    )
}

/// Whole-round cap of an overview script (seconds): each request gets
/// `min(OVERVIEW_CURL_TIMEOUT, remaining)`; once it is spent the remaining
/// requests are reported as curl 28 / http 000 without running.
pub const OVERVIEW_ROUND_DEADLINE: u32 = 12;

/// One bash script for one overview round: no ids = `GET /api/session/active`;
/// ids = `GET /api/session/{id}` + `GET /api/session/{id}/permission` each.
/// Output: one line per response, `key \t curl_exit \t http_code \t body`
/// (newlines/tabs of the body folded to spaces: raw ones are only JSON
/// whitespace). Keys: `active`, `s:<id>`, `p:<id>`. The password goes
/// through a `-K` fd, never through args. The round is capped at
/// OVERVIEW_ROUND_DEADLINE seconds in total (40 slow requests × 5 s would
/// otherwise hold the refresh for minutes).
pub fn overview_script(c: &OcSide, ids: &[&str]) -> Result<String> {
    overview_script_dl(c, ids, OVERVIEW_ROUND_DEADLINE)
}

fn overview_script_dl(c: &OcSide, ids: &[&str], deadline: u32) -> Result<String> {
    let base = c.url.trim_end_matches('/');
    let mut s = format!(
        r#"{setup}
D=$((SECONDS+{dl}))
r() {{ local o ec code b m=$((D-SECONDS)); ((m>0)) || {{ printf '%s\t28\t000\t\n' "$1"; return; }}; ((m>{t})) && m={t}; o=$(curl -sS -m "$m" -K <(printf 'user = "%s:%s"\n' {u} "$pw") -w '\n%{{http_code}}' "$2" 2>/dev/null); ec=$?; code=${{o##*$'\n'}}; b=${{o%$'\n'*}}; [ "$o" = "$code" ] && b=; b=${{b//$'\n'/ }}; b=${{b//$'\r'/ }}; b=${{b//$'\t'/ }}; printf '%s\t%s\t%s\t%s\n' "$1" "$ec" "$code" "$b"; }}
"#,
        setup = pw_setup(c),
        dl = deadline,
        t = OVERVIEW_CURL_TIMEOUT,
        u = q(&c.username),
    );
    if ids.is_empty() {
        s.push_str(&format!(
            "r active {}\n",
            q(&format!("{base}/api/session/active"))
        ));
    }
    for id in ids {
        let id = check_id(id)?;
        s.push_str(&format!(
            "r {} {}\nr {} {}\n",
            q(&format!("s:{id}")),
            q(&format!("{base}/api/session/{id}")),
            q(&format!("p:{id}")),
            q(&format!("{base}/api/session/{id}/permission")),
        ));
    }
    Ok(s)
}

/// One parsed overview response.
#[derive(Debug, Clone, PartialEq)]
pub struct OvResp {
    pub curl: i32,
    pub http: u16,
    pub body: Value,
}

impl OvResp {
    /// Payload when 2xx (`data` unwrapped), else None.
    pub fn data(&self) -> Option<Value> {
        (self.curl == 0 && (200..300).contains(&self.http))
            .then(|| self.body.get("data").cloned().unwrap_or(self.body.clone()))
    }
    pub fn error(&self) -> Option<OvError> {
        match (self.curl, self.http) {
            (0, 200..=299) => None,
            (7, _) => Some(OvError::Down),
            (28, _) => Some(OvError::Timeout),
            (0, 401) => Some(OvError::Auth),
            _ => Some(OvError::Error),
        }
    }
}

pub fn parse_overview(stdout: &str) -> std::collections::HashMap<String, OvResp> {
    stdout
        .lines()
        .filter_map(|l| {
            let mut p = l.splitn(4, '\t');
            let key = p.next()?.to_string();
            let curl = p.next()?.trim().parse().ok()?;
            let http = p.next()?.trim().parse().unwrap_or(0);
            let body = p.next().unwrap_or("").trim();
            let body = serde_json::from_str(body).unwrap_or(Value::Null);
            Some((key, OvResp { curl, http, body }))
        })
        .collect()
}

fn norm_dir(d: &str) -> &str {
    let t = d.trim_end_matches('/');
    if t.is_empty() {
        d
    } else {
        t
    }
}

/// Short tool kind only (`bash`, `edit`, `external_directory`…).
fn safe_action(a: &str) -> String {
    a.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
        .take(40)
        .collect()
}

/// Pure mapping: `active` = `/session/active` data, `per_session` = (id,
/// `/session/{id}` data, `/session/{id}/permission` data) — Null when that
/// request failed. Directory → worktree of the SAME side by exact path;
/// unknown or unmanaged directories → `managed: false` (no worktree_id).
pub fn overview_view(
    side: Side,
    active: &Value,
    per_session: &[(String, Value, Value)],
    wts: &[WtRef],
) -> (Vec<OvSession>, Vec<OvPerm>) {
    let mut sessions = vec![];
    let mut perms = vec![];
    for (id, s, p) in per_session {
        if check_id(id).is_err() || active.get(id).is_none() {
            continue;
        }
        let wt = s
            .pointer("/location/directory")
            .and_then(Value::as_str)
            .and_then(|d| {
                wts.iter()
                    .find(|w| w.side == side && norm_dir(&w.path) == norm_dir(d))
            });
        let managed = wt.is_some_and(|w| w.managed);
        let project = wt.map(|w| w.project.clone());
        let worktree_id = wt.filter(|w| w.managed).map(|w| w.id);
        let mine: Vec<&Value> = p
            .as_array()
            .map(|a| a.as_slice())
            .unwrap_or_default()
            .iter()
            .filter(|x| x["sessionID"].as_str().is_none_or(|sid| sid == id))
            .filter(|x| x["id"].as_str().is_some_and(|i| check_id(i).is_ok()))
            .collect();
        for x in &mine {
            perms.push(OvPerm {
                side,
                id: x["id"].as_str().unwrap_or_default().to_string(),
                session: id.clone(),
                project: project.clone(),
                worktree_id,
                action: safe_action(x["action"].as_str().unwrap_or_default()),
            });
        }
        sessions.push(OvSession {
            side,
            session: id.clone(),
            project,
            worktree_id,
            managed,
            state: if mine.is_empty() {
                "running"
            } else {
                "waiting"
            },
            pending: mine.len(),
            updated: s.pointer("/time/updated").and_then(Value::as_i64),
        });
    }
    (sessions, perms)
}

/// One side of an overview refresh, prepared under the hub lock.
pub struct OverviewJob {
    pub side: Side,
    /// None = no `[opencode.<side>]`
    pub client: Option<Client>,
    /// worktrees of this side, all projects
    pub wts: Vec<WtRef>,
}

pub struct SideResult {
    pub side: OvSide,
    pub sessions: Vec<OvSession>,
    pub permissions: Vec<OvPerm>,
}

impl SideResult {
    fn empty(side: Side, configured: bool, error: OvError, checked_at: Option<i64>) -> Self {
        Self {
            side: OvSide {
                side,
                configured,
                up: false,
                error: Some(error),
                checked_at,
                took_ms: 0,
                truncated: false,
                partial: false,
            },
            sessions: vec![],
            permissions: vec![],
        }
    }
}

impl OverviewJob {
    fn round(c: &Client, ids: &[&str]) -> std::result::Result<String, OvError> {
        let s = overview_script(&c.cfg, ids).map_err(|_| OvError::Error)?;
        match c.exec.sh(&s) {
            Err(ExecError::Offline(_)) => Err(OvError::Offline),
            Err(_) => Err(OvError::Error),
            Ok(o) if o.code == 90 => Err(OvError::Auth),
            Ok(o) if !o.ok() => Err(OvError::Error),
            Ok(o) => Ok(o.stdout),
        }
    }

    /// Runs WITHOUT the hub lock (1-2 ssh on WSL).
    pub fn run(&self) -> SideResult {
        let Some(c) = &self.client else {
            return SideResult::empty(self.side, false, OvError::NotConfigured, None);
        };
        let t0 = std::time::Instant::now();
        let checked = crate::state::now_ms();
        let took = |t0: std::time::Instant| t0.elapsed().as_millis() as i64;
        let fail = |e: OvError| {
            let mut r = SideResult::empty(self.side, true, e, Some(checked));
            r.side.took_ms = took(t0);
            r
        };
        let out = match Self::round(c, &[]) {
            Ok(o) => o,
            Err(e) => return fail(e),
        };
        let r1 = parse_overview(&out);
        let Some(act) = r1.get("active") else {
            return fail(OvError::Error);
        };
        let Some(active) = act.data() else {
            return fail(act.error().unwrap_or(OvError::Error));
        };
        let mut ids: Vec<&str> = active
            .as_object()
            .map(|m| m.keys().map(String::as_str).collect())
            .unwrap_or_default();
        ids.retain(|i| check_id(i).is_ok());
        ids.sort_unstable();
        let truncated = ids.len() > OVERVIEW_MAX_SESSIONS;
        ids.truncate(OVERVIEW_MAX_SESSIONS);
        let (r2, round2_failed) = if ids.is_empty() {
            (Default::default(), false)
        } else {
            match Self::round(c, &ids) {
                Ok(o) => (parse_overview(&o), false),
                Err(OvError::Offline) => return fail(OvError::Offline),
                // per-session data missing: sessions still counted, unmapped,
                // and the side is flagged `partial`
                Err(_) => (Default::default(), true),
            }
        };
        let get = |k: String| r2.get(&k).and_then(OvResp::data);
        let mut partial = round2_failed;
        let per: Vec<(String, Value, Value)> = ids
            .iter()
            .map(|i| {
                let (s, p) = (get(format!("s:{i}")), get(format!("p:{i}")));
                partial |= s.is_none() || p.is_none();
                (
                    i.to_string(),
                    s.unwrap_or(Value::Null),
                    p.unwrap_or(Value::Null),
                )
            })
            .collect();
        let (sessions, permissions) = overview_view(self.side, &active, &per, &self.wts);
        SideResult {
            side: OvSide {
                side: self.side,
                configured: true,
                up: true,
                error: None,
                checked_at: Some(checked),
                took_ms: took(t0),
                truncated,
                partial,
            },
            sessions,
            permissions,
        }
    }
}

type Clock = Box<dyn Fn() -> std::time::Instant + Send + Sync>;

#[derive(Default)]
struct OvState {
    last: Option<(std::time::Instant, Overview)>,
    /// side offline until, + its last real check
    backoff: Vec<(Side, std::time::Instant, Option<i64>)>,
}

/// On-demand cache of the overview: TTL 5 s, single-flight refresh (while one
/// runs, others get the previous result), per-side 30 s backoff when offline.
/// No background work: nothing runs unless someone asks.
pub struct OverviewCache {
    st: std::sync::Mutex<OvState>,
    refresh: std::sync::Mutex<()>,
    clock: Clock,
}

impl Default for OverviewCache {
    fn default() -> Self {
        Self::with_clock(Box::new(std::time::Instant::now))
    }
}

impl OverviewCache {
    pub fn with_clock(clock: Clock) -> Self {
        Self {
            st: Default::default(),
            refresh: Default::default(),
            clock,
        }
    }

    fn st(&self) -> std::sync::MutexGuard<'_, OvState> {
        self.st.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn cached(&self, max_age: Option<std::time::Duration>) -> Option<Overview> {
        let now = (self.clock)();
        let st = self.st();
        let (t, ov) = st.last.as_ref()?;
        if max_age.is_some_and(|m| now.saturating_duration_since(*t) >= m) {
            return None;
        }
        let mut ov = ov.clone();
        ov.cached = true;
        Some(ov)
    }

    /// `prepare` (hub lock) is only called when a refresh actually runs.
    pub fn get(
        &self,
        fresh: bool,
        prepare: impl FnOnce() -> Result<Vec<OverviewJob>>,
    ) -> Result<Overview> {
        if !fresh {
            if let Some(ov) = self.cached(Some(OVERVIEW_TTL)) {
                return Ok(ov);
            }
        } else if let Some(ov) = self.cached(Some(OVERVIEW_FRESH_MIN)) {
            // `?fresh=1` is reachable from the tailnet: it may skip the TTL,
            // never hammer WSL with back-to-back ssh rounds
            return Ok(ov);
        }
        let _g = match self.refresh.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                // single flight: serve the previous result, else wait for it
                if let Some(ov) = self.cached(None) {
                    return Ok(ov);
                }
                self.refresh.lock().unwrap_or_else(|p| p.into_inner())
            }
        };
        // re-check under the refresh lock: one may have finished while we waited
        let max_age = if fresh {
            OVERVIEW_FRESH_MIN
        } else {
            OVERVIEW_TTL
        };
        if let Some(ov) = self.cached(Some(max_age)) {
            return Ok(ov);
        }
        let jobs = prepare()?;
        let now = (self.clock)();
        let skip: Vec<(Side, Option<i64>)> = self
            .st()
            .backoff
            .iter()
            .filter(|(_, until, _)| now < *until)
            .map(|(s, _, c)| (*s, *c))
            .collect();
        let meta: Vec<(Side, bool)> = jobs.iter().map(|j| (j.side, j.client.is_some())).collect();
        // both sides in parallel: a sleeping PC never delays the server side
        let results: Vec<SideResult> = std::thread::scope(|sc| {
            let hs: Vec<_> = jobs
                .into_iter()
                .map(|j| {
                    let sk = skip.iter().find(|(s, _)| *s == j.side).copied();
                    sc.spawn(move || match sk {
                        Some((s, c)) if j.client.is_some() => {
                            SideResult::empty(s, true, OvError::Offline, c)
                        }
                        _ => j.run(),
                    })
                })
                .collect();
            hs.into_iter()
                .zip(&meta)
                .map(|(h, (s, c))| {
                    h.join()
                        .unwrap_or_else(|_| SideResult::empty(*s, *c, OvError::Error, None))
                })
                .collect()
        });
        let done = (self.clock)();
        let mut ov = Overview {
            generated_at: crate::state::now_ms(),
            cached: false,
            sides: vec![],
            sessions: vec![],
            permissions: vec![],
        };
        let mut st = self.st();
        for r in results {
            let s = r.side.side;
            let skipped = skip.iter().any(|(k, _)| *k == s);
            if !skipped {
                st.backoff.retain(|(k, _, _)| *k != s);
                if r.side.error == Some(OvError::Offline) {
                    st.backoff
                        .push((s, done + OVERVIEW_OFFLINE_BACKOFF, r.side.checked_at));
                }
            }
            ov.sides.push(r.side);
            ov.sessions.extend(r.sessions);
            ov.permissions.extend(r.permissions);
        }
        st.last = Some((done, ov.clone()));
        Ok(ov)
    }
}

// ---------- hub integration ----------

/// Where an OpenCode request goes: the side's server + the worktree directory.
#[derive(Debug, Serialize, Clone)]
pub struct Target {
    pub side: Side,
    pub dir: Option<String>,
    pub worktree_id: Option<i64>,
    pub branch: Option<String>,
}

/// Prepared under the hub lock, run without it (prompt waits take minutes).
pub struct Oc {
    pub client: Client,
    pub target: Target,
    pub oc: OpenCodeCfg,
    pub pc: Box<dyn Exec>,
}

const TIMEOUT_MARK: &str = "no respondió a tiempo";
/// Longest synchronous wait accepted (seconds).
pub const MAX_WAIT: u32 = 600;

impl crate::hub::Hub {
    /// Resolve the target: worktree `sel` (its side + path), else an explicit
    /// `dir` on `side`, else the ACTIVE worktree — so every project/worktree
    /// talks to its own directory with no extra arguments.
    pub fn oc(
        &self,
        project: Option<&str>,
        sel: Option<&str>,
        side: Option<Side>,
        dir: Option<&str>,
    ) -> Result<Oc> {
        let t = if let Some(sel) = sel.filter(|s| !s.is_empty()) {
            let w = self.resolve(project, sel)?;
            Target {
                side: w.side,
                dir: Some(w.path),
                worktree_id: Some(w.id),
                branch: w.branch,
            }
        } else {
            let active = self.where_()?;
            match dir.filter(|d| !d.is_empty()) {
                Some(d) => Target {
                    side: side
                        .or(active.as_ref().map(|a| a.side))
                        .unwrap_or(Side::Server),
                    dir: Some(d.to_string()),
                    worktree_id: None,
                    branch: None,
                },
                None => match active.filter(|a| side.is_none_or(|s| s == a.side)) {
                    Some(a) => Target {
                        side: a.side,
                        dir: Some(a.path),
                        worktree_id: Some(a.worktree_id),
                        branch: a.branch,
                    },
                    None => Target {
                        side: side.unwrap_or(Side::Server),
                        dir: None,
                        worktree_id: None,
                        branch: None,
                    },
                },
            }
        };
        let cfg = self.cfg.opencode.side(t.side).cloned().with_context(|| {
            format!(
                "OpenCode no configurado para el lado {} ([opencode.{}])",
                t.side, t.side
            )
        })?;
        if t.dir.as_deref().is_some_and(|d| !d.starts_with('/')) {
            bail!("directorio no absoluto: {:?}", t.dir);
        }
        Ok(Oc {
            client: Client {
                exec: self.exec(t.side),
                cfg,
                side: t.side,
            },
            target: t,
            oc: self.cfg.opencode.clone(),
            pc: self.exec(Side::Wsl),
        })
    }

    /// Overview jobs (WSL first, then server), prepared under the hub lock:
    /// each side's client (None = not configured) + every worktree the hub
    /// knows on that side, all projects (managed and externo).
    pub fn oc_overview_prepare(&self) -> Result<Vec<OverviewJob>> {
        let mut wts = vec![];
        for name in self.cfg.projects.keys() {
            for w in self.state.list(name)? {
                wts.push(WtRef {
                    project: w.project,
                    id: w.id,
                    side: w.side,
                    path: w.path,
                    managed: w.managed,
                });
            }
        }
        Ok([Side::Wsl, Side::Server]
            .into_iter()
            .map(|s| OverviewJob {
                side: s,
                client: self.cfg.opencode.side(s).cloned().map(|cfg| Client {
                    exec: self.exec(s),
                    cfg,
                    side: s,
                }),
                wts: wts.iter().filter(|w| w.side == s).cloned().collect(),
            })
            .collect())
    }
}

impl Oc {
    fn dir(&self) -> Result<&str> {
        self.target
            .dir
            .as_deref()
            .context("sin worktree activo: indica sel (worktree) o dir")
    }

    /// Server info, or why it's unreachable.
    pub fn status(&self) -> Value {
        let base = json!({ "target": self.target, "url": self.client.cfg.url,
                           "can_start": self.client.cfg.start.is_some() });
        let mut v = base;
        match self.client.raw("GET", "/api/info", None, 5) {
            Ok((200, info)) => {
                v["up"] = json!(true);
                v["version"] = info["version"].clone();
            }
            Ok((st, _)) => {
                v["up"] = json!(false);
                v["error"] = json!(if st == 401 {
                    "contraseña rechazada (401)".to_string()
                } else {
                    format!("HTTP {st}")
                });
            }
            Err(e) => {
                v["up"] = json!(false);
                v["error"] = json!(e.to_string());
            }
        }
        v
    }

    /// Start the server when it's down (`start` of that side), wait until up.
    pub fn ensure(&self) -> Result<Value> {
        let s = self.status();
        if s["up"] == json!(true) {
            return Ok(json!({ "started": false, "status": s }));
        }
        let err = s["error"].as_str().unwrap_or_default();
        if err == crate::hub::PC_OFFLINE || err.contains("401") {
            bail!("{err}");
        }
        let start = self
            .client
            .cfg
            .start
            .as_deref()
            .context("OpenCode caído y sin comando `start` configurado")?;
        let o = match self.client.exec.sh(start) {
            Err(ExecError::Offline(_)) => bail!("{}", crate::hub::PC_OFFLINE),
            r => r?,
        };
        if !o.ok() {
            bail!(
                "start falló (exit {}): {}",
                o.code,
                clip(o.stderr.trim(), 300)
            );
        }
        for _ in 0..30 {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let s = self.status();
            if s["up"] == json!(true) {
                return Ok(json!({ "started": true, "status": s }));
            }
        }
        bail!(
            "OpenCode no arrancó en 30 s (revisa `start` / logs del lado {})",
            self.target.side
        )
    }

    pub fn permissions(&self) -> Result<Vec<PermView>> {
        let d = self.client.call(
            "GET",
            &format!("/api/permission/request?{}", loc_query(self.dir()?)),
            None,
        )?;
        Ok(perms_view(&d))
    }

    pub fn sessions(&self) -> Result<Vec<SessionView>> {
        let dir = self.dir()?;
        let list =
            self.client
                .call("GET", &format!("/api/session?directory={}", enc(dir)), None)?;
        let active = self.client.call("GET", "/api/session/active", None)?;
        let perms = self.client.call(
            "GET",
            &format!("/api/permission/request?{}", loc_query(dir)),
            None,
        )?;
        let perms = perms.as_array().cloned().unwrap_or_default();
        let mut v: Vec<SessionView> = list
            .as_array()
            .map(|a| a.as_slice())
            .unwrap_or_default()
            .iter()
            // the list may include other directories of the same project
            .filter(|s| s.pointer("/location/directory").and_then(|d| d.as_str()) == Some(dir))
            .map(|s| session_view(s, &active, &perms))
            .collect();
        v.sort_by_key(|a| std::cmp::Reverse(a.updated));
        Ok(v)
    }

    pub fn session(&self, id: &str) -> Result<SessionView> {
        let s = self
            .client
            .call("GET", &format!("/api/session/{}", check_id(id)?), None)?;
        let active = self.client.call("GET", "/api/session/active", None)?;
        let perms = self
            .client
            .call("GET", &format!("/api/session/{id}/permission"), None)?;
        Ok(session_view(
            &s,
            &active,
            perms.as_array().map(|a| a.as_slice()).unwrap_or_default(),
        ))
    }

    /// New session in the target directory (+ optional first prompt, async).
    pub fn create(
        &self,
        title: Option<&str>,
        prompt: Option<&str>,
        model: Option<&str>,
        agent: Option<&str>,
    ) -> Result<Value> {
        let dir = self.dir()?;
        let cfg = &self.client.cfg;
        let title = title
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| match (&self.target.branch, prompt) {
                (Some(b), _) => format!("hub: {b}"),
                (None, Some(p)) => clip(p, 40),
                _ => "hub".into(),
            });
        let body = new_session_body(
            &title,
            dir,
            model.or(cfg.default_model.as_deref()),
            agent.or(cfg.default_agent.as_deref()),
        )?;
        let s = self.client.call("POST", "/api/session", Some(&body))?;
        let id = s["id"]
            .as_str()
            .context("OpenCode no devolvió id de sesión")?
            .to_string();
        let mut out = json!({ "session": session_view(&s, &json!({}), &[]) });
        if let Some(p) = prompt.filter(|p| !p.trim().is_empty()) {
            out["queued"] = self.prompt(&id, p)?;
        }
        Ok(out)
    }

    /// Queue a prompt (returns at once; the run continues on the server).
    pub fn prompt(&self, id: &str, text: &str) -> Result<Value> {
        if text.trim().is_empty() {
            bail!("prompt vacío");
        }
        let m = self.client.call(
            "POST",
            &format!("/api/session/{}/prompt", check_id(id)?),
            Some(&json!({ "text": text })),
        )?;
        Ok(json!({ "message_id": m["id"], "delivery": m["delivery"] }))
    }

    /// Block until the session is idle or `secs` pass. Ok(true) = done.
    pub fn wait(&self, id: &str, secs: u32) -> Result<bool> {
        let secs = secs.clamp(1, MAX_WAIT);
        match self.client.raw(
            "POST",
            &format!("/api/experimental/session/{}/wait", check_id(id)?),
            Some(&json!({})),
            secs,
        ) {
            Ok((200..=299, _)) => Ok(true),
            Ok((st, v)) => bail!("OpenCode {st} esperando la sesión: {}", err_text(&v)),
            Err(e) if e.to_string().contains(TIMEOUT_MARK) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn messages(&self, id: &str, n: usize, max: usize) -> Result<Vec<MsgView>> {
        let d = self.client.call(
            "GET",
            &format!(
                "/api/session/{}/message?limit={}",
                check_id(id)?,
                n.clamp(1, 200)
            ),
            None,
        )?;
        Ok(messages_view(&d, n, max))
    }

    pub fn interrupt(&self, id: &str) -> Result<Value> {
        self.client.call(
            "POST",
            &format!("/api/session/{}/interrupt", check_id(id)?),
            Some(&json!({})),
        )
    }

    /// Reply to a permission request; the session is looked up when not given.
    pub fn reply(
        &self,
        request: &str,
        decision: Decision,
        message: Option<&str>,
        session: Option<&str>,
    ) -> Result<Value> {
        check_id(request)?;
        let sid = match session.filter(|s| !s.is_empty()) {
            Some(s) => s.to_string(),
            None => self
                .permissions()?
                .into_iter()
                .find(|p| p.id == request)
                .map(|p| p.session)
                .with_context(|| {
                    format!("permiso {request} no está pendiente en este directorio")
                })?,
        };
        let mut body = json!({ "decision": decision });
        if let Some(m) = message.filter(|m| !m.is_empty()) {
            body["message"] = json!(m);
        }
        self.client.call(
            "POST",
            &format!(
                "/api/session/{}/permission/{request}/reply",
                check_id(&sid)?
            ),
            Some(&body),
        )?;
        Ok(json!({ "replied": request, "session": sid, "decision": decision }))
    }

    pub fn session_diff(&self, id: &str, max_patch: usize) -> Result<Vec<FileDiff>> {
        let d = self
            .client
            .call("GET", &format!("/api/session/{}/diff", check_id(id)?), None)?;
        Ok(diff_view(&d, max_patch))
    }

    /// Working-tree status (+ patches for `mode` working|branch|committed).
    pub fn vcs(&self, mode: &str, max_patch: usize) -> Result<Vec<FileDiff>> {
        if !["working", "branch", "committed"].contains(&mode) {
            bail!("mode debe ser working|branch|committed");
        }
        let d = self.client.call(
            "GET",
            &format!("/api/vcs/diff?mode={mode}&{}", loc_query(self.dir()?)),
            None,
        )?;
        Ok(diff_view(&d, max_patch))
    }

    /// The Windows Terminal command for "OpenCode en PC" (not run).
    pub fn attach_cmd(&self, session: &str) -> Result<String> {
        let title = format!(
            "OpenCode {}",
            self.target.branch.as_deref().unwrap_or("hub")
        );
        Ok(attach_script(
            &self.oc,
            &self.client.cfg,
            self.target.side,
            self.dir()?,
            check_id(session)?,
            &title,
        ))
    }

    /// "OpenCode en PC": open a Windows Terminal tab on Raul's PC attached to
    /// the session (runs on WSL through interop).
    pub fn open_pc(&self, session: &str) -> Result<String> {
        let s = self.attach_cmd(session)?;
        match self.pc.sh(&s) {
            Err(ExecError::Offline(_)) => bail!("{}", crate::hub::PC_OFFLINE),
            Err(e) => Err(e.into()),
            Ok(o) if o.code == 127 => bail!("no se encontró wt.exe en la PC ([opencode] wt)"),
            Ok(o) if !o.ok() => bail!(
                "wt.exe falló (exit {}): {}",
                o.code,
                clip(o.stderr.trim(), 300)
            ),
            Ok(_) => Ok(format!(
                "sesión {session} abierta en Windows Terminal de la PC"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::LocalExec;

    fn side(url: &str, pwf: Option<&str>) -> OcSide {
        OcSide {
            url: url.into(),
            password_file: pwf.map(str::to_string),
            password_env: None,
            username: "opencode".into(),
            default_model: None,
            default_agent: None,
            bin: "opencode".into(),
            start: None,
            launcher: "~/.local/bin/oc-attach".into(),
        }
    }

    #[test]
    fn config_parses() {
        let c: crate::config::Config = crate::config::Config::parse(
            "[opencode.server]\nurl = \"http://127.0.0.1:4196\"\npassword_file = \"~/.config/hub-work/oc.pw\"\ndefault_model = \"opencode/big-pickle\"\nstart = \"systemctl --user start opencode-serve\"\n[opencode.wsl]\nurl = \"http://127.0.0.1:4096\"\n[projects.x.server]\nrepo_path=\"/r\"\nworktree_root=\"/w\"\nport_base=1\n",
        )
        .unwrap();
        let s = c.opencode.side(Side::Server).unwrap();
        assert_eq!(s.username, "opencode");
        assert_eq!(s.default_model.as_deref(), Some("opencode/big-pickle"));
        assert_eq!(c.opencode.side(Side::Wsl).unwrap().bin, "opencode");
        assert_eq!(c.opencode.wsl_distro, "Ubuntu");
        assert!(c.opencode.wt.ends_with("wt.exe"));
        let none = crate::config::Config::parse(
            "[projects.x.server]\nrepo_path=\"/r\"\nworktree_root=\"/w\"\nport_base=1\n",
        )
        .unwrap();
        assert!(none.opencode.side(Side::Server).is_none());
    }

    #[test]
    fn encodes_location_query() {
        assert_eq!(enc("/a b/ñ"), "%2Fa%20b%2F%C3%B1");
        assert_eq!(loc_query("/x"), "location%5Bdirectory%5D=%2Fx");
    }

    #[test]
    fn ids_are_validated() {
        assert!(check_id("ses_da0186fc0ffeXVBsM1wZzpJxUR").is_ok());
        assert!(check_id("../x").is_err());
        assert!(check_id("a b").is_err());
        assert!(check_id("").is_err());
    }

    #[test]
    fn password_never_in_args_and_reaches_curl() {
        // a fake curl on PATH prints its argv and the -K config it received
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("curl");
        std::fs::write(
            &bin,
            "#!/bin/bash\nfor a in \"$@\"; do echo \"ARG:$a\"; done\nwhile [ $# -gt 0 ]; do [ \"$1\" = -K ] && cat \"$2\"; shift; done\nprintf '{\"data\":1}\\n200'\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let pwf = d.path().join("pw");
        std::fs::write(&pwf, "s3cr\"et\\x\n").unwrap();
        let c = side("http://127.0.0.1:1", Some(pwf.to_str().unwrap()));
        let s = curl_script(&c, "GET", "/api/info", false, 5);
        assert!(!s.contains("s3cr"));
        let ex = LocalExec {
            prelude: vec![format!("PATH={}:$PATH", d.path().display())],
        };
        let o = ex.sh(&s).unwrap();
        let args: Vec<&str> = o.stdout.lines().filter(|l| l.starts_with("ARG:")).collect();
        assert!(args.iter().all(|a| !a.contains("s3cr")), "{args:?}");
        // escaped for curl's config syntax (trailing newline dropped by $(<))
        assert!(
            o.stdout.contains(r#"user = "opencode:s3cr\"et\\x""#),
            "{}",
            o.stdout
        );
        assert_eq!(parse_response(&o.stdout).unwrap().0, 200);
    }

    #[test]
    fn transport_errors_are_actionable() {
        let c = Client {
            exec: Box::new(LocalExec::default()),
            cfg: side("http://127.0.0.1:9", None),
            side: Side::Server,
        };
        let e = c.call("GET", "/api/info", None).unwrap_err().to_string();
        assert!(e.contains("no está corriendo"), "{e}");
        let c = Client {
            exec: Box::new(LocalExec::default()),
            cfg: side("http://127.0.0.1:9", Some("/nonexistent/pw")),
            side: Side::Server,
        };
        assert!(c
            .call("GET", "/x", None)
            .unwrap_err()
            .to_string()
            .contains("contraseña"));
    }

    #[test]
    fn parses_status_line() {
        let (s, v) = parse_response("{\"data\":{\"a\":1}}\n200").unwrap();
        assert_eq!(s, 200);
        assert_eq!(v["data"]["a"], 1);
        assert_eq!(parse_response("\n204").unwrap(), (204, Value::Null));
    }

    #[test]
    fn condenses_sessions_messages_perms() {
        let s = json!({"id":"ses_1","title":"t","model":{"providerID":"opencode","id":"big-pickle"},
            "time":{"created":1,"updated":5,"busy":4,"idle":3},"location":{"directory":"/d"}});
        let perms = vec![
            json!({"id":"per_1","sessionID":"ses_1","action":"read","resources":[".env"],"save":["*"]}),
        ];
        let v = session_view(&s, &json!({}), &perms);
        assert_eq!(v.status, "busy");
        assert_eq!(v.pending, 1);
        assert_eq!(v.model.as_deref(), Some("opencode/big-pickle"));
        let idle = json!({"id":"ses_2","time":{"busy":1,"idle":2}});
        assert_eq!(session_view(&idle, &json!({}), &[]).status, "idle");
        assert_eq!(
            session_view(&idle, &json!({"ses_2":{"type":"running"}}), &[]).status,
            "busy"
        );

        let msgs = json!([
            {"id":"m3","type":"idle","outcome":"succeeded","time":{"created":3}},
            {"id":"m2","type":"assistant","agent":"build","time":{"created":2},"content":[
                {"type":"reasoning","text":"secret thoughts"},{"type":"text","text":"hello"},
                {"type":"tool","name":"read","state":{"status":"completed"}}]},
            {"id":"m1","type":"user","text":"hi","time":{"created":1}}]);
        let m = messages_view(&msgs, 10, 100);
        assert_eq!(
            m.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(),
            ["m1", "m2", "m3"]
        );
        assert_eq!(m[1].text, "hello");
        assert_eq!(m[1].tools, ["read completed"]);
        assert_eq!(m[2].outcome.as_deref(), Some("succeeded"));
        assert_eq!(messages_view(&msgs, 1, 100)[0].id, "m3");
        assert_eq!(
            messages_view(&json!([{"id":"x","type":"user","text":"abcdef"}]), 5, 3)[0].text,
            "abc…"
        );
        let p = perms_view(&json!(perms));
        assert_eq!(p[0].resources, [".env"]);
        assert_eq!(p[0].session, "ses_1");
    }

    #[test]
    fn secret_patches_are_redacted() {
        let d = diff_view(
            &json!([{"file":".env","patch":"+TOKEN=x","additions":1,"deletions":0,"status":"added"},
                    {"file":"src/a.ts","patch":"+ok","additions":1,"deletions":0}]),
            1000,
        );
        assert!(!d[0].patch.as_ref().unwrap().contains("TOKEN"));
        assert_eq!(d[1].patch.as_deref(), Some("+ok"));
        assert!(is_secret("a/.env.local") && is_secret(".npmrc") && !is_secret("env.ts"));
    }

    #[test]
    fn session_body() {
        let b = new_session_body("t", "/d", Some("opencode/big-pickle"), Some("plan")).unwrap();
        assert_eq!(b["model"]["providerID"], "opencode");
        assert_eq!(b["model"]["id"], "big-pickle");
        assert_eq!(b["agent"], "plan");
        assert_eq!(b["location"]["directory"], "/d");
        assert!(new_session_body("t", "/d", Some("nomodel"), None).is_err());
        assert!(new_session_body("t", "/d", None, None)
            .unwrap()
            .get("model")
            .is_none());
        assert!("always".parse::<Decision>().is_ok() && "x".parse::<Decision>().is_err());
    }

    #[test]
    fn attach_command_wsl_and_server() {
        let oc = OpenCodeCfg {
            wt: default_wt(),
            wsl_distro: "Ubuntu".into(),
            server_ssh: "homelab".into(),
            ..Default::default()
        };
        let mut c = side("http://127.0.0.1:4096", Some("~/.config/hub-work/oc.pw"));
        let s = attach_script(
            &oc,
            &c,
            Side::Wsl,
            "/home/user/Yape/wt/a b",
            "ses_1",
            "OC a",
        );
        assert!(s.contains("\"$wt\" -w 0 nt --title 'OC a' wsl.exe -d 'Ubuntu' --cd '/home/user/Yape/wt/a b' -- \"$HOME\"/'.local/bin/oc-attach' 'http://127.0.0.1:4096' '/home/user/Yape/wt/a b' 'ses_1' '~/.config/hub-work/oc.pw'"), "{s}");
        assert!(!s.to_lowercase().contains("opencode_password"));
        c.launcher = "/usr/local/bin/oc-attach".into();
        let s = attach_script(&oc, &c, Side::Server, "/srv/x", "ses_2", "OC");
        assert!(
            s.contains("wsl.exe -d 'Ubuntu' -- ssh -t 'homelab' "),
            "{s}"
        );
        assert!(s.contains("/usr/local/bin/oc-attach"));
        // the script is valid bash; with a missing wt.exe it exits 127 (nothing launched)
        let o = LocalExec::default()
            .sh(&s.replacen(&default_wt(), "/nonexistent/wt.exe", 1))
            .unwrap();
        assert_eq!(o.code, 127);
    }
    // ---------- overview ----------

    fn wt(project: &str, id: i64, side: Side, path: &str, managed: bool) -> WtRef {
        WtRef {
            project: project.into(),
            id,
            side,
            path: path.into(),
            managed,
        }
    }

    fn ov_fixture() -> (Value, Vec<(String, Value, Value)>, Vec<WtRef>) {
        let active = json!({"ses_a":{"type":"running"},"ses_b":{"type":"running"},
                            "ses_c":{"type":"running"},"ses_d":{"type":"running"}});
        let per = vec![
            (
                "ses_a".to_string(),
                json!({"id":"ses_a","title":"rm -rf secret","location":{"directory":"/w/a/"},"time":{"updated":42}}),
                json!([{"id":"per_1","sessionID":"ses_a","action":"bash","resources":["rm -rf /tmp/x"],"save":["rm *"]},
                       {"id":"per_other","sessionID":"ses_zz","action":"edit"},
                       {"id":"../bad","sessionID":"ses_a","action":"bash"}]),
            ),
            (
                "ses_b".to_string(),
                json!({"id":"ses_b","location":{"directory":"/w/ext"}}),
                json!([]),
            ),
            (
                "ses_c".to_string(),
                json!({"id":"ses_c","location":{"directory":"/unknown"}}),
                json!([]),
            ),
            ("ses_d".to_string(), Value::Null, Value::Null),
            // not active: never listed
            (
                "ses_x".to_string(),
                json!({"id":"ses_x","location":{"directory":"/w/a"}}),
                json!([]),
            ),
        ];
        let wts = vec![
            wt("yape", 27, Side::Wsl, "/w/a", true),
            wt("yape", 30, Side::Wsl, "/w/ext", false),
            wt("hub-work", 5, Side::Server, "/w/a", true),
        ];
        (active, per, wts)
    }

    #[test]
    fn overview_view_maps_state_pending_and_worktrees() {
        let (active, per, wts) = ov_fixture();
        let (s, p) = overview_view(Side::Wsl, &active, &per, &wts);
        let ids: Vec<&str> = s.iter().map(|x| x.session.as_str()).collect();
        assert_eq!(ids, ["ses_a", "ses_b", "ses_c", "ses_d"]);
        assert_eq!(
            (s[0].state, s[0].pending, s[0].managed, s[0].worktree_id),
            ("waiting", 1, true, Some(27))
        );
        assert_eq!(s[0].project.as_deref(), Some("yape"));
        assert_eq!(s[0].updated, Some(42));
        // externo worktree: counted, project known, no worktree id (no link)
        assert_eq!(
            (
                s[1].state,
                s[1].managed,
                s[1].worktree_id,
                s[1].project.as_deref()
            ),
            ("running", false, None, Some("yape"))
        );
        // unknown dir / failed lookup: unmapped
        assert!(s[2..].iter().all(|x| !x.managed && x.project.is_none()));
        assert_eq!(p.len(), 1);
        assert_eq!(
            (
                p[0].id.as_str(),
                p[0].session.as_str(),
                p[0].action.as_str(),
                p[0].worktree_id
            ),
            ("per_1", "ses_a", "bash", Some(27))
        );
        // same path on the other side maps to that side's worktree only
        let (s, _) = overview_view(Side::Server, &active, &per, &wts);
        assert_eq!(s[0].worktree_id, Some(5));
        assert_eq!(s[0].project.as_deref(), Some("hub-work"));
        assert!(!s[1].managed && s[1].project.is_none());
    }

    #[test]
    fn overview_never_carries_titles_paths_or_resources() {
        let (active, per, wts) = ov_fixture();
        let (sessions, permissions) = overview_view(Side::Wsl, &active, &per, &wts);
        let ov = Overview {
            generated_at: 1,
            cached: false,
            sides: vec![SideResult::empty(Side::Server, false, OvError::NotConfigured, None).side],
            sessions,
            permissions,
        };
        let txt = serde_json::to_string(&ov).unwrap();
        for k in [
            "\"title\"",
            "\"directory\"",
            "\"resources\"",
            "\"save\"",
            "\"message\"",
            "/w/",
            "rm -rf",
            "rm *",
        ] {
            assert!(!txt.contains(k), "{k} leaked: {txt}");
        }
        assert!(txt.contains("\"error\":\"not_configured\""), "{txt}");
        assert_eq!(safe_action("bash; rm -rf /"), "bashrm-rf");
    }

    #[test]
    fn overview_script_validates_ids_and_hides_password() {
        let c = side("http://127.0.0.1:4096/", Some("~/.config/hub-work/oc.pw"));
        assert!(overview_script(&c, &["ses_ok", "../x"]).is_err());
        assert!(overview_script(&c, &["a b"]).is_err());
        let one = overview_script(&c, &["ses_1"]).unwrap();
        assert_eq!(one.matches("\nr ").count(), 2, "{one}");
        assert!(one.contains("'http://127.0.0.1:4096/api/session/ses_1'"));
        assert!(one.contains("'http://127.0.0.1:4096/api/session/ses_1/permission'"));
        assert!(!one.contains("api/session/active"));
        let act = overview_script(&c, &[]).unwrap();
        assert_eq!(act.matches("\nr ").count(), 1);
        assert!(act.contains("'http://127.0.0.1:4096/api/session/active'"));
        for s in [&one, &act] {
            assert!(!s.contains(" -u "), "{s}");
            assert!(s.contains("-K <("), "{s}");
        }
    }

    /// Fake curl: logs argv, answers by URL with multi-line JSON bodies.
    fn fake_curl(dir: &std::path::Path) {
        let bin = dir.join("curl");
        std::fs::write(
            &bin,
            r#"#!/bin/bash
url="${@: -1}"
for a in "$@"; do echo "ARG:$a" >> "$(dirname "$0")/argv.log"; done
while [ $# -gt 0 ]; do [ "$1" = -K ] && cat "$2" >> "$(dirname "$0")/cfg.log"; shift; done
case "$url" in
  */api/session/active) printf '{\n "data": {"ses_a": {"type": "running"},\n\t"ses_b": {"type": "running"}}}\n200' ;;
  */api/session/ses_a) printf '{"data":{"id":"ses_a","title":"t","location":{"directory":"/w/a"}}}\n200' ;;
  */api/session/ses_a/permission) printf '{"data":[{"id":"per_1","sessionID":"ses_a","action":"bash"}]}\n200' ;;
  */api/session/ses_b) printf '{"error":"boom"}\n500' ;;
  */api/session/ses_b/permission) exit 28 ;;
esac
"#,
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn overview_job_runs_two_rounds_through_fake_curl() {
        let d = tempfile::tempdir().unwrap();
        fake_curl(d.path());
        let pwf = d.path().join("pw");
        std::fs::write(&pwf, "s3cr\"et\n").unwrap();
        let job = OverviewJob {
            side: Side::Wsl,
            client: Some(Client {
                exec: Box::new(LocalExec {
                    prelude: vec![format!("PATH={}:$PATH", d.path().display())],
                }),
                cfg: side("http://127.0.0.1:4096", Some(pwf.to_str().unwrap())),
                side: Side::Wsl,
            }),
            wts: vec![wt("yape", 27, Side::Wsl, "/w/a", true)],
        };
        let r = job.run();
        assert!(
            r.side.up && r.side.configured && r.side.error.is_none(),
            "{:?}",
            r.side
        );
        assert_eq!(r.sessions.len(), 2);
        assert_eq!(r.sessions[0].worktree_id, Some(27));
        assert_eq!(r.sessions[0].state, "waiting");
        // ses_b lookups failed (500 / curl timeout): still counted, unmapped
        assert_eq!(
            (r.sessions[1].managed, r.sessions[1].state),
            (false, "running")
        );
        assert_eq!(r.permissions.len(), 1);
        // B2: ses_b lookups failed → flagged, never a silent clean `up`
        assert!(r.side.partial, "{:?}", r.side);
        let argv = std::fs::read_to_string(d.path().join("argv.log")).unwrap();
        assert!(!argv.contains("s3cr"), "{argv}");
        assert_eq!(argv.matches("ARG:-K").count(), 5, "1 + 2x2 requests");
        // per-request timeout: min(5, remaining of the 12 s round)
        assert_eq!(argv.matches("ARG:-m\nARG:5\n").count(), 5, "{argv}");
        let cfg = std::fs::read_to_string(d.path().join("cfg.log")).unwrap();
        assert!(cfg.contains(r#"user = "opencode:s3cr\"et""#), "{cfg}");
        // server down / bad password are codes, not text
        let mut job = job;
        job.client.as_mut().unwrap().cfg.url = "http://127.0.0.1:9".into();
        job.client.as_mut().unwrap().exec = Box::new(LocalExec::default());
        assert_eq!(job.run().side.error, Some(OvError::Down));
        job.client.as_mut().unwrap().cfg.password_file = Some("/nonexistent/pw".into());
        assert_eq!(job.run().side.error, Some(OvError::Auth));
        job.client = None;
        let r = job.run();
        assert_eq!(
            (r.side.configured, r.side.error),
            (false, Some(OvError::NotConfigured))
        );
    }

    #[test]
    fn parse_overview_lines() {
        let m = parse_overview("active\t0\t200\t{\"data\":{}}\ns:x\t7\t000\t\np:x\t0\t401\t{}\n");
        assert_eq!(m["active"].data(), Some(json!({})));
        assert_eq!(m["s:x"].error(), Some(OvError::Down));
        assert_eq!(m["p:x"].error(), Some(OvError::Auth));
        assert!(m["p:x"].data().is_none());
    }

    /// B1: fake curl that sleeps 1 s per request and logs the `-m` it got.
    #[test]
    fn overview_round_has_a_global_deadline() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("curl");
        std::fs::write(
            &bin,
            "#!/bin/bash\nwhile [ $# -gt 0 ]; do [ \"$1\" = -m ] && echo \"$2\" >> \"$(dirname \"$0\")/m.log\"; shift; done\nsleep 1\nprintf '{\"data\":[]}\\n200'\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let c = side("http://127.0.0.1:4096", None);
        let ids: Vec<String> = (0..6).map(|i| format!("ses_{i}")).collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let s = overview_script_dl(&c, &ids, 3).unwrap();
        let ex = LocalExec {
            prelude: vec![format!("PATH={}:$PATH", d.path().display())],
        };
        let t0 = std::time::Instant::now();
        let o = ex.sh(&s).unwrap();
        let took = t0.elapsed();
        assert!(o.ok(), "{o:?}");
        // 12 requests × 1 s without the cap
        assert!(took < std::time::Duration::from_secs(6), "{took:?}");
        let m = parse_overview(&o.stdout);
        assert_eq!(m.len(), 12, "every request has a line: {}", o.stdout);
        let ran: Vec<u32> = std::fs::read_to_string(d.path().join("m.log"))
            .unwrap()
            .lines()
            .map(|l| l.parse().unwrap())
            .collect();
        assert!(!ran.is_empty() && ran.len() < 12, "{ran:?}");
        // min(5, remaining): never the full 5 s once less is left
        assert!(ran.iter().all(|&x| (1..=3).contains(&x)), "{ran:?}");
        assert!(ran.windows(2).all(|w| w[1] <= w[0]), "{ran:?}");
        let skipped: Vec<&OvResp> = m.values().filter(|r| (r.curl, r.http) == (28, 0)).collect();
        assert_eq!(skipped.len(), 12 - ran.len(), "{}", o.stdout);
        assert!(skipped
            .iter()
            .all(|r| r.error() == Some(OvError::Timeout) && r.data().is_none()));
        // the real round is capped at 12 s
        assert!(overview_script(&c, &["ses_1"])
            .unwrap()
            .contains(&format!("D=$((SECONDS+{OVERVIEW_ROUND_DEADLINE}))")));
        assert_eq!(OVERVIEW_ROUND_DEADLINE, 12);
    }

    /// Exec double for B2: round 1 = one active session, round 2 = canned.
    struct CannedExec {
        round2: std::result::Result<String, i32>,
    }
    impl Exec for CannedExec {
        fn sh(&self, script: &str) -> Result<crate::exec::Output, ExecError> {
            let out = |code, stdout: &str| crate::exec::Output {
                code,
                stdout: stdout.into(),
                stderr: String::new(),
            };
            if script.contains("api/session/active") {
                return Ok(out(
                    0,
                    "active\t0\t200\t{\"data\":{\"ses_a\":{\"type\":\"running\"}}}\n",
                ));
            }
            Ok(match &self.round2 {
                Ok(s) => out(0, s),
                Err(code) => out(*code, ""),
            })
        }
        fn sh_input(&self, script: &str, _: &[u8]) -> Result<crate::exec::Output, ExecError> {
            self.sh(script)
        }
        fn host(&self) -> &str {
            "canned"
        }
    }

    #[test]
    fn overview_partial_flags_missing_lookups() {
        let run = |round2: std::result::Result<String, i32>| {
            OverviewJob {
                side: Side::Wsl,
                client: Some(Client {
                    exec: Box::new(CannedExec { round2 }),
                    cfg: side("http://127.0.0.1:4096", None),
                    side: Side::Wsl,
                }),
                wts: vec![],
            }
            .run()
        };
        let ok_s = "s:ses_a\t0\t200\t{\"data\":{\"id\":\"ses_a\"}}\n";
        let ok_p = "p:ses_a\t0\t200\t{\"data\":[{\"id\":\"per_1\",\"action\":\"bash\"}]}\n";
        let clean = run(Ok(format!("{ok_s}{ok_p}")));
        assert!(
            clean.side.up && !clean.side.partial && clean.side.error.is_none(),
            "{:?}",
            clean.side
        );
        assert_eq!(clean.permissions.len(), 1);
        for (what, r2) in [
            ("p missing", Ok(ok_s.to_string())),
            ("s missing", Ok(ok_p.to_string())),
            ("p curl 28", Ok(format!("{ok_s}p:ses_a\t28\t000\t\n"))),
            ("s http 500", Ok(format!("s:ses_a\t0\t500\t{{}}\n{ok_p}"))),
            ("round 2 failed", Err(1)),
            ("round 2 auth", Err(90)),
        ] {
            let r = run(r2);
            assert!(r.side.up && r.side.partial, "{what}: {:?}", r.side);
            assert_eq!(r.sessions.len(), 1, "{what}: still counted");
        }
        // contract: `sides[].partial` is always serialized
        let j = serde_json::to_value(&clean.side).unwrap();
        assert_eq!(j["partial"], json!(false));
        let e = SideResult::empty(Side::Wsl, false, OvError::NotConfigured, None).side;
        assert_eq!(serde_json::to_value(&e).unwrap()["partial"], json!(false));
    }

    #[test]
    fn password_with_newline_or_cr_is_refused_before_curl() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("curl");
        std::fs::write(
            &bin,
            "#!/bin/bash\ntouch \"$(dirname \"$0\")/called\"\nprintf '{\"data\":{}}\\n200'\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let called = d.path().join("called");
        let pwf = d.path().join("pw");
        let ex = LocalExec {
            prelude: vec![format!("PATH={}:$PATH", d.path().display())],
        };
        let c = side("http://127.0.0.1:4096", Some(pwf.to_str().unwrap()));
        for pw in [
            "s3cr\nurl = http://evil/\n",
            "s3cr\r\noutput = /tmp/x\n",
            "a\rb",
            "ok\r\n",
        ] {
            std::fs::write(&pwf, pw).unwrap();
            let o = ex
                .sh(&curl_script(&c, "GET", "/api/info", false, 5))
                .unwrap();
            assert_eq!(o.code, 90, "{pw:?}");
            let o = ex.sh(&overview_script(&c, &[]).unwrap()).unwrap();
            assert_eq!(o.code, 90, "{pw:?}");
            assert!(!called.exists(), "curl ran for {pw:?}");
        }
        // env source is checked too
        let mut ce = side("http://127.0.0.1:4096", None);
        ce.password_env = Some("HUB_TEST_OC_PW".into());
        let exe = LocalExec {
            prelude: vec![
                format!("PATH={}:$PATH", d.path().display()),
                "export HUB_TEST_OC_PW=$'a\\nuser = x'".into(),
            ],
        };
        assert_eq!(
            exe.sh(&overview_script(&ce, &[]).unwrap()).unwrap().code,
            90
        );
        assert!(!called.exists());
        // a normal file (single trailing newline, dropped by $(<)) still works
        std::fs::write(&pwf, "s3cr\"et\n").unwrap();
        let o = ex
            .sh(&curl_script(&c, "GET", "/api/info", false, 5))
            .unwrap();
        assert_eq!(o.code, 0, "{o:?}");
        assert!(called.exists());
    }

    #[test]
    fn overview_fresh_is_rate_limited_to_2s() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (c, t) = clocked();
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let get = |fresh| c.get(fresh, || Ok(fake_jobs(&calls, false))).unwrap();
        assert!(!get(true).cached);
        for _ in 0..10 {
            assert!(get(true).cached, "fresh inside 2 s: cache");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        advance(&t, 1);
        assert!(get(true).cached);
        advance(&t, 1);
        assert!(!get(true).cached, "2 s old: fresh refreshes");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        // no active sessions: nothing to look up, not partial
        assert!(!get(false).sides[0].partial);
    }

    /// Exec double: counts calls; offline or answering canned rounds.
    struct FakeExec {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        offline: bool,
    }
    impl Exec for FakeExec {
        fn sh(&self, script: &str) -> Result<crate::exec::Output, ExecError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.offline {
                return Err(ExecError::Offline("ssh: connect timed out".into()));
            }
            let stdout = if script.contains("api/session/active") {
                "active\t0\t200\t{\"data\":{}}\n".to_string()
            } else {
                String::new()
            };
            Ok(crate::exec::Output {
                code: 0,
                stdout,
                stderr: String::new(),
            })
        }
        fn sh_input(&self, script: &str, _: &[u8]) -> Result<crate::exec::Output, ExecError> {
            self.sh(script)
        }
        fn host(&self) -> &str {
            "fake"
        }
    }

    type Shared<T> = std::sync::Arc<std::sync::Mutex<T>>;

    fn fake_jobs(
        calls: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
        offline: bool,
    ) -> Vec<OverviewJob> {
        vec![
            OverviewJob {
                side: Side::Wsl,
                client: Some(Client {
                    exec: Box::new(FakeExec {
                        calls: calls.clone(),
                        offline,
                    }),
                    cfg: side("http://127.0.0.1:4096", None),
                    side: Side::Wsl,
                }),
                wts: vec![],
            },
            OverviewJob {
                side: Side::Server,
                client: None,
                wts: vec![],
            },
        ]
    }

    fn clocked() -> (OverviewCache, Shared<std::time::Instant>) {
        let t: Shared<std::time::Instant> =
            std::sync::Arc::new(std::sync::Mutex::new(std::time::Instant::now()));
        let tc = t.clone();
        (
            OverviewCache::with_clock(Box::new(move || *tc.lock().unwrap())),
            t,
        )
    }

    fn advance(t: &Shared<std::time::Instant>, secs: u64) {
        *t.lock().unwrap() += std::time::Duration::from_secs(secs);
    }

    #[test]
    fn overview_cache_ttl_and_fresh() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (c, t) = clocked();
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let prepared = AtomicUsize::new(0);
        let get = |fresh| {
            c.get(fresh, || {
                prepared.fetch_add(1, Ordering::SeqCst);
                Ok(fake_jobs(&calls, false))
            })
            .unwrap()
        };
        let a = get(false);
        assert!(!a.cached && a.sides[0].up && !a.sides[1].configured);
        assert_eq!(a.sides[1].error, Some(OvError::NotConfigured));
        advance(&t, 4);
        assert!(get(false).cached);
        assert_eq!(prepared.load(Ordering::SeqCst), 1);
        assert!(!get(true).cached, "fresh skips the cache");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        advance(&t, 5);
        assert!(!get(false).cached, "TTL 5 s expired");
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn overview_offline_side_backs_off_30s() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (c, t) = clocked();
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let get = || c.get(false, || Ok(fake_jobs(&calls, true))).unwrap();
        let a = get();
        assert_eq!(a.sides[0].error, Some(OvError::Offline));
        let first_check = a.sides[0].checked_at;
        assert!(first_check.is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // refreshes inside the backoff answer offline without any ssh
        for _ in 0..5 {
            advance(&t, 5);
            let o = get();
            assert!(!o.cached);
            assert_eq!(o.sides[0].error, Some(OvError::Offline));
            assert_eq!(o.sides[0].checked_at, first_check);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "1 ssh in 30 s");
        advance(&t, 6);
        get();
        assert_eq!(calls.load(Ordering::SeqCst), 2, "retried after the backoff");
    }

    #[test]
    fn overview_refresh_is_single_flight() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (c, t) = clocked();
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        c.get(false, || Ok(fake_jobs(&calls, false))).unwrap();
        advance(&t, 6);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let (cr, callsr) = (&c, &calls);
        std::thread::scope(|sc| {
            let slow = sc.spawn(move || {
                cr.get(false, move || {
                    started_tx.send(()).unwrap();
                    go_rx.recv().unwrap();
                    Ok(fake_jobs(callsr, false))
                })
                .unwrap()
            });
            started_rx.recv().unwrap();
            // a refresh is running: the previous result comes back at once
            let o = c.get(false, || panic!("second refresh started")).unwrap();
            assert!(o.cached);
            go_tx.send(()).unwrap();
            assert!(!slow.join().unwrap().cached);
        });
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
