"""Shima island: publish "agent waiting on Raul" state from Hermes' human-input hooks.

`on_human_input_request` / `on_human_input_resolved` (Hermes `approval/human_input_hooks.py`) are
observers called SYNCHRONOUSLY on the agent thread right before/after a human prompt (approval,
clarify, sudo, MCP elicitation). Each Hermes process keeps one small JSON per profile:

    <hermes root>/cache/island/<profile>-<pid>.json      (contract `island-file v1`)

homelab-hub reads that directory (validating pid + process start time) to build `/api/island`.

Rules:
- stdlib only; writes are inline under a lock (~0.1 ms, keeps request→resolved order),
  tmp file in the same dir + os.replace, file 0600, dir 0700.
- Never raises: a broken disk must never break a human prompt.
- Only ids, kind, platform and timestamps are stored. NEVER the prompt, session_key, outcome or
  anything the human types.
- No open waits → the file is deleted (no file = nothing waiting).
"""
from __future__ import annotations

import json
import logging
import os
import re
import threading
import time
from datetime import datetime
from pathlib import Path

logger = logging.getLogger(__name__)

KINDS = {"approval", "clarify", "sudo", "elicitation"}
MAX_AGE_S = 7200
VERSION = 1

_REQ_ID = re.compile(r"^[0-9a-fA-F]{1,64}$")
_SAFE = re.compile(r"^[A-Za-z0-9_.-]{0,80}$")
# Same alphabets the reader (homelab-hub island_sources.py) accepts, so nothing written here is
# silently dropped there: platform lowercase, profile without dots (it is part of the file name).
_PLATFORM = re.compile(r"^[a-z0-9_-]{0,32}$")
_PROFILE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")
_FILE = re.compile(r"^(?P<profile>[A-Za-z0-9_-]+)-(?P<pid>\d+)\.json$")
_TMP = re.compile(r"^\.(?P<profile>[A-Za-z0-9_-]+)-(?P<pid>\d+)\.json\.[0-9a-f]+\.tmp$")

_lock = threading.Lock()


def default_root() -> Path:
    """Hermes ROOT (not the profile home): every profile writes to the same dir so the reader sweeps
    one place. `get_default_hermes_root()` maps ~/.hermes/profiles/<p> back to ~/.hermes."""
    try:
        from hermes_constants import get_default_hermes_root
        return Path(get_default_hermes_root())
    except Exception:
        return Path.home() / ".hermes"


def default_dir() -> Path:
    env = os.environ.get("HUB_WORK_ISLAND_DIR")
    return Path(env) if env else default_root() / "cache" / "island"


def proc_start(pid: int) -> int | None:
    """Field 22 (starttime, clock ticks since boot) of /proc/<pid>/stat: detects pid reuse."""
    try:
        raw = Path(f"/proc/{int(pid)}/stat").read_text()
        # comm (field 2) may contain spaces/parens: split after the LAST ')'
        rest = raw.rsplit(")", 1)[1].split()
        return int(rest[19])  # rest[0] = field 3 (state) → field 22 = rest[19]
    except Exception:
        return None


def _iso(ts: float) -> str:
    return datetime.fromtimestamp(ts).astimezone().isoformat(timespec="seconds")


def _epoch(iso: str) -> float | None:
    try:
        return datetime.fromisoformat(iso).timestamp()
    except Exception:
        return None


