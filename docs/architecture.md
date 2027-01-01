# hub-work architecture: modules and profiles

Status: phase 3a steps S0–S7 and phase 3b (codex module, §8.2) implemented (see §8.1/§8.2
implementation notes for where the code differs from the sketches); phase 4 is **designed** in §8.3
with decisions D9–D22 closed (§9.2); everything else is **design**. Line references point at the code as
of commit `db61ae4`.

**Contents:**
1. Current state: features × layers, platform vs modules, coupling hot spots
2. Target: module contract per layer (Rust, web, Hermes plugin) + "add a module" checklist
3. Profile registry (data model, storage, API, validation, seeding)
4. Context pipeline (pieces, rendering, delivery with zero network per turn)
5. Tool registration per profile (reloads, failure policy, legacy settings)
6. Island / overview contributions
7. Web sections contract
8. Migration plan (phase 3a steps, 3b, phase 4 design §8.3), risks, rollbacks
9. Decisions (3a/3b and phase 4 closed)

Glossary:

| Term | Meaning |
|---|---|
| **Platform** | Shared infrastructure every module uses: config load + hot reload, state dir, exec (local/ssh), Host guard, `X-Hub-Action` guard, static web, homelab proxy, profile registry, context publisher, overview aggregator. |
| **Module** | One feature that can span every layer (Rust core, server routes, web module, plugin tools, context pieces, island). It has a stable id (`work`, `opencode`, `codex`, `island`, ...). |
| **Profile** | A Hermes profile (`ctx.profile_name`). The hub-work plugin is loaded once per profile in the multiplexed gateway. Work profiles: `default`, `reviewer`. Personal profiles: e.g. `<personal>` (Codex). |
| **Context piece** | One named line of text injected by `pre_llm_call` (e.g. `work.active`, `codex.live`). Toggled per profile. |

---

## 1. Current state

### 1.1 Features × layers

`—` = the feature has nothing in that layer.

| Feature | Core (`crates/hub-core/src`) | Server routes (`crates/hub-server/src`) | Web (`web/src/modules`) | Plugin tools | Plugin context / hooks | Island / overview |
|---|---|---|---|---|---|---|
| Projects, worktrees, active project | `hub.rs` (Hub, create/use/rm/sync/adopt, `active.json`, `active_project.json`), `state.rs`, `git.rs`, `model.rs` | `main.rs:1020-1047` (`/api/projects/*`, `/api/active*`) | `work/` (WorkModule, WorktreeCard), `lib/project.tsx` (switcher), root `api.ts` | `hw_status/use/new/sync/rm/open_pc` | `active_context_text` reads `active.json` + `active_project.json` + `hub.db` labels (`__init__.py:57-117`) | — |
| Dev servers, update, "Abrir en PC" | `hub.rs:1013-1205` | `main.rs:192-238` | `work/WorktreeCard.tsx` | `hw_open_pc` | — | — |
| Validation + heavy-job queue | `hub.rs:1207-1420` (ValidateJob, queue) | `main.rs:240-296` (`spawn_job`, `schedule`), scheduler task `main.rs:1174-1180` | `work/WorktreeCard.tsx` | `hw_validate`, `hw_report` | — | — |
| Change sets + "Promover a WSL" | `hub.rs:715-1011` | `main.rs:424-467` | `work/WorktreeCard.tsx` | `hw_capture/changeset/promote` | — | — |
| "Actualizar main" (human-only) | `base.rs` (`impl Hub` at `:473`) | `main.rs:483-535` | `work/BaseMain.tsx` | — (by design) | — | — |
| Unlock signing / SSH (human-only) | `unlock.rs` (`impl Hub` at `:490`) | `main.rs:537-628`; probe task `main.rs:1197-1206` writes `unlock_status.json` (`main.rs:546`) | `unlock/Unlock.tsx` (chip in shell `Layout.tsx:21`, bar in WorkModule) | — (by design) | `unlock_context_text` reads `unlock_status.json` (`__init__.py:125-168`) | — |
| Activity monitor | `activity.rs`, `monitor.rs` (`impl Hub` at `:330`) | `main.rs:298-420`; scanner task `main.rs:1181-1196`; statics `mon()` `main.rs:311` | `activity/` (module + shell chip `Layout.tsx:22`) | `hw_activity` | `pre/post_tool_call` on `terminal` (`__init__.py:245-295`) | — |
| AI labels | `ai.rs` | `main.rs:677-775` (label routes + `ai_worker` thread `main.rs:1207-1211`, static `AI_WAKE` `:701`) | `work/WorktreeCard.tsx` | — | "About this branch" inside `work.active` | — |
| Zellij | `zellij.rs`, `hub.rs:1470-1578`; wasm crate `crates/zellij-hub` (outside the workspace) | `main.rs:134-149, 630-675` | — | — | — | — |
| Onboarding | `onboard.rs` | — (CLI only: `hw project add/rm/guard`) | — | — | — | — |
| OpenCode | `opencode.rs` (`impl Hub` at `:1104`, `OverviewCache`) | `main.rs:777-1010`, static `ov()` `:984` | `opencode/` | `oc_*` (10) | listed in the tools line | `GET /api/opencode/overview` → homelab-hub `island_sources.py` (`fetch_oc_overview`) |
| Codex (personal) | `codex.rs` (config, `Live`, normalization) | `codex.rs` (own `Codex` handle, supervisor task, `router<S>()` at `:1468`) | — (phase 4) | `cx_*` (12, 3b) | `codex.live` + `codex.tools` (3b) | `GET /api/codex/overview` exists; **not consumed yet** by homelab-hub |
| Pizarra | `pizarra.rs` | `pizarra.rs` (`router()` at `:129`, needs `Shared`) | `pizarra/` | — (agent-agnostic by design) | — | — |
| Homelab proxy | — | `proxy.rs` (`/api/homelab/*`) | `system/` (Sistema, Servicios) | — | — | — |
| Island "agent waiting" | — | — | — | — | `island.py` hooks `on_human_input_request/resolved` → `<hermes root>/cache/island/<profile>-<pid>.json` | read by homelab-hub `/api/island` |
| Host guard, `X-Hub-Action` | `hosts.rs` | `host.rs` (layer applied last, `main.rs:1095`), `require_action` `main.rs:473` | — | — | — | — |
| Codex bridge (PC side) | — | — | — | — | — | `deploy/windows/codex-bridge/` (PowerShell supervisor) |

### 1.2 Platform vs feature modules

```
                 ┌──────────────────────────── platform ────────────────────────────┐
                 │ config load + hot reload · state dir / hub.db · exec local|ssh    │
                 │ Host guard · X-Hub-Action · static web · homelab proxy            │
                 │ (new) profile registry · context publisher · overview aggregator │
                 └───────────────────────────────────────────────────────────────────┘
   modules:  work  ·  opencode  ·  codex  ·  pizarra  ·  zellij  ·  system  ·  island
             (work = worktrees + validation + change sets + base + unlock + activity + AI labels)
```

`work` stays one module for profile purposes: its sub-features share the `Hub`
object and the active worktree, and Raul's profile sets name it as one unit. `opencode`
depends on `work` (default target = active worktree). `island` is plugin-only.
`pizarra`, `zellij`, `system` have no agent-facing parts (no tools, no pieces), so
they are never toggled per profile.

### 1.3 Coupling that blocks modularity

