"""codex module (phase 3b): cx_* tools, the codex.live renderer, the personal-profile goldens and the
leak invariants between the personal and the work profiles (docs/architecture.md §4.6, §8.2).

- Goldens `registrations.personal.json` / `context.personal.json`: profile `personal` with the sample
  registry (`[codex, island]`) and settings `fallback_modules: [island]`; context scenarios differ only
  in the inline `codex.live` data of `personal.json`.
- Tool tests run the real HTTP client against a local fake hub (stdlib http.server) and record
  method, path, headers and body of every request.
"""
from __future__ import annotations

import json
import shutil
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

import test_goldens as g
import test_registry as r
from test_goldens import env  # noqa: F401  (fixture: island dir + atexit sandbox)

PERSONAL_SETTINGS = {"fallback_modules": ["island"]}
CX = ["cx_status", "cx_threads", "cx_new", "cx_prompt", "cx_wait", "cx_messages", "cx_approvals", "cx_reply",
      "cx_interrupt", "cx_diff", "cx_focus", "cx_usage"]
T1 = "019b0000-0000-7000-8000-000000000001"
T2 = "019c0000-0000-7000-8000-000000000002"
NOW = g.NOW


def _live(data, data_at=NOW - 5, mode="always"):
    """prepare(): put inline codex.live data into personal.json (as the hub publisher would)."""
    def prep(d: Path):
        f = d / "personal.json"
        v = json.loads(f.read_text())
        for p in v["pieces"]:
            if p["id"] == "codex.live":
                p["mode"] = mode
                if data is not None:
                    p["data"] = data
                    p["data_at"] = data_at
        f.write_text(json.dumps(v))
    return prep


def _ap(rid, thread=T1, name="refactor parser", kind="file_change", age=40):
    return {"rid": rid, "thread": thread, "name": name, "kind": kind, "age_s": age}


def _run(thread=T2, name="tests", age=300):
    return {"thread": thread, "name": name, "age_s": age}


CONN = "connected"
LIVE_SCENARIOS = {
    # hub published nothing live (no data key) → tools line only
    "no_data": None,
    # connected, nothing pending/running (empty lists) → tools line only
    "idle": {"state": CONN, "approvals": [], "running": []},
    # the §4.3 example
    "approval_and_running": {"state": CONN, "approvals": [_ap("17")], "running": [_run()]},
    "running_only": {"state": CONN, "approvals": [], "running": [_run(name=None, age=3700)]},
    # 4 approvals + 2 running: 3 listed, then "+1 más", running only counted
    "many": {"state": CONN, "approvals": [_ap(str(i), age=10 * i, kind="command") for i in range(1, 5)],
             "running": [_run(), _run(thread=T1, name="ñ" * 60, age=90000)]},
    # long/multi-line names and unknown fields are cut/ignored; bad ids are skipped
    "untrusted_fields": {"state": CONN, "approvals": [
        _ap("r-1", name="línea uno\nlínea dos " + "x" * 80) | {"command": "rm -rf /", "cwd": "C:\\secret"},
        _ap("bad id!", name="skip me"), _ap("2", thread="../etc", name="skip too")], "running": []},
    # PC offline: the hub sends empty lists
    "pc_offline": {"state": "pc_offline", "approvals": [], "running": []},
}


def _setup_personal(root, monkeypatch, prepare=None, settings=None, condition="registry"):
    return r._setup(root, monkeypatch, dict(PERSONAL_SETTINGS if settings is None else settings),
                    profile="personal", condition=condition, prepare=prepare)


def _render_at(ctx, monkeypatch, now=NOW):
    import time
    with monkeypatch.context() as m:
        m.setattr(time, "time", lambda: now)
        return ctx.hooks["pre_llm_call"](session_id="s", user_message="hola", conversation_history=[],
                                         is_first_turn=False, model="m", platform="cli")


# ---- goldens ---------------------------------------------------------------------------------------

def test_personal_registrations_golden(env, monkeypatch):
    _, ctx, _ = _setup_personal(env, monkeypatch)
    g._check("registrations.personal.json", ctx.events)
    assert r._tools(ctx) == set(CX)
    assert set(ctx.hooks) == {"pre_llm_call", "on_human_input_request", "on_human_input_resolved"}
    tools = [e["tool"]["name"] for e in ctx.events if "tool" in e]
    assert tools == CX  # catalog order, nothing else


