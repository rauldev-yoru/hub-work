"""opencode module: OpenCode v2 through the hub (`/api/opencode/*`; replaces the opencode_wsl MCP)."""
from __future__ import annotations

import urllib.parse

from ...core import http, state
from ...core.tools import PROJECT_PROP as _PROJECT, Module, Piece, Tool


def _oq(params, **extra) -> str:
    """Target query: worktree sel (+project), else the hub's ACTIVE worktree."""
    q = {k: params.get(k) for k in ("sel", "project", "dir", "side") if params.get(k)}
    if q.get("sel") and not q.get("project"):
        q["project"] = state.project(params)
    q.update({k: v for k, v in extra.items() if v is not None})
    return ("?" + urllib.parse.urlencode(q)) if q else ""


def _sid(params, key="session") -> str:
    return urllib.parse.quote(str(params[key]), safe="")


def _oc_status(params, **_):
    if params.get("start"):
        return http.out(http.call("POST", f"/api/opencode/ensure{_oq(params)}"))
    return http.out(http.call("GET", f"/api/opencode/status{_oq(params)}"))


def _oc_sessions(params, **_):
    return http.out(http.call("GET", f"/api/opencode/sessions{_oq(params)}"))


def _oc_new(params, **_):
    body = {k: params[k] for k in ("prompt", "agent", "model", "title") if params.get(k)}
    return http.out(http.call("POST", f"/api/opencode/sessions{_oq(params)}", body))


def _oc_prompt(params, **_):
    body = {"text": params["text"]}
    if params.get("wait"):
        body["wait"] = int(params["wait"])
    return http.out(http.call("POST", f"/api/opencode/sessions/{_sid(params)}/prompt{_oq(params)}", body))


def _oc_messages(params, **_):
    return http.out(http.call("GET", f"/api/opencode/sessions/{_sid(params)}/messages{_oq(params, n=params.get('n') or 10)}"))


def _oc_permissions(params, **_):
    return http.out(http.call("GET", f"/api/opencode/permissions{_oq(params)}"))


def _oc_reply(params, **_):
    d = params["decision"]
    hdr = None
    if d == "always":
        if not params.get("raul_approved"):
            return http.out({"ok": False, "error": "'always' guarda una regla permanente en OpenCode: pide el OK explícito de Raul y repite con raul_approved=true (o usa 'once')."})
        hdr = {"X-Hub-Action": "1"}
    body = {"decision": d}
    for k in ("message", "session"):
        if params.get(k):
            body[k] = params[k]
    rid = urllib.parse.quote(str(params["request"]), safe="")
    return http.out(http.call("POST", f"/api/opencode/permissions/{rid}/reply{_oq(params)}", body, headers=hdr))


def _oc_interrupt(params, **_):
    return http.out(http.call("POST", f"/api/opencode/sessions/{_sid(params)}/interrupt{_oq(params)}", {}))


def _oc_diff(params, **_):
    if params.get("session"):
        r = http.call("GET", f"/api/opencode/sessions/{_sid(params)}/diff{_oq(params)}")
    else:
        r = http.call("GET", f"/api/opencode/vcs{_oq(params, mode=params.get('mode'))}")
    return http.out(r)[:30000]


def _oc_open_pc(params, **_):
    # Raul asked for it: same guard header the web sends for human actions
    return http.out(http.call("POST", f"/api/opencode/sessions/{_sid(params)}/open-pc{_oq(params)}", headers={"X-Hub-Action": "1"}))


_SEL = {"type": "string", "description": "Worktree id or branch (default: the ACTIVE worktree; its side picks the OpenCode server)."}
_SESSION = {"type": "string", "description": "OpenCode session id (ses_…)."}
TOOLS = (
    Tool("oc_status", _oc_status, "OpenCode v2 server of the worktree's side (server or WSL): up/version/url + target dir. start=true starts it when down (oc_ensure). 'PC apagada o WSL inactivo' = PC asleep: report it, don't retry.",
         {"sel": _SEL, "start": {"type": "boolean"}, "project": _PROJECT}, []),
    Tool("oc_sessions", _oc_sessions, "OpenCode sessions of the worktree directory (busy/idle, last outcome, pending permission count) + pending permission requests.",
         {"sel": _SEL, "project": _PROJECT}, []),
    Tool("oc_new", _oc_new, "New OpenCode session in the worktree; optional first prompt (async — then oc_prompt wait / oc_messages). Brief = WHAT to do + context; Raul reviews briefs before you send them unless he said otherwise. Tell OpenCode to run the tests and NEVER commit.",
         {"prompt": {"type": "string"}, "agent": {"type": "string", "description": "e.g. build | plan"}, "model": {"type": "string", "description": "provider/model"},
          "title": {"type": "string"}, "sel": _SEL, "project": _PROJECT}, []),
    Tool("oc_prompt", _oc_prompt, "Send a message to an OpenCode session. Returns at once unless wait=<seconds> (max 600): then waits for the run to finish and returns the last messages (done=false = still running).",
         {"session": _SESSION, "text": {"type": "string"}, "wait": {"type": "integer"}, "sel": _SEL, "project": _PROJECT}, ["session", "text"]),
    Tool("oc_messages", _oc_messages, "Last n (default 10) messages of a session, condensed: role, text, tool calls with status, run outcome.",
         {"session": _SESSION, "n": {"type": "integer"}, "sel": _SEL, "project": _PROJECT}, ["session"]),
    Tool("oc_permissions", _oc_permissions, "Pending OpenCode permission requests in the worktree (id, session, action, resources).",
         {"sel": _SEL, "project": _PROJECT}, []),
    Tool("oc_reply", _oc_reply, "Answer a permission request: once | reject (+message telling OpenCode why/what instead). NEVER 'always' on your own: it saves a permanent rule — only with Raul's explicit OK (raul_approved=true). Secrets (.env, keys): reject unless Raul says otherwise.",
         {"request": {"type": "string", "description": "Permission request id (per_…)."}, "decision": {"type": "string", "enum": ["once", "always", "reject"]},
          "message": {"type": "string"}, "raul_approved": {"type": "boolean"}, "session": _SESSION, "sel": _SEL, "project": _PROJECT}, ["request", "decision"]),
    Tool("oc_interrupt", _oc_interrupt, "Stop the running turn of an OpenCode session.",
         {"session": _SESSION, "sel": _SEL, "project": _PROJECT}, ["session"]),
    Tool("oc_diff", _oc_diff, "Diff: of a session's changes (session=…) or of the worktree's uncommitted changes (no session; mode working|branch|committed). Secret files are redacted.",
         {"session": _SESSION, "mode": {"type": "string", "enum": ["working", "branch", "committed"]}, "sel": _SEL, "project": _PROJECT}, []),
    Tool("oc_open_pc", _oc_open_pc, "'OpenCode en PC': open Windows Terminal on Raul's PC with the OpenCode TUI attached to that session in the worktree dir. Only when Raul asks. PC off = report, don't retry.",
         {"session": _SESSION, "sel": _SEL, "project": _PROJECT}, ["session"]),
)


MODULE = Module(
    "opencode",
    tools=TOOLS,
    pieces=(Piece("opencode.tools", lambda inp: None, budget=120, kind="tools", source="plugin"),),
)
