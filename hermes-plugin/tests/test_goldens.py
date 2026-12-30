"""Golden tests: what the plugin registers and injects, frozen byte for byte.

Baseline for the module refactor (docs/architecture.md §8.1 S0): every later step must keep these
outputs identical for the work profiles. The plugin is imported fresh per test with
`HUB_WORK_STATE` pointing at a fixture state dir (active.json, active_project.json,
unlock_status.json, hub.db built from hub.sql), and `time.time` frozen while the context renders
(the signing line is time-relative).

Run: python -m pytest hermes-plugin/tests -q
Regenerate (only when a change is MEANT to alter the output): HUB_WORK_GOLDEN_UPDATE=1 python -m pytest hermes-plugin/tests/test_goldens.py
"""
from __future__ import annotations

import importlib.util
import itertools
import json
import os
import shutil
import sqlite3
import sys
import time
from pathlib import Path

import pytest

TESTS = Path(__file__).resolve().parent
PLUGIN_DIR = TESTS.parent / "hub-work"
FIXTURES = TESTS / "fixtures" / "state"
GOLDENS = TESTS / "goldens"
UPDATE = os.environ.get("HUB_WORK_GOLDEN_UPDATE") == "1"
NOW = 1767132000.0  # frozen wall clock; unlock_status.json checked_at = NOW - 120
_seq = itertools.count()

SETTINGS = {
    "default": {},
    "island_only": {"island_only": True},
    "island_off": {"island": False},
}


def _json(name: str) -> dict:
    return json.loads((FIXTURES / name).read_text())


# Each scenario = the fixture files with overrides (None = file absent).
SCENARIOS = {
    # WSL worktree, label from hub.db (manual summary wins over AI), unlocked 58m, ssh locked
    "wsl_label": {},
    # server worktree of a normal clone, label inside active.json, stale + locked signing, ssh loaded
    "server_normal_stale": {
        "active.json": {**_json("active.json"), "side": "server", "server_clone": "normal",
                        "path": "/home/dev/work-hub/wt/demo/feat-golden-path", "port": None,
                        "title": "Título en active.json", "summary": "Resumen en active.json."},
        "unlock_status.json": {"checked_at": NOW - 900, "gpg": {"state": "locked"},
                               "ssh": {"state": "loaded"}},
    },
    # server worktree of a readonly clone, detached head, unknown signing time, no ssh info
    "server_readonly_unknown": {
        "active.json": {**_json("active.json"), "side": "server", "branch": None,
                        "path": "/home/dev/clones/demo-wt/detached"},
        "unlock_status.json": {"checked_at": NOW - 30, "gpg": {"state": "unknown"}},
    },
    # active project has no active worktree (the active one belongs to another project), PC offline
    "project_only_offline": {
        "active_project.json": {"project": "other"},
        "unlock_status.json": {"checked_at": NOW - 60, "offline": True},
    },
    # unlocked with an upper bound only, remaining already elapsed → shown as locked
    "unlock_expired": {
        "unlock_status.json": {"checked_at": NOW - 4000, "gpg": {"state": "unlocked", "remaining_s": 3600,
                                                                   "exact": False}},
    },
    "unlock_bound": {
        "unlock_status.json": {"checked_at": NOW - 60, "gpg": {"state": "unlocked", "remaining_s": 7260,
                                                                 "exact": False}},
    },
    # nothing published yet: only the tools line
    "empty": {"active.json": None, "active_project.json": None, "unlock_status.json": None,
              "hub.sql": None},
}


def _state_dir(root: Path, overrides: dict) -> Path:
    d = root / "state"
    d.mkdir()
    for name in ("active.json", "active_project.json", "unlock_status.json"):
        data = overrides.get(name, _json(name))
        if data is not None:
            (d / name).write_text(json.dumps(data, ensure_ascii=False))
    if overrides.get("hub.sql", True) is not None:
        con = sqlite3.connect(d / "hub.db")
        con.executescript((FIXTURES / "hub.sql").read_text())
        con.commit()
        con.close()
    return d


