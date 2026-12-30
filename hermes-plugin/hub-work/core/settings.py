"""Plugin settings (`plugins.entries.hub-work.settings.*`, read with `ctx.get_config`)."""
from __future__ import annotations


def flag(value, default: bool) -> bool:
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


def setting(ctx, key: str, default: bool) -> bool:
    try:
        return flag(ctx.get_config(key, default), default)
    except Exception:
        return default


def module_list(ctx, key: str) -> tuple | None:
    """List setting (YAML list or "a, b" string). None = unset; anything unusable = () (fail closed)."""
    try:
        v = ctx.get_config(key, None)
    except Exception:
        return None
    if v is None:
        return None
    if isinstance(v, str):
        items = v.split(",")
    elif isinstance(v, (list, tuple)):
        items = [s for s in v if isinstance(s, str)]
    else:
        return ()
    return tuple(s.strip() for s in items if s.strip())
