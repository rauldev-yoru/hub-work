"""hub-work Hermes plugin (loader only; features live in `modules/`).

- work: pre_llm_call injects the active worktree + WSL signing status (read from the hub's state
  files, no network) and the hw_* tool signatures; hw_* tools are thin wrappers over the
  hub-server HTTP API (127.0.0.1:8795); pre/post_tool_call on `terminal` report heavy checks to
  the hub's activity monitor (fire-and-forget, never raises, never blocks the call).
- opencode: oc_* tools over `/api/opencode/*`.
- island: on_human_input_request/resolved publish "agent waiting on Raul" for the Shima island
  (`island.py`).

Settings: `island` (default true), `island_only` (default false: true = only the island hooks).
"""
from __future__ import annotations

from .core.context import ProfileContext
from .core.settings import setting
from .core.tools import schema
from .modules import MODULES

# Every tool of every module (plugin.yaml `provides_tools` must list exactly these names).
TOOLS = [t for m in MODULES for t in m.tools]


def _modules(ctx) -> tuple:
    """Modules loaded for this profile. Settings only narrow the set (legacy vetoes, §5)."""
    mods = MODULES
    # island_only: true → only the island hooks (non-work profiles: no hw_* tools, no injected context)
    if setting(ctx, "island_only", False):
        mods = tuple(m for m in mods if m.id == "island")
    if not setting(ctx, "island", True):
        mods = tuple(m for m in mods if m.id != "island")
    return mods


def register(ctx):
    mods = _modules(ctx)
    try:
        profile = ctx.profile_name
    except Exception:
        profile = "default"
    for m in mods:
        for t in m.tools:
            ctx.register_tool(name=t.name, toolset="hub_work", schema=schema(t), handler=t.handler)
    pc = ProfileContext(profile, mods)
    if pc.has_pieces():
        ctx.register_hook("pre_llm_call", pc.pre_llm_call)
    for m in mods:
        for name, fn in m.hooks.items():
            ctx.register_hook(name, fn)
    for m in mods:
        if m.setup is not None:
            try:
                m.setup(ctx, profile)
            except Exception:  # optional parts (island) never take the hub-work tools down with them
                pass
