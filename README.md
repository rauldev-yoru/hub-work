# hub-work

Hub de flujo de trabajo humano ↔ agente: gestiona los worktrees de un proyecto en dos lados (**server** y **WSL**), con tope configurable, puertos asignados y un contexto activo que leen la web y el plugin de Hermes.

```
Web (F3)      Plugin Hermes (F2)
      \            /
   hub (server, Rust) ── SQLite + active.json
     │                 │
   server (local)    WSL (ssh wsl-pc, stdio; PC dormida = offline, sin reintentos)
```

## CLI `hw` (Fase 1)

| Comando | Qué hace |
|---|---|
| `hw sync` | Descubre worktrees en ambos lados; los ajenos quedan `adopted` (no cuentan para el tope, no se tocan) |
| `hw ls` | Lado, origen, puerto, estado (clean/dirty/missing/offline), commits sin push |
| `hw new <rama> --side wsl\|server [--origin raul\|agent\|cron]` | Worktree desde rama existente (nunca hace fetch) + `node_modules` por hardlink |
| `hw use <id\|rama>` / `hw where` | Contexto activo (`~/.local/state/hub-work/active.json`) |
| `hw adopt <id>` | Un `adopted` pasa a gestionado (respeta el tope) |
| `hw validate <id\|rama>` / `hw report <id\|rama>` | Corre los checks `validate` del lado (tsc, lint, tests…) en el worktree; guarda reporte (exit, duración, últimas 80 líneas) en SQLite. `validate` sale con 1 si algo falla |
| `hw rm <id> [--force] [--discard]` | Sin `--force` = dry run. Con cambios sin commitear o sin push lo rechaza salvo `--discard`. La rama nunca se borra |

Todos aceptan `--json`. Config: `~/.config/hub-work/config.toml` (ejemplo en `examples/config.toml`).

## API `hub-server` (Fase 2)

Unit systemd de usuario (`deploy/hub-server.service`), escucha en `127.0.0.1:8795`.

**Allowlist de `Host` (anti DNS-rebinding).** Toda ruta (API, web estática, `/api/homelab/*`, Pizarra) exige que el `Host` (o la authority de la URI) esté permitido; si no → `403 {error, code: "host_not_allowed"}` y un `warn: host not allowed: "<host>"` en el journal. Siempre permitidos: `127.0.0.1:<puerto>`, `localhost:<puerto>` y `[::1]:<puerto>` del puerto real de escucha (plugin, homelab-hub e instancias dev con su `HUB_WORK_ADDR` funcionan sin config). Nombres públicos solo por config, clave global `allowed_hosts` (se recarga en caliente; una entrada inválida rechaza el archivo y se mantiene la config anterior):

```toml
allowed_hosts = ["myhost.tailnet-name.ts.net:8796"]   # nombre de `tailscale serve`
```

Comparación exacta de `host[:puerto]` sin mayúsculas/minúsculas, sin comodines; IPv6 entre corchetes. Sin puerto = puerto por defecto del esquema: equivale a `:80` o `:443` del otro lado. Sin `Host` o `Host` duplicado → 403. `tailscale serve` reenvía el `Host` del cliente tal cual (`<nombre-magicdns>:<puerto https>`), así que hay que listar ese nombre con su puerto.

**Peticiones de otro origen.** El mismo middleware rechaza los métodos no seguros (todo salvo GET/HEAD/OPTIONS) que traen `Sec-Fetch-Site` con un valor distinto de `same-origin` → `403 {error: "Solicitud bloqueada: petición de otro origen", code: "cross_site"}` (un POST "simple" desde otra página no pasa por preflight). Sin la cabecera pasa: urllib (plugin, crons, homelab-hub), curl (`hwz-pick`) y el plugin de Zellij no la envían; la web solo hace fetch relativos (`same-origin`). Los `warn` de rechazo (host y cross-site) salen como máximo 1 por segundo, con `(+N suppressed)`.

| Método | Ruta | |
|---|---|---|
| GET | `/api/health`, `/api/projects`, `/api/active` | |
| GET / POST | `/api/projects/{p}/worktrees` | listar / crear `{branch, side, origin}` |
| POST | `/api/projects/{p}/sync`, `/use`, `/adopt` | `{sel}` en use/adopt |
| DELETE | `/api/projects/{p}/worktrees/{sel}?force=&discard=` | dry run sin `force` |
| POST | `/api/projects/{p}/worktrees/{sel}/validate` | arranca en segundo plano → `{report_id, status: running}` |
| GET | `/api/projects/{p}/worktrees/{sel}/report` | último reporte (`running`/`ok`/`fail`/`interrupted`) |
| GET | `/api/opencode/overview[?fresh=1]` | sesiones OpenCode activas de todos los lados → worktree (ver abajo) |
| GET / POST | `/api/codex/*` | puente **personal** a la app Codex de Windows (un app-server compartido vía enishi; sección opcional `[codex]`): hilos, prompts/wait/steer, aprobaciones (`accept*` exige `X-Hub-Action: 1`), uso, `overview`, SSE `events` |

