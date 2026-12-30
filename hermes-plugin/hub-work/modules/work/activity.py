"""pre/post_tool_call on `terminal`: heavy checks (tsc/lint/test/build) run inside a known
worktree are reported to the hub's activity monitor. Fire-and-forget on a daemon thread with short
timeouts: never raises, never slows or blocks the call. Never import `tools.*` here."""
from __future__ import annotations

import json
import re
import threading
import time
import urllib.request

from ...core import http

_HEAVY = re.compile(r"\b(tsc|eslint|lint|vitest|jest|test|build|typecheck)\b")
_roots_cache: dict = {"at": 0.0, "roots": [], "wsl_host": "wsl-pc"}
_pending: set[str] = set()
_lock = threading.Lock()
_roots_lock = threading.Lock()


def _roots() -> list[str]:
    with _roots_lock:  # concurrent hook threads wait for one refresh instead of seeing []
        if time.time() - _roots_cache["at"] <= 30:
            return _roots_cache["roots"]
        _roots_cache["at"] = time.time()  # also throttles retries while the hub is down
        try:
            with urllib.request.urlopen(http.API + "/api/activity/roots", timeout=http.HOOK_TIMEOUT) as r:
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
            http.post_quiet("/api/activity/hook/start", {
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
            http.post_quiet("/api/activity/hook/end", {
                "key": tool_call_id, "exit_code": code, "background": bg,
                "tail": "\n".join(out.splitlines()[-60:])})
        _bg(go)
    except Exception:
        pass
    return None
