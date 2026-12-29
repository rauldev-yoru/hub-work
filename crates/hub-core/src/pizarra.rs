//! Pizarra (whiteboard) ↔ Raul's Windows PC, through enishi only (D6).
//!
//! - Captures and the window/monitor list come from the windows-sosa MCP
//!   service: one short MCP session per call (`<enishi> mcp <device>/<service>`:
//!   `initialize` → `notifications/initialized` → `tools/call`, read the
//!   matching id, close stdin).
//! - "Enviar a PC" runs a FIXED PowerShell script through
//!   `<enishi> -d <device> exec --raw -- powershell … -STA -EncodedCommand <script>`;
//!   request data travels ONLY on stdin (line 1 = JSON params, then base64 PNG,
//!   all ASCII because PowerShell decodes piped stdin as OEM). The script names
//!   the file with the PC's local time, never overwrites (`-2`, `-3` … on
//!   collision) and never deletes anything (D5).
//!
//! Error texts are Spanish and final: the web shows `error` as is.
use crate::exec::{q, qp, Exec, LocalExec};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";
/// sosa's upper bound for captures (and the export width of a background).
pub const MAX_WIDTH: u32 = 2560;
/// Largest PNG accepted by `send` (the web route has the same body limit).
pub const MAX_PNG_BYTES: usize = 30 * 1024 * 1024;

// ── config ─────────────────────────────────────────────────────────────────

/// `[pizarra]` (optional: absent = module "no configurado").
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PizarraCfg {
    /// enishi binary (absolute or `~/…`: the hub-server unit has no PATH)
    #[serde(default = "default_enishi")]
    pub enishi_bin: String,
    /// enishi peer name of the Windows PC
    pub device: String,
    /// MCP service published by the PC that does the captures (windows-sosa)
    #[serde(default = "default_capture_service")]
    pub capture_service: String,
    /// Windows folder for the PNGs (created on first send, never cleaned)
    pub save_dir: String,
    /// target preselected in the web
    pub default_target: String,
    /// seconds for a list/capture call; a send gets this + 1 s per MB
    #[serde(default = "default_timeout")]
    pub timeout_s: u64,
    pub targets: Vec<Target>,
}

/// A destination: what lands on the Windows clipboard.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub id: String,
    pub label: String,
    pub clipboard: Vec<ClipFormat>,
}

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ClipFormat {
    /// PNG stream (format name "PNG") + Bitmap
    Image,
    /// FileDropList with the saved file
    File,
    /// text `C:\…\file.png`
    PathWin,
    /// text `/mnt/c/…/file.png`
    PathWsl,
}

fn default_enishi() -> String {
    "~/.local/bin/enishi".into()
}
fn default_capture_service() -> String {
    "sosa".into()
}
fn default_timeout() -> u64 {
    30
}

fn is_name(s: &str, extra: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

/// `X:\…` absolute Windows path without control characters or reserved ones.
fn is_win_abs(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && b[2] == b'\\'
        && !p.chars().any(|c| c.is_control() || "\"<>|?*".contains(c))
        && !p[2..].contains(':')
}

impl PizarraCfg {
    pub fn validate(&self) -> anyhow::Result<()> {
        use anyhow::bail;
        if self.enishi_bin.trim().is_empty() {
            bail!("pizarra: enishi_bin is empty");
        }
        if !is_name(&self.device, "-_.") {
            bail!("pizarra: device must be [A-Za-z0-9._-]");
        }
        if !is_name(&self.capture_service, "-_.") {
            bail!("pizarra: capture_service must be [A-Za-z0-9._-]");
        }
        if !is_win_abs(&self.save_dir) {
            bail!("pizarra: save_dir must be an absolute Windows path like C:\\Users\\<you>\\Pictures\\Bocetos");
        }
        if !(1..=600).contains(&self.timeout_s) {
            bail!("pizarra: timeout_s must be 1..=600");
        }
        if self.targets.is_empty() {
            bail!("pizarra: needs at least one [[pizarra.targets]]");
        }
        let mut ids = HashSet::new();
        for t in &self.targets {
            if !is_name(&t.id, "-_") || t.id.chars().any(|c| c.is_ascii_uppercase()) {
                bail!("pizarra: target id '{}' must be [a-z0-9_-]", t.id);
            }
            if !ids.insert(t.id.as_str()) {
                bail!("pizarra: duplicate target id '{}'", t.id);
            }
            if t.label.trim().is_empty() {
                bail!("pizarra: target '{}' needs a label", t.id);
            }
            if t.clipboard.is_empty() {
                bail!("pizarra: target '{}' has an empty clipboard list", t.id);
            }
            let set: HashSet<_> = t.clipboard.iter().collect();
            if set.len() != t.clipboard.len() {
                bail!("pizarra: target '{}' repeats a clipboard format", t.id);
            }
            if set.contains(&ClipFormat::PathWin) && set.contains(&ClipFormat::PathWsl) {
                bail!(
                    "pizarra: target '{}': path_win and path_wsl both set the clipboard text; pick one",
                    t.id
                );
            }
        }
        if !ids.contains(self.default_target.as_str()) {
            bail!(
                "pizarra: default_target '{}' is not a target id",
                self.default_target
            );
        }
        Ok(())
    }

    pub fn target(&self, id: &str) -> Option<&Target> {
        self.targets.iter().find(|t| t.id == id)
    }

    fn bin(&self) -> String {
        match self.enishi_bin.strip_prefix("~/") {
            Some(r) => format!(
                "{}/{r}",
                std::env::var("HOME").unwrap_or_else(|_| ".".into())
            ),
            None => self.enishi_bin.clone(),
        }
    }

    /// What the web needs (no device or binary paths).
    pub fn public(&self) -> Value {
        json!({
            "configured": true,
            "default_target": self.default_target,
            "save_dir": self.save_dir,
            "targets": self.targets,
        })
    }
}

// ── errors ─────────────────────────────────────────────────────────────────

/// Display = final Spanish text for the web; `code()` = stable machine code.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum PcError {
    #[error("Pizarra no configurada: falta [pizarra] en config.toml del hub")]
    NotConfigured,
    #[error("PC apagada o sin conexión")]
    Offline,
    #[error("enishi no está corriendo en el server")]
    EnishiDown,
    #[error("enishi no permite esta acción en la PC: {0}")]
    Denied(String),
    #[error("La PC tardó demasiado en responder ({0})")]
    Timeout(String),
    /// sosa / the script refused (protected or minimized window, busy clipboard…)
    #[error("{message}")]
    Refused { kind: String, message: String },
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Failed(String),
}