### `GET /api/opencode/overview` (isla / homelab-hub)

Vista global de solo lectura: cada sesión **activa** (`/api/session/active`) de cada lado con `[opencode.<lado>]`, mapeada al worktree cuyo path es su directorio (match exacto, mismo lado). Máximo 2 ssh por lado (`/session/active`, y un script con `/session/{id}` + `/session/{id}/permission` por id; tope 20 sesiones → `truncated`). Sin auth, como el resto del hub.

- `sides[]`: `{side, configured, up, error, checked_at, took_ms, truncated, partial}`; `error` es un código: `offline | down | timeout | auth | not_configured | error`. Lado sin config → `not_configured` (nunca 500). `partial` (bool, siempre presente): el lado respondió (`up:true`) pero a alguna sesión listada le faltó `/session/{id}` o `/permission` (lookup fallido, timeout o la ronda 2 entera falló) → su estado/pendientes pueden estar incompletos; un consumidor no debe tratarlo como dato limpio.
- Ronda 2 con tope global de 12 s: cada curl recibe `min(5, restante)`; lo que ya no cabe sale como curl 28 / http 000 (→ `partial`).
- `sessions[]`: `{side, session, project, worktree_id, managed, state: running|waiting, pending, updated}`; worktree externo → `managed:false`, sin `worktree_id`; dir desconocido → también sin `project`.
- `permissions[]`: `{side, id, session, project, worktree_id, action}`.
- **Nunca** títulos, directorios, `resources`, `save` ni mensajes.
- Cache 5 s (`cached:true`), `?fresh=1` salta el TTL pero nunca un resultado de menos de 2 s, refresh *single-flight* (mientras corre uno, los demás reciben el anterior), lado `offline` (ssh 255) sin reintento por 30 s. Sin trabajo de fondo: solo corre si alguien pide.
- Link a una sesión (web): `#/opencode?project=<p>&sel=<worktree_id>&session=<ses_…>` (solo worktrees gestionados). Sigue valiendo `#/opencode?side=<lado>&dir=<path>`; el módulo relee el hash en `hashchange`.

## Plugin de Hermes (`hermes-plugin/hub-work`)

- Hook `pre_llm_call`: inyecta el worktree activo en cada turno (lee `active.json`, sin red).
- Tools `hw_status`, `hw_use`, `hw_new`, `hw_sync`, `hw_rm` (el agente no tiene `discard`), `hw_validate`, `hw_report`.
- Instalación: `ln -s $PWD/hermes-plugin/hub-work ~/.hermes/plugins/hub-work && hermes plugins enable hub-work` y reiniciar el gateway.

### Hooks island (Shima)

- `on_human_input_request` / `on_human_input_resolved` (`hermes-plugin/hub-work/island.py`, solo stdlib):
  cada espera humana (aprobación, clarify, sudo, elicitation) se publica en
  `~/.hermes/cache/island/<perfil>-<pid>.json` (raíz compartida por todos los perfiles; override
  `HUB_WORK_ISLAND_DIR`). Formato `island-file v1`: `v, profile, pid, proc_start, updated_at, waiting[]`
  con `request_id, kind, session_id, platform, since`. **Nunca** `prompt`, `session_key` ni `outcome`.
- Escritura inline bajo lock, tmp + `os.replace`, archivo `0600`, dir `0700`; sin esperas = sin archivo.
  Un error de disco nunca llega al prompt. Entradas > 2 h se descartan; `register()` borra archivos de
  pids muertos o reusados (`proc_start` = campo 22 de `/proc/<pid>/stat`).
- Settings (`plugins.entries.hub-work.settings`): `island` (default `true`; `false` = sin hooks island) e
  `island_only` (default `false`; `true` = **solo** los hooks island, sin tools ni contexto: perfiles que
  no son de trabajo, p. ej. `coder`).
- Código nuevo requiere reiniciar `hermes-gateway` **y** `hermes-dashboard` (cachea plugins aparte); los
  CLI/TUI abiertos lo ven solo en sesiones nuevas.

## Desarrollo

```
cargo test && cargo clippy --all-targets
cargo build --release   # target/release/hw
python -m pytest hermes-plugin/tests -q   # plugin (stdlib; pytest + pyyaml solo para tests)
```

Licencia: MIT OR Apache-2.0.

## Web (Fase 3)

`web/` (React + Vite + Tailwind v4, dark/violeta, pensada para tablet y PC). `hub-server` sirve el build desde `~/.local/share/hub-work/web` (`HUB_WORK_WEB`); en el homelab se expone con `tailscale serve --bg --https=8796 http://127.0.0.1:8795`.

