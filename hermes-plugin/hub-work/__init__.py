"""hub-work Hermes plugin (loader only; features live in `modules/`).

- work: pre_llm_call injects the active worktree + WSL signing status (read from the hub's state
  files, no network) and the hw_* tool signatures; hw_* tools are thin wrappers over the
  hub-server HTTP API (127.0.0.1:8795); pre/post_tool_call on `terminal` report heavy checks to
  the hub's activity monitor (fire-and-forget, never raises, never blocks the call).
- opencode: oc_* tools over `/api/opencode/*`.
- codex (personal profiles): cx_* tools over `/api/codex/*` + the `codex.live` line (pending
  approvals, running turns) from the hub's inline context data.
- island: on_human_input_request/resolved publish "agent waiting on Raul" for the Shima island
  (`island.py`).

Which modules a profile loads comes from the hub's profile registry (`<state>/context/<profile>.json`,
docs/architecture.md §5), read once here; piece modes are re-read per turn (`core/context.py`).
Settings: `registry` (default true; false = legacy: every module), `fallback_modules` (used when the
registry file is unreadable; personal profiles set it to fail closed), `island` (default true) and
`island_only` (default false) — the last two only remove modules.
"""
from __future__ import annotations

from .core import registry, state
from .core.context import ProfileContext
from .core.tools import schema
from .modules import MODULES

# Every tool of every module (plugin.yaml `provides_tools` must list exactly these names).
TOOLS = [t for m in MODULES for t in m.tools]


def register(ctx):
    try:
        profile = ctx.profile_name
    except Exception:
        profile = "default"
    load = registry.resolve(ctx, profile, state.STATE, MODULES)
    mods = load.modules
    # No per-tool check_fn: Hermes gates only a new session's tool list with it, never dispatch or
    # a live session's frozen tools — removing a module needs a restart like adding one (§5).
    for m in mods:
        for t in m.tools:
            ctx.register_tool(name=t.name, toolset="hub_work", schema=schema(t), handler=t.handler)
    pc = ProfileContext(profile, mods, snapshot=load.snapshot, use_registry=load.use_registry)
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
