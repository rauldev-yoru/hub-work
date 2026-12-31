"""Tests for the Shima island hooks of the hub-work Hermes plugin (stdlib plugin; pytest here only).

Run: python -m pytest hermes-plugin/tests -q
"""
from __future__ import annotations

import importlib.util
import json
import os
import stat
import subprocess
import sys
import threading
import time
from pathlib import Path

import pytest

PLUGIN_DIR = Path(__file__).resolve().parents[1] / "hub-work"
PKG = "hubwork_plugin_under_test"


def _load():
    """Import the plugin dir as a package, like Hermes' loader (`hermes_plugins.<slug>`)."""
    for name in [m for m in sys.modules if m == PKG or m.startswith(PKG + ".")]:
        del sys.modules[name]
    spec = importlib.util.spec_from_file_location(
        PKG, PLUGIN_DIR / "__init__.py", submodule_search_locations=[str(PLUGIN_DIR)])
    mod = importlib.util.module_from_spec(spec)
    sys.modules[PKG] = mod
    spec.loader.exec_module(mod)
    return mod


plugin = _load()
from hubwork_plugin_under_test import island  # noqa: E402

PROMPT = "rm -rf /tmp/shima-secret-PROMPT-marker"
SESSION_KEY = "agent:main:telegram:dm:SESSIONKEY-marker"


def payload(rid: str, kind: str = "approval", **over) -> dict:
    """Exact shape of approval/human_input_hooks.py `human_input_request` (+ extras it may pass)."""
    p = {"kind": kind, "request_id": rid, "session_id": "20261217_143900_ab12cd",
         "session_key": SESSION_KEY, "platform": "desktop", "prompt": PROMPT, "extra_field": "x"}
    p.update(over)
    return p


def rid(n: int) -> str:
    return f"{n:032x}"


@pytest.fixture
def idir(tmp_path):
    return tmp_path / "cache" / "island"  # does not exist yet: island creates it


@pytest.fixture
def isl(idir):
    return island.Island("default", dir=idir)


def read(path: Path) -> dict:
    return json.loads(path.read_text())


# ── request / resolved ─────────────────────────────────────────────────────
def test_request_writes_only_allowed_fields(isl, idir):
    isl.on_request(**payload(rid(1)))
    assert isl.path == idir / f"default-{os.getpid()}.json"
    data = read(isl.path)
    assert set(data) == {"v", "profile", "pid", "proc_start", "updated_at", "waiting"}
    assert data["v"] == 1 and data["profile"] == "default" and data["pid"] == os.getpid()
    assert data["proc_start"] == island.proc_start(os.getpid()) and data["proc_start"]
    [w] = data["waiting"]
    assert set(w) == {"request_id", "kind", "session_id", "platform", "since"}
    assert w["request_id"] == rid(1) and w["kind"] == "approval"
    assert w["session_id"] == "20261217_143900_ab12cd" and w["platform"] == "desktop"
    raw = isl.path.read_bytes()
    for secret in (PROMPT, "PROMPT-marker", SESSION_KEY, "SESSIONKEY-marker", "extra_field", "outcome"):
        assert secret.encode() not in raw


def test_file_0600_dir_0700(isl, idir):
    isl.on_request(**payload(rid(1)))
    assert stat.S_IMODE(isl.path.stat().st_mode) == 0o600
    assert stat.S_IMODE(idir.stat().st_mode) == 0o700


def test_existing_open_dir_is_tightened(idir):
    idir.mkdir(parents=True, mode=0o755)
    os.chmod(idir, 0o755)
    island.Island("default", dir=idir).on_request(**payload(rid(1)))
    assert stat.S_IMODE(idir.stat().st_mode) == 0o700


def test_resolved_removes_file(isl):
    isl.on_request(**payload(rid(1)))
    assert isl.path.exists()
    isl.on_resolved(**payload(rid(1)), outcome="denied")
    assert not isl.path.exists()


def test_resolved_unknown_id_is_noop(isl):
    isl.on_resolved(request_id=rid(9), outcome="error")
    assert not isl.path.exists()