impl PcError {
    pub fn status(&self) -> u16 {
        match self {
            PcError::NotConfigured => 404,
            PcError::Offline | PcError::EnishiDown => 503,
            PcError::Denied(_) => 403,
            PcError::Timeout(_) => 504,
            PcError::Refused { .. } => 409,
            PcError::BadRequest(_) => 400,
            PcError::Failed(_) => 502,
        }
    }

    pub fn code(&self) -> &str {
        match self {
            PcError::NotConfigured => "not_configured",
            PcError::Offline => "pc_offline",
            PcError::EnishiDown => "enishi_down",
            PcError::Denied(_) => "enishi_denied",
            PcError::Timeout(_) => "timeout",
            PcError::Refused { kind, .. } => kind,
            PcError::BadRequest(_) => "bad_request",
            PcError::Failed(_) => "pc_error",
        }
    }
}

/// Exit of an enishi process that gave no usable answer → error kind.
/// enishi: 255 peer offline, 254 not allowed, 252 daemon not running, 124 timeout
/// (also coreutils `timeout`).
pub fn classify_exit(code: Option<i32>, stderr: &str) -> PcError {
    let low = stderr.to_ascii_lowercase();
    let tail: String = stderr
        .trim()
        .chars()
        .rev()
        .take(400)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if code == Some(255) || low.contains("peer offline") || low.contains("is offline") {
        PcError::Offline
    } else if code == Some(252) || low.contains("daemon not running") {
        PcError::EnishiDown
    } else if code == Some(254) {
        PcError::Denied(tail)
    } else if code == Some(124) {
        PcError::Timeout("enishi".into())
    } else if code == Some(137) || code == Some(-1) {
        // `timeout -k` had to SIGKILL enishi after the deadline (137, or -1 =
        // killed by a signal in exec::Output when timeout re-raises it)
        PcError::Timeout("enishi no respondió y se forzó el cierre".into())
    } else {
        PcError::Failed(format!(
            "enishi terminó sin respuesta (código {}): {tail}",
            code.map(|c| c.to_string())
                .unwrap_or_else(|| "señal".into())
        ))
    }
}

/// sosa error kind → error with the Spanish text the web shows. `timeout` and
/// bad arguments keep their own status; every other failure is a 409 refusal
/// (known kinds translated, unknown ones keep sosa's message).
pub fn map_tool_error(kind: &str, message: &str) -> PcError {
    let refused = |m: &str| PcError::Refused {
        kind: kind.to_string(),
        message: m.to_string(),
    };
    match kind {
        "timeout" => PcError::Timeout(message.to_string()),
        "invalid_arguments" => PcError::BadRequest(format!("Petición inválida: {message}")),
        "" => PcError::Failed(format!("La PC falló: {message}")),
        "window_excluded" => {
            refused("Ventana protegida: la política de privacidad de la PC la excluye")
        }
        "window_minimized" => {
            refused("Ventana minimizada: restáurala en la PC y vuelve a intentar")
        }
        "capture_disabled_by_policy" => {
            refused("La captura de monitores está desactivada en la PC")
        }
        "redaction_required" => {
            refused("La PC exige ocultar las ventanas protegidas en la captura")
        }
        "window_not_found" | "ambiguous_window" => {
            refused("La ventana ya no existe o cambió: actualiza la lista")
        }
        _ => refused(&format!("La PC rechazó la operación ({kind}): {message}")),
    }
}

// ── pure helpers ───────────────────────────────────────────────────────────

/// `[a-z0-9-]`, ≤ 40 chars, never empty (`boceto`).
pub fn sanitize_slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 40 {
            break;
        }
    }
    out.truncate(40);
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "boceto".into()
    } else {
        out
    }
}

