"""Registry loader + per-profile context pipeline (docs/architecture.md §4-§5, §8.1 S7).

- S0 goldens stay byte-identical for the work profiles `default` and `reviewer` in three
  conditions: registry files present (contracts/context/sample, written by the Rust publisher
  snapshot test), no files at all (seed), hub down (stale files, API unreachable).
- Leak invariants §4.6, fallbacks D3, narrowing-only settings D8, budgets, inline data, and the
  shared contracts (seed, catalog) with the hub.
"""
from __future__ import annotations

import json
import logging
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

import pytest

import test_goldens as g
from test_goldens import env  # noqa: F401  (fixture: island dir + atexit sandbox)

CONTRACTS = g.TESTS.parent.parent / "contracts"
SAMPLE = CONTRACTS / "context" / "sample"
WORK_TOOLS = {"hw_status", "oc_status"}


def _context(state: Path, condition: str) -> None:
    d = state / "context"
    if condition == "missing":
        return
    shutil.copytree(SAMPLE, d)
    if condition == "hub_down":
        # last publish two days ago, hub gone (HUB_WORK_API already points at a closed port)
        old = time.time() - 2 * 86400
        for f in d.iterdir():
            os.utime(f, (old, old))


def _setup(root: Path, monkeypatch, settings=None, scenario=None, profile="default", condition="registry",
           prepare=None):
    root.mkdir(parents=True, exist_ok=True)
    st = g._state_dir(root, scenario or {})
    _context(st, condition)
    if prepare:
        prepare(st / "context")
    mod = g._load(st, monkeypatch)
    ctx = g.RecordingCtx(dict(settings or {}), profile=profile)
    mod.register(ctx)
    return mod, ctx, st


def _golden(name: str) -> str:
    return (g.GOLDENS / name).read_text()


def _text(got) -> str:
    return json.dumps(got, ensure_ascii=False, indent=1) + "\n"


def _tools(ctx) -> set:
    return {e["tool"]["name"] for e in ctx.events if "tool" in e}


# ---- zero change for the work profiles -------------------------------------------------------

@pytest.mark.parametrize("condition", ["registry", "missing", "hub_down"])
@pytest.mark.parametrize("profile", ["default", "reviewer"])
@pytest.mark.parametrize("case", sorted(g.SETTINGS))
def test_work_profiles_match_the_s0_goldens(env, monkeypatch, case, profile, condition):
    _, ctx, _ = _setup(env / "reg", monkeypatch, g.SETTINGS[case], profile=profile, condition=condition)
    assert _text(ctx.events) == _golden(f"registrations.{case}.json")
    out = {}
    for sc, overrides in g.SCENARIOS.items():
        root = env / sc
        root.mkdir()
        _, c, _ = _setup(root, monkeypatch, g.SETTINGS[case], overrides, profile, condition)
        out[sc] = g._render(c, monkeypatch)
    assert _text(out) == _golden(f"context.{case}.json")


@pytest.mark.parametrize("condition,origin", [("registry", "registry"), ("missing", "seed"),
                                              ("hub_down", "registry")])
def test_conditions_take_the_expected_path(env, monkeypatch, condition, origin):
    mod, ctx, st = _setup(env, monkeypatch, profile="reviewer", condition=condition)
    load = mod.core.registry.resolve(ctx, "reviewer", st, mod.MODULES)
    assert load.origin == origin
    assert [m.id for m in load.modules] == ["work", "opencode", "island"]
    pc = ctx.hooks["pre_llm_call"].__self__
    assert pc.use_registry and (pc._sig is not None) == (condition != "missing")


def test_hub_down_after_load_keeps_the_plan(env, monkeypatch):
    """Files deleted after load (state dir wiped) → last good plan, same text."""
    _, ctx, st = _setup(env, monkeypatch)
    before = g._render(ctx, monkeypatch)
    shutil.rmtree(st / "context")
    assert g._render(ctx, monkeypatch) == before


# ---- leak invariants (§4.6) -----------------------------------------------------------------

def _personal_ctx(env, monkeypatch, settings=None, condition="registry", prepare=None, profile="personal"):
    return _setup(env, monkeypatch, settings, profile=profile, condition=condition, prepare=prepare)


def test_personal_never_reads_a_foreign_file(env, monkeypatch):
    # only the work profiles' files + _defaults (island) exist: personal gets island only
    def drop_own(d):
        (d / "personal.json").unlink()
    _, ctx, _ = _personal_ctx(env, monkeypatch, prepare=drop_own)
    assert _tools(ctx) == set()
    assert "pre_llm_call" not in ctx.hooks
    assert set(ctx.hooks) == {"on_human_input_request", "on_human_input_resolved"}


