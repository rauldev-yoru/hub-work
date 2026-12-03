"""hub-work Hermes plugin.

- pre_llm_call: injects the active worktree (read from active.json, no network) so the
  agent knows where "change X" applies without spending tool calls to locate it.
- hw_* tools: thin wrappers over the hub-server HTTP API (127.0.0.1:8795).
"""
from __future__ import annotations

import json
import os
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

API = os.environ.get("HUB_WORK_API", "http://127.0.0.1:8795")
STATE = Path(os.environ.get("HUB_WORK_STATE", Path.home() / ".local/state/hub-work"))
TIMEOUT = 120


def _call(method: str, path: str, body: dict | None = None) -> dict:
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(API + path, data=data, method=method,
                                 headers={"content-type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=TIMEOUT) as r:
            return {"ok": True, "data": json.loads(r.read() or b"null")}
    except urllib.error.HTTPError as e:
        try:
            return {"ok": False, "error": json.loads(e.read()).get("error", str(e))}
        except Exception:
            return {"ok": False, "error": str(e)}
    except Exception as e:  # hub down
        return {"ok": False, "error": f"hub-server unreachable at {API}: {e}"}


def _project(params: dict) -> str:
    p = params.get("project")
    if p:
        return p
    a = read_active()
    return a["project"] if a else "yape"


def read_active() -> dict | None:
    try:
        return json.loads((STATE / "active.json").read_text())
    except Exception:
        return None


def active_context_text(a: dict | None) -> str | None:
    if not a:
        return None
    branch = a.get("branch") or "(detached)"
    port = a.get("port") or "-"
    if a["side"] == "wsl":
        how = (f"Files live ONLY in WSL (not Mutagen-synced): read/edit/run via "
               f"`ssh {a['host']} 'cd {a['path']} && …'`. Commits/push happen here (Raul's signing rules apply).")
    else:
        how = (f"Files are local on this server at {a['path']} (use file tools directly). "
               f"Read-only clone: commits/push are blocked; validation only (tsc/tests/build).")
    return (f"[hub-work] Active worktree → project {a['project']}, branch {branch}, side {a['side']}, "
            f"path {a['path']}, dev port {port} (#{a['worktree_id']}). When Raul asks for a change "
            f"without naming a branch, it applies to this worktree. {how}")


def _pre_llm_call(**kwargs):
    text = active_context_text(read_active())
    return {"context": text} if text else None


def _out(r: dict) -> str:
    return json.dumps(r, ensure_ascii=False)


def _status(params, **_):
    p = _project(params)
    return _out({"active": read_active(), **_call("GET", f"/api/projects/{p}/worktrees")})


def _use(params, **_):
    return _out(_call("POST", f"/api/projects/{_project(params)}/use", {"sel": str(params["sel"])}))


def _new(params, **_):
    body = {"branch": params["branch"], "side": params["side"], "origin": params.get("origin", "agent")}
    return _out(_call("POST", f"/api/projects/{_project(params)}/worktrees", body))


def _sync(params, **_):
    return _out(_call("POST", f"/api/projects/{_project(params)}/sync"))


def _rm(params, **_):
    q = "?force=true" if params.get("force") else ""
    sel = urllib.parse.quote(str(params["sel"]), safe="")
    return _out(_call("DELETE", f"/api/projects/{_project(params)}/worktrees/{sel}{q}"))


def _sel(params) -> str:
    return urllib.parse.quote(str(params["sel"]), safe="")


def _validate(params, **_):
    return _out(_call("POST", f"/api/projects/{_project(params)}/worktrees/{_sel(params)}/validate"))


def _report(params, **_):
    return _out(_call("GET", f"/api/projects/{_project(params)}/worktrees/{_sel(params)}/report"))


_PROJECT = {"type": "string", "description": "Project name (default: active project)."}
TOOLS = [
    ("hw_status", _status, "List the project's worktrees (side server|wsl, branch, port, health clean/dirty/missing/offline, unpushed commits) plus the active one.",
     {"project": _PROJECT}, []),
    ("hw_use", _use, "Make a worktree the active context (by id or branch). Do it when Raul says he's switching to / working on a branch.",
     {"sel": {"type": "string", "description": "Worktree id or branch name."}, "project": _PROJECT}, ["sel"]),
    ("hw_new", _new, "Create a managed worktree for an EXISTING branch (local or origin/<branch>; never fetches). side=server for validation (read-only clone), side=wsl for work that will be committed. Respects the per-project cap.",
     {"branch": {"type": "string"}, "side": {"type": "string", "enum": ["server", "wsl"]},
      "origin": {"type": "string", "enum": ["agent", "raul", "cron"], "description": "Who asked for it (default agent)."},
      "project": _PROJECT}, ["branch", "side"]),
    ("hw_sync", _sync, "Rediscover worktrees on every side; unknown ones are recorded as adopted (never modified).",
     {"project": _PROJECT}, []),
    ("hw_rm", _rm, "Remove a worktree (branch is kept). Without force it is a dry run. Only pass force=true after Raul explicitly approved removing that worktree. Dirty/unpushed worktrees are always refused.",
     {"sel": {"type": "string"}, "force": {"type": "boolean"}, "project": _PROJECT}, ["sel"]),
    ("hw_validate", _validate, "Start the configured validation checks (e.g. tsc, lint, tests) in a worktree. Runs in the background and returns report_id with status running; poll hw_report until status is ok/fail.",
     {"sel": {"type": "string", "description": "Worktree id or branch name."}, "project": _PROJECT}, ["sel"]),
    ("hw_report", _report, "Last validation report of a worktree: status running|ok|fail|interrupted, HEAD validated, and per check exit code, duration and output tail.",
     {"sel": {"type": "string", "description": "Worktree id or branch name."}, "project": _PROJECT}, ["sel"]),
]


def register(ctx):
    for name, handler, desc, props, req in TOOLS:
        ctx.register_tool(
            name=name,
            toolset="hub_work",
            schema={"name": name, "description": desc,
                    "parameters": {"type": "object", "properties": props, "required": req}},
            handler=handler,
        )
    ctx.register_hook("pre_llm_call", _pre_llm_call)
