#!/usr/bin/env python3
"""Dry run of the hub-work Hermes plugin for one profile: what it registers and injects.

Loads the plugin package from --plugin-dir (the live main-tree plugin or a worktree's) with a fake
Hermes PluginContext, against --state-dir (default: the live hub state), and prints JSON:
registered tools, hooks, every registration event in order, and the pre_llm_call context.

Read-only by construction: no bytecode is written, the island directory is a throwaway temp dir,
the hub API points at a closed port (tools are never called), hub.db is opened read-only by the
plugin. Used at deploy to diff default/reviewer before/after:

  scripts/plugin-dryrun.py --profile default --plugin-dir ~/projects/hub-work/hermes-plugin/hub-work \
      --now 1767132000 > before.json
  ... swap ...
  scripts/plugin-dryrun.py --profile default --plugin-dir <new> --now 1767132000 > after.json
  diff before.json after.json

--now freezes the clock while rendering (the signing line is time-relative and inline data such as
codex.live is dropped after its max age). A personal profile passes its plugin settings too:

  scripts/plugin-dryrun.py --profile <personal> --settings '{"fallback_modules": ["island"]}'
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import os
import sys
import tempfile
import time
from pathlib import Path

sys.dont_write_bytecode = True


class FakeCtx:
    """Records registrations like Hermes' PluginContext (only what the plugin uses)."""

    def __init__(self, profile: str, settings: dict):
        self.profile_name = profile
        self.settings = settings
        self.events: list = []
        self.tools: list = []
        self.hooks: dict = {}
        self.unloads: list = []

    def get_config(self, key, default=None):
        return self.settings.get(key, default)

    def register_tool(self, name=None, toolset=None, schema=None, handler=None, **kw):
        ev = {"name": name, "toolset": toolset, "schema": schema, **kw}
        self.events.append({"tool": ev})
        self.tools.append(name)

    def register_hook(self, name, cb):
        self.hooks.setdefault(name, []).append(cb)
        self.events.append({"hook": name})

    def on_unload(self, cb):
        self.unloads.append(cb)
        self.events.append({"on_unload": len(self.unloads)})


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--profile", required=True)
    ap.add_argument("--plugin-dir", default=str(Path(__file__).resolve().parent.parent / "hermes-plugin" / "hub-work"))
    ap.add_argument("--state-dir", default=os.environ.get("HUB_WORK_STATE")
                    or str(Path.home() / ".local/state/hub-work"))
    ap.add_argument("--settings", default="{}", help="plugin settings as JSON (plugins.entries.hub-work.settings)")
    ap.add_argument("--now", type=float, default=None, help="freeze time.time() while rendering")
    a = ap.parse_args()

    settings = json.loads(a.settings)
    plugin = Path(a.plugin_dir).expanduser().resolve()
    with tempfile.TemporaryDirectory(prefix="hub-work-dryrun-") as tmp:
        os.environ["HUB_WORK_STATE"] = str(Path(a.state_dir).expanduser())
        os.environ["HUB_WORK_API"] = "http://127.0.0.1:9"  # never the live hub
        os.environ["HUB_WORK_ISLAND_DIR"] = str(Path(tmp) / "island")
        import atexit
        atexit.register = lambda fn, *x, **k: fn  # island cleanup must not run against anything real
        spec = importlib.util.spec_from_file_location(
            "hubwork_dryrun", plugin / "__init__.py", submodule_search_locations=[str(plugin)])
        mod = importlib.util.module_from_spec(spec)
        sys.modules["hubwork_dryrun"] = mod
        spec.loader.exec_module(mod)
        ctx = FakeCtx(a.profile, settings)
        mod.register(ctx)
        context = None
        hooks = ctx.hooks.get("pre_llm_call") or []
        if hooks:
            real = time.time
            if a.now is not None:
                time.time = lambda: a.now
            try:
                out = hooks[0](session_id="dryrun", user_message="", conversation_history=[], is_first_turn=False,
                               model="dryrun", platform="cli")
            finally:
                time.time = real
            context = (out or {}).get("context")
    print(json.dumps({
        "profile": a.profile,
        "settings": settings,
        "tools": ctx.tools,
        "hooks": list(ctx.hooks),
        "events": ctx.events,
        "context": context,
    }, ensure_ascii=False, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