def test_mismatched_profile_field_is_ignored_at_load(env, monkeypatch):
    # personal.json carrying the work profile's content → invalid → fallback_modules (fail closed)
    def foreign(d):
        shutil.copy(d / "default.json", d / "personal.json")
    _, ctx, _ = _personal_ctx(env, monkeypatch, {"fallback_modules": ["island"]}, prepare=foreign)
    assert _tools(ctx) == set() and "pre_llm_call" not in ctx.hooks
    # a work profile in the same situation keeps the seed work set (D3)
    def foreign_default(d):
        shutil.copy(d / "reviewer.json", d / "default.json")
    _, ctx, _ = _setup(env / "w", monkeypatch, prepare=foreign_default)
    assert _text(ctx.events) == _golden("registrations.default.json")


def test_unknown_profile_gets_defaults_island_only(env, monkeypatch):
    _, ctx, _ = _setup(env, monkeypatch, profile="someone-new")
    assert _tools(ctx) == set()
    assert set(ctx.hooks) == {"on_human_input_request", "on_human_input_resolved"}
    # invalid names never build a path: `../x` reads _defaults.json only
    _, ctx, _ = _setup(env / "b", monkeypatch, profile="../default")
    assert _tools(ctx) == set()


@pytest.mark.parametrize("condition", ["missing", "hub_down", "corrupted"])
def test_personal_with_fallback_never_gets_work(env, monkeypatch, condition):
    def corrupt(d):
        (d / "personal.json").write_text("{not json")
        (d / "_defaults.json").write_text("{}")
    cond = "registry" if condition == "corrupted" else condition
    _, ctx, _ = _personal_ctx(env, monkeypatch, {"fallback_modules": ["island"]}, condition=cond,
                              prepare=corrupt if condition == "corrupted" else None)
    # hub_down = its (old) registry file is still read: codex only, never work
    want = {"cx_status"} if condition == "hub_down" else set()
    assert {t for t in _tools(ctx) if t in want | WORK_TOOLS} == want
    assert not any(t.startswith(("hw_", "oc_")) for t in _tools(ctx))
    assert ("pre_llm_call" in ctx.hooks) == (condition == "hub_down")
    if condition == "hub_down":
        text = g._render(ctx, monkeypatch)["context"]
        assert "Active project" not in text and "Firma WSL" not in text and "hw_" not in text
    # and as a comma string
    _, ctx, _ = _personal_ctx(env / "s", monkeypatch, {"fallback_modules": "island"}, condition=cond,
                              prepare=corrupt if condition == "corrupted" else None)
    assert not any(t.startswith(("hw_", "oc_")) for t in _tools(ctx))


def test_runtime_file_cannot_grant_modules_not_loaded(env, monkeypatch):
    """lean loads only `work`; its file later lists opencode + opencode.tools → never rendered."""
    _, ctx, st = _setup(env, monkeypatch, profile="lean")
    tools = _tools(ctx)
    assert "hw_status" in tools and not any(t.startswith("oc_") for t in tools)
    first = g._render(ctx, monkeypatch)["context"]
    assert "oc_status" not in first
    assert "Firma WSL" not in first  # lean: work.signing = never
    f = st / "context" / "lean.json"
    v = json.loads(f.read_text())
    v["modules"] = ["work", "opencode", "island"]
    v["pieces"] = [{"id": p, "mode": "always"} for p in ("work.active", "work.signing", "work.tools", "opencode.tools")]
    f.write_text(json.dumps(v))
    later = g._render(ctx, monkeypatch)["context"]
    assert "oc_status" not in later  # opencode was not loaded: no renderer, no tools
    assert "Firma WSL" in later  # piece modes are live


def test_corrupted_or_foreign_file_at_runtime_keeps_the_last_plan(env, monkeypatch):
    _, ctx, st = _setup(env, monkeypatch)
    good = g._render(ctx, monkeypatch)
    f = st / "context" / "default.json"
    for bad in ("{garbage", (SAMPLE / "reviewer.json").read_text(), json.dumps({"v": 2})):
        f.write_text(bad)
        os.utime(f, None)
        assert g._render(ctx, monkeypatch) == good
    # a valid change is picked up next turn (mode never)
    v = json.loads((SAMPLE / "default.json").read_text())
    v["pieces"][1]["mode"] = "never"
    f.write_text(json.dumps(v))
    assert "Firma WSL" not in g._render(ctx, monkeypatch)["context"]