def test_personal_context_golden(env, monkeypatch):
    out = {}
    for name, data in LIVE_SCENARIOS.items():
        _, ctx, _ = _setup_personal(env / name, monkeypatch, prepare=_live(data))
        out[name] = _render_at(ctx, monkeypatch)
    # stale data (older than max_age_s = 90) is dropped even with items in it
    _, ctx, _ = _setup_personal(env / "stale", monkeypatch,
                                prepare=_live(LIVE_SCENARIOS["approval_and_running"], data_at=NOW - 91))
    out["stale"] = _render_at(ctx, monkeypatch)
    # mode never: the hub writes no data; even with data the piece is not planned
    _, ctx, _ = _setup_personal(env / "never", monkeypatch,
                                prepare=_live(LIVE_SCENARIOS["approval_and_running"], mode="never"))
    out["never"] = _render_at(ctx, monkeypatch)
    g._check("context.personal.json", out)
    tools_only = out["idle"]
    assert tools_only["context"].startswith("[hub-work] Tools (deferred; call directly with tool_call")
    assert "\n" not in tools_only["context"]
    for k in ("no_data", "idle", "pc_offline", "stale", "never"):
        assert out[k] == tools_only, k
    line = out["approval_and_running"]["context"].split("\n")[0]
    assert line == ("[hub-work] Codex: 1 aprobación pendiente — file_change en «refactor parser» (" + T1 +
                    ", solicitud 17, hace 45 s); 1 turno en curso — «tests» (" + T2 + ", hace 5 min). "
                    "Raul responde en la app o el hub; tú solo aceptas (cx_reply accept, raul_approved=true) "
                    "con su OK explícito para esa solicitud.")
    assert len(line) <= 700
    many = out["many"]["context"].split("\n")[0]
    assert "4 aprobaciones pendientes" in many and ", +1 más; 2 turnos en curso." in many and len(many) <= 700
    u = out["untrusted_fields"]["context"]
    assert "rm -rf" not in u and "secret" not in u and "skip" not in u and "línea uno línea dos" in u
    for text in (x["context"] for x in out.values()):
        assert "Active project" not in text and "Firma WSL" not in text and "hw_status" not in text
        assert "oc_status" not in text


def test_renderer_humanizes_ages_and_cuts_names(env, monkeypatch):
    mod, _ = r._pkg(env, monkeypatch)
    c = mod.modules.codex.context
    assert [c.ago(s) for s in (0, 59, 60, 3599, 3600, 86399, 86400 * 3)] == \
           ["hace 0 s", "hace 59 s", "hace 1 min", "hace 59 min", "hace 1 h", "hace 23 h", "hace 3 d"]
    n = c.short_name("ñ" * 41)
    assert len(n) == 40 and n.endswith("…")
    assert c.short_name("a\tb\r\nc") == "a b c"
    assert c.short_name(None) == ""
    # data_at drift is added to each age
    inp = mod.core.tools.PieceInput(now=NOW, state_dir=Path("."), data={"approvals": [], "running": [_run(age=50)]},
                                    data_at=NOW - 20)
    assert "hace 1 min" in c.render_live(inp)
    assert c.render_live(mod.core.tools.PieceInput(now=NOW, state_dir=Path("."), data="garbage")) is None


# ---- leak invariants ---------------------------------------------------------------------------------

def test_personal_never_gets_work_even_if_its_file_lists_work_pieces_later(env, monkeypatch):
    _, ctx, st = _setup_personal(env, monkeypatch)
    f = st / "context" / "personal.json"
    v = json.loads(f.read_text())
    v["modules"] = ["work", "opencode", "codex", "island"]
    v["pieces"] += [{"id": p, "mode": "always"} for p in ("work.active", "work.signing", "work.tools",
                                                           "opencode.tools")]
    f.write_text(json.dumps(v))
    text = _render_at(ctx, monkeypatch)["context"]
    assert "Active project" not in text and "Firma WSL" not in text and "hw_" not in text and "oc_" not in text
    assert "pre_tool_call" not in ctx.hooks and "post_tool_call" not in ctx.hooks


@pytest.mark.parametrize("profile", ["default", "reviewer"])
def test_work_profiles_never_get_cx(env, monkeypatch, profile):
    # (a) a foreign file in the work profile's place (profile field "personal") → seed, no codex
    def foreign(d):
        shutil.copy(d / "personal.json", d / f"{profile}.json")
    _, ctx, _ = r._setup(env / "a", monkeypatch, profile=profile, prepare=foreign)
    assert r._text(ctx.events) == r._golden("registrations.default.json")
    # (b) its own file later lists codex + live data → never rendered (codex not loaded)
    _, ctx, st = r._setup(env / "b", monkeypatch, profile=profile)
    before = g._render(ctx, monkeypatch)
    f = st / "context" / f"{profile}.json"
    v = json.loads(f.read_text())
    v["modules"].append("codex")
    v["pieces"] += [{"id": "codex.live", "mode": "always", "data_at": NOW - 1,
                     "data": LIVE_SCENARIOS["approval_and_running"]}, {"id": "codex.tools", "mode": "always"}]
    f.write_text(json.dumps(v))
    after = g._render(ctx, monkeypatch)
    assert after == before
    assert "cx_" not in after["context"] and "Codex" not in after["context"]
    assert not any(t.startswith("cx_") for t in r._tools(ctx))


