"""Profile registry snapshot (docs/architecture.md §5): which modules this profile loads.

The hub's context publisher writes `<state>/context/<profile>.json` (+ `_defaults.json` for profiles
it doesn't list). Read once at plugin load (tools register at load) and again per turn by
`core.context` (piece modes). No network: a hub outage never blocks Hermes.

Failure policy at load (D3): file unreadable → setting `fallback_modules` if set (personal
profiles fail closed locally) → else the legacy seed (work profiles keep their tools).
Settings `island_only` / `island` can only REMOVE modules (D8); `registry: false` = legacy path.
"""
from __future__ import annotations

import json
import logging
import re
from pathlib import Path
from typing import NamedTuple

from .settings import module_list, setting

log = logging.getLogger(__name__)

# = contracts/profiles.seed.json `defaults.modules` (the hub's code seed; asserted by the tests)
SEED_MODULES = ("work", "opencode", "island")
# = hub catalog `requires` (a module is dropped when what it needs isn't loaded)
REQUIRES = {"opencode": ("work",)}
DEFAULTS = "_defaults"
FORMAT = 1
MODES = ("always", "never")
_NAME = re.compile(r"[A-Za-z0-9_-]{1,64}")
_warned: set = set()


def warn_once(key, msg: str, *args, **kw) -> None:
    """One warning per process and key (a broken file must not flood the log every turn)."""
    if key in _warned:
        return
    _warned.add(key)
    log.warning(msg, *args, **kw)


def valid_name(profile) -> bool:
    return isinstance(profile, str) and not profile.startswith("_") and bool(_NAME.fullmatch(profile))


def context_dir(state_dir) -> Path:
    return Path(state_dir) / "context"


def choose(state_dir, profile) -> tuple[Path, str] | None:
    """The file this profile reads (its own when present, else `_defaults.json`) and the
    `profile` value that file must carry. Each profile reads only its own name (§4.6)."""
    d = context_dir(state_dir)
    if valid_name(profile):
        own = d / f"{profile}.json"
        if own.exists():
            return own, profile
    dflt = d / "_defaults.json"
    return (dflt, DEFAULTS) if dflt.exists() else None


class Snapshot(NamedTuple):
    profile: str
    rev: int
    modules: tuple
    pieces: dict  # id → {"mode", "data"?, "data_at"?}


def parse(raw, expect: str) -> Snapshot | None:
    """Validated snapshot, or None (wrong format, foreign `profile` field, bad types)."""
    try:
        d = json.loads(raw)
        if not isinstance(d, dict) or d.get("v") != FORMAT or d.get("profile") != expect:
            return None
        mods = d.get("modules")
        pieces = d.get("pieces")
        if not isinstance(mods, list) or not all(isinstance(m, str) for m in mods):
            return None
        if not isinstance(pieces, list):
            return None
        out = {}
        for p in pieces:
            if not isinstance(p, dict) or not isinstance(p.get("id"), str) or p.get("mode") not in MODES:
                return None
            out[p["id"]] = p
        rev = d.get("rev")
        return Snapshot(expect, rev if isinstance(rev, int) else 0, tuple(mods), out)
    except Exception:
        return None


def read(state_dir, profile) -> tuple[Snapshot | None, Path | None]:
    """(snapshot, file) for this profile; (None, file) = present but invalid; (None, None) = none."""
    c = choose(state_dir, profile)
    if c is None:
        return None, None
    path, expect = c
    try:
        snap = parse(path.read_bytes(), expect)
    except OSError:
        return None, path
    if snap is None:
        warn_once(("bad", str(path)), "hub-work: ignoring invalid registry file %s", path)
    return snap, path


class Loadout(NamedTuple):
    modules: tuple  # plugin Module objects, in registry order
    snapshot: Snapshot | None  # what the plan starts from (None = default modes)
    use_registry: bool  # False = legacy path: never read context files
    origin: str  # "registry" | "fallback_modules" | "seed" | "legacy" (dry run / logs)


def _pick(ids, available) -> tuple:
    by_id = {m.id: m for m in available}
    out, seen = [], set()
    for i in ids:
        if i in by_id and i not in seen:
            seen.add(i)
            out.append(by_id[i])
    # requirements: opencode without work is dropped (the hub validates this too)
    ids_ok = {m.id for m in out}
    return tuple(m for m in out if all(r in ids_ok for r in REQUIRES.get(m.id, ())))


def resolve(ctx, profile, state_dir, available) -> Loadout:
    """Modules to load for `profile` (§5), settings applied as narrowing vetoes."""
    if not setting(ctx, "registry", True):
        ids, snap, use, origin = SEED_MODULES, None, False, "legacy"
    else:
        use = True
        snap, _path = read(state_dir, profile)
        if snap is not None:
            ids, origin = snap.modules, "registry"
        else:
            fb = module_list(ctx, "fallback_modules")
            ids, origin = (fb, "fallback_modules") if fb is not None else (SEED_MODULES, "seed")
    mods = _pick(ids, available)
    # legacy settings only narrow (D8)
    if setting(ctx, "island_only", False):
        mods = tuple(m for m in mods if m.id == "island")
    if not setting(ctx, "island", True):
        mods = tuple(m for m in mods if m.id != "island")
    return Loadout(mods, snap, use, origin)