def test_settings_only_narrow(env, monkeypatch):
    # registry grants island only (defaults): island_only/island can't add anything back
    _, ctx, _ = _setup(env, monkeypatch, {"island_only": False, "island": True}, profile="someone-new")
    assert _tools(ctx) == set()
    _, ctx, _ = _setup(env / "b", monkeypatch, {"island": False}, profile="someone-new")
    assert ctx.events == []
    # island_only narrows the personal profile's [codex, island] to island
    _, ctx, _ = _setup(env / "d", monkeypatch, {"island_only": True}, profile="personal")
    assert _tools(ctx) == set() and "pre_llm_call" not in ctx.hooks
    # fallback can't widen past island_only either
    _, ctx, _ = _setup(env / "c", monkeypatch, {"island_only": True, "fallback_modules": ["work"]},
                       profile="personal", condition="missing")
    assert _tools(ctx) == set()


def test_registry_false_is_the_legacy_path(env, monkeypatch):
    # rollback switch: ignore the registry (even island-only defaults) → today's full set
    _, ctx, st = _setup(env, monkeypatch, {"registry": False}, profile="someone-new")
    assert _text(ctx.events) == _golden("registrations.default.json")
    (st / "context" / "_defaults.json").write_text("{garbage")
    assert g._render(ctx, monkeypatch)["context"].startswith("[hub-work] Active project")


def test_fallback_modules_respect_requires(env, monkeypatch):
    _, ctx, _ = _setup(env, monkeypatch, {"fallback_modules": ["opencode", "island"]}, profile="p",
                       condition="missing")
    assert _tools(ctx) == set()  # opencode without work is dropped


# ---- pipeline: budgets, inline data, failures (fake modules) ---------------------------------

def _pkg(env, monkeypatch):
    st = g._state_dir(env, {"active.json": None, "active_project.json": None, "unlock_status.json": None,
                            "hub.sql": None})
    return g._load(st, monkeypatch), st


def _snap(mod, profile, pieces, modules=("fake",)):
    return mod.core.registry.Snapshot(profile, 1, tuple(modules), {p["id"]: p for p in pieces})


def test_budgets_are_enforced_and_logged_once(env, monkeypatch, caplog):
    mod, st = _pkg(env, monkeypatch)
    T = mod.core.tools
    long_tool = T.Tool("fx_" + "a" * 200, lambda *a, **k: "", "d", {"x": {}}, ["x"])
    fake = T.Module("fake", tools=(long_tool,), pieces=(
        T.Piece("fake.big", lambda inp: "[hub-work] " + "x" * 500, budget=50),
        T.Piece("fake.tools", lambda inp: None, budget=40, kind="tools", source="plugin"),
    ))
    pc = mod.core.context.ProfileContext("p", (fake,), state_dir=st)
    with caplog.at_level(logging.WARNING):
        out = pc.pre_llm_call()["context"]
        pc.pre_llm_call()
    big, tools = out.split("\n")
    assert len(big) == 50 and big.endswith("…")
    sig = tools[len(mod.core.context.TOOLS_PREFIX):]
    assert len(sig) == 40 and sig.endswith("…")
    warnings = [r for r in caplog.records if "over budget" in r.getMessage()]
    assert len(warnings) == 2  # one per piece, not per turn
    # hard cap for the whole context
    many = T.Module("fake", pieces=tuple(T.Piece(f"fake.p{i}", lambda inp: "[hub-work] " + "y" * 900, budget=1000)
                                         for i in range(6)))
    out = mod.core.context.ProfileContext("p", (many,), state_dir=st).pre_llm_call()["context"]
    assert len(out) == mod.core.context.HARD_CAP and out.endswith("…")


