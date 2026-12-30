"""Files the hub publishes in its state dir (`HUB_WORK_STATE`), read without network."""
from __future__ import annotations

import json
import os
from pathlib import Path

STATE = Path(os.environ.get("HUB_WORK_STATE", Path.home() / ".local/state/hub-work"))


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


def read_unlock() -> dict | None:
    try:
        return json.loads((STATE / "unlock_status.json").read_text())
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


def project(params: dict) -> str:
    """Explicit project, else the hub's active project (web switcher / `hw project use` / last use)."""
    p = params.get("project")
    if p:
        return p
    ap = read_active_project()
    if ap:
        return ap
    a = read_active()
    return a["project"] if a else "_"  # "_" → the hub answers "unknown project" (no silent default)