def test_personal_fallback_when_the_registry_is_unreadable(env, monkeypatch):
    _, ctx, _ = _setup_personal(env, monkeypatch, condition="missing")
    assert r._tools(ctx) == set() and "pre_llm_call" not in ctx.hooks
    # [codex, island] as fallback = cx_* only, never work
    _, ctx, _ = _setup_personal(env / "b", monkeypatch, settings={"fallback_modules": ["codex", "island"]},
                                condition="missing")
    assert r._tools(ctx) == set(CX)


# ---- tools against a fake hub --------------------------------------------------------------------------

class _Hub:
    def __init__(self):
        self.requests = []
        self.reply = {"ok": 1}
        hub = self

        class H(BaseHTTPRequestHandler):
            def _do(self):
                n = int(self.headers.get("content-length") or 0)
                body = self.rfile.read(n) if n else b""
                hub.requests.append({"method": self.command, "path": self.path,
                                     "action": self.headers.get("x-hub-action"),
                                     "body": json.loads(body) if body else None})
                out = json.dumps(hub.reply).encode()
                self.send_response(200)
                self.send_header("content-type", "application/json")
                self.send_header("content-length", str(len(out)))
                self.end_headers()
                self.wfile.write(out)

            do_GET = do_POST = _do

            def log_message(self, *a):
                pass

        self.srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.srv.server_address[1]}"


@pytest.fixture
def hub(env, monkeypatch):
    h = _Hub()
    mod, _ = r._pkg(env, monkeypatch)
    monkeypatch.setattr(mod.core.http, "API", h.url)
    tools = {t.name: t.handler for t in mod.modules.codex.TOOLS}
    yield h, tools, mod
    h.srv.shutdown()


def _call(tools, tool, **params):
    return json.loads(tools[tool](params))


def test_cx_reply_accept_needs_raul_approved(hub):
    h, tools, _ = hub
    for extra in ({}, {"raul_approved": False}, {"raul_approved": "true"}):
        out = _call(tools, "cx_reply", request="17", decision="accept", **extra)
        assert out["ok"] is False and "OK explícito" in out["error"] and "raul_approved=true" in out["error"]
    assert h.requests == []  # never reached the hub
    out = _call(tools, "cx_reply", request="17", decision="accept", raul_approved=True)
    assert out["ok"] is True
    assert h.requests == [{"method": "POST", "path": "/api/codex/approvals/17/reply", "action": "1",
                           "body": {"decision": "accept"}}]


@pytest.mark.parametrize("decision", ["decline", "cancel"])
def test_cx_reply_decline_and_cancel_never_send_the_header(hub, decision):
    h, tools, _ = hub
    _call(tools, "cx_reply", request="req:7", decision=decision, raul_approved=True)
    assert h.requests == [{"method": "POST", "path": "/api/codex/approvals/req%3A7/reply", "action": None,
                           "body": {"decision": decision}}]


@pytest.mark.parametrize("params", [
    {"request": "17", "decision": "acceptForSession", "raul_approved": True},
    {"request": "17", "decision": "always"},
    {"request": "../17", "decision": "decline"},
    {"request": "x" * 81, "decision": "decline"},
    {"request": 17, "decision": "decline"},
])
def test_cx_reply_rejects_bad_input_locally(hub, params):
    h, tools, _ = hub
    assert _call(tools, "cx_reply", **params)["ok"] is False
    assert h.requests == []


def test_cx_reply_schema_offers_no_accept_for_session(hub):
    _, _, mod = hub
    t = {t.name: t for t in mod.modules.codex.TOOLS}["cx_reply"]
    assert t.props["decision"]["enum"] == ["accept", "decline", "cancel"]
    assert t.required == ["request", "decision"]


@pytest.mark.parametrize("sandbox", ["danger-full-access", "dangerFullAccess", ""])
def test_cx_new_rejects_other_sandboxes(hub, sandbox):
    h, tools, mod = hub
    out = _call(tools, "cx_new", prompt="hola", project="demo", sandbox=sandbox)
    assert out["ok"] is False and "danger-full-access" in out["error"]
    assert h.requests == []
    t = {t.name: t for t in mod.modules.codex.TOOLS}["cx_new"]
    assert t.props["sandbox"]["enum"] == ["workspace-write", "read-only"]


