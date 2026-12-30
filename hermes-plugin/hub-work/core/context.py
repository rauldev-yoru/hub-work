"""pre_llm_call pipeline (docs/architecture.md §4.3): plan → render → budget → assemble.

Per turn, zero network: stat the profile's context file (or `_defaults.json`) and re-read it only
when it changed. plan = file pieces ∩ pieces of the modules LOADED for this profile ∩ mode != never
(a foreign/broken/missing file keeps the last good plan; before any file, the load-time plan).
State pieces render one line each, then ONE tools line with every tools piece's signatures in module
order — byte-identical to the historical `_pre_llm_call` for the work profiles.
"""
from __future__ import annotations

import logging

from . import registry, state
from .tools import PieceInput, now, signatures

log = logging.getLogger(__name__)

TOOLS_PREFIX = "[hub-work] Tools (deferred; call directly with tool_call, no search needed): "
HARD_CAP = 4000  # chars of the whole injected context per profile
ELLIPSIS = "…"


def cut(text: str, budget: int, key) -> str:
    """Text within `budget` chars (cut with "…"); logged once per process and key."""
    if budget is None or len(text) <= budget:
        return text
    registry.warn_once(("budget", key), "hub-work: context piece %s over budget (%d > %d chars), cut",
                       key, len(text), budget)
    return text[: max(0, budget - 1)] + ELLIPSIS


class ProfileContext:
    """Context of one profile: `pre_llm_call` over the modules loaded for it. Register the bound
    method (a plain callable with a `__name__`, as Hermes names hook callbacks in its logs). One
    instance per profile: the gateway reuses the imported module across profiles."""

    def __init__(self, profile: str, modules, snapshot=None, use_registry: bool = False, state_dir=None):
        self.profile = profile
        self.modules = tuple(modules)
        self.state_dir = state.STATE if state_dir is None else state_dir
        self.use_registry = use_registry
        self._sig = None
        if snapshot is not None:
            self._good = self._plan(snapshot)
            path = registry.choose(self.state_dir, profile)
            self._sig = self._stat(path[0]) if path else None
        else:
            # no registry file at load: every piece of the loaded modules, default modes
            self._good = [(m, p, None) for m in self.modules for p in m.pieces]

    def has_pieces(self) -> bool:
        return any(m.pieces for m in self.modules)

    def _plan(self, snap) -> list:
        return [(m, p, snap.pieces[p.id]) for m in self.modules for p in m.pieces
                if p.id in snap.pieces and snap.pieces[p.id].get("mode") != "never"]

    @staticmethod
    def _stat(path):
        try:
            st = path.stat()
            return (str(path), st.st_mtime_ns, st.st_size)
        except OSError:
            return None

    def current_plan(self) -> list:
        """Re-read the context file only when it changed; any problem → last good plan."""
        if not self.use_registry:
            return self._good
        c = registry.choose(self.state_dir, self.profile)
        if c is None:
            return self._good
        path, expect = c
        sig = self._stat(path)
        if sig is None or sig == self._sig:
            return self._good
        self._sig = sig
        try:
            snap = registry.parse(path.read_bytes(), expect)
        except OSError:
            snap = None
        if snap is None:
            registry.warn_once(("bad", self.profile, str(path)),
                               "hub-work: ignoring invalid context file %s (profile %s), keeping the last plan",
                               path, self.profile)
            return self._good
        self._good = self._plan(snap)
        return self._good

    def render(self):
        t = now()
        lines, sigs = [], []
        for m, p, entry in self.current_plan():
            if p.kind == "tools":
                sigs.extend(cut(s, p.budget, p.id) for s in signatures(m.tools))
                continue
            data = data_at = None
            if p.source == "inline":
                data = (entry or {}).get("data")
                data_at = (entry or {}).get("data_at")
                if data is None or not isinstance(data_at, (int, float)):
                    continue
                if p.max_age_s is not None and t - data_at > p.max_age_s:
                    continue  # never show stale inline data (e.g. resolved approvals)
            try:
                line = p.render(PieceInput(now=t, state_dir=self.state_dir, tools=m.tools,
                                           data=data, data_at=data_at))
            except Exception:
                registry.warn_once(("render", p.id), "hub-work: renderer of %s failed; piece skipped",
                                   p.id, exc_info=True)
                continue
            if not line:
                continue
            lines.append(cut(" ".join(str(line).splitlines()), p.budget, p.id))
        if sigs:
            lines.append(TOOLS_PREFIX + "; ".join(sigs))
        text = cut("\n".join(lines), HARD_CAP, "_total")
        return {"context": text} if text else None

    def pre_llm_call(self, **kwargs):
        try:
            return self.render()
        except Exception:  # never take the turn down
            registry.warn_once(("assemble", self.profile), "hub-work: context assembly failed", exc_info=True)
            return None
