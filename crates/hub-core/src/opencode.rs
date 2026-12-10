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
    "/mnt/c/Users/raulr/AppData/Local/Microsoft/WindowsApps/wt.exe".into()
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
        "{pw}; pw=\"${{pw//\\\\/\\\\\\\\}}\"; pw=\"${{pw//\\\"/\\\\\\\"}}\"; \
         exec curl -sS -m {timeout} -X {m} -K <(printf 'user = \"%s:%s\"\\n' {u} \"$pw\") \
         -H 'content-type: application/json' {data} -w '\\n%{{http_code}}' {url}",
        pw = pw_fragment(c),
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
        90 => "no se pudo leer el archivo de contraseña de OpenCode (password_file)".into(),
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
            "/home/raul/Yape/wt/a b",
            "ses_1",
            "OC a",
        );
        assert!(s.contains("\"$wt\" -w 0 nt --title 'OC a' wsl.exe -d 'Ubuntu' --cd '/home/raul/Yape/wt/a b' -- \"$HOME\"/'.local/bin/oc-attach' 'http://127.0.0.1:4096' '/home/raul/Yape/wt/a b' 'ses_1' '~/.config/hub-work/oc.pw'"), "{s}");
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
}