def test_cx_new_body_wait_and_required_target(hub):
    h, tools, _ = hub
    assert _call(tools, "cx_new", prompt="hola")["ok"] is False  # no project/cwd
    assert _call(tools, "cx_new", prompt="  ", project="demo")["ok"] is False
    assert h.requests == []
    _call(tools, "cx_new", prompt="hola", project="demo", name="tests", sandbox="read-only", wait=True, timeout=9999)
    _call(tools, "cx_new", prompt="hola", cwd="C:\\p", model="gpt-x", effort="high")
    assert h.requests == [
        {"method": "POST", "path": "/api/codex/threads", "action": None,
         "body": {"prompt": "hola", "project": "demo", "name": "tests", "sandbox": "read-only", "wait": True,
                  "timeout": 600}},
        {"method": "POST", "path": "/api/codex/threads", "action": None,
         "body": {"prompt": "hola", "cwd": "C:\\p", "model": "gpt-x", "effort": "high"}},
    ]


def test_thread_tools_paths_and_id_validation(hub):
    h, tools, _ = hub
    for name, extra in (("cx_prompt", {"text": "x"}), ("cx_wait", {}), ("cx_messages", {}), ("cx_interrupt", {}),
                        ("cx_diff", {}), ("cx_focus", {})):
        for bad in ("../x", "019b; rm", "abc", 5, None):
            assert _call(tools, name, thread=bad, **extra)["ok"] is False, (name, bad)
    assert h.requests == []
    _call(tools, "cx_prompt", thread=T1, text="sigue", steer=True)
    _call(tools, "cx_prompt", thread=T1, text="otra", wait=True)
    _call(tools, "cx_wait", thread=T1)
    _call(tools, "cx_messages", thread=T1, n=5)
    _call(tools, "cx_interrupt", thread=T1)
    _call(tools, "cx_diff", thread=T1)
    _call(tools, "cx_focus", thread=T1)
    _call(tools, "cx_status")
    _call(tools, "cx_threads", project="demo", limit=5)
    _call(tools, "cx_approvals")
    _call(tools, "cx_usage")
    got = [(q["method"], q["path"], q["action"], q["body"]) for q in h.requests]
    assert got == [
        ("POST", f"/api/codex/threads/{T1}/prompt", None, {"text": "sigue", "steer": True}),
        ("POST", f"/api/codex/threads/{T1}/prompt", None, {"text": "otra", "wait": True, "timeout": 120}),
        ("POST", f"/api/codex/threads/{T1}/wait?timeout=120", None, None),
        ("GET", f"/api/codex/threads/{T1}/messages?n=5", None, None),
        ("POST", f"/api/codex/threads/{T1}/interrupt", None, {}),
        ("GET", f"/api/codex/threads/{T1}/diff", None, None),
        ("POST", f"/api/codex/threads/{T1}/focus", "1", None),  # UI action Raul asked for
        ("GET", "/api/codex/status", None, None),
        ("GET", "/api/codex/threads?project=demo&limit=5", None, None),
        ("GET", "/api/codex/approvals", None, None),
        ("GET", "/api/codex/usage", None, None),
    ]
    # only focus and an approved accept ever carry the human-action header
    assert [q["path"] for q in h.requests if q["action"]] == [f"/api/codex/threads/{T1}/focus"]


def test_cx_diff_is_truncated(hub):
    h, tools, _ = hub
    h.reply = {"diff": "x" * 50000}
    assert len(tools["cx_diff"]({"thread": T1})) == 30000


def test_hub_down_is_reported_not_raised(env, monkeypatch):
    mod, _ = r._pkg(env, monkeypatch)  # HUB_WORK_API = closed port
    out = json.loads({t.name: t.handler for t in mod.modules.codex.TOOLS}["cx_status"]({}))
    assert out["ok"] is False and "unreachable" in out["error"]


def test_dryrun_personal_profile(env, monkeypatch):
    import subprocess
    import sys
    st = g._state_dir(env, {})
    r._context(st, "registry")
    _live(LIVE_SCENARIOS["approval_and_running"])(st / "context")
    run = subprocess.run(
        [sys.executable, str(r.DRYRUN), "--profile", "personal", "--plugin-dir", str(g.PLUGIN_DIR), "--state-dir",
         str(st), "--settings", json.dumps(PERSONAL_SETTINGS), "--now", str(NOW)],
        capture_output=True, text=True, timeout=60)
    assert run.returncode == 0, run.stderr
    out = json.loads(run.stdout)
    assert out["tools"] == CX
    assert out["hooks"] == ["pre_llm_call", "on_human_input_request", "on_human_input_resolved"]
    golden = json.loads((g.GOLDENS / "context.personal.json").read_text())
    assert out["context"] == golden["approval_and_running"]["context"]