class Island:
    """Open human waits of ONE profile in THIS process, mirrored to `<profile>-<pid>.json`."""

    def __init__(self, profile: str, dir: Path | str | None = None, pid: int | None = None):
        p = str(profile or "")
        self.profile = p if _PROFILE.match(p) else "custom"
        self.dir = Path(dir) if dir is not None else default_dir()
        self.pid = int(pid) if pid is not None else os.getpid()
        self.proc_start = proc_start(self.pid)
        self.path = self.dir / f"{self.profile}-{self.pid}.json"
        self._waiting: dict[str, dict] = {}  # request_id → entry (insertion order = request order)
        self._adopt()

    # ── hooks ─────────────────────────────────────────────────────────────
    def on_request(self, kind: str = "", request_id: str = "", session_id: str = "", platform: str = "",
                   **_ignored) -> None:
        """`on_human_input_request` observer. Ignores prompt, session_key and any extra keys."""
        try:
            rid = str(request_id or "")
            if not _REQ_ID.match(rid):
                return
            sid = str(session_id or "")
            plat = str(platform or "")
            now = time.time()
            entry = {
                "request_id": rid,
                "kind": kind if kind in KINDS else "other",
                "session_id": sid if _SAFE.match(sid) else "",
                "platform": plat if _PLATFORM.match(plat) else "",
                "since": _iso(now),
            }
            with _lock:
                self._waiting[rid] = entry
                self._flush(now)
        except Exception:
            logger.debug("hub-work island: request hook failed", exc_info=True)

    def on_resolved(self, request_id: str = "", **_ignored) -> None:
        """`on_human_input_resolved` observer. Ignores outcome, prompt and session_key."""
        try:
            rid = str(request_id or "")
            with _lock:
                if rid not in self._waiting:
                    # Unknown id: during a plugin reload the previous Island may have published
                    # this wait after we adopted the file. Re-read it so the wait is not left
                    # on disk as a ghost.
                    self._adopt()
                if self._waiting.pop(rid, None) is None:
                    return
                self._flush(time.time())
        except Exception:
            logger.debug("hub-work island: resolved hook failed", exc_info=True)

    # ── maintenance ───────────────────────────────────────────────────────
    def prune_dead(self) -> int:
        """Delete `<profile>-<pid>.json` (and leftover tmp files) of dead or reused pids. Never raises."""
        removed = 0
        try:
            names = os.listdir(self.dir)
        except Exception:
            return 0
        for name in names:
            try:
                path = self.dir / name
                tmp = _TMP.match(name)
                if tmp:  # leftover of a crashed write; a live pid may be writing it right now
                    if proc_start(int(tmp.group("pid"))) is None:
                        path.unlink(missing_ok=True)
                        removed += 1
                    continue
                m = _FILE.match(name)
                if not m:
                    continue
                pid = int(m.group("pid"))
                if pid == self.pid and m.group("profile") == self.profile:
                    continue  # our own file
                alive = proc_start(pid)
                if alive is not None:
                    try:
                        stored = json.loads(path.read_text()).get("proc_start")
                    except Exception:
                        stored = alive  # unreadable file of a live process: not ours to judge
                    if stored is None or stored == alive:
                        continue
                path.unlink(missing_ok=True)  # dead pid, or pid reused by another process
                removed += 1
            except Exception:
                logger.debug("hub-work island: prune failed for %s", name, exc_info=True)
        return removed

    def cleanup(self) -> None:
        """atexit: this process waits on nobody anymore."""
        try:
            with _lock:
                self._waiting.clear()
                self.path.unlink(missing_ok=True)
        except Exception:
            pass

    def waiting(self) -> list[dict]:
        with _lock:
            return [dict(e) for e in self._waiting.values()]

    # ── internals ─────────────────────────────────────────────────────────
    def _adopt(self) -> None:
        """Plugin reload in the same process: keep waits already published by the previous instance
        (the resolved hook of an in-flight wait now reaches THIS instance)."""
        try:
            data = json.loads(self.path.read_text())
            if data.get("pid") != self.pid or data.get("proc_start") != self.proc_start:
                return
            for e in data.get("waiting") or []:
                rid = e.get("request_id") if isinstance(e, dict) else None
                if isinstance(rid, str) and _REQ_ID.match(rid):
                    self._waiting[rid] = {k: e.get(k, "") for k in
                                          ("request_id", "kind", "session_id", "platform", "since")}
        except Exception:
            pass

    def _flush(self, now: float) -> None:
        """Write (or delete) the file. Caller holds `_lock`. Raises on disk errors (callers catch)."""
        for rid, e in list(self._waiting.items()):
            t = _epoch(e.get("since", ""))
            if t is None or now - t > MAX_AGE_S:
                del self._waiting[rid]
        if not self._waiting:
            self.path.unlink(missing_ok=True)
            return
        self._ensure_dir()
        payload = {
            "v": VERSION,
            "profile": self.profile,
            "pid": self.pid,
            "proc_start": self.proc_start,
            "updated_at": _iso(now),
            "waiting": list(self._waiting.values()),
        }
        data = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode()
        tmp = self.dir / f".{self.path.name}.{os.urandom(4).hex()}.tmp"
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        try:
            with os.fdopen(fd, "wb") as f:
                f.write(data)
            os.replace(tmp, self.path)
        except BaseException:
            try:
                tmp.unlink(missing_ok=True)
            except Exception:
                pass
            raise

    def _ensure_dir(self) -> None:
        self.dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        st = self.dir.stat()
        if st.st_mode & 0o077 and st.st_uid == os.getuid():
            os.chmod(self.dir, 0o700)
