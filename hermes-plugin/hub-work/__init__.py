"""hub-work Hermes plugin.

- pre_llm_call: injects the active worktree (read from active.json, no network) so the
  agent knows where "change X" applies without spending tool calls to locate it.
- hw_* tools: thin wrappers over the hub-server HTTP API (127.0.0.1:8795).
- pre/post_tool_call on `terminal`: heavy checks (tsc/lint/test/build) run inside a
  known worktree are reported to the hub's activity monitor. Fire-and-forget on a
  daemon thread with short timeouts: never raises, never slows or blocks the call.
- on_human_input_request/resolved: "agent waiting on Raul" state for the Shima island
  (`island.py`). Settings: `island` (default true), `island_only` (default false).
"""
from __future__ import annotations

import json
import os
import re
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

API = os.environ.get("HUB_WORK_API", "http://127.0.0.1:8795")
STATE = Path(os.environ.get("HUB_WORK_STATE", Path.home() / ".local/state/hub-work"))
TIMEOUT = 120


def _call(method: str, path: str, body: dict | None = None, headers: dict | None = None) -> dict:
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(API + path, data=data, method=method,
                                 headers={"content-type": "application/json", **(headers or {})})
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
    """Explicit project, else the hub's active project (web switcher / `hw project use` / last use)."""
    p = params.get("project")
    if p:
        return p
    ap = read_active_project()
    if ap:
        return ap
    a = read_active()
    return a["project"] if a else "_"  # "_" → the hub answers "unknown project" (no silent default)


def read_active() -> dict | None:
    try:
        return json.loads((STATE / "active.json").read_text())
    except Exception:
        return None


def read_active_project() -> str | None:
    try:
        return json.loads((STATE / "active_project.json").read_text()).get("project")
    except Exception:
        return None


def read_label(project: str, branch: str | None, path: str) -> tuple[str | None, str | None]:
    """Branch label (manual wins over AI) straight from hub.db, read-only; never raises."""
    try:
        import sqlite3
        key = branch or f"@{path}"
        con = sqlite3.connect(f"file:{STATE / 'hub.db'}?mode=ro", uri=True, timeout=0.5)
        try:
            row = con.execute(
                "SELECT COALESCE(title, ai_title), COALESCE(summary, ai_summary) FROM labels WHERE project=? AND key=?",
                (project, key)).fetchone()
        finally:
            con.close()
        return (row[0], row[1]) if row else (None, None)
    except Exception:
        return (None, None)


def active_context_text(a: dict | None, project: str | None = None) -> str | None:
    """Context line for the agent. `project` = active project (may have no active worktree)."""
    if a and project and a.get("project") != project:
        a = None  # the active worktree belongs to another project: don't point agents at it
    if not a:
        if not project:
            return None
        return (f"[hub-work] Active project → {project} (no active worktree: ask Raul or use hw_status / "
                f"hw_use; hw_* tools default to this project).")
    branch = a.get("branch") or "(detached)"
    port = a.get("port") or "-"
    if a["side"] == "wsl":
        how = (f"Files live ONLY in WSL (not Mutagen-synced): read/edit/run via "
               f"`ssh {a['host']} 'cd {a['path']} && …'`. Commits/push happen here (Raul's signing rules apply).")
    elif a.get("server_clone") == "normal":
        how = (f"Files are local on this server at {a['path']} (use file tools directly). "
               f"Normal clone: you may commit and push on the server when the task calls for it "
               f"(run the project's checks first, e.g. hw_validate).")
    else:
        how = (f"Files are local on this server at {a['path']} (use file tools directly). "
               f"Read-only clone: commits/push are blocked; validation only (tsc/tests/build).")
    title, summary = a.get("title"), a.get("summary")
    if not title and not summary:
        title, summary = read_label(a["project"], a.get("branch"), a["path"])
    about = ""
    if title or summary:
        about = f" About this branch: {title or ''}{' — ' if title and summary else ''}{(summary or '').rstrip('.')}."
    return (f"[hub-work] Active project {a['project']} · worktree → branch {branch}, side {a['side']}, "
            f"path {a['path']}, dev port {port} (#{a['worktree_id']}).{about} When Raul asks for a change "
            f"without naming a branch, it applies to this worktree. {how}")