Es un **shell de homelab**: pantalla de inicio (lanzador de tiles) + módulos. Hash router propio (`src/lib/router.tsx`), riel lateral en ≥ md y barra inferior en pantallas angostas, kit de componentes en `src/ui/` (Button, Badge, Card, Tile, Sheet, Toast; estilo shadcn, objetivos táctiles ≥ 44 px).

- Añadir un módulo = una entrada en `src/modules/registry.tsx` (+ su carpeta en `src/modules/<id>/`). Sin `component` aparece como "Próximamente".
- **Work** (`modules/work`): el gestor de worktrees (abajo).
- **Sistema** / **Servicios** (`modules/system`): consumen homelab-hub vía el proxy same-origin de `hub-server`: `/api/homelab/*` → `http://127.0.0.1:8790/api/*` (`HUB_HOMELAB_URL` para cambiarlo; 502 si no responde).

Módulo Work:

- Contexto activo, worktrees por lado (server / WSL), crear desde rama existente, activar, gestionar externos.
- Dev server: levantar/parar (proceso desacoplado, log en `~/.local/state/hub-work/dev/<id>.log` del lado), logs en vivo, abrir app.
- "Abrir en PC" (botón principal, sirve desde la tablet): el hub corre el CLI de VS Code del PC vía interop de WSL (`pc_code`, `editor_remote` por lado: `wsl+Ubuntu` / `ssh-remote+homelab`); el deep link `editor_url` queda como enlace "aquí" solo en escritorio. Actualizar (fetch + ff-only; solo donde `update = true`).

```
cd web && npm ci && npm run build && rm -rf ~/.local/share/hub-work/web && cp -r dist ~/.local/share/hub-work/web
```

## Validación (Fase 4)

Clave por lado `validate = [{ name, cmd }, …]`. Cada check corre con `timeout 1800` en el worktree (en server con `server_prelude`). La API registra el reporte `running` y ejecuta fuera del lock del hub; la web hace polling, muestra badge (validado ✔ / ✘ / validando…) con detalle desplegable y botón **Validar**. Al reiniciar `hub-server`, los `running` huérfanos pasan a `interrupted`.

Flujo cron (deps/vulns), 100% en el server (la PC puede estar apagada):

```
git -C <clon-server> fetch -q origin main            # el hub nunca hace fetch; el cron sí, solo en el clon del server
hw new rh/deps/bump-YYYYMMDD --side server --origin cron --from origin/main   # rama NUEVA si no existe
# en el worktree: rm -rf node_modules && npm ci && npm install --save-exact <pkg>@<ver>
hw validate rh/deps/bump-YYYYMMDD                    # Yape server: tsc + lint + vitest + build (queued → poll hw report)
hw capture rh/deps/bump-YYYYMMDD                     # change set = git diff HEAD (trackeados) guardado por el hub
```

El cron nunca promueve ni usa "Actualizar main" (acciones humanas). Limpieza de sus propios worktrees
del server (promovidos o >3 días): `hw rm <id> --force --discard` (el `.patch` queda en el hub).
Medido en Yape (server, `limits` 6G/8G, 2026-12): validate 2m49s — tsc 10.9 s, lint 26.8 s,
test 106.5 s, build 24.8 s; pico por scope: tsc 1.49 GB, lint 2.19 GB, test 1.47 GB, build 3.60 GB, sin OOM.

## Change sets y "Promover a WSL"

- `hw capture <sel>` guarda el diff en `<state>/changesets/*.patch` + tabla `changesets`; `hw changeset <sel> [--diff]`.
- API: `POST /api/projects/{p}/worktrees/{sel}/capture`, `GET .../changeset`, `GET /api/changesets/{id}/diff`, `POST .../promote` (`{"at_base": bool}`).
- `hw promote <sel> [--at-base]`: con WSL online, crea la misma rama en un worktree gestionado de WSL desde su `main` local **sin fetch**; si ese `main` no contiene la base del cambio, se detiene (hacer fetch/pull en WSL) o, con `--at-base`, parte del commit exacto si existe allí. Aplica con `git apply --3way` y deja todo **sin commitear**. Rechaza si la rama o el path ya existen; si el patch no aplica, borra lo que creó.
- Web: la tarjeta muestra **Cambio listo: N archivos** con **Ver diff** y **Promover a WSL**. Plugin: `hw_capture`, `hw_changeset`, `hw_promote`.
- La promoción en la API es un **trabajo en segundo plano** (`POST .../promote` → `{changeset_id, status: "running"}`):
  el change set lleva `promote_status` (`running|ok|fail|interrupted`), `promote_step`
  (`preflight → worktree → apply → node_modules`), `promote_message` (error o avisos). Cuenta como
  trabajo pesado (`max_heavy_jobs`; lleno → rechazo), su `npm ci` en WSL corre dentro de `limits`
  (scope `hub-prom-<changeset>.scope`), aparece en Actividad (`kind = "promote"`) y un reinicio de
  hub-server la marca `interrupted`. `hw promote` (CLI) sigue siendo síncrono.
