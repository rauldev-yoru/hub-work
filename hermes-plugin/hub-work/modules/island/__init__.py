"""island module (plugin-only): "agent waiting on Raul" for the Shima island. Wraps `island.py`
(its file contract `island-file v1` is unchanged). Settings: `island` (default true)."""
from __future__ import annotations

import atexit

from ... import island
from ...core.tools import Module


def register_island(ctx, profile: str) -> None:
    """Shima island observers (`plugins.entries.hub-work.settings.island`, default on)."""
    isl = island.Island(profile)
    isl.prune_dead()
    # bound to this profile's Island: the multiplexed gateway loads the plugin once per profile
    ctx.register_hook("on_human_input_request", isl.on_request)
    ctx.register_hook("on_human_input_resolved", isl.on_resolved)
    atexit.register(isl.cleanup)
    # The dashboard tears per-profile managers down routinely: without this every reload would
    # leave one more atexit handler (holding an old Island) in a long-lived process. The file is
    # NOT deleted on unload: the next Island adopts it. `ctx.on_unload` exists in current Hermes
    # (PluginContext + host child); older hosts without it just keep the old behaviour.
    try:
        ctx.on_unload(lambda: atexit.unregister(isl.cleanup))
    except Exception:
        pass


MODULE = Module("island", setup=register_island)
