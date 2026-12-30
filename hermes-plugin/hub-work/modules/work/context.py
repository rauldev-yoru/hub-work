"""Context pieces of the work module: `work.active` and `work.signing` renderers."""
from __future__ import annotations

import time

from ...core.state import read_active, read_active_project, read_label, read_unlock
from ...core.tools import PieceInput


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


def render_active(inp: PieceInput) -> str | None:
    return active_context_text(read_active(), read_active_project())


def render_signing(inp: PieceInput) -> str | None:
    return unlock_context_text(read_unlock(), inp.now)