- `wsl_host = "local"` ejecuta el lado WSL en la misma máquina (tests).

### Poda de change sets

Al capturar y al arrancar hub-server se borran (fila + `.patch`) los change sets que están fuera
de los `changesets_keep` (default 20) más nuevos de su proyecto **o** tienen más de
`changesets_max_days` (default 30) días — **salvo** los de promoción pendiente o desconocida:
promoción `running`/`fail`/`interrupted`, nunca promovidos mientras su worktree exista, o promovidos
a un worktree WSL que siga registrado (la rama aún puede no estar commiteada/pusheada).

## "Actualizar main" (acción humana, solo web)

`GET /api/projects/{p}/base?bases=<sha,…>` → por lado: sha de `main`, rama del checkout, `dirty`,
`agent_ready` (lados con `agent_socket`), `contains` (¿`main` contiene cada base?) y el último intento.
`POST /api/projects/{p}/base/{server|wsl}/update` (requiere cabecera `X-Hub-Action: 1`, la pone la
web; sin CORS una página ajena no puede) → `{status: updated|up_to_date|needs_passphrase|fail, old_sha, new_sha, message}`.

- En el checkout principal del lado: rechaza si hay cambios; en `main` → `git fetch origin main` +
  `git merge --ff-only origin/main`; en otra rama → `git fetch origin main:main` (solo ff). Nunca
  merge commits ni resolución de conflictos. Errores en español con el stderr de git (divergido,
  cambios, auth, red, PC apagado).
- Server: auth git vía `server_prelude`. WSL: `agent_socket` (ssh-agent persistente) y opcional
  `ssh_key` (default: primer `IdentityFile` existente de `ssh -G <github_host>`; `github_host` opcional,
  default = host de `origin`, si no `github.com`). "Llave cargada" significa que la **huella de esa llave**
  (`ssh-keygen -lf <llave>.pub`) aparece en `ssh-add -l`: otras llaves del agente (p. ej. la de homelab que
  añade `AddKeysToAgent`) no cuentan y se muestran solo como info. Si falta, la web pide la passphrase (input password); se envía una vez y hub-server corre
  `ssh-add -t 7200` con un `SSH_ASKPASS` temporal que **no contiene el secreto** (lo lee de la env
  `HUB_PP` heredada) y responde una sola vez (passphrase errónea → falla, no bucle). La passphrase
  viaja solo por el **stdin** del script (no en argv/ps), nunca a disco, logs, DB, actividad ni
  mensajes (se enmascara por si acaso) y se pone a cero en memoria al terminar.
- No es herramienta del plugin ni comando de agentes: actualizar main en WSL es decisión de Raul.
- Preflight git (WSL: "Actualizar main", "Promover a WSL", estado de firma): `git config --list` + un
  `git apply --stat` de un parche de una línea (carga la config de merge sin tocar nada). Detecta
  config ilegible **y valores que la versión de git no soporta** (`merge.conflictStyle=zdiff3` con git
  2.34 pasa `config --list` pero rompe apply/merge/checkout) → error claro en español (exit 94).


## "Desbloquear firma" (acción humana, solo web)

Chip global **Firma: 1h 42m** (cabecera, junto a actividad; verde, ámbar < 15 min, gris bloqueada) y franja
"Firma WSL" en Work junto a "Actualizar main". Al tocarlos se abre la hoja con la passphrase.

- `POST /api/wsl/unlock` (`X-Hub-Action: 1`; body `{passphrase, ssh?, ssh_passphrase?}`): la passphrase va por
  **stdin** a `gpg --batch --pinentry-mode loopback --passphrase-fd 0 --local-user <user.signingkey> --clearsign /dev/null`
  en WSL; queda en gpg-agent con su TTL normal. Nunca en args/env/archivos/logs/DB (test con llave GPG
  desechable en un `GNUPGHOME` temporal + chequeo de `ps`). Loopback lo permite gpg-agent por defecto
  (`no-allow-loopback-pinentry` no está puesto): no se toca `gpg-agent.conf`. Si la firma ya está en caché
  no se toca (el tiempo no cambia). Casilla opcional: cargar también la llave SSH (`ssh-add -t 7200`, mismo
  askpass de un solo uso que "Actualizar main"; passphrase SSH vacía = la misma). Errores en español
  ("Passphrase incorrecta…"). No es tool del plugin ni comando del CLI.