pub fn sha256_hex(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

/// Width/height from the IHDR chunk (None if not a PNG).
pub fn png_size(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 24 || !b.starts_with(PNG_MAGIC) || &b[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(b[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(b[20..24].try_into().ok()?);
    Some((w, h))
}

/// JSON with every non-ASCII char as `\uXXXX` (stdin must be ASCII).
pub fn ascii_json(v: &Value) -> String {
    let s = v.to_string();
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    out
}

// ── sosa results ───────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct Monitor {
    pub index: u32,
    #[serde(default)]
    pub device: String,
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
    #[serde(default)]
    pub primary: bool,
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct Window {
    pub hwnd: i64,
    pub process: Option<String>,
    pub title: Option<String>,
    pub monitor: Option<u32>,
    pub state: String,
    /// PrintWindow can't render minimized windows
    pub capturable: bool,
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct Screens {
    pub monitors: Vec<Monitor>,
    pub windows: Vec<Window>,
    /// windows hidden because the PC's privacy policy excludes them
    pub hidden: usize,
    /// the PC had more windows than WINDOW_LIMIT (list cut)
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Capture {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// filename slug for a later send (`monitor-1`, `ventana-chrome`)
    pub slug: String,
}

/// `tools/call` result → (envelope `data`, PNG of the first image block).
pub fn parse_tool_result(result: &Value) -> Result<(Value, Option<Vec<u8>>), PcError> {
    let sc = match result.get("structuredContent") {
        Some(v) if v.is_object() => v.clone(),
        _ => result["content"]
            .as_array()
            .and_then(|c| {
                c.iter()
                    .find(|b| b["type"] == "text")
                    .and_then(|b| b["text"].as_str())
            })
            .and_then(|t| serde_json::from_str::<Value>(t).ok())
            .unwrap_or(Value::Null),
    };
    let ok = sc["status"] == "succeeded" && result["isError"] != json!(true);
    if !ok {
        let kind = sc["error"]["kind"]
            .as_str()
            .or_else(|| sc["error_kind"].as_str())
            .unwrap_or("");
        let msg = sc["error"]["message"].as_str().unwrap_or("sin detalle");
        return Err(map_tool_error(kind, msg));
    }
    let mut png = None;
    if let Some(blocks) = result["content"].as_array() {
        if let Some(b) = blocks.iter().find(|b| b["type"] == "image") {
            if b["mimeType"].as_str().is_some_and(|m| m != "image/png") {
                return Err(PcError::Failed(format!(
                    "Captura con tipo inesperado {}",
                    b["mimeType"]
                )));
            }
            let raw = B64
                .decode(b["data"].as_str().unwrap_or("").as_bytes())
                .map_err(|e| PcError::Failed(format!("Imagen base64 inválida: {e}")))?;
            if !raw.starts_with(PNG_MAGIC) {
                return Err(PcError::Failed("La captura no es un PNG".into()));
            }
            if let Some(want) = sc["capture_sha256"].as_str() {
                if !want.eq_ignore_ascii_case(&sha256_hex(&raw)) {
                    return Err(PcError::Failed(
                        "El sha256 de la captura no coincide".into(),
                    ));
                }
            }
            png = Some(raw);
        }
    }
    Ok((sc["data"].clone(), png))
}

/// Max windows asked from sosa; `Screens::truncated` says the PC had more.
pub const WINDOW_LIMIT: usize = 200;

/// sosa's `excluded` is null or the policy reason (string): only a truthy,
/// non-empty value hides the window.
fn is_excluded(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => false,
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// `windows_list_windows` data → monitors + capturable windows (excluded hidden).
pub fn screens_from(data: &Value) -> Result<Screens, PcError> {
    let monitors: Vec<Monitor> = serde_json::from_value(data["monitors"].clone())
        .map_err(|e| PcError::Failed(format!("Lista de monitores inválida: {e}")))?;
    let mut windows = vec![];
    let mut hidden = 0;
    let listed = data["windows"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    for w in listed {
        if is_excluded(&w["excluded"]) {
            hidden += 1;
            continue;
        }
        let Some(hwnd) = w["hwnd"].as_i64() else {
            continue;
        };
        let state = w["state"].as_str().unwrap_or("normal").to_string();
        windows.push(Window {
            hwnd,
            process: w["process"].as_str().map(String::from),
            title: w["title"].as_str().map(String::from),
            monitor: w["monitor"].as_u64().map(|m| m as u32),
            capturable: state != "minimized",
            state,
        });
    }
    // sosa reports `total` (before its limit); older replies: a full page = maybe more
    let truncated = match data["total"].as_u64() {
        Some(total) => total as usize > listed.len(),
        None => listed.len() >= WINDOW_LIMIT,
    };
    Ok(Screens {
        monitors,
        windows,
        hidden,
        truncated,
    })
}

// ── MCP session (streamed: the answer may be several MB) ───────────────────

fn read_stderr(child: &mut Child) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    if let Some(mut e) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = (&mut e).take(64 * 1024).read_to_string(&mut s);
            // drain the rest so the child never blocks on a full pipe
            let _ = std::io::copy(&mut e, &mut std::io::sink());
            let _ = tx.send(s);
        });
    }
    rx
}

/// Wait up to `d` for the exit; kill after that.
fn reap(child: &mut Child, d: Duration) -> Option<i32> {
    let end = Instant::now() + d;
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return s.code(),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                return child.wait().ok().and_then(|s| s.code());
            }
        }
    }
}

/// Why an MCP exchange stopped before the answer.
enum Stop {
    Timeout,
    /// stdout closed: the exit code says why (offline, denied…)
    Eof,
    Err(PcError),
}

/// Run one MCP `tools/call` in a fresh session; returns the JSON-RPC `result`.
pub fn mcp_call(cfg: &PizarraCfg, tool: &str, args: Value) -> Result<Value, PcError> {
    let timeout = Duration::from_secs(cfg.timeout_s);
    let target = format!("{}/{}", cfg.device, cfg.capture_service);
    let bin = cfg.bin();
    let mut child = Command::new(&bin)
        .args(["mcp", &target])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| PcError::Failed(format!("No se pudo ejecutar enishi ({bin}): {e}")))?;
    let err_rx = read_stderr(&mut child);
    let (tx, rx) = mpsc::channel::<String>();
    let out = child.stdout.take().expect("piped stdout");
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines() {
            let Ok(l) = line else { break };
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + timeout;
    let mut stdin = child.stdin.take();
    let res = (|| -> Result<Value, Stop> {
        let mut send = |v: Value| -> Result<(), Stop> {
            let Some(w) = stdin.as_mut() else {
                return Err(Stop::Eof);
            };
            // a closed pipe means enishi exited: its code explains it
            writeln!(w, "{v}")
                .and_then(|_| w.flush())
                .map_err(|_| Stop::Eof)
        };
        send(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "hub-work", "version": env!("CARGO_PKG_VERSION")}}}),
        )?;
        let init = wait_id(&rx, 1, deadline)?;
        if let Some(e) = init.get("error") {
            return Err(Stop::Err(PcError::Failed(format!("MCP initialize: {e}"))));
        }
        send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                    "params": {"name": tool, "arguments": args}}))?;
        let resp = wait_id(&rx, 2, deadline)?;
        if let Some(e) = resp.get("error") {
            return Err(Stop::Err(PcError::Failed(format!(
                "MCP {tool}: {}",
                e["message"].as_str().unwrap_or("error")
            ))));
        }
        Ok(resp["result"].clone())
    })();
    drop(stdin);
    match res {
        Ok(v) => {
            reap(&mut child, Duration::from_secs(2));
            Ok(v)
        }
        Err(Stop::Eof) => {
            let code = reap(&mut child, Duration::from_secs(3));
            let stderr = err_rx
                .recv_timeout(Duration::from_secs(1))
                .unwrap_or_default();
            Err(classify_exit(code, &stderr))
        }
        Err(Stop::Timeout) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(PcError::Timeout(format!("{tool} > {} s", cfg.timeout_s)))
        }
        Err(Stop::Err(e)) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(e)
        }
    }
}

fn wait_id(rx: &mpsc::Receiver<String>, id: i64, deadline: Instant) -> Result<Value, Stop> {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Stop::Timeout);
        }
        match rx.recv_timeout(left) {
            Ok(line) => {
                let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                    continue;
                };
                if v["id"].as_i64() == Some(id) && v.get("method").is_none() {
                    return Ok(v);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => return Err(Stop::Timeout),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Stop::Eof),
        }
    }
}

// ── operations ─────────────────────────────────────────────────────────────

pub fn screens(cfg: &PizarraCfg) -> Result<Screens, PcError> {
    let r = mcp_call(cfg, "windows_list_windows", json!({"limit": WINDOW_LIMIT}))?;
    let (data, _) = parse_tool_result(&r)?;
    screens_from(&data)
}

fn capture_from(png: Option<Vec<u8>>, slug: String) -> Result<Capture, PcError> {
    let png = png.ok_or_else(|| PcError::Failed("La PC no devolvió imagen".into()))?;
    let (width, height) =
        png_size(&png).ok_or_else(|| PcError::Failed("PNG sin cabecera IHDR".into()))?;
    Ok(Capture {
        png,
        width,
        height,
        slug,
    })
}

