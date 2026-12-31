"""cx_* tools: the personal Codex desktop app through the hub (`/api/codex/*`).

Client-side guards (never reach the hub when they fail):
- thread / request ids use the hub's charsets (UUID hex + `-`; `[A-Za-z0-9._:-]`, ≤ 80);
- `sandbox` is `workspace-write` or `read-only` only (never `danger-full-access`);
- `cx_reply`: `accept` needs `raul_approved=true` (Raul's explicit OK for THAT request) and only then
  sends `X-Hub-Action: 1`; `decline`/`cancel` never send it; `acceptForSession` is not offered.
"""
from __future__ import annotations

import re
import urllib.parse

from ...core import http
from ...core.tools import Tool

THREAD_RE = re.compile(r"[0-9A-Fa-f-]{8,64}")
REQUEST_RE = re.compile(r"[A-Za-z0-9._:-]{1,80}")
SANDBOXES = ("workspace-write", "read-only")
DECISIONS = ("accept", "decline", "cancel")
MAX_WAIT = 600
DEFAULT_WAIT = 120
DIFF_MAX = 30000
ACTION = {"X-Hub-Action": "1"}


def _err(msg: str) -> str:
    return http.out({"ok": False, "error": msg})


def _thread(params):
    t = params.get("thread")
    if not isinstance(t, str) or not THREAD_RE.fullmatch(t):
        return None
    return t


def _bad_thread() -> str:
    return _err("id de hilo inválido (UUID de Codex, p. ej. de cx_threads)")


def _secs(v, default: int) -> int:
    try:
        n = int(v)
    except (TypeError, ValueError):
        n = default
    return max(1, min(MAX_WAIT, n))


def _q(**kw) -> str:
    q = {k: v for k, v in kw.items() if v not in (None, "")}
    return ("?" + urllib.parse.urlencode(q)) if q else ""


def _cx_status(params, **_):
    return http.out(http.call("GET", "/api/codex/status"))


def _cx_threads(params, **_):
    limit = params.get("limit")
    q = _q(cwd=params.get("cwd"), project=params.get("project"),
           limit=max(1, min(100, int(limit))) if isinstance(limit, int) else None)
    return http.out(http.call("GET", f"/api/codex/threads{q}"))


def _cx_new(params, **_):
    prompt = params.get("prompt")
    if not isinstance(prompt, str) or not prompt.strip():
        return _err("falta prompt")
    if not params.get("project") and not params.get("cwd"):
        return _err("falta project (alias) o cwd (ruta absoluta de Windows)")
    sb = params.get("sandbox")
    if sb is not None and sb not in SANDBOXES:
        return _err(f"sandbox no permitido: usa {' o '.join(SANDBOXES)} (nunca danger-full-access)")
    body = {"prompt": prompt}
    for k in ("project", "cwd", "name", "model", "effort", "sandbox"):
        if params.get(k):
            body[k] = params[k]
    timeout = None
    if params.get("wait"):
        body["wait"] = True
        body["timeout"] = timeout = _secs(params.get("timeout"), DEFAULT_WAIT)
    return http.out(http.call("POST", "/api/codex/threads", body, timeout=_http_timeout(timeout)))


def _http_timeout(wait):
    return None if wait is None else wait + 30


def _cx_prompt(params, **_):
    t = _thread(params)
    if t is None:
        return _bad_thread()
    text = params.get("text")
    if not isinstance(text, str) or not text.strip():
        return _err("falta text")
    body = {"text": text}
    if params.get("steer"):
        body["steer"] = True
    timeout = None
    if params.get("wait"):
        body["wait"] = True
        body["timeout"] = timeout = _secs(params.get("timeout"), DEFAULT_WAIT)
    return http.out(http.call("POST", f"/api/codex/threads/{t}/prompt", body, timeout=_http_timeout(timeout)))


def _cx_wait(params, **_):
    t = _thread(params)
    if t is None:
        return _bad_thread()
    secs = _secs(params.get("timeout"), DEFAULT_WAIT)
    return http.out(http.call("POST", f"/api/codex/threads/{t}/wait{_q(timeout=secs)}", timeout=_http_timeout(secs)))


def _cx_messages(params, **_):
    t = _thread(params)
    if t is None:
        return _bad_thread()
    n = params.get("n")
    n = max(1, min(200, n)) if isinstance(n, int) else 10
    return http.out(http.call("GET", f"/api/codex/threads/{t}/messages{_q(n=n)}"))


def _cx_approvals(params, **_):
    return http.out(http.call("GET", "/api/codex/approvals"))


def _cx_reply(params, **_):
    rid = params.get("request")
    if not isinstance(rid, str) or not REQUEST_RE.fullmatch(rid):
        return _err("id de solicitud inválido (rid de cx_approvals)")
    d = params.get("decision")
    if d not in DECISIONS:
        return _err("decision debe ser accept, decline o cancel (acceptForSession no está permitido para agentes)")
    hdr = None
    if d == "accept":
        if params.get("raul_approved") is not True:
            return _err("'accept' deja que Codex ejecute la acción: Raul responde en la app o el hub; tú solo "
                        "aceptas con su OK explícito para ESTA solicitud — pídeselo y repite con "
                        "raul_approved=true (o usa 'decline').")
        hdr = ACTION
    q = urllib.parse.quote(rid, safe="")
    return http.out(http.call("POST", f"/api/codex/approvals/{q}/reply", {"decision": d}, headers=hdr))


