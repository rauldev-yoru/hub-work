"""pre_llm_call assembly: state pieces one line each, then ONE tools line (§4.3).

Phase 3a S1: every piece of the loaded modules is rendered (no registry plan, no budgets yet).
Output for the work modules is byte-identical to the historical `_pre_llm_call`."""
from __future__ import annotations

from . import state
from .tools import PieceInput, now, signatures

TOOLS_PREFIX = "[hub-work] Tools (deferred; call directly with tool_call, no search needed): "


class ProfileContext:
    """Context of one profile: `pre_llm_call` over the modules loaded for it. Register the bound
    method (a plain callable with a `__name__`, as Hermes names hook callbacks in its logs)."""

    def __init__(self, profile: str, modules):
        self.profile = profile
        self.modules = tuple(modules)

    def has_pieces(self) -> bool:
        return any(m.pieces for m in self.modules)

    def pre_llm_call(self, **kwargs):
        lines, sigs = [], []
        t = now()
        for m in self.modules:
            inp = PieceInput(now=t, state_dir=state.STATE, tools=m.tools)
            for p in m.pieces:
                if p.kind == "tools":
                    sigs.extend(signatures(m.tools))
                    continue
                lines.append(p.render(inp))
        if sigs:
            lines.append(TOOLS_PREFIX + "; ".join(sigs))
        return {"context": "\n".join(p for p in lines if p)}
