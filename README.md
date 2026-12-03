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

| Método | Ruta | |
|---|---|---|
| GET | `/api/health`, `/api/projects`, `/api/active` | |
| GET / POST | `/api/projects/{p}/worktrees` | listar / crear `{branch, side, origin}` |
| POST | `/api/projects/{p}/sync`, `/use`, `/adopt` | `{sel}` en use/adopt |
| DELETE | `/api/projects/{p}/worktrees/{sel}?force=&discard=` | dry run sin `force` |
| POST | `/api/projects/{p}/worktrees/{sel}/validate` | arranca en segundo plano → `{report_id, status: running}` |
| GET | `/api/projects/{p}/worktrees/{sel}/report` | último reporte (`running`/`ok`/`fail`/`interrupted`) |

## Plugin de Hermes (`hermes-plugin/hub-work`)

- Hook `pre_llm_call`: inyecta el worktree activo en cada turno (lee `active.json`, sin red).
- Tools `hw_status`, `hw_use`, `hw_new`, `hw_sync`, `hw_rm` (el agente no tiene `discard`), `hw_validate`, `hw_report`.
- Instalación: `ln -s $PWD/hermes-plugin/hub-work ~/.hermes/plugins/hub-work && hermes plugins enable hub-work` y reiniciar el gateway.

## Desarrollo

```
cargo test && cargo clippy --all-targets
cargo build --release   # target/release/hw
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
- VS Code por deep link (`editor_url`), actualizar (fetch + ff-only; solo donde `update = true`).

```
cd web && npm ci && npm run build && rm -rf ~/.local/share/hub-work/web && cp -r dist ~/.local/share/hub-work/web
```

## Validación (Fase 4)

Clave por lado `validate = [{ name, cmd }, …]`. Cada check corre con `timeout 1800` en el worktree (en server con `server_prelude`). La API registra el reporte `running` y ejecuta fuera del lock del hub; la web hace polling, muestra badge (validado ✔ / ✘ / validando…) con detalle desplegable y botón **Validar**. Al reiniciar `hub-server`, los `running` huérfanos pasan a `interrupted`.

Flujo cron (deps/vulns): tras el push de la rama → `hw new <rama> --side server --origin cron && hw validate <rama>`; el reporte queda en la web.
