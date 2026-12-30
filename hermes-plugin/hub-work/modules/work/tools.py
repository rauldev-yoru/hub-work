"""hw_* tools: thin wrappers over the hub-server HTTP API."""
from __future__ import annotations

import urllib.parse

from ...core import http, state
from ...core.tools import PROJECT_PROP as _PROJECT, Tool


def _status(params, **_):
    p = state.project(params)
    return http.out({"active": state.read_active(), "active_project": state.read_active_project(),
                     **http.call("GET", f"/api/projects/{p}/worktrees")})


def _use(params, **_):
    return http.out(http.call("POST", f"/api/projects/{state.project(params)}/use", {"sel": str(params["sel"])}))


def _new(params, **_):
    body = {"branch": params["branch"], "side": params["side"], "origin": params.get("origin", "agent")}
    if params.get("from"):
        body["from"] = params["from"]
    return http.out(http.call("POST", f"/api/projects/{state.project(params)}/worktrees", body))


def _sync(params, **_):
    return http.out(http.call("POST", f"/api/projects/{state.project(params)}/sync"))


def _rm(params, **_):
    q = "?force=true" if params.get("force") else ""
    sel = urllib.parse.quote(str(params["sel"]), safe="")
    return http.out(http.call("DELETE", f"/api/projects/{state.project(params)}/worktrees/{sel}{q}"))


def _sel(params) -> str:
    return urllib.parse.quote(str(params["sel"]), safe="")


def _validate(params, **_):
    return http.out(http.call("POST", f"/api/projects/{state.project(params)}/worktrees/{_sel(params)}/validate"))


def _report(params, **_):
    return http.out(http.call("GET", f"/api/projects/{state.project(params)}/worktrees/{_sel(params)}/report"))


def _capture(params, **_):
    return http.out(http.call("POST", f"/api/projects/{state.project(params)}/worktrees/{_sel(params)}/capture"))


def _changeset(params, **_):
    r = http.call("GET", f"/api/projects/{state.project(params)}/worktrees/{_sel(params)}/changeset")
    if params.get("diff") and r.get("ok") and r.get("data"):
        d = http.call("GET", f"/api/changesets/{r['data']['id']}/diff")
        if d.get("ok"):
            r["data"]["diff"] = d["data"]["diff"][:20000]
    return http.out(r)


def _promote(params, **_):
    body = {"at_base": bool(params.get("at_base"))}
    return http.out(http.call("POST", f"/api/projects/{state.project(params)}/worktrees/{_sel(params)}/promote", body))


def _open_pc(params, **_):
    # Raul asked for it: same guard header the web sends for human actions
    return http.out(http.call("POST", f"/api/projects/{state.project(params)}/worktrees/{_sel(params)}/open-pc",
                              headers={"X-Hub-Action": "1"}))


def _activity(params, **_):
    r = http.call("GET", "/api/activity")
    if not r.get("ok") or params.get("full"):
        return http.out(r)
    d = r["data"]

    def slim(i):
        keep = ("kind", "source", "who", "status", "worktree_id", "branch", "side", "command", "elapsed_ms",
                "expected_ms", "progress", "queue_position", "current", "checks_done", "checks_total",
                "exit_code", "contained", "report_id")
        return {k: i.get(k) for k in keep if i.get(k) is not None}
    return http.out({"ok": True, "running": [slim(i) for i in d["running"]], "queued": [slim(i) for i in d["queued"]],
                     "recent": [slim(i) for i in d["recent"][:8]], "heavy": f"{d['heavy_running']}/{d['max_heavy_jobs']}",
                     "slices": d.get("slices"), "offline": d.get("offline")})


