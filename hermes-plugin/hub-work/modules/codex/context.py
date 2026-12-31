"""`codex.live` renderer (docs/architecture.md §4.3): pending approvals and running turns from the
hub's inline data, one line, ≤ 3 items listed (approvals first), ages in Spanish, ending with the
approval rule. None when nothing is pending or running (stale data never reaches here: the pipeline
drops inline data older than the piece's max_age_s)."""
from __future__ import annotations

from .tools import REQUEST_RE, THREAD_RE

MAX_ITEMS = 3
NAME_MAX = 40
RULE = ("Raul responde en la app o el hub; tú solo aceptas (cx_reply accept, raul_approved=true) "
        "con su OK explícito para esa solicitud.")


def short_name(s, max_chars: int = NAME_MAX) -> str:
    """One line, ≤ max_chars (char-safe, "…" when cut) — same rule as the hub."""
    if not isinstance(s, str):
        return ""
    flat = " ".join(w for w in "".join(c if c.isprintable() else " " for c in s).split())
    if len(flat) <= max_chars:
        return flat
    return flat[: max_chars - 1].rstrip() + "…"


def ago(secs) -> str:
    s = max(0, int(secs))
    if s < 60:
        return f"hace {s} s"
    if s < 3600:
        return f"hace {s // 60} min"
    if s < 86400:
        return f"hace {s // 3600} h"
    return f"hace {s // 86400} d"


def _count(n: int, one: str, many: str) -> str:
    return f"{n} {one if n == 1 else many}"


def _age(item, extra: float) -> str:
    a = item.get("age_s")
    return ago((a if isinstance(a, (int, float)) else 0) + extra)


def _approval(a, extra) -> str | None:
    rid, thread = a.get("rid"), a.get("thread") or ""
    if not isinstance(rid, str) or not REQUEST_RE.fullmatch(rid):
        return None
    if not isinstance(thread, str) or (thread and not THREAD_RE.fullmatch(thread)):
        return None
    kind = a.get("kind") if isinstance(a.get("kind"), str) and a["kind"].isidentifier() else "other"
    name = short_name(a.get("name"))
    where = f" en «{name}»" if name else ""
    ids = ", ".join(x for x in (thread, f"solicitud {rid}", _age(a, extra)) if x)
    return f"{kind}{where} ({ids})"


def _running(r, extra) -> str | None:
    thread = r.get("thread")
    if not isinstance(thread, str) or not THREAD_RE.fullmatch(thread):
        return None
    name = short_name(r.get("name"))
    if name:
        return f"«{name}» ({thread}, {_age(r, extra)})"
    return f"{thread} ({_age(r, extra)})"


def render_live(inp):
    d = inp.data
    if not isinstance(d, dict):
        return None
    extra = max(0.0, inp.now - inp.data_at) if isinstance(inp.data_at, (int, float)) else 0.0
    approvals = [x for x in (_approval(a, extra) for a in d.get("approvals") or [] if isinstance(a, dict)) if x]
    running = [x for x in (_running(r, extra) for r in d.get("running") or [] if isinstance(r, dict)) if x]
    if not approvals and not running:
        return None
    parts, slots = [], MAX_ITEMS
    for items, one, many in ((approvals, "aprobación pendiente", "aprobaciones pendientes"),
                             (running, "turno en curso", "turnos en curso")):
        if not items:
            continue
        head = _count(len(items), one, many)
        shown = items[:slots]
        slots -= len(shown)
        if shown:
            rest = len(items) - len(shown)
            parts.append(f"{head} — " + ", ".join(shown) + (f", +{rest} más" if rest else ""))
        else:
            parts.append(head)
    return "[hub-work] Codex: " + "; ".join(parts) + ". " + RULE