def test_multiple_pending_in_order_and_partial_resolve(isl):
    isl.on_request(**payload(rid(1), kind="approval"))
    isl.on_request(**payload(rid(2), kind="clarify"))
    assert [w["request_id"] for w in read(isl.path)["waiting"]] == [rid(1), rid(2)]
    isl.on_resolved(request_id=rid(1), outcome="approved")
    [w] = read(isl.path)["waiting"]
    assert w["request_id"] == rid(2) and w["kind"] == "clarify"
    isl.on_resolved(request_id=rid(2), outcome="answered")
    assert not isl.path.exists()


def test_concurrent_requests_from_threads(isl):
    n = 16
    barrier = threading.Barrier(n)

    def go(i):
        barrier.wait()
        isl.on_request(**payload(rid(i + 1)))

    ts = [threading.Thread(target=go, args=(i,)) for i in range(n)]
    for t in ts:
        t.start()
    for t in ts:
        t.join()
    ids = {w["request_id"] for w in read(isl.path)["waiting"]}
    assert ids == {rid(i + 1) for i in range(n)}
    assert isl.waiting() and len(isl.waiting()) == n


def test_profiles_get_separate_files(idir):
    a, b = island.Island("default", dir=idir), island.Island("reviewer", dir=idir)
    a.on_request(**payload(rid(1)))
    b.on_request(**payload(rid(2)))
    assert read(a.path)["waiting"][0]["request_id"] == rid(1)
    assert read(b.path)["waiting"][0]["request_id"] == rid(2)
    assert a.path != b.path


# ── validation ─────────────────────────────────────────────────────────────
def test_validation(isl):
    isl.on_request(**payload("not-hex!"))
    isl.on_request(**payload("a" * 65))
    assert not isl.path.exists()
    isl.on_request(**payload(rid(1), kind="weird", session_id="../../etc/passwd x", platform="a b"))
    [w] = read(isl.path)["waiting"]
    assert w["kind"] == "other" and w["session_id"] == "" and w["platform"] == ""
    assert island.Island("../evil", dir=isl.dir).profile == "custom"


@pytest.mark.parametrize("kind", sorted(island.KINDS))
def test_known_kinds_kept(isl, kind):
    isl.on_request(**payload(rid(1), kind=kind))
    assert read(isl.path)["waiting"][0]["kind"] == kind


def test_old_entries_dropped_on_next_write(isl, monkeypatch):
    isl.on_request(**payload(rid(1)))
    real = time.time()
    monkeypatch.setattr(island.time, "time", lambda: real + island.MAX_AGE_S + 5)
    isl.on_request(**payload(rid(2)))
    assert [w["request_id"] for w in read(isl.path)["waiting"]] == [rid(2)]


# ── atomic write + disk errors ─────────────────────────────────────────────
def test_atomic_no_tmp_leftovers(isl, idir):
    for i in range(1, 6):
        isl.on_request(**payload(rid(i)))
    isl.on_resolved(request_id=rid(3))
    assert sorted(p.name for p in idir.iterdir()) == [isl.path.name]


def test_failed_replace_keeps_old_file_and_no_tmp(isl, idir, monkeypatch):
    isl.on_request(**payload(rid(1)))
    before = isl.path.read_bytes()

    def boom(*a, **k):
        raise OSError(28, "No space left on device")

    monkeypatch.setattr(island.os, "replace", boom)
    isl.on_request(**payload(rid(2)))  # must not raise
    assert isl.path.read_bytes() == before
    assert sorted(p.name for p in idir.iterdir()) == [isl.path.name]


def test_readonly_dir_never_raises(idir):
    idir.mkdir(parents=True, mode=0o700)
    os.chmod(idir, 0o500)
    try:
        if os.access(idir, os.W_OK):
            pytest.skip("running as root: chmod does not block writes")
        isl = island.Island("default", dir=idir)
        isl.on_request(**payload(rid(1)))
        isl.on_resolved(request_id=rid(1))
        assert isl.prune_dead() == 0
        isl.cleanup()
        assert list(idir.iterdir()) == []
    finally:
        os.chmod(idir, 0o700)


def test_dir_is_a_file_never_raises(tmp_path):
    f = tmp_path / "island"
    f.write_text("not a dir")
    isl = island.Island("default", dir=f)
    isl.on_request(**payload(rid(1)))
    isl.on_resolved(request_id=rid(1))
    assert isl.prune_dead() == 0
    isl.cleanup()