| # | Where | Problem |
|---|---|---|
| C1 | `main.rs:1017` `router(hub, hosts, cx)` + `main.rs:1018-1096` | One router fn holds 51 `.route` calls of every feature (+ pizarra/codex/proxy merges); its signature grows per stateful feature (`cx` was added for Codex). The host test calls it too (`host.rs:188`). |
| C2 | `main.rs:1108-1220` | `main()` hand-starts every background task (reload loop, scheduler, scanner, unlock probe, AI worker, Codex supervisor). |
| C3 | `main.rs:1159-1166` | Reload loop pushes config to each consumer by hand (`hosts.set`, `cx.set_cfg`, `hub.cfg = c`). |
| C4 | `main.rs:311, 540, 701, 984` | Feature state as process statics in `main.rs` (`mon`, `unlock_cache`, `AI_WAKE`, `ov`). |
| C5 | `hub.rs:13-17` + `impl Hub` in `opencode.rs:1104`, `unlock.rs:490`, `base.rs:473`, `monitor.rs:330` | `Hub` is a god object: every feature hangs methods on it; `type Shared = Arc<Mutex<Hub>>` (`main.rs:30`) is the state of every route. |
| C6 | `hub-server/src/pizarra.rs:26-33` | Pizarra takes the work Mutex just to clone its config — it waits behind work handlers that hold the lock across ssh. |
| C7 | `config.rs:8-55` (`deny_unknown_fields`) + `config.rs:324-329` | Every module's section is a typed field + a validate line in the core `Config`. `hw` parses the same struct (`hub-cli/src/main.rs:466`), so a new section needs both binaries rebuilt. |
| C8 | `__init__.py:398-428, 534` | One flat `TOOLS` list; `OC_TOOLS` is appended into it. |
| C9 | `__init__.py:298-311` | `_pre_llm_call` hardcodes the three lines (active, unlock, all tool signatures) for every profile. |
| C10 | `__init__.py:586-604` | `register()` has one switch (`island_only`): all `hw_*`/`oc_*` tools + context + activity hooks, or none. |
| C11 | `__init__.py:71-85` | The plugin reads `hub.db` directly (labels) — a schema dependency across processes. |
| C12 | `plugin.yaml:7-29` | Static `provides_tools` list (must stay the union of every module's tools). |
| C13 | `web/src/modules/registry.tsx:24-80`, `shell/Layout.tsx:21-22` | Flat module list, no sections; the shell hardcodes work chips (`UnlockChip`, `ActivityIndicator`) on every page. |
| C14 | `web/src/api.ts`, `web/src/lib/project.tsx` | Work-module API types and the project switcher live at the web root and are imported by `opencode/` and `activity/`. |
| C15 | homelab-hub `backend/island.py` (`SourceCache("opencode", …)`) | The island consumer polls one module endpoint by name; each new module = new consumer code (acceptable: the consumer whitelists fields on purpose). |

---

## 2. Target module architecture

```mermaid
flowchart LR
  subgraph Hub["hub-server (Rust)"]
    REG["profile registry<br/>profiles.toml"]
    PUB["context publisher"]
    OV["GET /api/overview"]
    M1["module: work"] & M2["module: opencode"] & M3["module: codex"]
  end
  subgraph Files["state/context/"]
    F1["default.json"] & F2["personal.json"] & F3["_defaults.json"]
  end
  subgraph Plugin["Hermes plugin hub-work (per profile)"]
    L["loader"] --> T["tools of enabled modules"]
    L --> C["pre_llm_call: render + assemble pieces"]
  end
  REG --> PUB
  M1 & M2 & M3 -- "context data / notify" --> PUB
  PUB --> Files
  Files -- "stat + read, no network" --> C
  Files -- "read once at load" --> L
  M2 & M3 -- "overview()" --> OV --> HH["homelab-hub /api/island → Shima"]
```

### 2.1 Rust contract (recommended: trait for behaviour + `const` descriptor for metadata)

Metadata lives in **hub-core** (so `hw`, the registry validator and tests see the
catalog without starting anything); behaviour lives in **hub-server**.

```rust
// crates/hub-core/src/modules.rs  — the catalog (pure data)
pub enum PieceSource { StateFile(&'static str), Inline, Plugin }
pub enum Mode { Always, Never }                     // v1; v2 adds rule-based modes

pub struct PieceInfo {
    pub id: &'static str,             // "<module>.<name>", e.g. "codex.live"
    pub default_mode: Mode,
    pub source: PieceSource,          // where the plugin gets the data
    pub budget: usize,                // max chars of the rendered line
    pub max_age_s: Option<u32>,       // Inline data older than this is dropped
}
pub struct ModuleInfo {
    pub id: &'static str,
    pub title: &'static str,
    pub requires: &'static [&'static str],   // e.g. opencode → ["work"]
    pub agent_facing: bool,                  // has tools/pieces/hooks → may appear in a profile
    pub config_key: Option<&'static str>,    // TOML section it owns
    pub tools: &'static [&'static str],      // tool names (catalog + validation)
    pub pieces: &'static [PieceInfo],
    pub section: &'static str,               // web section: "trabajo" | "personal" | "sistema"
}
pub const CATALOG: &[&ModuleInfo] = &[&work::INFO, &opencode::INFO, &codex::INFO, &island::INFO, ...];
```

```rust
// crates/hub-server/src/modules/mod.rs — behaviour
pub trait HubModule: Send + Sync + 'static {
    fn info(&self) -> &'static ModuleInfo;
    /// Router fragment with its state already applied (Router<()>), so main
    /// merges fragments without one shared state type (codex already does this).
    fn routes(&self) -> Router { Router::new() }
    /// Background tasks (supervisors, workers). Called once after bind.
    fn start(&self, _app: &App) {}
    /// Hot reload: called by the platform reload loop with the new config.
    fn on_config(&self, _cfg: &Config) {}
    /// Island/web overview: ids, enums, numbers, timestamps only.
    fn overview(&self) -> Option<BoxFuture<'static, anyhow::Result<Value>>> { None }
    /// Data of an `Inline` piece (None = empty → not rendered).
    fn context(&self, _piece: &str) -> Option<Value> { None }
}
/// THE registration point: one line per module, compile time.
pub fn build(app: &App) -> Vec<Arc<dyn HubModule>> {
    vec![work::module(app), opencode::module(app), codex::module(app),
         pizarra::module(app), zellij::module(app), system::module(app)]
}
```

`App` (platform handle passed to modules): `state_dir`, `hub: Shared` (work state, until
C5 is unwound), `ctx_bus: ContextBus` (`notify(module_id)` wakes the publisher),
`cfg: Arc<RwLock<Arc<Config>>>` (read-only snapshot; lets pizarra stop locking the hub).

`main()` becomes: load config → `build(app)` → `router = fold(modules, |r, m| r.merge(m.routes()))`
+ platform routes + static + Host layer last → `for m in &modules { m.start(&app) }` →
reload loop calls `m.on_config(&cfg)` for each module.

**Trait vs descriptor of fn pointers:**

| | Trait object + const `ModuleInfo` (recommended) | Plain descriptor struct (`fn` pointers) |
|---|---|---|
| Per-module state | Natural (`struct CodexModule { handle }`) | Needs a type map in `App` and downcasts |
| Optional parts | Default methods = no-ops | `Option<fn>` fields everywhere |
| Static catalog for `hw`/validation | `const INFO` in hub-core | Same |
| Cost | One `dyn` call per route build/start — negligible | None |
| Over-engineering risk | Low if the trait stays at these 6 methods | Low |

No dynamic loading, no plugin crates: a module is a folder + one line in `build()` and one
in `CATALOG`. A test asserts both lists contain the same ids.

**Config sections (fixes C7 without breaking strictness):** parse the file into a
`toml::Table`; the core takes its known keys (`wsl_host`, `projects`, `allowed_hosts`, ...,
plus today's typed sections, which stay as they are); each module claims its
`config_key` and parses/validates its own type; **leftover top-level keys are still an
error** (`unknown section [x]`). New modules store their parsed config in
`Config.modules: BTreeMap<&'static str, Arc<dyn Any + Send + Sync>>` with a typed getter.
Existing typed fields (`opencode`, `pizarra`, `codex`, `ai`, `zellij`) migrate only when touched.

**Rules for module code:** no new fields or `impl Hub` blocks (C5 is frozen, not grown);
never hold the work Mutex for module-only data; module state in the module struct, not in
statics; errors as `{error, code}` with final Spanish text (like pizarra/codex).

### 2.2 Web contract

See §7. Per module: one folder `web/src/modules/<id>/`, one entry in `registry.tsx`
with `section`, lazy `component`, optional tile `status` and shell `chips`; API client
inside the folder; cross-module imports only through `modules/<id>/public.ts`.

### 2.3 Hermes plugin contract

One plugin (`hermes-plugin/hub-work`), modules as sub-packages:

```
hub-work/
  __init__.py            # register(ctx) = loader only (~60 lines)
  plugin.yaml            # provides_tools = union of all modules' tools
  core/
    http.py              # _call(), _post_quiet()  (today __init__.py:29-42, 180-187)
    state.py             # STATE dir, json readers
    registry.py          # profile snapshot reader + fallback (§5)
    context.py           # ProfileContext: plan → render → budget → assemble (§4)
    tools.py             # Tool/Piece/Module dataclasses, signature formatter
  modules/
    __init__.py          # MODULES = (work, opencode, codex, island)   ← compile-time list
    work/__init__.py     # MODULE = Module("work", tools=HW_TOOLS, pieces=(ACTIVE, SIGNING, TOOLS), hooks={pre_tool_call, post_tool_call})
    opencode/__init__.py # MODULE = Module("opencode", tools=OC_TOOLS, pieces=(TOOLS,))
    codex/__init__.py    # phase 3b: cx_* + codex.live renderer
    island/__init__.py   # MODULE = Module("island", setup=register_island)  (wraps island.py)
```

```python
@dataclass(frozen=True)
class Tool:   name: str; handler: Callable; description: str; props: dict; required: list
@dataclass(frozen=True)
class Piece:  id: str; render: Callable[["PieceInput"], str | None]; budget: int; kind: str = "state"  # "state" | "tools"
@dataclass(frozen=True)
class Module: id: str; tools: tuple = (); pieces: tuple = (); hooks: dict = field(default_factory=dict)
              setup: Callable[[Any, str], None] | None = None   # (ctx, profile) → extra registration
```

- Renderers are pure: `PieceInput(data, data_at, now, state_dir, tools)` → one line
  starting with `[hub-work] ` or `None`. They never raise past the assembler and never
  touch the network.
- Hooks are bound per profile (the gateway loads the plugin once per profile and reuses the
  imported module: module-level state is shared across profiles).
- Anything process-wide (atexit) is undone in `ctx.on_unload` (as `island.py` does today).

### 2.4 Adding a new module (checklist)

1. **Catalog** — `crates/hub-core/src/<id>.rs` (or folder): logic + `pub const INFO: ModuleInfo`
   (id, section, requires, agent_facing, config_key, tools, pieces). Add to `CATALOG`.
2. **Config** — if it needs settings: claim `config_key`, parse + validate your type; mirror a
   sanitized example in `examples/config.toml`. Absent section = `not_configured` (200), never a crash.
3. **Server** — `crates/hub-server/src/modules/<id>.rs`: `impl HubModule` (routes with own
   state, `start`, `on_config`, optional `overview`/`context`). One line in `build()`.
   Human-only actions require `X-Hub-Action: 1` (`require_action`).
4. **Web** (if any UI) — `web/src/modules/<id>/`, entry in `registry.tsx` with `section` and
   `serverModule: "<id>"`.
5. **Plugin** (if agent-facing) — `hermes-plugin/hub-work/modules/<id>/__init__.py` exporting
   `MODULE`; add to `modules/__init__.py`; add tool names to `plugin.yaml provides_tools`.
   Every piece: renderer + budget + golden test.
6. **Island** (optional) — `overview()` returning ids/enums/numbers; consumer change in
   homelab-hub (whitelist parser) — §6.
7. **Profiles** — enable it for the profiles that need it (`PUT /api/profiles/<p>` or hand-edit
   `profiles.toml`); tell Raul a gateway + dashboard restart is needed for new tools.
8. **Tests** — catalog/build parity test passes; route test for each new path; plugin
   golden tests for every existing profile unchanged; leak test (§4.6) extended.

---

## 3. Profile registry

### 3.1 Data model

```toml
# ~/.config/hub-work/profiles.toml   (hub-owned; hand edits allowed)
version = 1
rev = 4                                  # bumped by every API write (optimistic concurrency)

[defaults]                               # any profile not listed below
modules = ["island"]

[profiles.default]
modules = ["work", "opencode", "island"]

[profiles.reviewer]
modules = ["work", "opencode", "island"]

[profiles.personal]                      # real name lives only in the private file
modules = ["codex", "island"]
[profiles.personal.pieces]
"codex.tools" = "always"
"codex.live"  = "always"                 # renderer itself skips it when nothing is pending/running
# table form reserved for v2 rules:  "work.active" = { mode = "always" }
```

| Field | Rule |
|---|---|
| `modules` | Ordered list of agent-facing module ids. Order = render order of pieces and of signatures in the tools line. |
| `pieces.<id>` | `"always"` \| `"never"`, or `{ mode = ... }`. Omitted piece = its `default_mode`. Only pieces of listed modules. |
| `defaults` | Used for profiles not listed. Same shape (no `pieces` needed). |
| Profile names | `[A-Za-z0-9_-]{1,64}`, not starting with `_` (same alphabet as the island file names). |

"Only when non-empty" is a **renderer property** (the piece returns `None`), not a mode,
so v1 needs only `always | never`. v2 (the context page) adds rule modes in the table form
(`{ mode = "when", when = "work_mode" }`); v1 parsers reject unknown keys, so a v2 file is
never silently half-applied by an old binary.

### 3.2 Storage

| Option | Hot reload | Raul hand-edits | Future web editor | Backups | Concurrency |
|---|---|---|---|---|---|
| `[profiles]` section in `config.toml` | yes (existing mtime loop) | yes | must rewrite Raul's commented config; a bad profile edit invalidates the WHOLE config reload | existing `.bak-<ts>` | hub + `hw project add` + hand edits on one file |
| **`~/.config/hub-work/profiles.toml`, hub-owned (recommended)** | yes (same loop, second file) | yes | hub writes it atomically (tmp + fsync + rename) with `toml_edit` (keeps comments), `.bak-<ms>` keeps last 10 | own backups, tiny file | single writer (hub) + `rev`/`If-Match`; a hand edit bumps mtime → reloaded |
| SQLite (`hub.db`) | needs change polling | no | trivial | inside db backups | transactional |

Recommendation: `profiles.toml`. Config stays "how the hub talks to the world" (Raul's),
profiles are "what each agent sees" (edited from the web later). Invalid file (hand edit) →
journal `profiles reload skipped (invalid): …`, old registry kept, `GET /api/profiles` shows
`load_error`. Missing file → in-memory **seed** (`defaults.modules = ["work","opencode","island"]`,
no named profiles = exactly today's behaviour for any profile that enables the plugin); the hub
never creates the file on its own — the first API write (or Raul) materializes it.

### 3.3 Seeding / migration (zero change for work profiles)

- Code seed (public repo): only `defaults = [work, opencode, island]` — identical to today's
  `register()` without settings.
- Private file written at the 3a deploy (step S8): `default` and `reviewer` listed explicitly with
  `[work, opencode, island]` and no piece overrides; the personal profile `[codex, island]`;
  `defaults = ["island"]` (unknown profiles fail closed). The personal profile does not have the
  plugin enabled yet, so 3a changes nothing for it.
- A shared fixture `contracts/profiles.seed.json` is asserted by both the Rust tests and the plugin
  tests, so the plugin's offline fallback (§5) and the hub seed can't drift.

### 3.4 API

| Method + path | Body / query | Notes |
|---|---|---|
| `GET /api/modules` | — | Catalog: id, title, section, requires, agent_facing, tools, pieces (id, default_mode, budget), `configured` (server side). |
| `GET /api/profiles` | — | `{rev, source:"file"\|"seed", load_error?, defaults, profiles:{name: resolved}}`. "Resolved" = modules + every piece with its effective mode. |
| `GET /api/profiles/{name}` | — | Resolved profile (falls back to `defaults`, `listed:false`). |
| `PUT /api/profiles/{name}` | `{modules, pieces?}`, header `If-Match: <rev>` | Human-only (`X-Hub-Action: 1`, else 400 `action_required`). 409 `rev_conflict` on stale rev. Writes file atomically, bumps `rev`, republishes context files. |
| `DELETE /api/profiles/{name}` | `If-Match` | Human-only. Profile falls back to `defaults`. |
| `PUT /api/profiles/_defaults` | same | Edits `defaults`. |

### 3.5 Validation (API writes and hand edits alike)

| Error `code` | When |
|---|---|
| `unknown_module` | id not in `CATALOG`, or not `agent_facing` (e.g. `pizarra`). |
| `module_requires` | `opencode` without `work`. |
| `unknown_piece` | piece id not in the catalog. |
| `piece_module_disabled` | piece belongs to a module not in this profile's `modules`. |
| `bad_mode` | mode not `always`/`never` (v1). |
| `bad_profile_name` | alphabet / leading `_`. |
| `duplicate_module` | id listed twice. |

---

## 4. Context pipeline

### 4.1 Pieces (catalog)

| Piece | Module | Produced by | Source | Default | Budget (chars) | Today |
|---|---|---|---|---|---|---|
| `work.active` | work | hub (`use_` writes `active.json`) | `StateFile` `active.json` + `active_project.json` (+ label, see note) | always | 800 | 633 |
| `work.signing` | work | hub unlock probe (every ≤5 min) | `StateFile` `unlock_status.json` | always | 400 | 33–260 |
| `work.tools` | work | plugin (registered `hw_*` schemas) | `Plugin` | always | 120 / tool | part of 860 |
| `opencode.tools` | opencode | plugin (`oc_*`) | `Plugin` | always | 120 / tool | part of 860 |
| `codex.tools` | codex | plugin (`cx_*`, 3b) | `Plugin` | always | 120 / tool | — |
| `codex.live` | codex | hub `Live` (pending approvals, active turns) | `Inline`, `max_age_s = 90` | always (empty → skipped) | 700 | — |

Hard cap for the whole injected context per profile: 4,000 chars (today 1,528 measured with live
state). A piece over budget is cut to its budget with `…` and logged once per process.

Note: `work.active` keeps reading labels from `hub.db` in 3a (zero change). Later the hub writes
the label into `active.json` on change and the plugin stops opening the DB (removes C11).

### 4.2 Context file (hub → plugin)

The hub's **context publisher** writes one file per listed profile plus `_defaults.json`:

```
<state>/context/<profile>.json      (dir 0700, files 0600, tmp + rename, written only when bytes change)
```

```json
{
  "v": 1,
  "profile": "personal",
  "rev": 4,
  "generated_at": 1767132000,
  "modules": ["codex", "island"],
  "pieces": [
    { "id": "codex.live",  "mode": "always", "data_at": 1767131995,
      "data": { "approvals": [{ "rid": "17", "thread": "019b…", "name": "refactor parser", "kind": "file_change", "age_s": 40 }],
                "running":   [{ "thread": "019c…", "name": "tests", "age_s": 300 }] } },
    { "id": "codex.tools", "mode": "always" }
  ]
}
```

Triggers: registry change (API write or reload) → all files; `ctx_bus.notify("codex")` from the
Codex event stream (`approval_requested/resolved`, `turn_started/completed`, connection change),
debounced 500 ms → that module's profiles; periodic refresh every 30 s (keeps `generated_at`
fresh and catches missed events). Writing only on byte change keeps disk writes near zero.

### 4.3 Plugin side (per turn, zero network)

```
pre_llm_call (bound to ProfileContext(profile, loaded_modules))
  1. stat <state>/context/<profile>.json (or _defaults.json); re-read only if mtime changed
  2. plan = file.pieces  ∩  pieces of LOADED modules  ∩  mode != never
     (file unreadable/missing/profile mismatch → last good plan → load-time plan)
  3. for piece in plan (catalog order):      # module order, then piece order
        line = renderer(PieceInput) in try/except → None on any error
        drop Inline pieces whose data_at is older than max_age_s
        cut to budget
  4. assemble: state pieces, one per line; then ONE tools line =
        "[hub-work] Tools (deferred; call directly with tool_call, no search needed): "
        + "; ".join(signatures of every tools piece, in module order)
  5. return {"context": text} or None when empty
```

Exact text format: every line starts with `[hub-work] `, a piece is exactly one line (no `\n`),
lines joined with `\n`. For `default`/`reviewer` the output is byte-identical to today's
`_pre_llm_call` (`__init__.py:308-311`): active line, signing line, tools line with `hw_*` then `oc_*`.

Proposed `codex.live` line (≤ 3 items listed, then `+N más`):

```
[hub-work] Codex: 1 aprobación pendiente — file_change en «refactor parser» (019b…, hace 1 min); 1 turno en curso — «tests» (019c…, hace 5 min). Raul responde en la app o el hub; tú solo "once" con su OK explícito (cx_reply).
```

### 4.4 Staleness and failure rules

| Situation | Behaviour |
|---|---|
| Hub down, file present | Plan keeps working (modes are config, not live data). `StateFile` pieces behave as today (signing shows "estado de hace N min" after 10 min). `Inline` pieces older than `max_age_s` are dropped — never show stale pending approvals. |
| File missing at runtime | Last good plan in memory; if none, the plan built at load time. |
| File corrupted / `profile` field ≠ `ctx.profile_name` | Ignored (last good plan); one warning per process. |
| Renderer raises | That piece is skipped; the turn continues. |
| Everything fails | `pre_llm_call` returns `None`. It never raises. |

### 4.5 Why the plugin renders (not the hub)

Today's renderers are Python (`active_context_text`, `unlock_context_text`) and must stay
byte-identical; the signing line is time-relative (`remaining_s - age`, `__init__.py:139-146`);
tool signatures come from the plugin's own schemas. The hub owns **what** is injected (plan +
inline data), the plugin owns **how** it reads. The future context page shows the plan from
`/api/profiles`; a "preview" can be added later by having the plugin write its last rendered sizes
to `<hermes root>/cache/hub-work/<profile>.rendered.json`.

### 4.6 Leak invariants (tested)

1. A piece is rendered only if its module was **loaded** for this profile at plugin load. A
   profile that never loaded `work` has no `work.*` renderer in memory — a wrong/foreign file
   cannot inject work context into a personal profile.
2. Each profile reads only its own file name; the file's `profile` field must match.
3. Unlisted profiles get `defaults` (live file: island only → no pieces, no tools).
4. Inline data is written only into files of profiles that enable that module.

---

## 5. Tool registration per profile

Hermes registers plugin tools at plugin load (`register_tool`, scoped per profile manager). The loader:

```
register(ctx):
  profile = ctx.profile_name
  s = settings: registry (default true), island_only, island, fallback_modules
  if not s.registry:                          # kill switch = today's code path
      modules = [work, opencode, island]
  else:
      snap = read <state>/context/<profile>.json (else _defaults.json)
      modules = snap.modules if readable
                else s.fallback_modules if set
                else SEED.defaults            # = [work, opencode, island]  (zero change)
  if s.island_only: modules = modules ∩ {island}      # legacy, narrowing only
  if not s.island:  modules = modules − {island}
  for m in modules: register m.tools (check_fn bound to profile), m.hooks, m.setup(ctx, profile)
  if any piece: register pre_llm_call bound to ProfileContext(profile, modules)
```

| Registry change | Effect |
|---|---|
| Piece mode changes | Live, next turn (file re-read on mtime). |
| Module removed from a profile | Pieces: live, next turn (file re-read on mtime). Tools: **need a restart** — verified in 3a (S7) that Hermes does not honour `check_fn` for this: it filters only the tool list a NEW session is built with, never `dispatch`/`tool_call`, and a live session's tools[] are frozen (see §8.1 S7 note). The plugin registers no `check_fn`. |
| Module added to a profile | Needs plugin reload = gateway + dashboard restart (tools register at load). The registry API returns `restart_required: true` whenever the module set changes (added or removed). |

**Failure policy when the registry is unreadable at load:**

| Profile kind | Behaviour | Why |
|---|---|---|
| Work (no `fallback_modules` setting) | Seed defaults = full work set (today's behaviour). | Zero change; a hub outage must not strip Raul's work tools. |
| Personal | Its `config.yaml` sets `fallback_modules: [island]` (or `[codex, island]`) → never work tools/context. | Fail closed **locally**, independent of the hub. The private profile name never needs to be in the public repo. |
| Unknown | Seed defaults (legacy) if no setting — but the live registry lists `defaults = [island]` and is normally readable. | Same as today for any profile that enables the plugin. |

**Backward compatibility of the settings (`plugin.yaml config_schema`):**

| Setting | New meaning |
|---|---|
| `island` (default true) | Veto: removes `island` from the loaded set. Unchanged semantics. |
| `island_only` (default false) | Veto: keeps only `island`. Unchanged semantics; documented as legacy (the registry expresses it as `modules = ["island"]`). |
| `registry` (new, default true) | `false` = ignore the registry, legacy code path. Rollback switch. |
| `fallback_modules` (new, list) | Modules used when the registry file is unreadable at load. |

Settings can only **narrow** what the registry grants (except `fallback_modules`, which applies
only when there is no registry).

---

## 6. Island / overview contributions

Today homelab-hub polls `GET /api/opencode/overview` (5 s cache, single flight, offline backoff,
`sides[].partial`); `GET /api/codex/overview` exists but isn't consumed.

Target:

- Each module may implement `overview()` (Rust). Payload rule: **ids, enums, numbers, timestamps
  only** — never titles, paths, prompts, commands or permission resources. The module owns its
  cache/TTL.
- Platform route `GET /api/overview` = `{ v:1, at, modules: { "<id>": { scope, ...payload } | { error, code } } }`.
  Modules are polled concurrently with a 4 s per-module deadline, so a slow WSL ssh (opencode) never
  delays codex. `scope` = the module's web section (`trabajo` / `personal` / `sistema`) so Shima can
  filter (e.g. hide personal items in a work view).
- Per-module endpoints stay (backward compatible). Phase 4 proposes keeping them and deferring the
  aggregator (§8.3.4, D16); the consumer keeps whitelisting fields per module.
- A future personal Shima integration = a hub module with `section = "personal"`, an `overview()`
  payload, optional own endpoints for Shima, and (if the agent should see it) tools/pieces in the
  plugin — no core change.
- The plugin-side island (`island.py`, agent waiting on a human) stays a plugin-only module; its file
  contract (`island-file v1`) is unchanged.

---

## 7. Web sections contract

```ts
// web/src/modules/registry.tsx
export type SectionId = "trabajo" | "personal" | "sistema";
export interface SectionDef { id: SectionId; title: string; order: number }
export const SECTIONS: SectionDef[] = [
  { id: "trabajo", title: "Trabajo", order: 1 },
  { id: "personal", title: "Personal", order: 2 },
  { id: "sistema", title: "Sistema", order: 3 },
];

export interface ModuleDef {
  id: string;                 // route: #/<id>   (unchanged)
  section: SectionId;
  title: string; subtitle: string; icon: LucideIcon; hue: string;
  component?: LazyExoticComponent<ComponentType>;   // lazy chunk per module
  status?: ComponentType;     // tile badge
  fullscreen?: boolean;
  serverModule?: string;      // hub module id → hidden unless /api/modules says configured
  chips?: { id: string; component: ComponentType; scope: "section" | "global" }[];
}
```

| Module | Section (proposal) |
|---|---|
| work, opencode, actividad | trabajo |
| codex (phase 4) | personal |
| sistema, servicios, pizarra | sistema (pizarra is agent-agnostic; Raul may move it) |

Routing implications:

- Module routes stay flat (`#/opencode?project=&sel=&session=`, `#/pizarra`): deep links from Shima,
  homelab-hub and tablet bookmarks keep working. Sections only group.
- `#/` = home with tiles grouped by section; optional `#/s/<section>` landing (reserve `s` as a
  module id).
- Nav rail/bottom bar: modules of the current module's section + a section switcher.
- Shell chips move out of `Layout.tsx`: `work` declares `UnlockChip` and `ActivityIndicator` with
  `scope: "section"` → never shown in Personal (the web analogue of §4.6).
- Visibility comes from the hub (`GET /api/modules` → compiled + configured), not from Hermes
  profiles: the web is Raul's single UI. Hermes profiles only decide what each **agent** sees.
- Work-only shared code (`web/src/api.ts`, `lib/project.tsx`) moves into `modules/work/` and is
  imported by others only via `modules/work/public.ts` (C14).

---

## 8. Migration plan

### 8.1 Phase 3a — multi-profile base (zero change for `default` / `reviewer`)

Each step is one PR-sized commit, green CI (`fmt`, `clippy -D warnings`, `cargo test`, plugin
pytest matrix), independently revertable.

| Step | Change | Tests / zero-change check | Size (est.) |
|---|---|---|---|
| **S0** Baseline goldens | Plugin tests only: build fixture state dir (`active.json`, `active_project.json`, `unlock_status.json`, tiny `hub.db` with a label) and freeze (a) exact `_pre_llm_call` text, (b) registered tool names + schemas + hooks, for settings `{}`, `{island_only:true}`, `{island:false}`. Fake ctx records registrations. | New goldens pass on current code. | 1 test file ~180 lines + 4 fixtures |
| **S1** Plugin split | `core/` + `modules/{work,opencode,island}`; `register()` builds from the static list (no registry yet). Pure move. | S0 goldens byte-identical; `test_island.py` unchanged. | ~8 files; ~650 lines moved, ~120 new; `__init__.py` → ~60 |
| **S2** Rust module trait + catalog | `hub-core/src/modules.rs` (`ModuleInfo`, `CATALOG`); `hub-server/src/modules/{mod,work,opencode,pizarra,codex,zellij,system}.rs`; routes move out of `main.rs`; `router()` folds modules; reload loop calls `on_config`. | Route test: every path in a const table (all routes of main.rs, pizarra, codex, proxy today) answers non-404 through `router()`; catalog↔`build()` parity test; existing tests (incl. `host.rs` 403 test) green. | ~7 files; ~550 moved, ~200 new |
| **S3** Config section claiming | Two-phase parse; leftover sections rejected; existing typed fields untouched. | Old config tests green; new: unknown section still rejected, claimed section parsed; `examples/config.toml` and (read-only) the live config parse to the same `Debug` output before/after. | 2 files ~150 lines |
| **S4** Profile registry core | `hub-core/src/profiles.rs`: model, parse (short + table form), validation vs `CATALOG`, seed, `toml_edit` atomic write + `.bak-<ms>` (keep 10), `rev`. Fixture `contracts/profiles.seed.json`. | Unit tests for every validation code, round-trip keeps comments, seed = fixture. | 1 file ~450 (≈200 tests) + `toml_edit` dep |
| **S5** Registry API + reload | `/api/modules`, `/api/profiles[/{name}]` GET/PUT/DELETE (`X-Hub-Action`, `If-Match`), second file in the reload loop. | 400 per validation code, 409 rev conflict, 400 without header, invalid hand edit keeps old registry, file mode 0600. | 1–2 files ~300 |
| **S6** Context publisher | `<state>/context/<profile>.json` + `_defaults.json`; triggers (registry change, `ctx_bus`, 30 s tick); write-on-change. Work/opencode pieces declared (`StateFile` / `Plugin`), no inline data yet. | Snapshot of generated files for the seed and a sample registry; no write when unchanged (mtime stable); 0700/0600. | 1 file ~250 |
| **S7** Plugin loader + context pipeline | `core/registry.py`, `core/context.py`, per-profile binding, settings `registry` / `fallback_modules`, `check_fn` gating. Verify `check_fn` with deferred tools on a scratch Hermes profile; drop it if not honoured. | S0 goldens for profiles `default` and `reviewer` byte-identical in 3 conditions: registry file present (sample), file missing, hub down. Leak tests §4.6 (foreign file, mismatched `profile`, unknown profile → island only, corrupted file → last good). Budgets enforced. Script `scripts/plugin-dryrun.py --profile <p>` prints tool list + context using a fake ctx against a given state dir. | 3 files ~300 + tests ~350 + script ~80 |
| **S8** Deploy | Release build; swap `hub-server` **and** `hw`; write the private `profiles.toml` (§3.3); restart hub. Run `plugin-dryrun.py` for `default` and `reviewer` against the live state dir **before and after** → `diff` empty. Raul restarts gateway + dashboard; one real turn per work profile: injected context identical, `hw_status` reachable via `tool_call`. | Zero-change evidence = empty diffs + real turns. | config + docs |

**Implementation notes (where 3a differs from the sketches above):**

- S0: goldens in `hermes-plugin/tests/goldens/` (7 state scenarios × 3 settings; `time.time` frozen
  while rendering); regenerate only on purpose with `HUB_WORK_GOLDEN_UPDATE=1`.
- S1: `Tool` is a `NamedTuple` (not a dataclass) so the package-level `TOOLS` keeps the historical
  tuple shape; `island.py` stays at the package root (`modules/island` wraps it). Extra
  `core/settings.py` (`flag`/`setting`). `core/registry.py` comes with S7; until then
  `core/context.py` renders every piece of the loaded modules with no budgets (zero change) and
  `pre_llm_call` is the bound method `ProfileContext.pre_llm_call` (Hermes names hook callbacks by
  `__name__`).
- S2: all `ModuleInfo` consts live in `hub-core/src/modules.rs` (`WORK`, `OPENCODE`, ...), with one
  extra field `server: bool` (false = plugin-only, `island`) used by the `build()` parity test. The
  trait has 4 methods for now (`info`, `routes`, `start`, `on_config`); `overview`/`context` arrive
  with their first caller (S6 / phase 4). `App` = `{ hub, homelab_upstream }`; `state_dir`,
  `ctx_bus` and the config snapshot are added with the publisher. `modules/{work,opencode,zellij}.rs`
  hold the handlers moved out of `main.rs` (statics `mon`, `unlock_cache`, `AI_WAKE`, `ov` moved
  as they were — C4 later); `modules/{codex,pizarra,system}.rs` wrap the existing `codex.rs`,
  `pizarra.rs`, `proxy.rs`. Route table test: 73 routes (51 ex-`main.rs`, 4 pizarra, 17 codex,
  1 proxy), probed with `TRACE` → 405 + exact `Allow` (no handler runs), plus a source count of
  `.route(` calls so a new route can't skip the table.
- S3: a claiming module sets `ModuleInfo::config_parse` (`fn(toml::Value) -> Result<ModuleCfg>`)
  next to `config_key`; results land in `Config.modules` (getter `cfg.module::<T>(id)`). Leftover
  top-level keys keep today's error (``unknown field `x` ``, from `deny_unknown_fields`), not a new
  `unknown section [x]` text. Without a claimed section present, `parse` is the old single serde
  parse byte for byte (same `Debug`, same errors with line/column); with one, the core part is
  deserialized from the remaining table (its errors lose line/column). No module claims a
  section yet — the typed `ai`/`zellij`/`opencode`/`pizarra`/`codex` fields stay (a test asserts
  each catalog `config_key` has exactly one owner). `Config`'s `Debug` is hand-written to print
  exactly the derived text (+ `modules` only when non-empty). Manual check done at S3: a throwaway
  `cfgdump` example printed `{:#?}` of `examples/config.toml`, the live config and 7 invalid files
  before and after the change — all identical (live content never committed).
- S4: `hub-core/src/profiles.rs`. Extra error code `bad_format` (structure: TOML syntax, unknown
  key, wrong type, `version` ≠ 1). Missing `[defaults]` in a file = unlisted profiles get nothing
  (fail closed); missing `version`/`rev` = 1/0. `update()` (the only writer) re-reads the file,
  checks `If-Match` against its `rev`, validates, bumps `rev`, backs up and writes; it refuses
  (`file_invalid`) while the file is broken. `Store` (hot reload + serialized writes) lives here
  too. Fixtures: `contracts/profiles.seed.json`, `contracts/profiles.sample.toml`.
- S5: routes in `hub-server/src/platform.rs` — platform, NOT a catalog module (like
  `/api/health`); 76 routes in the table. File = `profiles.toml` next to `config.toml`
  (`HUB_WORK_PROFILES` overrides). Extra codes: `action_required`, `rev_required` (400, no/invalid
  `If-Match`; quotes accepted), `rev_conflict`/`file_invalid` (409), `not_listed` (404, DELETE of an
  unlisted profile). `DELETE /api/profiles/_defaults` is a 400. A vanished file at runtime keeps
  the last good registry (+ `load_error`); only a file missing at START means seed.
- S6: `hub-server/src/publisher.rs` (std thread + `ContextBus` channel). Every trigger recomputes
  every file and writes only the changed ones, so `generated_at` = time the content last changed
  (the 30 s tick does not refresh it; inline staleness uses each piece's `data_at`). Files of
  profiles no longer listed are deleted. Registry invalid since start → the publisher never
  writes (the previous run's files stay) instead of publishing the legacy seed. Pieces carry
  `{id, mode}` (+ `data_at`, `data` for enabled `Inline` pieces only). `HubModule::context(piece)`
  returns `Inline { at, data }`; `App` gained `ctx_bus`. Snapshots `contracts/context/{seed,sample}/`
  are written by the Rust test and read by the plugin tests (`HUB_WORK_SNAPSHOT_UPDATE=1`), as is
  `contracts/catalog.json` (tools, pieces, budgets, requires).
- S7: `core/registry.py` + `core/context.py`. A profile reads `<profile>.json` when it exists,
  else `_defaults.json` — at load and per turn (so an unlisted/removed profile follows `defaults`
  live for pieces). Its own file present but invalid (bad JSON, `profile` field ≠ name) = unreadable
  → `fallback_modules` / seed at load, last good plan per turn. Profile names outside the alphabet
  never build a path. Loaded modules follow the file's order; `opencode` without `work` is dropped.
  `ctx.profile_name` is `"custom"` for a HERMES_HOME outside `~/.hermes[/profiles/<n>]`: such a
  process gets `defaults` unless `custom` is listed. Budgets: state line cut to its budget, each
  tool signature to the tools piece budget, whole text to 4,000; logged once per piece.
  `check_fn` verdict (Hermes `~/.hermes/hermes-agent` @ 4f19896848): `register_tool(..., check_fn)`
  exists (`hermes_cli/plugins_context.py:560-594`) and `ToolRegistry.get_definitions` filters on it
  with the 30 s cache (`tools/registry.py:960-975`, TTL `:211`), but `ToolRegistry.dispatch`
  never consults it (`tools/registry.py:1020-1060`), `tool_call` resolution only rejects *core*
  names missing from the session (`tools/deferral.py:243-252, 883-918`), `tool_search`/`tool_describe`
  read the session's own tool list (`tools/deferral.py:741-830`), and a live session's tools[] are
  frozen — "a still-registered tool whose check_fn merely flapped is carried forward (check_fn gates
  exposure, never invocation)" (`agent/tool_snapshot.py:225-240`). In-process probe with Hermes' own
  `ToolRegistry`: after `check_fn → False` the definition disappears but `dispatch` still ran the
  handler. Verdict: removal needs a restart (D5 (b) in practice); no `check_fn` registered.
  `scripts/plugin-dryrun.py --profile <p> [--plugin-dir D] [--state-dir D] [--settings JSON] [--now T]`
  prints tools, hooks, events and context with a fake ctx; read-only (no bytecode, temp island dir,
  closed API port) and works with the pre-split plugin too.

#### Adding a profile / editing `profiles.toml`

`~/.config/hub-work/profiles.toml` (0600, hub-owned; hand edits are reloaded within ~3 s):

```toml
version = 1
rev = 3                        # the hub bumps it on API writes; hand edits may leave it
[defaults]                     # every profile not listed below
modules = ["island"]
[profiles.default]
modules = ["work", "opencode", "island"]
[profiles.lean]                # example: work tools without the signing line
modules = ["work"]
[profiles.lean.pieces]
"work.signing" = "never"       # or { mode = "never" }
```

- From the web/API: `PUT /api/profiles/<name>` with `X-Hub-Action: 1`, `If-Match: <rev>` (from
  `GET /api/profiles`) and `{"modules": [...], "pieces": {...}}`; `_defaults` edits `[defaults]`;
  `DELETE` drops a profile back to `defaults`. Never from an agent tool (D4).
- By hand: edit, save, `curl -s localhost:8795/api/profiles` → no `load_error` (an invalid edit is
  ignored and reported there and in the journal: `profiles reload skipped (invalid)`). Each API
  write keeps a `.bak-<ms>` (last 10) to restore from.
- The profile's Hermes `config.yaml` must enable the plugin; a personal profile also sets
  `plugins.entries.hub-work.settings.fallback_modules: [island]`.
- Piece-mode changes are live next turn. Any module change (`restart_required: true`) needs a
  gateway + dashboard restart. Check with `scripts/plugin-dryrun.py --profile <name>`.

### 8.2 Phase 3b — codex module for the personal profile

- Plugin `modules/codex`: `cx_*` tools over `/api/codex/*` (`cx_reply` sends `X-Hub-Action`
  only with `raul_approved=true`, like `oc_reply`), `codex.tools` + `codex.live` renderer.
- Rust codex module: `context("codex.live")` from `Live` (pending approvals + active turns,
  names ≤ 40 chars), `ctx_bus.notify` on the Codex event stream.
- `plugin.yaml provides_tools` += `cx_*`.
- Personal profile `config.yaml`: enable `hub-work`, settings `fallback_modules: [island]` (Raul's step).
- A skill for the personal profile (cx_* usage, approval rules).
- Checks: personal tool list = `cx_*` only; context = tools line + Codex line only when non-empty;
  S0 goldens for work profiles still identical.

**Status: implemented** (branch `feat/codex-module-3b`; deploy = Raul's registry/config steps + a
gateway/dashboard restart). Implementation notes:

- Catalog (`hub-core/src/modules.rs` `CODEX`): 12 tools `cx_status, cx_threads, cx_new, cx_prompt,
  cx_wait, cx_messages, cx_approvals, cx_reply, cx_interrupt, cx_diff, cx_focus, cx_usage`; pieces
  in render order `codex.live` (Inline, budget 700, `max_age_s` 90) then `codex.tools` (Plugin) —
  state line first, tools line last, like `work`.
- Data (`hub-core` `Live::context`): `{state, approvals:[{rid, thread, name, kind, age_s}],
  running:[{thread, name, age_s}]}`. Names are one line and ≤ 40 chars (char-safe, `…`); `null`
  when the thread has none. A thread waiting on an approval is listed only under `approvals`. Not
  connected → both lists empty. The age of a running turn counts from `turn/started` (or from the
  first time the hub sees it in progress). Never prompts, cwd, commands, reasons or diffs (tested).
- `at` of the inline data: now while something is pending/running (the 30 s publisher tick keeps it
  under `max_age_s`), the connection state's `since` while both lists are empty — an idle hub
  never rewrites the file.
- Notify: `Codex::broadcast` calls `ctx_bus.notify("codex")` for `approval_requested`,
  `approval_resolved`, `turn_started`, `turn_completed` and `connection` (the publisher debounces
  500 ms). The bus is set by `modules::codex::module()` (`Codex::set_bus`).
- Renderer (`modules/codex/context.py`): ≤ 3 items in total, approvals first (`kind en «name»
  (<thread id>, solicitud <rid>, hace N s|min|h|d)`), then running turns; a category left without
  slots is only counted. Deviations from the §4.3 sketch: **full thread ids** (UUIDv7 prefixes are
  timestamps shared by threads created close together, so `019b…` is ambiguous and not callable)
  plus the request id (actionable for `cx_reply`); the closing rule names the tool call
  (`cx_reply accept, raul_approved=true`) instead of "once". Ids are re-validated with the hub's
  charsets and names re-cut, so a tampered file can't inject text. Example:

  ```
  [hub-work] Codex: 1 aprobación pendiente — file_change en «refactor parser» (019b0000-0000-7000-8000-000000000001, solicitud 17, hace 45 s); 1 turno en curso — «tests» (019c0000-0000-7000-8000-000000000002, hace 5 min). Raul responde en la app o el hub; tú solo aceptas (cx_reply accept, raul_approved=true) con su OK explícito para esa solicitud.
  ```
- Tool guards (client side, no HTTP when they fail): thread ids `[0-9A-Fa-f-]{8,64}`, request ids
  `[A-Za-z0-9._:-]{1,80}`; `cx_new` sandbox only `workspace-write | read-only`; `cx_reply` decisions
  `accept | decline | cancel` (no `acceptForSession`), `accept` only with `raul_approved=true`;
  `X-Hub-Action` is sent only by an approved accept and by `cx_focus` (a UI action Raul asked for,
  like `oc_open_pc`). Waits are capped at 600 s and `core/http.call` got a `timeout` argument so
  the HTTP call outlives the hub-side wait.
- Sample registry (`contracts/profiles.sample.toml`): `personal = [codex, island]` (the real shape).
  Goldens `registrations.personal.json` / `context.personal.json` (settings `fallback_modules:
  [island]`); the six S0 goldens are byte-identical. `scripts/plugin-dryrun.py --profile <p>
  --settings '{"fallback_modules":["island"]}'` covers the personal profile.
- Skill draft: `contrib/skills/codex-bridge/SKILL.md` (not installed by the repo).

### 8.3 Phase 4 — design (web sections, Codex web module, island, quota alert)

Status: steps **4.1–4.4 implemented and deployed**; **4.5–4.6 implemented** (branch
`feat/phase-4-codex-web`, notes in §8.3.12); 4.7+ still design. Decisions D9–D22 (§9.2) are closed (all recommendations). Scope order (Raul): web
first; the two capability gaps (per-turn sandbox network access, raw RPC / MCP reload) come after
and only their plug-in points are noted here (§8.3.8). Line references: commit `7008388`.

#### 8.3.1 Inventory — web code that changes

| File:line | Today | Phase 4 change |
|---|---|---|
| `web/src/modules/registry.tsx:11-22` | `ModuleDef` without section / server module / chips | + `section`, `serverModule`, `chips[]`, `pinned?` (§7 shape) |
| `registry.tsx:24-80` | Flat `MODULES`; `agentes`/`media` placeholders at `:78-79` | Entries tagged per section; `codex` added; placeholders → D11 |
| `registry.tsx:82` | `LIVE = MODULES.filter(component)` | `useModules()` = compiled ∩ `GET /api/modules` `configured` (fail-open when the call fails: it is Raul's UI) |
| `web/src/shell/Home.tsx:21-34` | One grid of every tile | One group per section (header + summary + grid); empty section hidden |
| `web/src/shell/Layout.tsx:8` | Nav = Inicio + every live module | Nav = current section's modules (+ section switcher, D9) + pinned modules (D10) |
| `Layout.tsx:19-24` | `UnlockChip` + `ActivityIndicator` hardcoded on every page | Chips from the registry by scope: `section` (only that section's pages + Home) or `global` |
| `Layout.tsx:38-42` | Bottom bar with every module (< md) | Bottom bar = current section + a "Secciones" button (sheet) |
| `web/src/App.tsx:13` | Route lookup in `LIVE` | Lookup in the compiled list (a deep link to a hidden module shows "no configurado", never 404) |
| `web/src/modules/tileStatus.tsx:24-35` | `WorkStatus` (fetches `/api/active`) next to homelab tiles | Moves to `modules/work/`; `SystemStatus`/`ServicesStatus` to `modules/system/` |
| `web/src/api.ts` (218 lines) | Work API + types at the root; own `req()` `:172-182` | → `modules/work/api.ts`; `req()` → platform `web/src/lib/http.ts` (also replaces the copy in `opencode/api.ts:62-71`) |
| `web/src/lib/project.tsx` | Project store/switcher at the root | → `modules/work/project.tsx` |
| importers of the two above | `opencode/OpenCodeModule.tsx:3-4`, `opencode/api.ts:1`, `activity/api.ts:1`, `activity/ActivityModule.tsx:9`, `unlock/Unlock.tsx:3` | Import only `modules/work/public.ts` (`useProject`, `ProjectSwitcher`, `api.list`, `Side`, `WorktreeView`) |
| `opencode/OpenCodeModule.tsx:318-320` | `scrollIntoView` on every new message | Not copied: at 820 px it scrolls the whole page (seen in the live screenshot); Codex scrolls its own message pane |
| `web/public/manifest.webmanifest` shortcuts | Pizarra, OpenCode, Work | + Codex (4 max) |

No hub-module id changes: `actividad`/`unlock` stay web folders of hub module `work`; `sistema`/
`servicios` map to hub module `system`.

#### 8.3.2 Target web structure

```
web/src/
  lib/http.ts              req(method, path, body) — X-Hub-Action on every non-GET, {error,code} → HubError
  lib/sse.ts               useEventStream(url, onEvent) — EventSource + resync + polling fallback
  shell/{Home,Layout,Page}.tsx, shell/sections.ts   SECTIONS + useSection() (last section in localStorage)
  modules/registry.tsx     ModuleDef[] (section, serverModule, chips, pinned) + useModules()
  modules/work/            api.ts, project.tsx, public.ts, WorkStatus, UnlockChip/ActivityIndicator chips
  modules/codex/           CodexModule.tsx, api.ts, types.ts, useCodexLive.ts,
                           ThreadList.tsx, ThreadPane.tsx, ApprovalCard.tsx, Messages.tsx,
                           Composer.tsx, DiffView.tsx, QuotaCard.tsx, NewThreadSheet.tsx, CodexChip.tsx
```

| Section | Modules (nav order) | Chips (scope) |
|---|---|---|
| Trabajo | Work, OpenCode, Actividad | `UnlockChip`, `ActivityIndicator` (section) |
| Personal | Codex (+ placeholders, D11) | `CodexChip` (D12) |
| Sistema | Sistema, Servicios (+ Pizarra, D10) | — |

Routes unchanged (`#/<module>?…`). New deep link `#/codex?thread=<uuid>` (Shima, homelab-hub,
Discord alert). No `#/s/<section>` route: Home already groups; the rail switcher keeps the last
section in `localStorage` (`hw.section`). A module page always selects its own section.

#### 8.3.3 Codex web module (section Personal, tablet-first)

Main use: approve/decline from the couch. Every screen answers "what is waiting for me".

| Screen | Content | API |
|---|---|---|
| List (`#/codex`) | Header: connection badge + "Nuevo hilo". Pending-approval banner (oldest first, "Revisar" → thread). Quota card (weekly %, reset, alert levels). Filters: Activos / Recientes / Del hub, project alias chips. Rows: name, alias, status (trabajando / espera aprobación / libre / no cargado), pending count, updated, model. | `status`, `usage`→`quota` (§8.3.5), `threads?limit=25&cursor=`, `approvals` |
| Thread (`#/codex?thread=`) | Header (name, alias, model·effort, sandbox) + Mensajes/Diff segment + "Abrir en PC" + ⋯ (Renombrar, Archivar). **Approval card pinned on top** while pending. Messages chronological. Turn bar (trabajando N s / espera aprobación) + Interrumpir. Composer. | `threads/{id}`, `messages?n=30`, `diff`, `prompt`, `interrupt`, `name`, `archive`, `focus` |
| Approval card | Command: command (mono), cwd, reason, thread. File change: cwd, reason, files with kind and +/- and an expandable proposed patch (secrets redacted). Permissions: requested profile in plain words. Elicitation / user input: "Responde en la app" + Rechazar only. Buttons from `available_decisions`: **Aprobar** (big, primary), **Para la sesión** (confirm sheet, D14), **Rechazar**. | `approvals/{rid}/reply {decision}` with `X-Hub-Action` (human action) |
| New thread (sheet) | Project alias (segmented, from config), prompt, optional name (default = first line), presets (D20), sandbox (escribir en el proyecto / solo lectura). "Crear hilo" = `wait:false`, then opens the thread. | `POST threads {project, prompt, name?, model?, effort?, sandbox?}` |
| Diff | Files +/-; redacted files show the lock note; source `live`/`history` labelled ("turno en curso" / "último turno"). | `diff?max=` |

Layout: **820 portrait = list → thread navigation** (back button, full-width pane); **≥ 1100 px =
split** (list 400 px + pane). The OpenCode stacked layout (list above pane) is not reused (D13).

Message rendering: the API is newest-first; the web reverses it and renders oldest → newest with
"Cargar anteriores" on top (D13). Items: user / agent (pre-wrap, code spans) / reasoning (one-line
summary, expandable) / command (mono, exit code, duration, collapsible output) / file_change
(files + totals) / mcp_tool·tool (chips) / plan / turn separators ("— turno completado · 2 min —").
The pane auto-sticks to the bottom only when the user is already at the bottom (own scroll box,
never `scrollIntoView` on the page).

**Data flow** (`useCodexLive`, one per tab):

| Concern | Rule |
|---|---|
| Live channel | One `EventSource('/api/codex/events')` for the whole module (list + pane need it). `hello` → re-fetch snapshot (status, approvals, list; open thread). Events: `approval_requested/resolved` → approvals + row; `turn_started/completed`, `status`, `name` → row (+ messages of the open thread on `turn_completed`); `agent_delta` → streaming bubble of the open thread; `diff` → Diff badge; `connection` → status; `rate_limits` → quota. |
| Missed events | The server has no `Last-Event-ID` replay and drops lagging clients (broadcast 1024): every (re)connect resyncs from the REST snapshot; `seq` gaps also trigger a resync. |
| Fallback | SSE error or no `hello` within 5 s → polling 3 s while something runs/waits, 15 s idle (OpenCode pattern), retry SSE with backoff 2→60 s. Hidden tab: close the stream; on `visibilitychange` visible → reopen + resync (Android suspends background tabs). |
| Optimistic | Approval buttons → card "Enviando…" (disabled); 200 → removed; 404 → "ya se respondió en la app" and removed; other error → card back + toast. Prompt → user bubble "enviando" until `turn_started`; composer sends `steer:true` whenever a turn is active (no 409 path in the UI). |
| Errors (`{error,code}`; texts stay in the backend) | `not_configured` → module hidden (`/api/modules`), direct link shows the config hint. `pc_offline` → "PC apagada" card + Reintentar (`POST connect`, human). `connecting` → spinner card. `bridge_down` → card with `last_error` + Reintentar. 409 `turn_active`/`no_active_turn`, 504 timeout, 502 `codex_error` → toast with the backend text. Cached lists stay visible (greyed, "sin conexión") while not connected. |

**acceptForSession (D14):** offered to the human UI only (the agent can't): second button, always
behind a confirm sheet that says what it covers (the same command / writes in this folder / the
permission profile) for the rest of the thread; shown only when the request offers it
(`available_decisions`, or the kind's defaults for file_change / permissions).

**Backend additions the web needs (small, codex module only):**

| Addition | Why |
|---|---|
| `GET /api/codex/config` → `{projects:[alias], defaults:{model, effort, sandbox}, sandboxes, presets[]}` (aliases only; paths shown as the alias' subtitle) | New-thread sheet; alias of a row. |
| `project` (alias whose path is a prefix of `cwd`, else `null`) in thread rows, `threads/{id}`, `overview` | Rows, island, Discord text without paths. |
| `Pending.files` → `[{path, kind, additions, deletions}]` + `GET /api/codex/approvals/{rid}` with the proposed per-file patch (redacted like `diff`) | "Full detail" file approvals; `item/started` already carries `changes[].diff`. |
| `[codex] presets = [{id, label, model, effort}]` (optional, private config) | Presets without model names in the public repo. |

#### 8.3.4 Island / overview

Findings (read-only, this design):

- homelab-hub (`:8790`) has **no codex source** and does not read the retired bridge's files; the
  only codex item it shows is the `enishi-codex-forward` unit in Servicios.
- Its Hermes-waiting source reads `ISLAND_PROFILES` (default `default,reviewer,coder`, no override in
  the unit): the personal profile's island files are ignored today.
- Shima's plugin parses `/api/island` v1 with `#[serde(other)]` for unknown agents, but renders any
  non-OpenCode agent in the **Hermes** section with a generic title and "Hermes espera" text. An
  `agent:"codex"` row emitted before the plugin knows it would be mislabelled.
- Island schema v1: `agent` enum `hermes|opencode`, agent key `^(hermes|oc):`, alert key
  `^(hermes|oc|svc|unit|oom|mem|gpu):`; both repos keep a copy compared by SHA.

Proposal (minimal):

| Piece | Change |
|---|---|
| hub `GET /api/codex/overview` | + `project` alias per thread, + `quota:{used_pct, window_mins, resets_at, level}` (numbers/enums), + `scope:"personal"`. Still never names, prompts, commands, paths. |
| `/api/overview` aggregator (§6) | Deferred (D16): homelab-hub already isolates sources (own cache, cadence, deadline per source); a second endpoint buys nothing yet. |
| Shima plugin (first) | `AgentKind::Codex`, own "Codex" section, title `Codex · <alias>`, waiting text from `wait_kind` (aprobación de comando / archivos / permiso), summary count, quota alert. Schema copy updated. |
| homelab-hub (second) | `SourceCache("codex", 5 s, tolerate 2)` → `/api/codex/overview`, whitelisting parser; agents `agent:"codex"`, key `cx:<thread>`, `state` running / waiting, `wait_kind` from the approval kind, `open.web = <hub web>#/codex?thread=<id>`; alert `agent_waiting` (`detail.agent:"codex"`) and `quota_high` (key `cx:quota`, warn ≥ 75, crit ≥ 90/agotado); `agents_summary.codex {running, waiting, state}`; `sources.codex`. Schema v1 additive (enum + key patterns + optional `codex`). |
| homelab-hub env | `ISLAND_PROFILES` += the personal profile (D18) so its Hermes waits appear. |

Order: Shima plugin accepts `codex` → homelab-hub emits it (D17). `codex://threads/<id>` as a
desktop link stays out (Shima's link allowlist is exact `hermes://`); the web link is enough.

#### 8.3.5 Quota alert (replaces the personal profile's cron)

Today: an hourly no-agent cron of the personal profile runs a script that reads the meter through
the **retired** bridge (`codexctl`), alerts once per level per weekly window (75 %, 90 %,
"agotado" = `rateLimitReachedType` or `ordinaryUsageAllowed:false`, state keyed by `resetsAt`) and
delivers to the profile's Discord home channel. Since the bridge retirement the meter call fails, the
script exits 0 silently, and the cron reports `ok` every hour while its state file has not been
updated for days — the "fail silently" failure mode the new design forbids.

Hub-native design:

| Aspect | Rule |
|---|---|
| Data | Rate limits the hub already holds: `account/rateLimits/updated` notifications + `account/rateLimits/read` at connect; plus a 10 min refresh tick while connected. Every window present (`primary`, `secondary`) is evaluated; live today: `primary` = 10080 min (weekly), `secondary` null. |
| Levels | `ok` < 75 ≤ `warn` < 90 ≤ `high` < `exhausted` (100 % or reached/ordinary flags). Configurable `[codex.alerts] levels = [75, 90]`. |
| Hysteresis | Key = `limitId:window:resetsAt`. Send only when the level rises above the highest already sent for that key; never repeat the same or a lower level in the same window. A level re-arms only after `used_pct < level − 10` (credit top-ups) or a new `resetsAt`. After an `exhausted` alert, the renewal sends one "cupo renovado". State `<state>/codex-quota.json` (0600) survives restarts. |
| Fail loudly | PC off = normal (silence; web shows "último dato de hace N"). Connected but the meter unreadable for > 2 h, or data > 24 h old while the PC is online → one "no puedo leer el cupo de Codex desde hace N" per outage, cleared by the next good read. |
| Delivery (D19) | `[codex.alerts] notify = ["<abs path>/hermes", "send", "--to", "discord", "-q"]` + `notify_env = { HERMES_HOME = "<personal profile dir>" }` (argv, no shell; message on stdin; 30 s timeout; exit ≠ 0 → retried at the next tick, `last_error` shown in the web). Island/Shima alert `quota_high` in parallel. Web push is out (no service worker by decision). |
| Text (Spanish, backend-final) | "⚠️ Codex al 76 % del cupo semanal. Se renueva el vie 8 ene, 10:05." / "🚨 … 91 % …" / "🚨 Cupo semanal de Codex agotado. Se renueva …" + optional per-level `hint` strings from config (model advice stays in the private config). |
| API + web | `GET /api/codex/quota` → `{windows:[{id, label, used_pct, window_mins, resets_at, level}], level, sent:[{key, level, at}], last_notify:{at, ok, error}, stale, fetched_at}`; `POST /api/codex/quota/test` (human) sends a test message. Web: quota card (meter coloured by level, reset countdown, "último aviso: 75 % → Discord hace 2 h"), Codex tile badge "cupo 76 %" from `warn`. |
| Retirement | The cron is paused (not deleted) by Raul once the hub sent one real test alert; deleted in F5 with the rest of the bridge. |

#### 8.3.6 Context management page (later item of §8.3)

A read-only "Perfiles" page in Sistema over `GET /api/profiles` + `/api/modules` (profile × modules
matrix, effective piece modes, `rev`, `source`, `load_error`) needs no backend and fits as the last,
optional Phase 4 step (D21, ~0.5 day). Editing (PUT with `If-Match`, confirm sheet, backups) and the
"restart required" indicator (the plugin writes `<hermes root>/cache/hub-work/<profile>.loaded.json`,
a plugin change + gateway restart) stay in Phase 5 (~2 days).

#### 8.3.7 Step plan

Each step = one signed commit, `nice -n 19 npm run build` (+ Rust gate when Rust changes),
screenshots at 820×1180, 1848×1180, 1600×1000 (stubbed `/api/codex/*` via `page.route`, files
`*-STUB-*`; one real read-only pass against a dev instance), GET-only against the live hub.

| Step | Change | Verify | Size |
|---|---|---|---|
| **4.1** Work code into its module | `api.ts`, `lib/project.tsx` → `modules/work/`, `public.ts`, `lib/http.ts`; imports rewired | `tsc` + build; screenshots pixel-identical to before at 3 sizes | S (~10 files, ±150) |
| **4.2** Sections in the registry + Home | `section`/`serverModule`/`pinned`, `useModules()`, Home groups, tile statuses moved, placeholders (D11) | Home at 3 sizes; `/api/modules` with `configured:false` stub hides a tile; API down → all tiles | M (~250) |
| **4.3** Section nav + chips | Switcher (D9), pinned (D10), chips by scope, bottom bar sheet | Every module at 3 sizes; Trabajo chips absent on Personal pages (DOM assert in the screenshot script) | M (~250) |
| **4.4** Codex backend additions | `/api/codex/config`, `project` alias, rich `Pending.files` + `approvals/{rid}`, presets; route table +2 | Rust tests (fake app-server), gate, route table; read-only smoke on a dev instance | M (Rust ~300 + tests) |
| **4.5** Codex module, read-only | List, thread pane, messages, diff, status/quota card, SSE + fallback | Stub states (connected, pc_offline, bridge_down, not_configured, approval of each kind); SSE through `tailscale serve` on a temporary port | L (~900) |
| **4.6** Codex actions | Approve/decline/for-session, prompt/steer/interrupt, new-thread sheet, rename/archive/focus | Fake app-server dev instance for every action; then ONE real smoke with Raul's OK (creates and archives a probe thread, one real approval from the tablet) | M–L (~600) |
| **4.7** Quota alert | Evaluator + state + notify argv + `/quota` (+ test route) + web card/badge | Unit tests for levels/hysteresis/staleness; `quota/test` to Discord with Raul's OK; then Raul pauses the cron | M (Rust ~350 + web ~100) |
| **4.8** Island | Overview fields; Shima plugin `Codex`; homelab-hub source + schema; `ISLAND_PROFILES` | Each repo's CI; recorded fixture with a real pending approval; Shima view e2e | M (3 repos) |
| **4.9** (optional) Perfiles read-only | Sistema page over `/api/profiles` + `/api/modules` | Screenshots; no writes | S (~200) |

#### 8.3.8 Where the two capability gaps plug in (after Phase 4)

| Gap | Plug-in point |
|---|---|
| Per-turn sandbox network access | `TurnOpts` + `NewReq`/`PromptReq` `network: bool` → `sandbox_policy(…, networkAccess)`; new-thread sheet toggle "Permitir red"; `cx_new`/`cx_prompt` param (personal profile only). |
| Raw RPC / MCP reload | Human-only `POST /api/codex/admin/mcp-reload` (`config/mcpServer/reload`, `X-Hub-Action`) in the Codex ⋯ menu; no generic raw-RPC route for agents. |

#### 8.3.9 Risks and rollbacks

| Risk | Mitigation | Rollback |
|---|---|---|
| Step 4.1 moves break an import / change the look | `tsc`, pixel-identical screenshots | Restore `~/.local/share/hub-work/web.bak-<ts>` |
| Work chips leak into Personal pages | Chips declared per module with scope; screenshot-script DOM assert | Web backup |
| SSE buffered or cut by `tailscale serve` / Android background | Verified in 4.5 on the tablet; polling fallback always on | Fallback is the design, not a patch |
| Approval answered twice (app + tablet) | First answer wins; 404 handled as "ya respondida" | — |
| acceptForSession misunderstood | Confirm sheet with the exact scope; only when offered | Config flag to hide it |
| Quota alert spam or silence | Hysteresis + persisted state + loud staleness; cron paused, not deleted, until verified | `[codex.alerts] enabled = false`; resume the cron |
| Island mislabels codex rows | Shima plugin ships `Codex` first | homelab-hub flag to drop the codex source |

#### 8.3.10 Later (unchanged from the 3a plan)

v2 rule modes in the registry; opportunistic C6 (pizarra on the config snapshot), C11 (label into
`active.json`), C4 (statics into module structs).

#### 8.3.11 Implementation notes (4.1–4.4)

Web (`web/src/`):

- `lib/http.ts` `req()` throws `HubError {message, status, code}` (message = backend text
  verbatim, as before). `modules/work/public.ts` exports the whole `api` object plus the unlock
  types, not only `api.list`: `unlock/Unlock.tsx` needs `unlockStatus`/`unlock`. `project.tsx` now
  lands in the main chunk (Unlock, in the shell, imports `public.ts`).
- Registry fields beyond §7: `compact` (D11 one-row placeholder), `summary` (the section's
  "· …" text on Home; first module that declares one: Actividad for Trabajo, Servicios for
  Sistema) and `attention` (renders `AttentionDot` on its section's switcher button; no module
  declares one yet — Codex will in 4.5). `ChipDef.hideOn` keeps the old "no activity chip on
  Actividad" rule.
- `useModules()`: `GET /api/modules` at most once a minute, last answer cached in
  `localStorage hw.modules`; fetch error or an id the hub doesn't list = visible (fail-open).
- Nav semantics: a module page selects its section and stores it in `hw.section`; a pinned page
  (Pizarra) keeps the stored section, so opening it from Trabajo doesn't flip the rail to
  Sistema; Home shows no section until one is tapped (mockup 01); tapping a section changes the
  rail only (no navigation) until the route changes. Section chips show on that section's pages
  and on Home.
- Codex before 4.5: big "Próximamente" tile (no route, `#/codex` says "llega pronto"); the
  manifest Codex shortcut and the Codex chip land with the module (4.5), the `global` chip slot
  exists now.

Codex backend (4.4):

- `[[codex.presets]]` (`id` `[A-Za-z0-9_-]` ≤ 40, unique; `label` 1–40 chars; `model?`,
  `effort?` with the `[codex]` charsets; ≤ 12). Absent = `[]`. `CodexCfg` keeps
  `deny_unknown_fields`: swap `hub-server` AND `hw` before adding the section to a live config.
- `GET /api/codex/config` → `{configured, projects:[{alias, path}], defaults:{model, effort,
  sandbox}, sandboxes, presets}` (no connection needed; not configured = the usual 200
  `{configured:false}`).
- `project` (alias whose path equals or contains `cwd`, case-insensitive, `/` = `\`, longest
  path wins; `null` otherwise) on `threads` rows, `threads/{id}` `.thread` and `overview`
  `.threads[]` (never the path there).
- Deviation (backward compatibility): `Pending.files` stays the F2/3b list of paths; the rich
  form is a NEW field `file_changes: [{path, kind, additions, deletions, redacted}]` (lists,
  events and the injected context never carry patches). `GET /api/codex/approvals/{rid}?max=`
  → `{state, approval, files:[{path, kind, additions, deletions, redacted, patch}]}`: secret
  files get the lock note, patches clipped like `diff` (`max` 500–200 000, default 20 000; 64 KiB
  kept per file in memory, +/- counted before clipping). A change body without a `@@` hunk
  counts as all added (`add`) / all deleted (`delete`) lines — the wire shape of `add` diffs is
  UNVERIFIED against a real approval.

#### 8.3.12 Implementation notes (4.5–4.6)

Web (`web/src/modules/codex/`):

- Main chunk only gets `overview.ts` (store over `GET /api/codex/overview`, polled only while a
  shell piece subscribes: 5 s with an approval pending, 15 s otherwise, paused on hidden tabs) and
  `CodexChip.tsx` (D12 chip, tile status, Personal `attention` + `summary`); everything else is the
  lazy `CodexModule` chunk. The module calls `refreshOverview()` on its SSE events so the chip
  follows the stream while the module is open. The chip is hidden on `#/codex` itself.
- `ChipDef.active` (registry): a chip that renders only sometimes declares an external store
  (`subscribe/get`); `Layout` drops the chip bar when no chip is active, so pages without chips keep
  the padding they had. `Layout` also exposes `--chrome-top` / `--chrome-bottom` (space above /
  below the page content) for modules that fill the viewport with their own scroll panes.
- Files as planned in §8.3.2 plus `StateCard.tsx` and `util.ts`; no `lib/sse.ts` (only Codex uses
  SSE: `useCodexLive.ts` holds the EventSource, resync, polling fallback and the event fan-out to the
  open pane).
- The composer always sends `steer:true` (the hub starts a turn when none runs), so the UI never
  meets the 409 `turn_active` path; a `mode:"steer"` answer while the UI thought the thread idle
  shows the mockup 11 toast.
- `acceptForSession` (D14): shown when `available_decisions` contains it, or when the list is empty
  for `file_change` / `permissions` (the kind defaults); for `command` only when offered explicitly.
  Elicitation / user-input cards say "responde en la app" and offer only Descartar (decline).
- The approval card's detail scrolls inside the card (max 58 % of the pane, 62 % on phones) while
  its answer buttons stay visible; the footnote hides below 640 px.
- Optimistic rules as in §8.3.3; the approval card keeps "Enviando…" until the reply returns
  (removed on 200, 404 → toast + resync, other error → buttons back + toast).

Backend (needed by D22, additive): thread rows and `threads/{id}` `.thread` carry `effort`
(`reasoningEffort`) and `originator` (the starting client's `clientInfo.name`: `hub_work` for the
hub, `Codex Desktop` for the app — verified read-only on the live app-server, archived hub threads
show `hub_work`). The "Del hub" filter is `originator == "hub_work"`. The plugin passes the rows
through unchanged (goldens untouched).

Deviations from the mockups: the quota card has no "Avisos: 75 % · 90 % → Discord" line (that is
step 4.7); the thread header shows alias · model · effort but not the sandbox (the app-server keeps
the sandbox per turn, thread rows don't carry it); user bubbles say "Tú" (the history doesn't say
which client sent a prompt); agent text (Codex and OpenCode) renders as Markdown through the shared
`web/src/ui/Markdown.tsx` (react-markdown + remark-gfm, no raw HTML, images shown as links, code
blocks and tables scroll inside their box; lazy shared chunk, main chunk unchanged);
the new-thread sheet is a centered dialog from 640 px (the shared `Sheet`), a bottom sheet below.

Verification harness (outside the repo): a Node fake hub serves `web/dist`, a stateful fake of
every `/api/codex/*` route (scenarios, SSE with `hello`, approvals pushed live, fake turns with
deltas) and proxies other `/api/*` GETs to the live hub while refusing any non-GET; Playwright also
aborts non-GET requests outside `/api/codex`. A read-only pass proxied every GET (SSE included) to
the live hub with writes refused (0 attempted).

### 8.4 Risks and rollbacks

| Risk | Mitigation | Rollback |
|---|---|---|
| Loader bug hides `hw_*` or changes context in a work profile | S0 goldens, dry-run diff before/after, seed = legacy set | Setting `registry: false` for that profile (legacy path) or revert the plugin commit (the plugin dir is a symlink to the repo) + gateway restart |
| Work context leaks into the personal profile | Loaded-module gate (§4.6), `fallback_modules` in its config, leak tests | Disable the plugin in that profile |
| `hub-server` / `hw` version skew on config parse | Swap both binaries together (existing rule) | `.bak-pre-<change>` binaries |
| `check_fn` not honoured for deferred tools | Verified in S7 on a scratch profile | Removal needs restart (documented) |
| Bad hand edit of `profiles.toml` | Old registry kept, `load_error` visible | Restore `.bak-<ms>` |
| Route move drops a path | Route table test (S2) | Revert S2 |
| Publisher churn on disk | Write only on byte change | — |

---

## 9. Decisions

### 9.1 Phase 3 (closed — Raul, 2026-12-30: all recommendations accepted)

| # | Decision | Options | Decided |
|---|---|---|---|
| D1 | Registry storage | (a) `profiles.toml` hub-owned, (b) `[profiles]` in `config.toml`, (c) SQLite | **(a)**: hand-editable, safe for a web editor, a bad edit can't invalidate the main config. |
| D2 | Profiles not listed in the registry | (a) `defaults = [island]` in the live file, (b) legacy work set, (c) nothing | **(a)** in the live file; code seed stays legacy so an absent file changes nothing. |
| D3 | Registry unreachable when the plugin loads | (a) work profiles keep the seed work set; personal profiles fail closed via local `fallback_modules`, (b) fail closed everywhere | **(a)**: a hub outage at gateway start must not strip work tools; the personal guard lives in its own config. |
| D4 | Who may edit the registry | (a) human only (`X-Hub-Action` web + hand edit), (b) also an agent tool | **(a)**: an agent must not grant itself tools or context. |
| D5 | Removing a module without restart | (a) `check_fn` gating (if verified), (b) always restart | **(a)** if S7 verifies it; additions always need a restart either way. |
| D6 | `codex.live` content | (a) ids + kind + age, (b) + thread name ≤ 40 chars | **(b)**: names make the line actionable; file is 0600 and only in the personal profile's file. |
| D7 | Rust module contract | (a) trait + `const ModuleInfo`, (b) descriptor struct of fn pointers | **(a)**: per-module state without type maps; catalog stays static for `hw`. |
| D8 | Legacy settings `island_only` / `island` | (a) keep forever as narrowing vetoes, (b) remove after 3b | **(a)**: zero cost, useful as local kill switches. |

### 9.2 Phase 4 (closed — Raul, 2027-01-01: all recommendations accepted)

Mockups for the visual ones are rendered outside the repo (tablet 820×1180, landscape 1848×1180,
desktop 1600×1000); the switcher options are one contact sheet labelled A/B/C.

| # | Decision | Options | Recommendation |
|---|---|---|---|
| D9 | How to change section | (a) switcher at the top of the rail (3 stacked section buttons, amber dot = pending elsewhere); (b) segmented tabs above the content; (c) no switcher, change via Home | **(a)**: one thumb tap on the left edge, always visible, no fight with the top-right chips; (c) hides pending work of other sections. |
| D10 | Where Pizarra lives | (a) Sistema; (b) Trabajo; (c) global: pinned at the bottom of every section's nav, Home tile in Sistema | **(c)**: it is agent-agnostic and used from every section; pinning costs one rail slot. |
| D11 | Placeholder tiles Agentes / Media | (a) Personal, Home only, compact "Próximamente"; (b) delete; (c) keep as today | **(a)**: they belong to Personal and keep Codex from being a lone tile; no nav item until they exist. |
| D12 | Codex chip outside Personal | (a) Personal pages + Home only; (b) global, shown only while an approval is pending (count, no names) | **(b)**: a pending approval blocks a running turn; the chip carries no content, so no personal data on work screens. |
| D13 | Thread layout and message order | (a) 820: list → thread navigation, ≥ 1100 px split; messages chronological, composer at the bottom; (b) OpenCode-style stacked list + pane; (c) newest-first feed | **(a)**: the approval card and composer stay in reach; stacked panes push the pane below the fold at 820. |
| D14 | `acceptForSession` in the web | (a) offer it behind a confirm sheet, only when the request offers it; (b) never | **(a)**: Raul may decide it, the agent never can (`cx_reply` keeps refusing it). |
| D15 | Live transport | (a) SSE + resync + polling fallback; (b) polling only (OpenCode pattern) | **(a)**: the hub already serves SSE locally (no WSL tunnel problem); approvals and deltas show in < 1 s. |
| D16 | Overview for the island | (a) per-module endpoints (homelab-hub adds a codex source); (b) build `GET /api/overview` now | **(a)**: homelab-hub already isolates sources; revisit (b) when a third consumer appears. |
| D17 | Island rollout order | (a) Shima plugin learns `codex` first, then homelab-hub emits; (b) emit now (lands as "Agente" in the Hermes section) | **(a)**: (b) shows codex approvals as "Hermes espera". |
| D18 | Personal profile's Hermes waits on the island | (a) add it to `ISLAND_PROFILES`; (b) keep work profiles only | **(a)**: the island is on Raul's own PC and carries no content. |
| D19 | Quota alert delivery | (a) hub `notify` argv (`hermes send` with the personal profile) + island alert; (b) keep a thin cron that polls the hub; (c) island only | **(a)**: one owner evaluates and delivers; failures visible in the web; (b) duplicates state; (c) misses Discord when the PC is off. |
| D20 | New-thread model/effort choice | (a) presets from private config; (b) free model/effort fields; (c) config defaults only | **(a)**: big touch targets, no model names in the public repo; "Avanzado" free fields can come later. |
| D21 | Context management page | (a) read-only page as optional step 4.9, editing + restart indicator in Phase 5; (b) all in Phase 4; (c) all later | **(a)**: ~0.5 day, zero backend; editing needs the plugin `loaded.json` change and a gateway restart. |
| D22 | Threads listed | (a) every thread of the shared app-server (filter "Del hub"); (b) only hub-started threads | **(a)**: the app and the hub share one server; Raul approves whatever is waiting, wherever it started. |