def test_inline_data_age_and_failures(env, monkeypatch):
    mod, st = _pkg(env, monkeypatch)
    T = mod.core.tools
    seen = []

    def live(inp):
        seen.append(inp.data)
        return f"[hub-work] live {inp.data['n']}"

    fake = T.Module("fake", pieces=(
        T.Piece("fake.live", live, budget=100, source="inline", max_age_s=90),
        T.Piece("fake.boom", lambda inp: 1 / 0, budget=100),
        T.Piece("fake.none", lambda inp: None, budget=100),
    ))
    now = time.time()
    fresh = _snap(mod, "p", [{"id": "fake.live", "mode": "always", "data": {"n": 1}, "data_at": now - 10},
                             {"id": "fake.boom", "mode": "always"}, {"id": "fake.none", "mode": "always"}])
    pc = mod.core.context.ProfileContext("p", (fake,), snapshot=fresh, state_dir=st)
    assert pc.pre_llm_call() == {"context": "[hub-work] live 1"}  # boom skipped, none empty
    stale = _snap(mod, "p", [{"id": "fake.live", "mode": "always", "data": {"n": 2}, "data_at": now - 100}])
    assert mod.core.context.ProfileContext("p", (fake,), snapshot=stale, state_dir=st).pre_llm_call() is None
    nodata = _snap(mod, "p", [{"id": "fake.live", "mode": "always"}])
    assert mod.core.context.ProfileContext("p", (fake,), snapshot=nodata, state_dir=st).pre_llm_call() is None
    never = _snap(mod, "p", [{"id": "fake.live", "mode": "never", "data": {"n": 3}, "data_at": now}])
    assert mod.core.context.ProfileContext("p", (fake,), snapshot=never, state_dir=st).pre_llm_call() is None
    assert seen == [{"n": 1}]
    # inline data flows from the file through the per-turn re-read
    (st / "context").mkdir()
    f = st / "context" / "p.json"
    f.write_text(json.dumps({"v": 1, "profile": "p", "rev": 1, "modules": ["fake"], "pieces": [
        {"id": "fake.live", "mode": "always", "data": {"n": 4}, "data_at": now - 1}]}))
    pc = mod.core.context.ProfileContext("p", (fake,), use_registry=True, state_dir=st)
    assert pc.pre_llm_call() == {"context": "[hub-work] live 4"}


def test_pre_llm_call_never_raises(env, monkeypatch):
    mod, st = _pkg(env, monkeypatch)
    pc = mod.core.context.ProfileContext("p", (), state_dir=st)
    monkeypatch.setattr(pc, "render", lambda: 1 / 0)
    assert pc.pre_llm_call() is None


# ---- contracts shared with the hub ------------------------------------------------------------

def test_seed_and_catalog_match_the_hub(env, monkeypatch):
    mod, _ = _pkg(env, monkeypatch)
    seed = json.loads((CONTRACTS / "profiles.seed.json").read_text())
    assert list(mod.core.registry.SEED_MODULES) == seed["defaults"]["modules"]
    catalog = {m["id"]: m for m in json.loads((CONTRACTS / "catalog.json").read_text())}
    for m in mod.MODULES:
        c = catalog[m.id]
        assert [t.name for t in m.tools] == c["tools"], m.id
        assert [(p.id, p.budget, p.source, p.max_age_s) for p in m.pieces] == \
               [(p["id"], p["budget"], p["source"], p["max_age_s"]) for p in c["pieces"]], m.id
        assert tuple(c["requires"]) == mod.core.registry.REQUIRES.get(m.id, ()), m.id
        assert c["agent_facing"]


# ---- plugin-dryrun.py ---------------------------------------------------------------------------

DRYRUN = g.TESTS.parent.parent / "scripts" / "plugin-dryrun.py"


def _tree(d: Path) -> dict:
    return {str(p.relative_to(d)): (p.stat().st_mtime_ns, p.stat().st_size) for p in sorted(d.rglob("*"))}


def test_dryrun_is_read_only_and_matches_the_goldens(env, monkeypatch):
    st = g._state_dir(env, {})
    _context(st, "registry")
    before = _tree(st)
    plugin = g.PLUGIN_DIR
    plugin_before = _tree(plugin)
    run = subprocess.run(
        [sys.executable, str(DRYRUN), "--profile", "reviewer", "--plugin-dir", str(plugin), "--state-dir", str(st),
         "--now", str(g.NOW)],
        capture_output=True, text=True, timeout=60,
        env={**os.environ, "HUB_WORK_ISLAND_DIR": str(env / "should-not-be-used")})
    assert run.returncode == 0, run.stderr
    out = json.loads(run.stdout)
    assert _text(out["events"]) == _golden("registrations.default.json")
    assert out["context"] == json.loads(_golden("context.default.json"))["wsl_label"]["context"]
    assert out["tools"][0] == "hw_status" and len(out["tools"]) == 22
    assert _tree(st) == before
    assert _tree(plugin) == plugin_before  # no __pycache__ written into the plugin dir
    assert not (env / "should-not-be-used").exists()
    # settings pass through
    run = subprocess.run(
        [sys.executable, str(DRYRUN), "--profile", "default", "--plugin-dir", str(plugin), "--state-dir", str(st),
         "--settings", '{"island_only": true}'], capture_output=True, text=True, timeout=60)
    assert run.returncode == 0, run.stderr
    out = json.loads(run.stdout)
    assert out["tools"] == [] and out["context"] is None