def test_hooks_swallow_bad_payloads(isl):
    isl.on_request(kind=None, request_id=None, session_id=None, platform=None)
    isl.on_request(kind=["x"], request_id=rid(1), session_id=123, platform={"a": 1})
    isl.on_resolved(request_id=object())
    isl.on_resolved()


# ── pruning ────────────────────────────────────────────────────────────────
def _dead_pid() -> int:
    p = subprocess.Popen([sys.executable, "-c", "pass"])
    p.wait()
    assert island.proc_start(p.pid) is None
    return p.pid


def _write_foreign(idir: Path, name: str, pid: int, start) -> Path:
    idir.mkdir(parents=True, exist_ok=True, mode=0o700)
    path = idir / name
    path.write_text(json.dumps({"v": 1, "profile": name.rsplit("-", 1)[0], "pid": pid,
                                "proc_start": start, "waiting": [{"request_id": rid(7)}]}))
    return path


def test_proc_start_reads_field_22():
    me = island.proc_start(os.getpid())
    assert isinstance(me, int) and me > 0
    assert island.proc_start(os.getpid()) == me
    assert island.proc_start(2**22 + 12345) is None


def test_prune_dead_reused_and_keeps_live(isl, idir):
    isl.on_request(**payload(rid(1)))
    dead = _dead_pid()
    ppid = os.getppid()
    gone = _write_foreign(idir, f"default-{dead}.json", dead, 123)
    reused = _write_foreign(idir, f"reviewer-{ppid}.json", ppid, (island.proc_start(ppid) or 0) + 1)
    live = _write_foreign(idir, f"reviewer-{ppid}x.json", ppid, 0)  # bad name: not ours, untouched
    alive = _write_foreign(idir, f"coder-{ppid}.json", ppid, island.proc_start(ppid))
    same_pid_other_profile = _write_foreign(idir, f"reviewer-{os.getpid()}.json", os.getpid(),
                                            island.proc_start(os.getpid()))
    tmp_dead = idir / f".default-{dead}.json.deadbeef.tmp"
    tmp_dead.write_text("{")
    tmp_live = idir / f".coder-{ppid}.json.cafebabe.tmp"
    tmp_live.write_text("{")
    other = idir / "README.txt"
    other.write_text("keep")

    assert isl.prune_dead() == 3
    assert not gone.exists() and not reused.exists() and not tmp_dead.exists()
    for keep in (isl.path, live, alive, same_pid_other_profile, tmp_live, other):
        assert keep.exists(), keep.name


def test_prune_missing_dir_is_zero(tmp_path):
    assert island.Island("default", dir=tmp_path / "nope").prune_dead() == 0


# ── reload adoption + cleanup ──────────────────────────────────────────────
def test_new_instance_adopts_own_file_and_resolves(isl, idir):
    isl.on_request(**payload(rid(1)))
    again = island.Island("default", dir=idir)  # plugin reloaded in the same process
    assert [w["request_id"] for w in again.waiting()] == [rid(1)]
    again.on_resolved(request_id=rid(1))
    assert not again.path.exists()


def test_does_not_adopt_foreign_proc_start(idir):
    me = os.getpid()
    _write_foreign(idir, f"default-{me}.json", me, (island.proc_start(me) or 0) + 1)
    assert island.Island("default", dir=idir).waiting() == []


def test_resolved_unknown_id_readopts_ghost_from_reload(idir):
    """A2: the OLD Island publishes a wait after the NEW one adopted the file (plugin reload);
    the resolved hook reaches the new one, which must re-read the file instead of leaving a ghost."""
    new = island.Island("default", dir=idir)  # adopts nothing yet
    old = island.Island("default", dir=idir)  # same profile + pid: the pre-reload instance
    old.on_request(**payload(rid(1)))
    old.on_request(**payload(rid(2), kind="clarify"))
    assert new.waiting() == []
    new.on_resolved(request_id=rid(1), outcome="approved")
    [w] = read(new.path)["waiting"]
    assert w["request_id"] == rid(2) and w["kind"] == "clarify"
    new.on_resolved(request_id=rid(2), outcome="answered")
    assert not new.path.exists()


def test_resolved_unknown_id_not_in_file_keeps_file(isl, idir):
    isl.on_request(**payload(rid(1)))
    before = isl.path.read_bytes()
    island.Island("default", dir=idir).on_resolved(request_id=rid(9))
    assert isl.path.read_bytes() == before