def _load(state: Path, monkeypatch):
    """Fresh import of the plugin dir as a package (like Hermes' `hermes_plugins.<slug>`) so
    module-level constants (STATE) see this test's environment."""
    monkeypatch.setenv("HUB_WORK_STATE", str(state))
    monkeypatch.setenv("HUB_WORK_API", "http://127.0.0.1:9")  # never the live hub
    name = f"hubwork_golden_{next(_seq)}"
    spec = importlib.util.spec_from_file_location(
        name, PLUGIN_DIR / "__init__.py", submodule_search_locations=[str(PLUGIN_DIR)])
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    spec.loader.exec_module(mod)
    return mod


class RecordingCtx:
    """Fake Hermes PluginContext that records every registration in order."""

    def __init__(self, settings: dict, profile: str = "default"):
        self.settings = settings
        self.profile_name = profile
        self.events: list = []
        self.hooks: dict = {}
        self.unloads: list = []

    def get_config(self, key, default=None):
        return self.settings.get(key, default)

    def register_tool(self, **kw):
        handler = kw.pop("handler")
        assert callable(handler)
        self.events.append({"tool": kw})

    def register_hook(self, name, cb):
        assert callable(cb) and name not in self.hooks
        self.hooks[name] = cb
        self.events.append({"hook": name})

    def on_unload(self, cb):
        assert callable(cb)
        self.unloads.append(cb)
        self.events.append({"on_unload": len(self.unloads)})


@pytest.fixture
def env(tmp_path, monkeypatch):
    monkeypatch.setenv("HUB_WORK_ISLAND_DIR", str(tmp_path / "island"))
    import atexit
    exits: list = []
    monkeypatch.setattr(atexit, "register", lambda fn, *a, **k: exits.append(fn))
    monkeypatch.setattr(atexit, "unregister", lambda fn: exits.remove(fn) if fn in exits else None)
    return tmp_path


def _register(root: Path, monkeypatch, settings: dict, scenario: dict) -> RecordingCtx:
    mod = _load(_state_dir(root, scenario), monkeypatch)
    ctx = RecordingCtx(dict(settings))
    mod.register(ctx)
    return ctx


def _render(ctx: RecordingCtx, monkeypatch):
    hook = ctx.hooks.get("pre_llm_call")
    if hook is None:
        return None
    with monkeypatch.context() as m:
        m.setattr(time, "time", lambda: NOW)
        return hook(session_id="20261230_120000_abcdef", user_message="hola", conversation_history=[],
                    is_first_turn=False, model="test-model", platform="cli")


def _check(name: str, got) -> None:
    text = json.dumps(got, ensure_ascii=False, indent=1) + "\n"
    path = GOLDENS / name
    if UPDATE:
        GOLDENS.mkdir(exist_ok=True)
        path.write_text(text)
    assert path.exists(), f"missing golden {path} (run with HUB_WORK_GOLDEN_UPDATE=1 on the baseline)"
    assert text == path.read_text(), f"{name} differs from the golden"


@pytest.mark.parametrize("case", sorted(SETTINGS))
def test_registrations_golden(env, monkeypatch, case):
    ctx = _register(env, monkeypatch, SETTINGS[case], {})
    _check(f"registrations.{case}.json", ctx.events)


@pytest.mark.parametrize("case", sorted(SETTINGS))
def test_context_golden(env, monkeypatch, case):
    out = {}
    for sc, overrides in SCENARIOS.items():
        root = env / sc
        root.mkdir()
        ctx = _register(root, monkeypatch, SETTINGS[case], overrides)
        out[sc] = _render(ctx, monkeypatch)
    _check(f"context.{case}.json", out)


def test_context_is_deterministic_and_never_reads_the_live_state(env, monkeypatch):
    """Same inputs → same bytes, and the fixture (not ~/.local/state) is what was read."""
    out = []
    for sub in ("a", "b"):
        (env / sub).mkdir()
        out.append(_render(_register(env / sub, monkeypatch, {}, {}), monkeypatch))
    a, b = out
    assert a == b
    assert "branch feat/golden-path" in a["context"] and "Ruta dorada" in a["context"]


def test_hooks_are_quiet_for_other_tools(env, monkeypatch):
    ctx = _register(env, monkeypatch, {}, {})
    assert ctx.hooks["pre_tool_call"](tool_name="read_file", args={"path": "x"}, task_id="t",
                                      session_id="s", tool_call_id="c") is None
    assert ctx.hooks["post_tool_call"](tool_name="read_file", args={}, result="{}", tool_call_id="c") is None