- `GET /api/wsl/unlock`: un solo `ssh wsl-pc` (~250 ms), caché 10 s (30 s si offline, single-flight, sin
  reintentos). Estado real = `KEYINFO --list` (flag cached de los keygrips con capacidad de firma) y
  `ssh-add -l` (fila **SSH GitHub**: cargada solo si la huella de la llave de GitHub está en el agente;
  la respuesta incluye `ssh_key`, `ssh_fingerprint`, `ssh_other_keys`); tiempo restante = marca registrada en WSL `~/.local/state/hub-work/unlock.json`
  (`{gpg_at,gpg_ttl,gpg_source,ssh_at,ssh_ttl,ssh_source}`), escrita por el hub (también al cargar la llave
  en "Actualizar main") y por la terminal vía `scripts/hub-unlock-record` (instalado en WSL `~/.local/bin`).
  Cached sin marca vigente → "desbloqueada (tiempo desconocido)"; marca vigente pero no cached → bloqueada.
- Regla de expiración (gpg-agent): una entrada cae si `último uso + default-cache-ttl` o
  `desbloqueo + max-cache-ttl` pasan. Con la config de Raul (`default = max = 7200`) la expiración es
  exactamente `desbloqueo + 7200`; si `default < max`, el hub muestra "≤" (cota superior).
- El cliente cuenta hacia atrás desde `remaining_s` (sin desfase de reloj con WSL). Hub-server refresca
  cada 5 min y publica `~/.local/state/hub-work/unlock_status.json`, que el plugin de Hermes usa para el
  contexto ("Firma WSL: desbloqueada (1h38m restantes)" / "bloqueada") — solo estado.
- Hook de terminal (script de Raul `unlock_signing_session.sh`): llama
  `~/.local/bin/hub-unlock-record gpg <max-cache-ttl> terminal` solo si la llave no estaba ya en caché, y
  `… ssh <ttl> terminal` tras `ssh-add -t`.

## Heavy-job limit, queue and resource containment

- `max_worktrees` (per project) caps managed worktrees (Yape: 10). Idle worktrees only cost disk.
- `max_heavy_jobs` (global, default 2) caps concurrent **heavy jobs**: running validations
  plus dev servers started by the hub on the server. When full:
  - `validate` is **queued** (report status `queued`, FIFO, `queue_position` in the API/UI);
    hub-server starts it automatically when a slot frees. The queue survives restarts
    (only `running` rows become `interrupted`).
  - `dev start` is **refused** with a clear error (a dev server is long-lived; queueing it
    would start it at a surprising time).
- Per-side `limits` run every hub job (each check, each dev server) in a transient systemd
  user scope under `hub-heavy.slice` (named `hub-val-<report>-<n>.scope` / `hub-dev-<id>.scope`):
  `memory_high`, `memory_max`, `cpu_quota`, `io_weight`, `nice`, plus slice-wide
  `slice_memory_max` / `slice_memory_high` / `slice_cpu_quota` so the *sum* is bounded.
  WSL only delegates `memory pids`: use memory limits only there. Falls back to plain `nice`
  where `systemd-run --user` is unusable.
- Tool throttles live in the check commands (e.g. `npx vitest run --maxWorkers=4`).
  Measured on Yape (#19, server): unlimited vitest peak 4.74 GB / 158.7 s →
  `--maxWorkers=4` + MemoryHigh 6G/MemoryMax 8G/CPUQuota 600% peak 1.63 GB / 185.0 s, no OOM.
- `contain_external = true` (server): tsc/lint/test/build processes found by the scanner that
  the hub didn't start (agents, manual runs) are moved into the slice (D-Bus
  `StartTransientUnit` with their PIDs) — only this user's processes inside its `user@`
  systemd tree; anything else is shown uncontained.

## Activity monitor