pub fn capture_monitor(cfg: &PizarraCfg, index: u32) -> Result<Capture, PcError> {
    if index > 99 {
        return Err(PcError::BadRequest("Monitor fuera de rango".into()));
    }
    let r = mcp_call(
        cfg,
        "windows_capture_monitor",
        json!({"monitor": index.to_string(), "max_width": MAX_WIDTH, "redact": true}),
    )?;
    let (_, png) = parse_tool_result(&r)?;
    capture_from(png, format!("monitor-{index}"))
}

pub fn capture_window(cfg: &PizarraCfg, hwnd: i64) -> Result<Capture, PcError> {
    if hwnd <= 0 {
        return Err(PcError::BadRequest("hwnd inválido".into()));
    }
    let r = mcp_call(
        cfg,
        "windows_capture_window",
        json!({"window": {"hwnd": hwnd}, "max_width": MAX_WIDTH}),
    )?;
    let (data, png) = parse_tool_result(&r)?;
    let process = data["window"]["process"].as_str().unwrap_or("ventana");
    capture_from(png, sanitize_slug(&format!("ventana-{process}")))
}

/// Fixed PowerShell run on the PC by `send` (ASCII; never formatted with
/// request data: params `{dir, slug, formats, bytes, sha256}` arrive on stdin).
/// Order: verify the transfer (length + SHA-256) BEFORE touching disk or
/// clipboard → create the file (PC local time name, CreateNew, never
/// overwrite) → `saved` only once Write + Close succeeded (`partial` if not) →
/// re-hash from disk → clipboard.
pub const SEND_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$saved = $null
$partial = $null
function Out-Json($o) { [Console]::Out.Write(($o | ConvertTo-Json -Compress)) }
function Hex($b) { $h = [Security.Cryptography.SHA256]::Create(); -join ($h.ComputeHash($b) | ForEach-Object { $_.ToString('x2') }) }
try {
  try { [Console]::OutputEncoding = New-Object Text.UTF8Encoding($false) } catch { }
  Add-Type -AssemblyName System.Windows.Forms, System.Drawing
  $p = [Console]::In.ReadLine() | ConvertFrom-Json
  $bytes = [Convert]::FromBase64String(([Console]::In.ReadToEnd() -replace '\s', ''))
  if ($bytes.Length -ne [int64]$p.bytes -or (Hex $bytes) -ne $p.sha256) {
    Out-Json @{ error = 'transferencia incompleta'; kind = 'transfer_incomplete'; got = $bytes.Length }
    exit 4
  }
  [void][IO.Directory]::CreateDirectory($p.dir)
  $stem = (Get-Date -Format 'yyyy-MM-dd_HH-mm-ss') + '_' + $p.slug
  $fs = $null
  for ($n = 1; $n -le 99; $n++) {
    if ($n -eq 1) { $name = $stem + '.png' } else { $name = $stem + '-' + $n + '.png' }
    $path = [IO.Path]::Combine($p.dir, $name)
    try { $fs = [IO.File]::Open($path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write); break }
    catch { if (-not [IO.File]::Exists($path)) { throw } }
  }
  if ($null -eq $fs) { throw 'no free file name' }
  $done = $false
  try { $fs.Write($bytes, 0, $bytes.Length); $fs.Close(); $done = $true }
  finally { if (-not $done) { try { $fs.Dispose() } catch { }; $partial = $path } }
  $saved = $path
  $disk = [IO.File]::ReadAllBytes($saved)
  $hex = Hex $disk
  $wsl = $null
  if ($saved -match '^([A-Za-z]):\\(.*)$') { $wsl = '/mnt/' + $Matches[1].ToLower() + '/' + ($Matches[2] -replace '\\', '/') }
  $o = New-Object Windows.Forms.DataObject
  $formats = @($p.formats)
  foreach ($f in $formats) {
    switch ($f) {
      'image' {
        $o.SetData('PNG', $false, [IO.MemoryStream]::new($disk))
        $img = [Drawing.Image]::FromStream([IO.MemoryStream]::new($disk))
        $o.SetData([Windows.Forms.DataFormats]::Bitmap, $true, [Drawing.Bitmap]::new($img))
      }
      'file' { $l = New-Object Collections.Specialized.StringCollection; [void]$l.Add($saved); $o.SetFileDropList($l) }
      'path_win' { $o.SetText($saved, [Windows.Forms.TextDataFormat]::UnicodeText) }
      'path_wsl' { $o.SetText($wsl, [Windows.Forms.TextDataFormat]::UnicodeText) }
      default { throw ('unknown clipboard format ' + $f) }
    }
  }
  $ok = $false
  for ($i = 0; $i -lt 5 -and -not $ok; $i++) {
    try { [Windows.Forms.Clipboard]::SetDataObject($o, $true, 10, 100); $ok = $true } catch { Start-Sleep -Milliseconds 300 }
  }
  if (-not $ok) { Out-Json @{ error = 'clipboard busy'; kind = 'clipboard_busy'; saved = $saved }; exit 3 }
  Out-Json @{ path = $saved; path_wsl = $wsl; bytes = $disk.Length; sha256 = $hex; formats = $formats }
  exit 0
} catch {
  Out-Json @{ error = [string]$_.Exception.Message; kind = 'script_error'; saved = $saved; partial = $partial }
  exit 2
}
"#;