def _fmt_min(s: float) -> str:
    m = max(0, int(s // 60))
    return f"{m // 60}h{m % 60:02d}m" if m >= 60 else f"{m}m"


def unlock_context_text(st: dict | None, now: float | None = None) -> str | None:
    """WSL signing status (status only: there is NO unlock tool — unlocking is
    Raul's 'Desbloquear firma' button in the hub web). Read from the file the
    hub-server refreshes every ≤5 min; no network here."""
    if not st:
        return None
    now = time.time() if now is None else now
    age = now - (st.get("checked_at") or now)
    stale = f" (estado de hace {int(age // 60)} min)" if age > 600 else ""
    if st.get("offline"):
        return f"[hub-work] Firma WSL: PC offline{stale}."
    g = st.get("gpg") or {}
    state = g.get("state")
    text = None
    if state == "unlocked" and g.get("remaining_s") is not None:
        left = g["remaining_s"] - age
        if left <= 0:
            state = "locked"
        else:
            bound = "" if g.get("exact", True) else " como máximo"
            text = (f"[hub-work] Firma WSL: desbloqueada ({_fmt_min(left)}{bound} restantes){stale} — "
                    f"commits firmados en WSL posibles.")
    if text is None and state == "unknown":
        text = f"[hub-work] Firma WSL: desbloqueada (tiempo desconocido){stale} — commits firmados en WSL posibles."
    if text is None and state == "locked":
        text = (f"[hub-work] Firma WSL: bloqueada{stale} — un commit firmado en WSL fallará; pide a Raul "
                f"'Desbloquear firma' en el hub (no hay tool para desbloquear).")
    if text is None:
        return None
    sh = st.get("ssh")
    if sh:
        if sh.get("state") == "locked":
            text += (" SSH GitHub: no cargada — push/fetch por ssh en WSL fallará (Permission denied); "
                     "pide a Raul cargarla en el hub.")
        else:
            text += " SSH GitHub: cargada."
    return text


def read_unlock() -> dict | None:
    try:
        return json.loads((STATE / "unlock_status.json").read_text())
    except Exception:
        return None


# ── activity hooks ──────────────────────────────────────────────────────────
HOOK_TIMEOUT = 2
_HEAVY = re.compile(r"\b(tsc|eslint|lint|vitest|jest|test|build|typecheck)\b")
_roots_cache: dict = {"at": 0.0, "roots": [], "wsl_host": "wsl-pc"}
_pending: set[str] = set()
_lock = threading.Lock()
_roots_lock = threading.Lock()


def _post_quiet(path: str, body: dict) -> None:
    try:
        req = urllib.request.Request(API + path, data=json.dumps(body).encode(), method="POST",
                                     headers={"content-type": "application/json"})
        with urllib.request.urlopen(req, timeout=HOOK_TIMEOUT) as r:
            r.read()
    except Exception:
        pass


def _roots() -> list[str]:
    with _roots_lock:  # concurrent hook threads wait for one refresh instead of seeing []
        if time.time() - _roots_cache["at"] <= 30:
            return _roots_cache["roots"]
        _roots_cache["at"] = time.time()  # also throttles retries while the hub is down
        try:
            with urllib.request.urlopen(API + "/api/activity/roots", timeout=HOOK_TIMEOUT) as r:
                d = json.loads(r.read())
            _roots_cache["roots"] = [x["path"] for x in d.get("roots", [])]
            _roots_cache["wsl_host"] = d.get("wsl_host") or "wsl-pc"
        except Exception:
            pass
        return _roots_cache["roots"]


def _norm(p: str) -> str:
    m = re.match(r"^/home/[^/]+(/.*)?$", p)
    return "~" + (m.group(1) or "") if m else p


def _mentions_root(command: str, cwd: str | None) -> bool:
    roots = [_norm(r).rstrip("/") for r in _roots()]
    hay = [_norm(cwd or "")] + [_norm(t) for t in re.findall(r"[~/][^\s'\";&|)]+", command)]
    return any(h == r or h.startswith(r + "/") for h in hay for r in roots if r)


def _terminal_cwd(task_id: str) -> str | None:
    try:
        import sys  # never import here (slow / side effects): only peek if Hermes loaded it
        tt = sys.modules.get("tools.terminal_tool")
        if tt is None:
            return None
        envs = getattr(tt, "_active_environments", {})
        env = envs.get(task_id) or envs.get("default")
        return getattr(env, "cwd", None)
    except Exception:
        return None


def _who(session_id: str, task_id: str) -> str:
    sid = session_id or ""
    if sid.startswith("cron"):
        return f"cron {sid[:24]}"
    if task_id and task_id not in (sid, "default"):
        return f"subagente {task_id[:12]}"
    return f"agente {sid[:16]}" if sid else "agente"


def _bg(fn, *a) -> None:
    try:
        threading.Thread(target=fn, args=a, daemon=True, name="hub-work-activity").start()
    except Exception:
        pass


def _pre_tool_call(tool_name: str = "", args=None, task_id: str = "", session_id: str = "",
                   tool_call_id: str = "", **_):
    try:
        if tool_name != "terminal" or not isinstance(args, dict) or not tool_call_id:
            return None
        cmd = str(args.get("command") or "")
        if not _HEAVY.search(cmd):
            return None
        def go():
            cwd = args.get("workdir") or _terminal_cwd(task_id)
            if not _mentions_root(cmd, cwd):
                return
            with _lock:
                _pending.add(tool_call_id)
            _post_quiet("/api/activity/hook/start", {
                "key": tool_call_id, "command": cmd, "cwd": cwd, "who": _who(session_id, task_id)})
        _bg(go)
    except Exception:
        pass
    return None


def _post_tool_call(tool_name: str = "", args=None, result=None, tool_call_id: str = "", **_):
    try:
        if tool_name != "terminal" or not tool_call_id:
            return None

        def go():
            for _ in range(20):  # the start POST may still be in flight
                with _lock:
                    if tool_call_id in _pending:
                        _pending.discard(tool_call_id)
                        break
                time.sleep(0.1)
            else:
                return
            data = {}
            try:
                data = json.loads(result) if isinstance(result, str) else (result or {})
            except Exception:
                pass
            code = data.get("exit_code") if isinstance(data, dict) else None
            bg = bool((isinstance(args, dict) and args.get("background")) or code is None)
            out = str(data.get("output", "")) if isinstance(data, dict) else ""
            _post_quiet("/api/activity/hook/end", {
                "key": tool_call_id, "exit_code": code, "background": bg,
                "tail": "\n".join(out.splitlines()[-60:])})
        _bg(go)
    except Exception:
        pass
    return None


def _tool_signatures() -> str:
    """Compact `name(arg, opt?)` list so the agent can tool_call hw_* directly
    (plugin tools are always deferred by Hermes tool_search; no eager pin exists)."""
    sigs = []
    for name, _h, _d, props, req in TOOLS:
        args = [a if a in req else f"{a}?" for a in props]
        sigs.append(f"{name}({', '.join(args)})")
    return "; ".join(sigs)


def _pre_llm_call(**kwargs):
    parts = [active_context_text(read_active(), read_active_project()), unlock_context_text(read_unlock())]
    parts.append(f"[hub-work] Tools (deferred; call directly with tool_call, no search needed): {_tool_signatures()}")
    return {"context": "\n".join(p for p in parts if p)}


def _out(r: dict) -> str:
    return json.dumps(r, ensure_ascii=False)


def _status(params, **_):
    p = _project(params)
    return _out({"active": read_active(), "active_project": read_active_project(),
                 **_call("GET", f"/api/projects/{p}/worktrees")})


def _use(params, **_):
    return _out(_call("POST", f"/api/projects/{_project(params)}/use", {"sel": str(params["sel"])}))


def _new(params, **_):
    body = {"branch": params["branch"], "side": params["side"], "origin": params.get("origin", "agent")}
    if params.get("from"):
        body["from"] = params["from"]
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


def _capture(params, **_):
    return _out(_call("POST", f"/api/projects/{_project(params)}/worktrees/{_sel(params)}/capture"))


def _changeset(params, **_):
    r = _call("GET", f"/api/projects/{_project(params)}/worktrees/{_sel(params)}/changeset")
    if params.get("diff") and r.get("ok") and r.get("data"):
        d = _call("GET", f"/api/changesets/{r['data']['id']}/diff")
        if d.get("ok"):
            r["data"]["diff"] = d["data"]["diff"][:20000]
    return _out(r)


def _promote(params, **_):
    body = {"at_base": bool(params.get("at_base"))}
    return _out(_call("POST", f"/api/projects/{_project(params)}/worktrees/{_sel(params)}/promote", body))


def _open_pc(params, **_):
    # Raul asked for it: same guard header the web sends for human actions
    return _out(_call("POST", f"/api/projects/{_project(params)}/worktrees/{_sel(params)}/open-pc",
                      headers={"X-Hub-Action": "1"}))


def _activity(params, **_):
    r = _call("GET", "/api/activity")
    if not r.get("ok") or params.get("full"):
        return _out(r)
    d = r["data"]

    def slim(i):
        keep = ("kind", "source", "who", "status", "worktree_id", "branch", "side", "command", "elapsed_ms",
                "expected_ms", "progress", "queue_position", "current", "checks_done", "checks_total",
                "exit_code", "contained", "report_id")
        return {k: i.get(k) for k in keep if i.get(k) is not None}
    return _out({"ok": True, "running": [slim(i) for i in d["running"]], "queued": [slim(i) for i in d["queued"]],
                 "recent": [slim(i) for i in d["recent"][:8]], "heavy": f"{d['heavy_running']}/{d['max_heavy_jobs']}",
                 "slices": d.get("slices"), "offline": d.get("offline")})


_PROJECT = {"type": "string", "description": "Project name (default: active project)."}
TOOLS = [
    ("hw_status", _status, "List the project's worktrees (side server|wsl, branch, port, health clean/dirty/missing/offline, unpushed commits) plus the active one.",
     {"project": _PROJECT}, []),
    ("hw_use", _use, "Make a worktree the active context (by id or branch). Do it when Raul says he's switching to / working on a branch.",
     {"sel": {"type": "string", "description": "Worktree id or branch name."}, "project": _PROJECT}, ["sel"]),
    ("hw_new", _new, "Create a managed worktree for an EXISTING branch (local or origin/<branch>; never fetches). side=server: local files (readonly-clone projects like yape: validation only; normal projects: may commit/push), side=wsl: work Raul commits from his PC. Respects the per-project cap.",
     {"branch": {"type": "string"}, "side": {"type": "string", "enum": ["server", "wsl"]},
      "origin": {"type": "string", "enum": ["agent", "raul", "cron"], "description": "Who asked for it (default agent)."},
      "from": {"type": "string", "description": "Create the branch NEW from this ref (e.g. origin/main, after `git fetch` in the server clone) when it doesn't exist yet."},
      "project": _PROJECT}, ["branch", "side"]),
    ("hw_sync", _sync, "Rediscover worktrees on every side; unknown ones are recorded as adopted (never modified).",
     {"project": _PROJECT}, []),
    ("hw_rm", _rm, "Remove a worktree (branch is kept). Without force it is a dry run. Only pass force=true after Raul explicitly approved removing that worktree. Dirty/unpushed worktrees are always refused.",
     {"sel": {"type": "string"}, "force": {"type": "boolean"}, "project": _PROJECT}, ["sel"]),
    ("hw_validate", _validate, "Start the configured validation checks (e.g. tsc, lint, tests) in a worktree. Runs in the background (contained in the hub's resource slice) and returns report_id with status running, or queued + queue_position when the heavy-job limit is reached; poll hw_report until status is ok/fail.",
     {"sel": {"type": "string", "description": "Worktree id or branch name."}, "project": _PROJECT}, ["sel"]),
    ("hw_report", _report, "Last validation report of a worktree: status running|ok|fail|interrupted, HEAD validated, and per check exit code, duration and output tail.",
     {"sel": {"type": "string", "description": "Worktree id or branch name."}, "project": _PROJECT}, ["sel"]),
    ("hw_capture", _capture, "Store a worktree's uncommitted diff of tracked files as a change set (shown in the web as 'cambio listo'). Used by server cron runs after bumping deps + validating.",
     {"sel": {"type": "string", "description": "Worktree id or branch name."}, "project": _PROJECT}, ["sel"]),
    ("hw_changeset", _changeset, "Last change set of a worktree: files, +/- counts, base commit, promoted_to. diff=true adds the patch (first 20k chars).",
     {"sel": {"type": "string"}, "diff": {"type": "boolean"}, "project": _PROJECT}, ["sel"]),
    ("hw_promote", _promote, "'Promover a WSL': recreate a server change set as a NEW branch in a hub-managed WSL worktree, UNCOMMITTED (Raul reviews, signs, pushes). Runs in the BACKGROUND (returns changeset_id + status running; may npm ci on WSL): poll hw_changeset (promote_status running|ok|fail, promote_step, promote_message) or hw_activity. Never fetches on WSL; fails if WSL is offline, the branch/path exists, or WSL main lacks the base commit (updating main is Raul's own 'Actualizar main' button — never do it yourself). Only when Raul asks.",
     {"sel": {"type": "string", "description": "Server worktree id or branch."},
      "at_base": {"type": "boolean", "description": "Branch from the exact base commit when it exists in WSL but main lacks it."},
      "project": _PROJECT}, ["sel"]),
    ("hw_open_pc", _open_pc, "'Abrir en PC': open a worktree (server or WSL side) in VS Code on Raul's Windows PC (runs the VS Code CLI through WSL interop; server worktrees open via Remote-SSH). Only when Raul asks to open something on his PC. Fails with 'PC apagada o WSL inactivo' when the PC is off — report it, don't retry.",
     {"sel": {"type": "string", "description": "Worktree id or branch name."}, "project": _PROJECT}, ["sel"]),
    ("hw_activity", _activity, "Heavy work in progress across worktrees (server + WSL): hub validations (running/queued with position), tsc/lint/test/build/npm-install runs and promotions detected from agent terminals or running processes, ETA progress, recent results, heavy-job slots and resource-slice usage. Use before starting heavy work or to report progress.",
     {"full": {"type": "boolean", "description": "Return the raw API payload (with output tails)."}}, []),
]


# ---------- OpenCode v2 (hub-native; replaces the opencode_wsl MCP) ----------

def _oq(params, **extra) -> str:
    """Target query: worktree sel (+project), else the hub's ACTIVE worktree."""
    q = {k: params.get(k) for k in ("sel", "project", "dir", "side") if params.get(k)}
    if q.get("sel") and not q.get("project"):
        q["project"] = _project(params)
    q.update({k: v for k, v in extra.items() if v is not None})
    return ("?" + urllib.parse.urlencode(q)) if q else ""


def _sid(params, key="session") -> str:
    return urllib.parse.quote(str(params[key]), safe="")


def _oc_status(params, **_):
    if params.get("start"):
        return _out(_call("POST", f"/api/opencode/ensure{_oq(params)}"))
    return _out(_call("GET", f"/api/opencode/status{_oq(params)}"))


def _oc_sessions(params, **_):
    return _out(_call("GET", f"/api/opencode/sessions{_oq(params)}"))


def _oc_new(params, **_):
    body = {k: params[k] for k in ("prompt", "agent", "model", "title") if params.get(k)}
    return _out(_call("POST", f"/api/opencode/sessions{_oq(params)}", body))


def _oc_prompt(params, **_):
    body = {"text": params["text"]}
    if params.get("wait"):
        body["wait"] = int(params["wait"])
    return _out(_call("POST", f"/api/opencode/sessions/{_sid(params)}/prompt{_oq(params)}", body))


def _oc_messages(params, **_):
    return _out(_call("GET", f"/api/opencode/sessions/{_sid(params)}/messages{_oq(params, n=params.get('n') or 10)}"))


def _oc_permissions(params, **_):
    return _out(_call("GET", f"/api/opencode/permissions{_oq(params)}"))


def _oc_reply(params, **_):
    d = params["decision"]
    hdr = None
    if d == "always":
        if not params.get("raul_approved"):
            return _out({"ok": False, "error": "'always' guarda una regla permanente en OpenCode: pide el OK explícito de Raul y repite con raul_approved=true (o usa 'once')."})
        hdr = {"X-Hub-Action": "1"}
    body = {"decision": d}
    for k in ("message", "session"):
        if params.get(k):
            body[k] = params[k]
    rid = urllib.parse.quote(str(params["request"]), safe="")
    return _out(_call("POST", f"/api/opencode/permissions/{rid}/reply{_oq(params)}", body, headers=hdr))


def _oc_interrupt(params, **_):
    return _out(_call("POST", f"/api/opencode/sessions/{_sid(params)}/interrupt{_oq(params)}", {}))


def _oc_diff(params, **_):
    if params.get("session"):
        r = _call("GET", f"/api/opencode/sessions/{_sid(params)}/diff{_oq(params)}")
    else:
        r = _call("GET", f"/api/opencode/vcs{_oq(params, mode=params.get('mode'))}")
    return _out(r)[:30000]


def _oc_open_pc(params, **_):
    # Raul asked for it: same guard header the web sends for human actions
    return _out(_call("POST", f"/api/opencode/sessions/{_sid(params)}/open-pc{_oq(params)}", headers={"X-Hub-Action": "1"}))


_SEL = {"type": "string", "description": "Worktree id or branch (default: the ACTIVE worktree; its side picks the OpenCode server)."}
_SESSION = {"type": "string", "description": "OpenCode session id (ses_…)."}
OC_TOOLS = [
    ("oc_status", _oc_status, "OpenCode v2 server of the worktree's side (server or WSL): up/version/url + target dir. start=true starts it when down (oc_ensure). 'PC apagada o WSL inactivo' = PC asleep: report it, don't retry.",
     {"sel": _SEL, "start": {"type": "boolean"}, "project": _PROJECT}, []),
    ("oc_sessions", _oc_sessions, "OpenCode sessions of the worktree directory (busy/idle, last outcome, pending permission count) + pending permission requests.",
     {"sel": _SEL, "project": _PROJECT}, []),
    ("oc_new", _oc_new, "New OpenCode session in the worktree; optional first prompt (async — then oc_prompt wait / oc_messages). Brief = WHAT to do + context; Raul reviews briefs before you send them unless he said otherwise. Tell OpenCode to run the tests and NEVER commit.",
     {"prompt": {"type": "string"}, "agent": {"type": "string", "description": "e.g. build | plan"}, "model": {"type": "string", "description": "provider/model"},
      "title": {"type": "string"}, "sel": _SEL, "project": _PROJECT}, []),
    ("oc_prompt", _oc_prompt, "Send a message to an OpenCode session. Returns at once unless wait=<seconds> (max 600): then waits for the run to finish and returns the last messages (done=false = still running).",
     {"session": _SESSION, "text": {"type": "string"}, "wait": {"type": "integer"}, "sel": _SEL, "project": _PROJECT}, ["session", "text"]),
    ("oc_messages", _oc_messages, "Last n (default 10) messages of a session, condensed: role, text, tool calls with status, run outcome.",
     {"session": _SESSION, "n": {"type": "integer"}, "sel": _SEL, "project": _PROJECT}, ["session"]),
    ("oc_permissions", _oc_permissions, "Pending OpenCode permission requests in the worktree (id, session, action, resources).",
     {"sel": _SEL, "project": _PROJECT}, []),
    ("oc_reply", _oc_reply, "Answer a permission request: once | reject (+message telling OpenCode why/what instead). NEVER 'always' on your own: it saves a permanent rule — only with Raul's explicit OK (raul_approved=true). Secrets (.env, keys): reject unless Raul says otherwise.",
     {"request": {"type": "string", "description": "Permission request id (per_…)."}, "decision": {"type": "string", "enum": ["once", "always", "reject"]},
      "message": {"type": "string"}, "raul_approved": {"type": "boolean"}, "session": _SESSION, "sel": _SEL, "project": _PROJECT}, ["request", "decision"]),
    ("oc_interrupt", _oc_interrupt, "Stop the running turn of an OpenCode session.",
     {"session": _SESSION, "sel": _SEL, "project": _PROJECT}, ["session"]),
    ("oc_diff", _oc_diff, "Diff: of a session's changes (session=…) or of the worktree's uncommitted changes (no session; mode working|branch|committed). Secret files are redacted.",
     {"session": _SESSION, "mode": {"type": "string", "enum": ["working", "branch", "committed"]}, "sel": _SEL, "project": _PROJECT}, []),
    ("oc_open_pc", _oc_open_pc, "'OpenCode en PC': open Windows Terminal on Raul's PC with the OpenCode TUI attached to that session in the worktree dir. Only when Raul asks. PC off = report, don't retry.",
     {"session": _SESSION, "sel": _SEL, "project": _PROJECT}, ["session"]),
]
TOOLS.extend(OC_TOOLS)


def _flag(value, default: bool) -> bool:
    """Plugin setting as bool (YAML bool, or a string/number typed by hand)."""
    if isinstance(value, bool):
        return value
    if value is None:
        return default
    if isinstance(value, (int, float)):
        return bool(value)
    s = str(value).strip().lower()
    if s in ("1", "true", "yes", "on"):
        return True
    if s in ("0", "false", "no", "off"):
        return False
    return default


def _setting(ctx, key: str, default: bool) -> bool:
    try:
        return _flag(ctx.get_config(key, default), default)
    except Exception:
        return default


def _register_island(ctx) -> None:
    """Shima island observers (`plugins.entries.hub-work.settings.island`, default on)."""
    import atexit

    from . import island

    try:
        profile = ctx.profile_name
    except Exception:
        profile = "default"
    isl = island.Island(profile)
    isl.prune_dead()
    # bound to this profile's Island: the multiplexed gateway loads the plugin once per profile
    ctx.register_hook("on_human_input_request", isl.on_request)
    ctx.register_hook("on_human_input_resolved", isl.on_resolved)
    atexit.register(isl.cleanup)
    # The dashboard tears per-profile managers down routinely: without this every reload would
    # leave one more atexit handler (holding an old Island) in a long-lived process. The file is
    # NOT deleted on unload: the next Island adopts it. `ctx.on_unload` exists in current Hermes
    # (PluginContext + host child); older hosts without it just keep the old behaviour.
    try:
        ctx.on_unload(lambda: atexit.unregister(isl.cleanup))
    except Exception:
        pass


def register(ctx):
    # island_only: true → only the island hooks (non-work profiles: no hw_* tools, no injected context)
    if not _setting(ctx, "island_only", False):
        for name, handler, desc, props, req in TOOLS:
            ctx.register_tool(
                name=name,
                toolset="hub_work",
                schema={"name": name, "description": desc,
                        "parameters": {"type": "object", "properties": props, "required": req}},
                handler=handler,
            )
        ctx.register_hook("pre_llm_call", _pre_llm_call)
        ctx.register_hook("pre_tool_call", _pre_tool_call)
        ctx.register_hook("post_tool_call", _post_tool_call)
    if _setting(ctx, "island", True):
        try:
            _register_island(ctx)
        except Exception:  # the island is optional: never take the hub-work tools down with it
            pass