def _cx_interrupt(params, **_):
    t = _thread(params)
    if t is None:
        return _bad_thread()
    return http.out(http.call("POST", f"/api/codex/threads/{t}/interrupt", {}))


def _cx_diff(params, **_):
    t = _thread(params)
    if t is None:
        return _bad_thread()
    return http.out(http.call("GET", f"/api/codex/threads/{t}/diff"))[:DIFF_MAX]


def _cx_focus(params, **_):
    t = _thread(params)
    if t is None:
        return _bad_thread()
    # Raul asked to see it: same guard header the web sends for human actions (like oc_open_pc)
    return http.out(http.call("POST", f"/api/codex/threads/{t}/focus", headers=ACTION))


def _cx_usage(params, **_):
    return http.out(http.call("GET", "/api/codex/usage"))


_THREAD = {"type": "string", "description": "Codex thread id (UUID, from cx_threads / cx_new)."}
_WAIT = {"type": "boolean", "description": "Block until the turn ends (done=false = still running at timeout)."}
_TIMEOUT = {"type": "integer", "minimum": 1, "maximum": MAX_WAIT, "description": "Wait seconds (default 120, max 600)."}
TOOLS = (
    Tool("cx_status", _cx_status,
         "Codex bridge state: connected | connecting | pc_offline | bridge_down | not_configured, pending approvals, active threads.",
         {}, []),
    Tool("cx_threads", _cx_threads, "Recent Codex threads (id, name, status, pending approvals); filter by project alias or cwd.",
         {"cwd": {"type": "string", "description": "Absolute Windows path (C:\\...)."},
          "project": {"type": "string", "description": "Codex project alias from the hub config."},
          "limit": {"type": "integer", "minimum": 1, "maximum": 100}}, []),
    Tool("cx_new", _cx_new,
         "New Codex thread in Raul's desktop app (named, shown live in the app) + first prompt. project (alias) or cwd required. Async unless wait=true.",
         {"prompt": {"type": "string"}, "project": {"type": "string", "description": "Codex project alias."},
          "cwd": {"type": "string", "description": "Absolute Windows path (when there is no alias)."},
          "name": {"type": "string", "description": "Short thread title (default: from the prompt)."},
          "model": {"type": "string"}, "effort": {"type": "string"},
          "sandbox": {"type": "string", "enum": list(SANDBOXES), "description": "Default workspace-write."},
          "wait": _WAIT, "timeout": _TIMEOUT}, ["prompt"]),
    Tool("cx_prompt", _cx_prompt,
         "New turn in a Codex thread. 409 turn_active = a turn is running: steer=true adds to it, or cx_interrupt / cx_wait first.",
         {"thread": _THREAD, "text": {"type": "string"}, "steer": {"type": "boolean"}, "wait": _WAIT, "timeout": _TIMEOUT},
         ["thread", "text"]),
    Tool("cx_wait", _cx_wait, "Wait for the thread's current turn to finish; returns status + last agent message.",
         {"thread": _THREAD, "timeout": _TIMEOUT}, ["thread"]),
    Tool("cx_messages", _cx_messages, "Last n (default 10) history entries of a thread, NEWEST FIRST: turn outcome, agent text, commands, file changes.",
         {"thread": _THREAD, "n": {"type": "integer", "minimum": 1, "maximum": 200}}, ["thread"]),
    Tool("cx_approvals", _cx_approvals, "Pending Codex approval requests (rid, thread, kind, command/files, reason).",
         {}, []),
    Tool("cx_reply", _cx_reply,
         "Answer a Codex approval: accept | decline | cancel. Raul answers in the app or the hub; 'accept' ONLY with his explicit OK for THIS request in chat (raul_approved=true) — never on your own. 'decline' when he says no.",
         {"request": {"type": "string", "description": "Approval request id (rid from cx_approvals)."},
          "decision": {"type": "string", "enum": list(DECISIONS)}, "raul_approved": {"type": "boolean"}},
         ["request", "decision"]),
    Tool("cx_interrupt", _cx_interrupt, "Stop the running turn of a Codex thread.", {"thread": _THREAD}, ["thread"]),
    Tool("cx_diff", _cx_diff, "Diff of the thread's latest turn (live or from history; secret files redacted).",
         {"thread": _THREAD}, ["thread"]),
    Tool("cx_focus", _cx_focus,
         "Show a thread in the Codex app on Raul's PC (its sidebar/approval badge refresh only when the window gains focus). Only when Raul wants to see it. PC off = report, don't retry.",
         {"thread": _THREAD}, ["thread"]),
    Tool("cx_usage", _cx_usage, "Codex quota (rate limits: used %, window, reset time).", {}, []),
)