/// `-EncodedCommand` argument: base64 of the UTF-16LE script.
pub fn encoded_script() -> String {
    let utf16: Vec<u8> = SEND_SCRIPT
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    B64.encode(utf16)
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct SendResult {
    pub filename: String,
    pub path_win: String,
    pub path_wsl: Option<String>,
    pub bytes: usize,
    pub sha256: String,
    pub formats: Vec<String>,
    pub target: String,
}

/// stdin of the send script: JSON params line + base64 PNG (ASCII only).
/// `bytes`/`sha256` let the script refuse a truncated transfer before writing.
pub fn send_stdin(dir: &str, slug: &str, formats: &[ClipFormat], png: &[u8]) -> Vec<u8> {
    let params = json!({
        "dir": dir,
        "slug": slug,
        "formats": formats,
        "bytes": png.len(),
        "sha256": sha256_hex(png),
    });
    let mut s = ascii_json(&params);
    s.reserve(png.len().div_ceil(3) * 4 + 2);
    s.push('\n');
    B64.encode_string(png, &mut s);
    s.push('\n');
    s.into_bytes()
}

/// What the script says about the file on a failure — never claims a file it
/// didn't finish writing.
fn file_note(v: &Value) -> String {
    if let Some(p) = v["saved"].as_str() {
        format!("; el archivo quedó guardado en {p}")
    } else if let Some(p) = v["partial"].as_str() {
        format!("; quedó un archivo incompleto en {p}")
    } else {
        "; no se guardó ningún archivo".into()
    }
}

/// Script stdout (last JSON line) → result / error.
pub fn parse_send_output(
    stdout: &str,
    code: Option<i32>,
    stderr: &str,
    png: &[u8],
    save_dir: &str,
    target: &str,
) -> Result<SendResult, PcError> {
    let v = stdout
        .trim_start_matches('\u{feff}')
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with('{'))
        .and_then(|l| serde_json::from_str::<Value>(l).ok());
    let Some(v) = v else {
        return Err(classify_exit(code, stderr));
    };
    if let Some(e) = v["error"].as_str() {
        return Err(match v["kind"].as_str() {
            Some("transfer_incomplete") => PcError::Failed(format!(
                "Transferencia incompleta a la PC (llegaron {} de {} bytes o el sha256 no coincide): no se guardó nada ni se tocó el portapapeles",
                v["got"].as_u64().unwrap_or(0),
                png.len()
            )),
            Some("clipboard_busy") => PcError::Refused {
                kind: "clipboard_busy".into(),
                message: format!("Portapapeles ocupado en la PC{}", file_note(&v)),
            },
            _ => PcError::Failed(format!("Falló el guardado en la PC: {e}{}", file_note(&v))),
        });
    }
    if code != Some(0) {
        return Err(classify_exit(code, stderr));
    }
    let path = v["path"]
        .as_str()
        .ok_or_else(|| PcError::Failed("Respuesta de la PC sin ruta".into()))?
        .to_string();
    let want = sha256_hex(png);
    if !v["sha256"]
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case(&want))
    {
        return Err(PcError::Failed(format!(
            "El sha256 del archivo en la PC no coincide ({path})"
        )));
    }
    if v["bytes"].as_u64() != Some(png.len() as u64) {
        return Err(PcError::Failed(format!(
            "El tamaño del archivo en la PC no coincide ({path})"
        )));
    }
    let dir = save_dir.trim_end_matches('\\');
    if !path
        .to_ascii_lowercase()
        .starts_with(&format!("{}\\", dir.to_ascii_lowercase()))
    {
        return Err(PcError::Failed(format!("Ruta inesperada en la PC: {path}")));
    }
    let formats = match &v["formats"] {
        Value::Array(a) => a
            .iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect(),
        Value::String(s) => vec![s.clone()],
        _ => vec![],
    };
    Ok(SendResult {
        filename: path.rsplit('\\').next().unwrap_or(&path).to_string(),
        path_wsl: v["path_wsl"].as_str().map(String::from),
        path_win: path,
        bytes: png.len(),
        sha256: want,
        formats,
        target: target.to_string(),
    })
}

/// Save `png` in `save_dir` on the PC and put it on the clipboard as `target_id` says.
pub fn send(
    cfg: &PizarraCfg,
    png: &[u8],
    target_id: &str,
    slug: &str,
) -> Result<SendResult, PcError> {
    let target = cfg
        .target(target_id)
        .ok_or_else(|| PcError::BadRequest(format!("Destino desconocido '{target_id}'")))?;
    if !png.starts_with(PNG_MAGIC) {
        return Err(PcError::BadRequest(
            "El cuerpo debe ser una imagen PNG".into(),
        ));
    }
    if png.len() > MAX_PNG_BYTES {
        return Err(PcError::BadRequest(
            "La imagen es demasiado grande (máx. 30 MB)".into(),
        ));
    }
    let input = send_stdin(&cfg.save_dir, &sanitize_slug(slug), &target.clipboard, png);
    let secs = cfg.timeout_s + (png.len() as u64 / (1024 * 1024));
    // -k 5: SIGKILL if enishi ignores/hangs on the SIGTERM at the deadline
    let cmd = format!(
        "timeout -k 5 {secs} {bin} -d {dev} exec --raw -- powershell -NoProfile -NonInteractive -STA -EncodedCommand {enc}",
        bin = qp(&cfg.enishi_bin),
        dev = q(&cfg.device),
        enc = q(&encoded_script()),
    );
    let o = LocalExec { prelude: vec![] }
        .sh_input(&cmd, &input)
        .map_err(|e| PcError::Failed(format!("No se pudo ejecutar enishi: {e}")))?;
    parse_send_output(
        &o.stdout,
        Some(o.code),
        &o.stderr,
        png,
        &cfg.save_dir,
        &target.id,
    )
}

#[cfg(test)]
mod tests {
    //! Unit tests + integration tests against a FAKE `enishi`
    //! (`fixtures/fake_enishi.py`: MCP JSON-RPC + fake `exec`). Never the real PC.
    use super::*;
    use crate::config::Config;
    use std::path::PathBuf;
    use std::sync::OnceLock;

    /// 1×1 PNG
    const TINY: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
    const FAKE: &str = include_str!("../fixtures/fake_enishi.py");
    const SAVE: &str = r"C:\Users\you\Pictures\Bocetos";

    fn tiny() -> Vec<u8> {
        B64.decode(TINY).unwrap()
    }