`GET /api/activity` → `{running, queued, recent, heavy_running, max_heavy_jobs, offline, slices}`.
Sources, merged and de-duplicated per (worktree, kind):
- `hub`: validations run by the hub. Live output: `GET /api/activity/reports/{id}/log`
  (tee'd to `~/.local/state/hub-work/runs/<id>.log` on that side).
- `hook`: the Hermes plugin's `pre_tool_call`/`post_tool_call` on `terminal` report heavy
  commands whose `cd`/`workdir`/`ssh wsl-pc 'cd …'` targets a known worktree
  (`POST /api/activity/hook/{start,end}`, roots from `GET /api/activity/roots`). Fire-and-forget
  threads, 2 s timeouts, never raise. Output tail arrives at the end; background terminal
  processes have no log file on the local backend, so they show elapsed/ETA and close when
  the scanner stops seeing them.
- `scan`: hub-server lists processes on the server and WSL (one `find /proc` round-trip per
  side, WSL skipped 60 s after an offline) whose cwd is inside a known worktree and whose
  cmdline is tsc/eslint/vitest/jest/next build…; every 5 s while the web is watching,
  every 30 s otherwise.
Progress = elapsed / mean historical duration of the same check kind in the project
(reports + finished activities); indeterminate without history. Slice usage (memory current/max,
CPU %, tasks) is reported per side. Plugin tool: `hw_activity`.

## Proyectos (multi-proyecto)

Cada proyecto es un bloque `[projects.<nombre>]` con sus lados (`server`, `wsl`) y su política:

- `server_clone = "readonly" | "normal"` (por proyecto). `readonly` (Yape): el clon del server
  no puede commitear ni pushear — push URL `DISABLED` + `pre-commit` que falla, enlazado con un
  `core.hooksPath` **absoluto** (uno relativo se resuelve dentro de cada worktree, donde no
  existe, y los commits pasaban). `hw new` en el server lo verifica/repara; `hw project guard
  <p> [--fix]` a mano. `normal` (proyectos personales): el server puede commitear y pushear.
- Por lado: `env_files = [".env"]` (copiados del checkout principal si existen),
  `post_create = [...]` (hooks tras node_modules + env; `{repo}` `{path}` `{port}`; fallos =
  avisos). Ej. Yape: copiar `.husky/_` (generado y gitignorado) para que los hooks de git corran
  en worktrees nuevos. `setup` sigue aceptándose como alias de `post_create`.

```sh
hw project add ~/projects/yomeru            # detecta stack y propone el bloque (dry run)
hw project add ~/projects/yomeru --yes      # lo añade a config.toml (backup al lado)
hw project add https://github.com/x/y.git   # URL: clona en ~/work-hub/clones/<n> (solo server)
hw project add ~/Repo --side wsl --readonly # lado WSL / política readonly
hw project ls | use <p> | rm <p> [--yes] | guard <p> [--fix]
```

Detección (raíz y un nivel): `package.json` + lock → node npm/pnpm/yarn (install, tsc/typecheck,
lint, test, build, dev con `{port}`, watch vitest/jest; avisa de `.nvmrc`), `Cargo.toml` → rust
(fmt/clippy/test con `CARGO_TARGET_DIR` compartido por proyecto), `pyproject.toml` + `uv.lock` →
python uv (`uv sync`, ruff, pytest); monorepos mezclados (p. ej. yomeru `backend/` uv +
`frontend/` npm) generan checks `dir:check`. `port_base` = primer bloque de 100 libre desde 3100
(evita 3000, 5173, 7788, 8790, 8795, 8796). El bloque es un punto de partida: se ajusta a mano.
`hw project rm` solo edita config.toml (nunca borra archivos) y se niega si quedan worktrees.

**Proyecto activo**: `hw project use`, el selector de la web o el último `use`; se guarda en
`active_project.json` con el último worktree activo de cada proyecto (volver a un proyecto
restaura su worktree). Es el valor por defecto de `hw`, de las tools `hw_*`, de la línea de
contexto del plugin de Hermes y de la barra de Zellij. API: `GET/POST /api/active-project`.
hub-server relee config.toml cuando cambia (no hace falta reiniciarlo).

## Etiquetas IA por worktree

Cada rama (clave `project + branch`; `@<path>` si está detached) tiene un **título corto** (≤6 palabras) y un **resumen** (≤200 caracteres) en español, generados por un Ollama local (`[ai]` en `config.toml`, ver `examples/config.toml`).

- **Cuándo**: un worker de `hub-server` revisa cada `interval_s` (300 s) los worktrees de todos los proyectos (server primero; si WSL está offline, se salta ese lado) y llama al modelo **solo si el HEAD cambió** desde la última etiqueta. Llamadas secuenciales, `think: false`, `keep_alive` corto (30 s: la GPU se comparte con ComfyUI), salida JSON forzada con `format`, límites recortados en código.
- **Entrada**: nombre de rama, commits `merge-base(origin/HEAD|origin/main|main)..HEAD` (máx 20), `git diff --stat`, rutas cambiadas (incl. no trackeadas) e info del último change set. Sin commits ni cambios → describe la intención por el nombre de la rama.
- **Ollama caído**: etiqueta `null` (o la anterior), `label.error` con el motivo y backoff exponencial 60 s → 30 min; nunca un bucle de reintentos. `enabled = false` → el worker no hace nada.
- **Manual gana**: `PUT /api/projects/{p}/worktrees/{sel}/label` `{title, summary}` (vacío/`null` borra esa parte y vuelve la de IA); `POST …/label/regenerate` fuerza regenerar en la próxima pasada (inmediata desde la web). CLI: `hw label <sel> [--title T] [--summary S] [--clear] [--regen]` (`--regen` desde CLI espera la siguiente pasada del worker).
- **Dónde se ve**: campo `label` de cada worktree en `GET …/worktrees` (`title, summary, source: manual|ai, head, stale, error, model, ms, at`), `title`/`summary` en `/api/zellij/picker` (Alt+p) y en `/api/active` / `/api/active-project`, línea `↳ título` en `hw ls`, tarjeta web bajo el nombre de la rama (lápiz = editar, ↻ = regenerar) y el contexto del plugin de Hermes ("About this branch: …").

## Zellij (Fase B)

Layouts por worktree generados por el hub + plugin WASM de estado con sincronización
de "activo" en ambos sentidos.

### Layouts

```sh
hw layout 19                 # un worktree (id o rama): una pestaña con su nombre de rama
hw layout --all              # todos los worktrees gestionados, foco en el activo
hw layout 19 --viewer server # generado para un Zellij que corre en el server
HUB=https://<host>.<tailnet>.ts.net:8796   # URL del hub (nombre de `tailscale serve` + puerto https)
curl -s $HUB/api/projects/yape/worktrees/19/layout > wt.kdl
curl -s $HUB/api/zellij/layout > hub.kdl   # = --all (o /api/projects/{p}/layout)
```

**URL del hub** (`<host>.<tailnet>.ts.net` = tu nombre MagicDNS): los layouts le pasan al plugin
`hub_url` = `[zellij] hub_url` si está definido; si no, `https://` + la primera entrada de
`allowed_hosts` (el mismo `host:puerto` que ya acepta el hub). Sin ninguno de los dos, `hw layout`
y `/api/.../layout` fallan con un error que dice qué configurar: no hay host por defecto.
`hwz-pick` usa `$HUB_WORK_URL` o, si no está, el `hub_url` de `~/.config/zellij/layouts/hub.kdl`.

Cada pestaña: `shell` (55 %) + pila con `dev` (tail -F del log del dev server que arranca el hub,
`~/.local/state/hub-work/dev/<id>.log` del lado del worktree), `tests` (`watch_cmd` del lado;
**arranca suspendido**, Enter para lanzarlo — nada pesado corre solo) y `lazygit` (si no está
instalado en ese lado, avisa y deja un shell). Arriba la tab-bar, abajo el plugin `zellij-hub`.

- Worktree del mismo lado que Zellij (`[zellij].viewer`, por defecto `wsl`): `cwd` local.
- Worktree del otro lado: los paneles entran por ssh (`ssh -t homelab …` desde WSL — el mismo
  alias que usa VS Code Remote-SSH; `ssh -t wsl-pc …` si Zellij corre en el server). Si ssh
  falla, el panel muestra el error y queda en "Enter para reintentar": no hay reintentos solos.
- Nombre de pestaña = rama; si una rama existe en varios lados se añade ` @side` (y ` #id` si
  sigue ambigua). El hub es la única fuente de esos nombres (`/api/zellij/status` los publica).

Config (opcional, valores por defecto):

```toml
[zellij]
viewer = "wsl"
server_host = "homelab"
plugin = "file:~/.config/zellij/plugins/zellij-hub.wasm"
# hub_url = "https://<host>.<tailnet>.ts.net:8796"   # sin definir: "https://" + allowed_hosts[0]

[projects.yape.server]
watch_cmd = "npx vitest --maxWorkers=2"   # panel tests (suspendido al abrir)
```

### `hwz`: terminal normal + Alt+p (WSL)

`hwz` abre (o se une a) la sesión `hub` con **una pestaña de terminal normal** en `~`
(`hw layout --base` / `GET /api/zellij/layout/base`); las pestañas de worktree se abren solo
cuando se piden. Atajos directos (sin modos) sobre el preset `default` de Zellij 0.46.1 — los
modos Ctrl siguen igual (`zellij/config-hwz.kdl`, añadido al final de `~/.config/zellij/config.kdl`):

| Tecla | Acción |
|---|---|
| Alt+t | pestaña nueva (terminal normal) |
| Alt+1…9 | ir a la pestaña N |
| Alt+w | cerrar pestaña (pregunta s/N) |
| Alt+n | panel nuevo (del preset) |
| Alt+flechas | mover foco (izq/der saltan de pestaña en el borde; del preset) |
| Alt+p | selector del hub (reemplaza `TogglePaneInGroup` del preset) |

Alt+p = `zellij/hwz-pick` en un panel flotante: `GET /api/projects` + `GET /api/projects/{p}/worktrees`
por proyecto (TODOS los worktrees, gestionados y no gestionados marcados `externo`; orden: activo
del hub, luego gestionados, luego externos; con lado, estado git y última validación) → `fzf` →
Enter enfoca la pestaña
si ya está abierta o crea una con el layout del worktree (`zellij action new-tab --layout`);
los worktrees del server entran por `ssh -t homelab`. Se eligió script + fzf en vez de un modo
nuevo del plugin wasm: búsqueda difusa gratis, sin UI ni manejo de teclas en wasm, y usa las
mismas acciones CLI de Zellij que se pueden probar headless. Requiere curl, jq y fzf en WSL.
**Zellij es de solo lectura respecto al worktree activo del hub**: ni cambiar de pestaña ni
Alt+p hacen `POST use`. El activo solo lo cambian el hub (web/API), `hw use` o el agente
(`hw_use`); Zellij solo lo sigue (enfoca su pestaña) y lo muestra en la barra.

`hwz` (`zellij/hwz` → `~/.local/bin/hwz`) siempre arranca limpio: si la sesión `hub` está viva
(adjunta en otro lado o desacoplada) se adjunta a ella; si está `EXITED` (resucitable desde la
caché de serialización) la borra con `zellij delete-session --force hub` y crea una nueva con el
layout base. No se desactiva `session_serialization` globalmente (afectaría a otras sesiones);
si se quisiera, la opción de 0.46.1 es `session_serialization false` en `config.kdl`.

Instalación WSL: `zellij-hub.wasm` → `~/.config/zellij/plugins/`, `hwz`, `hwz-pick` y `hwz-close-tab` →
`~/.local/bin/`, `config-hwz.kdl` al final de `config.kdl`, `hwz-refresh` baja el layout base.
Test headless: `zellij/e2e/e2e-wsl.sh` (tmux + XDG aislados + hub simulado).

### Plugin `zellij-hub` (crates/zellij-hub, wasm32-wasip1, zellij-tile =0.46.1)

Barra de 1 línea: `proyecto · ● rama · lado · heavy n/max · ✓ ok │ atajos Alt` de la pestaña
enfocada (`●` = es el activo del hub, `○` = no). Pestañas normales muestran el activo del hub
(o `terminal · Alt+p abre un worktree` si no hay); los atajos se recortan si no caben.

- Solo la instancia de la pestaña enfocada consulta el hub (una por pestaña ≠ N pollers):
  `GET /api/zellij/status` cada 5 s (solo DB + /proc en el hub, sin git ni ssh).
- Fallo → backoff exponencial 10/20/40/60 s y un discreto `hub offline`; sin reintentos en ráfaga.
- Zellij → hub: nada. Enfocar una pestaña nunca cambia el activo del hub (solo lectura; `○`
  en la barra = esa pestaña no es el activo).
- Hub → Zellij: cuando el activo del hub *cambia* (`hw use`, web, agente) y hay una pestaña
  abierta de ese worktree, salta a ella. El primer poll de una instancia es solo línea base.

Build (en el server):

```sh
rustup target add wasm32-wasip1
cd crates/zellij-hub
cargo test --lib && cargo clippy --target wasm32-wasip1 --all-targets -- -D warnings
cargo build --release --target wasm32-wasip1
# → crates/zellij-hub/target/wasm32-wasip1/release/zellij-hub.wasm (~1.3 MB)
```

Instalación en WSL (Raul; Zellij ≥ 0.46.1, misma versión que `zellij-tile`):

```sh
mkdir -p ~/.config/zellij/plugins ~/.config/zellij/layouts
scp homelab:projects/hub-work/crates/zellij-hub/target/wasm32-wasip1/release/zellij-hub.wasm ~/.config/zellij/plugins/
curl -s https://<host>.<tailnet>.ts.net:8796/api/zellij/layout > ~/.config/zellij/layouts/hub.kdl
zellij --layout hub          # o: zellij -s hub --new-session-with-layout ~/.config/zellij/layouts/hub.kdl
```

La primera vez el plugin pide permisos (ReadApplicationState: pestañas/paneles;
ChangeApplicationState: `go_to_tab_name`/`set_selectable`; WebAccess: solo `GET status`):
enfocar la barra y pulsar `y`; Zellij los recuerda. Recargar el wasm en una sesión viva sin
cerrarla (verificado en 0.46.1, recarga en sitio sin duplicar paneles):
`zellij action start-or-reload-plugin -c hub_url=https://<host>.<tailnet>.ts.net:8796 file:$HOME/.config/zellij/plugins/zellij-hub.wasm`
(la `-c` debe coincidir con la config del layout). Alternativa: salir (Ctrl+q) y `hwz`. Para regenerar tras crear o
borrar worktrees: vuelve a bajar `hub.kdl` (o `zellij action new-tab --layout wt.kdl` para
añadir solo uno). Para usar el plugin en layouts propios:

```kdl
pane size=1 borderless=true {
    plugin location="file:~/.config/zellij/plugins/zellij-hub.wasm" {
        hub_url "https://<host>.<tailnet>.ts.net:8796"   // obligatorio: sin él la barra lo avisa
    }
}
```