def test_cleanup_removes_own_file(isl):
    isl.on_request(**payload(rid(1)))
    isl.cleanup()
    assert not isl.path.exists()


def test_default_dir_env_override(monkeypatch, tmp_path):
    monkeypatch.setenv("HUB_WORK_ISLAND_DIR", str(tmp_path / "x"))
    assert island.default_dir() == tmp_path / "x"
    monkeypatch.delenv("HUB_WORK_ISLAND_DIR")
    assert island.default_dir().parts[-2:] == ("cache", "island")


# ── register() ─────────────────────────────────────────────────────────────
class FakeCtx:
    def __init__(self, settings=None, profile="default"):
        self.settings = settings or {}
        self.profile_name = profile
        self.tools: list[str] = []
        self.hooks: dict[str, object] = {}

    def get_config(self, key, default=None):
        return self.settings.get(key, default)

    def register_tool(self, name, **_):
        self.tools.append(name)

    def register_hook(self, name, cb):
        assert name not in self.hooks
        self.hooks[name] = cb


class UnloadCtx(FakeCtx):
    """Current Hermes PluginContext: has `on_unload(callback)`."""

    def __init__(self, *a, **k):
        super().__init__(*a, **k)
        self.unloads: list = []

    def on_unload(self, cb):
        assert callable(cb)
        self.unloads.append(cb)


class BrokenUnloadCtx(FakeCtx):
    def on_unload(self, cb):
        raise RuntimeError("host refuses")


@pytest.fixture
def reg_env(monkeypatch, idir):
    monkeypatch.setenv("HUB_WORK_ISLAND_DIR", str(idir))
    exits = []
    import atexit
    monkeypatch.setattr(atexit, "register", lambda fn, *a, **k: exits.append(fn))
    monkeypatch.setattr(atexit, "unregister", lambda fn: exits.remove(fn) if fn in exits else None)
    return exits


ISLAND_HOOKS = {"on_human_input_request", "on_human_input_resolved"}
WORK_HOOKS = {"pre_llm_call", "pre_tool_call", "post_tool_call"}


def test_register_default_tools_and_five_hooks(reg_env, idir):
    ctx = FakeCtx()
    plugin.register(ctx)
    # default = work + opencode (22); plugin.TOOLS also lists the personal cx_* (12)
    assert len(ctx.tools) == 22 and len(plugin.TOOLS) == 34
    assert not any(t.startswith("cx_") for t in ctx.tools)
    assert set(ctx.hooks) == WORK_HOOKS | ISLAND_HOOKS
    assert len(reg_env) == 1
    ctx.hooks["on_human_input_request"](**payload(rid(1)))
    path = idir / f"default-{os.getpid()}.json"
    assert read(path)["waiting"][0]["request_id"] == rid(1)
    ctx.hooks["on_human_input_resolved"](**payload(rid(1)), outcome="approved")
    assert not path.exists()


def test_unload_unregisters_atexit_and_keeps_file(reg_env, idir):
    """A1: each reload must not leave one more atexit handler; the file stays for the next Island."""
    ctx = UnloadCtx()
    plugin.register(ctx)
    assert len(reg_env) == 1 and len(ctx.unloads) == 1
    ctx.hooks["on_human_input_request"](**payload(rid(1)))
    path = idir / f"default-{os.getpid()}.json"
    for cb in ctx.unloads:
        cb()
    assert reg_env == []
    assert read(path)["waiting"][0]["request_id"] == rid(1)  # adopted by the next instance
    ctx2 = UnloadCtx()
    plugin.register(ctx2)
    assert len(reg_env) == 1
    ctx2.hooks["on_human_input_resolved"](request_id=rid(1), outcome="approved")
    assert not path.exists()


def test_reloads_do_not_accumulate_atexit_handlers(reg_env):
    for _ in range(5):
        ctx = UnloadCtx()
        plugin.register(ctx)
        for cb in ctx.unloads:
            cb()
    assert reg_env == []