    /// Written once per test process (per-test logs go under `logs/<device>/`,
    /// so tests use distinct device names).
    fn fake_dir() -> &'static PathBuf {
        static D: OnceLock<PathBuf> = OnceLock::new();
        D.get_or_init(|| {
            let d = std::env::temp_dir().join(format!("hub-pizarra-fake-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            let p = d.join("enishi");
            std::fs::write(&p, FAKE.replace("__TINY__", TINY)).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            // a fork in another test thread may briefly hold the write fd (ETXTBSY)
            for _ in 0..100 {
                if Command::new(&p)
                    .arg("--probe")
                    .status()
                    .is_ok_and(|s| s.success())
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            d
        })
    }

    fn tgt(id: &str, f: &[ClipFormat]) -> Target {
        Target {
            id: id.into(),
            label: id.to_uppercase(),
            clipboard: f.to_vec(),
        }
    }

    fn cfg(device: &str) -> PizarraCfg {
        PizarraCfg {
            enishi_bin: fake_dir().join("enishi").display().to_string(),
            device: device.into(),
            capture_service: "sosa".into(),
            save_dir: SAVE.into(),
            default_target: "chat".into(),
            timeout_s: 10,
            targets: vec![
                tgt("chat", &[ClipFormat::Image, ClipFormat::File]),
                tgt("opencode", &[ClipFormat::PathWsl]),
            ],
        }
    }

    fn log(device: &str, f: &str) -> String {
        std::fs::read_to_string(fake_dir().join("logs").join(device).join(f)).unwrap()
    }

    /// `YYYY-MM-DD_HH-MM-SS_<rest>`
    fn has_stamp(f: &str) -> bool {
        let b = f.as_bytes();
        b.len() > 20
            && b[..19].iter().enumerate().all(|(i, c)| match i {
                4 | 7 | 13 | 16 => *c == b'-',
                10 => *c == b'_',
                _ => c.is_ascii_digit(),
            })
            && b[19] == b'_'
    }

    // ── config ─────────────────────────────────────────────────────────────

    const BLOCK: &str = r#"
[pizarra]
device = "windows-home"
save_dir = 'C:\Users\you\Pictures\Bocetos'
default_target = "chat"

[[pizarra.targets]]
id = "chat"
label = "Chat (imagen)"
clipboard = ["image", "file"]

[[pizarra.targets]]
id = "opencode"
label = "OpenCode (ruta WSL)"
clipboard = ["path_wsl"]
"#;

    #[test]
    fn config_parses_with_defaults_and_is_optional() {
        let c = Config::parse(BLOCK).unwrap();
        let p = c.pizarra.unwrap();
        assert_eq!(p.enishi_bin, "~/.local/bin/enishi");
        assert_eq!(p.capture_service, "sosa");
        assert_eq!(p.timeout_s, 30);
        assert_eq!(
            p.target("opencode").unwrap().clipboard,
            vec![ClipFormat::PathWsl]
        );
        assert!(Config::parse("").unwrap().pizarra.is_none());
        let pubv = p.public();
        assert_eq!(pubv["configured"], true);
        assert_eq!(pubv["targets"][0]["clipboard"], json!(["image", "file"]));
        assert!(pubv.get("device").is_none() && pubv.get("enishi_bin").is_none());
    }

    #[test]
    fn config_validation_rejects_bad_blocks() {
        let bad = |from: &str, to: &str, why: &str| {
            let s = BLOCK.replacen(from, to, 1);
            let e = Config::parse(&s).expect_err(why);
            format!("{e:#}")
        };
        assert!(bad(
            "default_target = \"chat\"",
            "default_target = \"nope\"",
            "default"
        )
        .contains("default_target"));
        assert!(bad("id = \"opencode\"", "id = \"chat\"", "dup").contains("duplicate"));
        assert!(
            bad("[\"path_wsl\"]", "[\"clipboard_magic\"]", "format").contains("invalid config"),
            "unknown format is a parse error"
        );
        assert!(bad("[\"path_wsl\"]", "[]", "empty").contains("empty clipboard"));
        assert!(bad("[\"path_wsl\"]", "[\"path_wsl\", \"path_win\"]", "both").contains("pick one"));
        assert!(bad("[\"path_wsl\"]", "[\"file\", \"file\"]", "repeat").contains("repeats"));
        assert!(bad(
            "save_dir = 'C:\\Users\\you\\Pictures\\Bocetos'",
            "save_dir = '/mnt/c/x'",
            "linux"
        )
        .contains("save_dir"));
        assert!(bad(
            "device = \"windows-home\"",
            "device = \"win home; rm\"",
            "device"
        )
        .contains("device"));
        assert!(bad("id = \"opencode\"", "id = \"Open Code\"", "id").contains("[a-z0-9_-]"));
        let no_targets = BLOCK.split("[[pizarra.targets]]").next().unwrap();
        assert!(Config::parse(no_targets).is_err());
    }

    #[test]
    fn example_config_parses_with_its_pizarra_block() {
        let s = include_str!("../../../examples/config.toml");
        let c = Config::parse(s).expect("examples/config.toml must stay valid");
        let p = c.pizarra.expect("example documents [pizarra]");
        assert!(p.target(&p.default_target).is_some());
    }

    // ── pure helpers ───────────────────────────────────────────────────────

    #[test]
    fn slug_sanitizing() {
        assert_eq!(sanitize_slug("Monitor-1"), "monitor-1");
        assert_eq!(
            sanitize_slug("ventana-WindowsTerminal"),
            "ventana-windowsterminal"
        );
        assert_eq!(sanitize_slug("  Diseño / Página  "), "dise-o-p-gina");
        assert_eq!(sanitize_slug("../../etc/passwd"), "etc-passwd");
        assert_eq!(sanitize_slug("日本"), "boceto");
        assert_eq!(sanitize_slug(""), "boceto");
        let long = sanitize_slug(&"ab-".repeat(40));
        assert!(long.len() <= 40 && !long.ends_with('-'), "{long}");
    }

    #[test]
    fn error_mapping_is_spanish_with_stable_codes() {
        assert_eq!(classify_exit(Some(255), ""), PcError::Offline);
        assert_eq!(
            classify_exit(Some(1), "error: peer offline"),
            PcError::Offline
        );
        assert_eq!(classify_exit(Some(252), ""), PcError::EnishiDown);
        assert!(matches!(classify_exit(Some(254), "no"), PcError::Denied(_)));
        assert!(matches!(classify_exit(Some(124), ""), PcError::Timeout(_)));
        assert!(matches!(classify_exit(Some(137), ""), PcError::Timeout(_)));
        assert!(matches!(classify_exit(Some(1), "boom"), PcError::Failed(_)));
        assert_eq!(PcError::Offline.status(), 503);
        assert_eq!(PcError::Offline.code(), "pc_offline");
        assert_eq!(PcError::Offline.to_string(), "PC apagada o sin conexión");
        assert_eq!(PcError::Timeout("x".into()).status(), 504);
        let r = map_tool_error("window_excluded", "excluded by policy");
        assert_eq!((r.status(), r.code()), (409, "window_excluded"));
        assert!(r.to_string().starts_with("Ventana protegida"), "{r}");
        assert!(map_tool_error("window_minimized", "m")
            .to_string()
            .starts_with("Ventana minimizada"));
        assert!(map_tool_error("capture_disabled_by_policy", "m")
            .to_string()
            .contains("desactivada"));
        let u = map_tool_error("weird_kind", "detail");
        assert_eq!(u.code(), "weird_kind");
        assert!(u.to_string().contains("detail"));
        assert_eq!(map_tool_error("invalid_arguments", "m").status(), 400);
        assert_eq!(map_tool_error("timeout", "m").status(), 504);
        assert_eq!(PcError::NotConfigured.status(), 404);
    }

    #[test]
    fn tool_result_parsing_extracts_the_image() {
        let png = tiny();
        let sc = json!({"status": "succeeded", "data": {"capture": {"width": 1}},
                        "capture_sha256": sha256_hex(&png)});
        let r = json!({"content": [{"type": "text", "text": sc.to_string()},
                                   {"type": "image", "data": TINY, "mimeType": "image/png"}],
                       "structuredContent": sc, "isError": false});
        let (data, img) = parse_tool_result(&r).unwrap();
        assert_eq!(data["capture"]["width"], 1);
        assert_eq!(img.unwrap(), png);
        assert_eq!(png_size(&png), Some((1, 1)));
        // text-only fallback (no structuredContent)
        let r2 = json!({"content": [{"type": "text", "text": json!({"status": "succeeded", "data": {"k": 2}}).to_string()}]});
        assert_eq!(parse_tool_result(&r2).unwrap().0["k"], 2);
        // error envelope
        let e = json!({"isError": true, "structuredContent": {"status": "failed",
                       "error": {"kind": "window_minimized", "message": "restore it"}}});
        assert_eq!(
            parse_tool_result(&e).unwrap_err().code(),
            "window_minimized"
        );
        // not a PNG / bad sha
        let bad = json!({"structuredContent": {"status": "succeeded"},
                         "content": [{"type": "image", "data": B64.encode(b"GIF89a....."), "mimeType": "image/png"}]});
        assert!(matches!(parse_tool_result(&bad), Err(PcError::Failed(_))));
        let mut sc2 = sc.clone();
        sc2["capture_sha256"] = json!("ff".repeat(32));
        let r3 = json!({"structuredContent": sc2, "content": [{"type": "image", "data": TINY, "mimeType": "image/png"}]});
        assert!(matches!(parse_tool_result(&r3), Err(PcError::Failed(_))));
    }

    #[test]
    fn script_is_fixed_ascii_and_stdin_is_ascii() {
        assert!(SEND_SCRIPT.is_ascii());
        // fits Windows' 32767-char command line with room to spare
        assert!(
            encoded_script().len() < 20_000,
            "{}",
            encoded_script().len()
        );
        let input = send_stdin(
            r"C:\Users\you\Imágenes",
            "blanco",
            &[ClipFormat::Image, ClipFormat::PathWsl],
            &tiny(),
        );
        assert!(input.is_ascii());
        let s = String::from_utf8(input).unwrap();
        let first: Value = serde_json::from_str(s.lines().next().unwrap()).unwrap();
        assert_eq!(first["dir"], r"C:\Users\you\Imágenes");
        assert_eq!(first["slug"], "blanco");
        assert_eq!(first["formats"], json!(["image", "path_wsl"]));
        assert_eq!(first["bytes"], tiny().len());
        assert_eq!(first["sha256"], sha256_hex(&tiny()));
        assert_eq!(B64.decode(s.lines().nth(1).unwrap()).unwrap(), tiny());
        assert_eq!(ascii_json(&json!("😀")), "\"\\ud83d\\ude00\"");
    }

    #[test]
    fn screens_excluded_is_truthy_only_and_truncation_is_reported() {
        let w = |hwnd: i64, excluded: Value| json!({"hwnd": hwnd, "process": "p", "title": "t", "state": "normal", "excluded": excluded});
        let data = json!({"monitors": [], "total": 9, "windows": [
            w(1, Value::Null), w(2, json!(false)), w(3, json!("")),
            w(4, json!("process")), w(5, json!(true))]});
        let s = screens_from(&data).unwrap();
        assert_eq!(
            s.windows.iter().map(|w| w.hwnd).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(s.hidden, 2);
        assert!(s.truncated, "total 9 > 5 listed");
        let full = json!({"monitors": [], "windows": (0..WINDOW_LIMIT as i64).map(|i| w(i + 1, Value::Null)).collect::<Vec<_>>()});
        assert!(
            screens_from(&full).unwrap().truncated,
            "no total + full page"
        );
        let exact = json!({"monitors": [], "total": 1, "windows": [w(1, Value::Null)]});
        assert!(!screens_from(&exact).unwrap().truncated);
    }

    #[test]
    fn send_output_parsing() {
        let png = tiny();
        let sha = sha256_hex(&png);
        let dir = r"C:\B";
        let line = |p: &str, s: &str, b: usize| {
            json!({"path": p, "path_wsl": "/mnt/c/B/x-2.png", "bytes": b, "sha256": s, "formats": "image"})
                .to_string()
        };
        let r = parse_send_output(
            &line(r"C:\B\x-2.png", &sha, png.len()),
            Some(0),
            "",
            &png,
            dir,
            "chat",
        )
        .unwrap();
        assert_eq!(r.filename, "x-2.png");
        assert_eq!(r.path_wsl.as_deref(), Some("/mnt/c/B/x-2.png"));
        assert_eq!(r.formats, vec!["image"]);
        let p = |o: String| parse_send_output(&o, Some(0), "", &png, dir, "c");
        assert!(p(line(r"C:\B\x.png", "00", png.len())).is_err());
        assert!(p(line(r"C:\B\x.png", &sha, 3)).is_err());
        assert!(p(line(r"C:\Other\x.png", &sha, png.len())).is_err());
        assert_eq!(
            parse_send_output("", Some(255), "", &png, dir, "c").unwrap_err(),
            PcError::Offline
        );
    }

    // ── integration: fake enishi ───────────────────────────────────────────

    #[test]
    fn fake_screens_hides_excluded_and_marks_minimized() {
        let s = screens(&cfg("ok-screens")).unwrap();
        assert_eq!(s.monitors.len(), 3);
        assert!(s.monitors[1].primary);
        assert_eq!(s.monitors[0].x, -2560);
        assert_eq!(s.hidden, 1);
        assert_eq!(s.windows.len(), 2);
        assert!(s.windows[0].capturable);
        assert!(!s.windows[1].capturable);
        assert!(s.windows.iter().all(|w| w.hwnd != 103));
        let argv: Value = serde_json::from_str(&log("ok-screens", "mcp_argv.json")).unwrap();
        assert_eq!(argv, json!(["mcp", "ok-screens/sosa"]));
    }

    #[test]
    fn fake_capture_monitor_and_window() {
        let c = capture_monitor(&cfg("ok-capmon"), 2).unwrap();
        assert_eq!((c.width, c.height, c.slug.as_str()), (1, 1, "monitor-2"));
        assert_eq!(c.png, tiny());
        let call: Value = serde_json::from_str(&log("ok-capmon", "call.json")).unwrap();
        assert_eq!(call["name"], "windows_capture_monitor");
        assert_eq!(
            call["arguments"],
            json!({"monitor": "2", "max_width": 2560, "redact": true})
        );

        let w = capture_window(&cfg("ok-capwin"), 4242).unwrap();
        assert_eq!(w.slug, "ventana-windowsterminal");
        let call: Value = serde_json::from_str(&log("ok-capwin", "call.json")).unwrap();
        assert_eq!(
            call["arguments"],
            json!({"window": {"hwnd": 4242}, "max_width": 2560})
        );
    }

    #[test]
    fn fake_capture_refusals_and_errors() {
        let e = capture_window(&cfg("ok-refuse"), 666).unwrap_err();
        assert_eq!((e.status(), e.code()), (409, "window_excluded"));
        assert!(e.to_string().starts_with("Ventana protegida"));
        let e = capture_window(&cfg("ok-refuse"), 777).unwrap_err();
        assert_eq!(e.code(), "window_minimized");
        let e = capture_window(&cfg("ok-refuse"), 888).unwrap_err();
        assert!(matches!(e, PcError::Failed(_)), "sha mismatch: {e:?}");
        let e = capture_monitor(&cfg("ok-refuse"), 7).unwrap_err();
        assert_eq!(e.status(), 400);
        assert_eq!(
            capture_monitor(&cfg("ok-refuse"), 100)
                .unwrap_err()
                .status(),
            400
        );
        assert_eq!(
            capture_window(&cfg("ok-refuse"), 0).unwrap_err().status(),
            400
        );
    }

    #[test]
    fn fake_offline_and_timeout() {
        assert_eq!(screens(&cfg("offline-mcp")).unwrap_err(), PcError::Offline);
        let mut c = cfg("slow-mcp");
        c.timeout_s = 1;
        let t = Instant::now();
        let e = screens(&c).unwrap_err();
        assert!(matches!(e, PcError::Timeout(_)), "{e:?}");
        assert!(t.elapsed() < Duration::from_secs(5));
        let mut c = cfg("missing");
        c.enishi_bin = "/nonexistent/enishi".into();
        assert!(matches!(screens(&c), Err(PcError::Failed(_))));
    }

    #[test]
    fn fake_send_chat_target() {
        let png = tiny();
        let r = send(&cfg("ok-send"), &png, "chat", "Monitor-1").unwrap();
        // the PC names the file: YYYY-MM-DD_HH-MM-SS_<slug>.png
        assert!(has_stamp(&r.filename), "{}", r.filename);
        assert!(r.filename.ends_with("_monitor-1.png"), "{}", r.filename);
        assert_eq!(r.path_win, format!(r"{SAVE}\{}", r.filename));
        assert_eq!(
            r.path_wsl.as_deref(),
            Some(format!("/mnt/c/Users/you/Pictures/Bocetos/{}", r.filename).as_str())
        );
        assert_eq!(r.sha256, sha256_hex(&png));
        assert_eq!(r.formats, vec!["image", "file"]);
        let argv: Vec<String> = serde_json::from_str(&log("ok-send", "exec_argv.json")).unwrap();
        assert_eq!(
            argv[..10],
            [
                "-d",
                "ok-send",
                "exec",
                "--raw",
                "--",
                "powershell",
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-EncodedCommand"
            ]
        );
        assert_eq!(argv.len(), 11);
        // the script the PC runs is exactly the fixed one: no request data inside
        assert_eq!(log("ok-send", "script.ps1"), SEND_SCRIPT);
        let stdin = log("ok-send", "stdin.txt");
        let p: Value = serde_json::from_str(stdin.lines().next().unwrap()).unwrap();
        assert_eq!(
            p,
            json!({"dir": SAVE, "slug": "monitor-1", "formats": ["image", "file"],
                   "bytes": png.len(), "sha256": sha256_hex(&png)})
        );
    }

    #[test]
    fn fake_send_other_targets_and_failures() {
        let png = tiny();
        let r = send(&cfg("collide-send"), &png, "opencode", "blanco").unwrap();
        assert!(has_stamp(&r.filename) && r.filename.ends_with("_blanco-2.png"));
        assert_eq!(r.formats, vec!["path_wsl"]);
        assert_eq!(
            send(&cfg("offline-send"), &png, "chat", "x").unwrap_err(),
            PcError::Offline
        );
        assert!(matches!(
            send(&cfg("denied-send"), &png, "chat", "x").unwrap_err(),
            PcError::Denied(_)
        ));
        let e = send(&cfg("busy-send"), &png, "chat", "x").unwrap_err();
        assert_eq!((e.status(), e.code()), (409, "clipboard_busy"));
        assert!(
            e.to_string().contains(r"quedó guardado en C:\Users\you"),
            "{e}"
        );
        // #5: truncated transfer is refused before anything is written
        let e = send(&cfg("trunc-send"), &png, "chat", "x").unwrap_err();
        assert_eq!((e.status(), e.code()), (502, "pc_error"));
        assert!(e.to_string().starts_with("Transferencia incompleta"), "{e}");
        assert!(e.to_string().contains("no se guardó nada"), "{e}");
        // #4: never claims a file that wasn't (fully) written
        let e = send(&cfg("noperm-send"), &png, "chat", "x").unwrap_err();
        assert!(e.to_string().contains("no se guardó ningún archivo"), "{e}");
        assert!(!e.to_string().contains("quedó guardado"), "{e}");
        let e = send(&cfg("diskfull-send"), &png, "chat", "x").unwrap_err();
        assert!(
            e.to_string()
                .contains("quedó un archivo incompleto en C:\\Users\\you"),
            "{e}"
        );
        assert!(!e.to_string().contains("quedó guardado"), "{e}");
        assert!(matches!(
            send(&cfg("badsha-send"), &png, "chat", "x").unwrap_err(),
            PcError::Failed(_)
        ));
        assert!(matches!(
            send(&cfg("garbage-send"), &png, "chat", "x").unwrap_err(),
            PcError::Failed(_)
        ));
        let mut c = cfg("slow-send");
        c.timeout_s = 1;
        assert!(matches!(
            send(&c, &png, "chat", "x").unwrap_err(),
            PcError::Timeout(_)
        ));
        // #6: an enishi that ignores SIGTERM is SIGKILLed 5 s later (timeout -k)
        let mut c = cfg("stubborn-send");
        c.timeout_s = 1;
        let t = Instant::now();
        let e = send(&c, &png, "chat", "x").unwrap_err();
        assert!(matches!(e, PcError::Timeout(_)), "{e:?}");
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        assert_eq!(
            send(&cfg("ok-x"), &png, "nope", "x").unwrap_err().status(),
            400
        );
        assert_eq!(
            send(&cfg("ok-x"), b"GIF89a", "chat", "x")
                .unwrap_err()
                .status(),
            400
        );
    }
}