TOOLS = (
    Tool("hw_status", _status, "List the project's worktrees (side server|wsl, branch, port, health clean/dirty/missing/offline, unpushed commits) plus the active one.",
         {"project": _PROJECT}, []),
    Tool("hw_use", _use, "Make a worktree the active context (by id or branch). Do it when Raul says he's switching to / working on a branch.",
         {"sel": {"type": "string", "description": "Worktree id or branch name."}, "project": _PROJECT}, ["sel"]),
    Tool("hw_new", _new, "Create a managed worktree for an EXISTING branch (local or origin/<branch>; never fetches). side=server: local files (readonly-clone projects like yape: validation only; normal projects: may commit/push), side=wsl: work Raul commits from his PC. Respects the per-project cap.",
         {"branch": {"type": "string"}, "side": {"type": "string", "enum": ["server", "wsl"]},
          "origin": {"type": "string", "enum": ["agent", "raul", "cron"], "description": "Who asked for it (default agent)."},
          "from": {"type": "string", "description": "Create the branch NEW from this ref (e.g. origin/main, after `git fetch` in the server clone) when it doesn't exist yet."},
          "project": _PROJECT}, ["branch", "side"]),
    Tool("hw_sync", _sync, "Rediscover worktrees on every side; unknown ones are recorded as adopted (never modified).",
         {"project": _PROJECT}, []),
    Tool("hw_rm", _rm, "Remove a worktree (branch is kept). Without force it is a dry run. Only pass force=true after Raul explicitly approved removing that worktree. Dirty/unpushed worktrees are always refused.",
         {"sel": {"type": "string"}, "force": {"type": "boolean"}, "project": _PROJECT}, ["sel"]),
    Tool("hw_validate", _validate, "Start the configured validation checks (e.g. tsc, lint, tests) in a worktree. Runs in the background (contained in the hub's resource slice) and returns report_id with status running, or queued + queue_position when the heavy-job limit is reached; poll hw_report until status is ok/fail.",
         {"sel": {"type": "string", "description": "Worktree id or branch name."}, "project": _PROJECT}, ["sel"]),
    Tool("hw_report", _report, "Last validation report of a worktree: status running|ok|fail|interrupted, HEAD validated, and per check exit code, duration and output tail.",
         {"sel": {"type": "string", "description": "Worktree id or branch name."}, "project": _PROJECT}, ["sel"]),
    Tool("hw_capture", _capture, "Store a worktree's uncommitted diff of tracked files as a change set (shown in the web as 'cambio listo'). Used by server cron runs after bumping deps + validating.",
         {"sel": {"type": "string", "description": "Worktree id or branch name."}, "project": _PROJECT}, ["sel"]),
    Tool("hw_changeset", _changeset, "Last change set of a worktree: files, +/- counts, base commit, promoted_to. diff=true adds the patch (first 20k chars).",
         {"sel": {"type": "string"}, "diff": {"type": "boolean"}, "project": _PROJECT}, ["sel"]),
    Tool("hw_promote", _promote, "'Promover a WSL': recreate a server change set as a NEW branch in a hub-managed WSL worktree, UNCOMMITTED (Raul reviews, signs, pushes). Runs in the BACKGROUND (returns changeset_id + status running; may npm ci on WSL): poll hw_changeset (promote_status running|ok|fail, promote_step, promote_message) or hw_activity. Never fetches on WSL; fails if WSL is offline, the branch/path exists, or WSL main lacks the base commit (updating main is Raul's own 'Actualizar main' button — never do it yourself). Only when Raul asks.",
         {"sel": {"type": "string", "description": "Server worktree id or branch."},
          "at_base": {"type": "boolean", "description": "Branch from the exact base commit when it exists in WSL but main lacks it."},
          "project": _PROJECT}, ["sel"]),
    Tool("hw_open_pc", _open_pc, "'Abrir en PC': open a worktree (server or WSL side) in VS Code on Raul's Windows PC (runs the VS Code CLI through WSL interop; server worktrees open via Remote-SSH). Only when Raul asks to open something on his PC. Fails with 'PC apagada o WSL inactivo' when the PC is off — report it, don't retry.",
         {"sel": {"type": "string", "description": "Worktree id or branch name."}, "project": _PROJECT}, ["sel"]),
    Tool("hw_activity", _activity, "Heavy work in progress across worktrees (server + WSL): hub validations (running/queued with position), tsc/lint/test/build/npm-install runs and promotions detected from agent terminals or running processes, ETA progress, recent results, heavy-job slots and resource-slice usage. Use before starting heavy work or to report progress.",
         {"full": {"type": "boolean", "description": "Return the raw API payload (with output tails)."}}, []),
)