_ATEXIT_CHILD = r'''
import importlib.util, sys
plugin_dir, unload = sys.argv[1], sys.argv[2] == "1"
spec = importlib.util.spec_from_file_location(
    "hw_child", plugin_dir + "/__init__.py", submodule_search_locations=[plugin_dir])
mod = importlib.util.module_from_spec(spec)
sys.modules["hw_child"] = mod
spec.loader.exec_module(mod)


class Ctx:
    profile_name = "default"

    def __init__(self):
        self.hooks, self.unloads = {}, []

    def get_config(self, key, default=None):
        return {"island_only": True}.get(key, default)

    def register_tool(self, *a, **k):
        pass

    def register_hook(self, name, cb):
        self.hooks[name] = cb

    def on_unload(self, cb):
        self.unloads.append(cb)


ctx = Ctx()
mod.register(ctx)
ctx.hooks["on_human_input_request"](kind="approval", request_id="ab" * 16,
                                     session_id="20261217_143900_ab12cd", platform="cli")
if unload:
    for cb in ctx.unloads:
        cb()
'''


@pytest.mark.parametrize("unload, file_left", [(False, False), (True, True)])
def test_real_atexit_unregister_on_unload(tmp_path, unload, file_left):
    """Real interpreter exit: without unload the atexit cleanup deletes the file; after unload it
    must not run (the handler was unregistered). Behavioural on purpose: `atexit._ncallbacks()`
    only shrinks on unregister from Python 3.14, so counting handlers fails on 3.11-3.13."""
    idir = tmp_path / "island"
    env = {**os.environ, "HUB_WORK_ISLAND_DIR": str(idir)}
    subprocess.run([sys.executable, "-c", _ATEXIT_CHILD, str(PLUGIN_DIR), "1" if unload else "0"],
                   env=env, check=True, timeout=30)
    assert bool(list(idir.glob("default-*.json"))) is file_left


@pytest.mark.parametrize("ctx_cls", [FakeCtx, BrokenUnloadCtx])
def test_host_without_on_unload_still_registers_island(reg_env, ctx_cls):
    ctx = ctx_cls()
    plugin.register(ctx)
    assert set(ctx.hooks) == WORK_HOOKS | ISLAND_HOOKS and len(reg_env) == 1


def test_register_island_only(reg_env, idir):
    ctx = FakeCtx({"island_only": True}, profile="coder")
    plugin.register(ctx)
    assert ctx.tools == []
    assert set(ctx.hooks) == ISLAND_HOOKS
    ctx.hooks["on_human_input_request"](**payload(rid(1), kind="sudo"))
    assert read(idir / f"coder-{os.getpid()}.json")["profile"] == "coder"


def test_register_island_false_has_no_island_hooks(reg_env):
    ctx = FakeCtx({"island": False})
    plugin.register(ctx)
    assert len(ctx.tools) == 22 and set(ctx.hooks) == WORK_HOOKS
    assert reg_env == []


def test_register_island_false_and_island_only_registers_nothing(reg_env):
    ctx = FakeCtx({"island": False, "island_only": True})
    plugin.register(ctx)
    assert ctx.tools == [] and ctx.hooks == {} and reg_env == []


@pytest.mark.parametrize("value,expected", [("false", False), ("off", False), (0, False),
                                            ("true", True), (1, True), (None, True), ("junk", True)])
def test_island_setting_parsing(reg_env, value, expected):
    ctx = FakeCtx({"island": value, "island_only": True})
    plugin.register(ctx)
    assert (set(ctx.hooks) == ISLAND_HOOKS) is expected


def test_register_prunes_dead_files(reg_env, idir):
    dead = _dead_pid()
    gone = _write_foreign(idir, f"default-{dead}.json", dead, 1)
    plugin.register(FakeCtx())
    assert not gone.exists()


def test_island_failure_never_breaks_tools(reg_env, monkeypatch):
    def boom(*a, **k):
        raise RuntimeError("island broken")

    monkeypatch.setattr(island, "Island", boom)
    ctx = FakeCtx()
    plugin.register(ctx)
    assert len(ctx.tools) == 22 and set(ctx.hooks) == WORK_HOOKS


def test_manifest_lists_hooks_and_tools():
    yaml = pytest.importorskip("yaml")
    m = yaml.safe_load((PLUGIN_DIR / "plugin.yaml").read_text())
    assert set(m["provides_hooks"]) == WORK_HOOKS | ISLAND_HOOKS
    assert set(m["provides_tools"]) == {t[0] for t in plugin.TOOLS}
    assert m["config_schema"]["island"]["default"] is True
    assert m["config_schema"]["island_only"]["default"] is False
