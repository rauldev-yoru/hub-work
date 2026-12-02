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

## Plugin de Hermes (`hermes-plugin/hub-work`)

- Hook `pre_llm_call`: inyecta el worktree activo en cada turno (lee `active.json`, sin red).
- Tools `hw_status`, `hw_use`, `hw_new`, `hw_sync`, `hw_rm` (el agente no tiene `discard`).
- Instalación: `ln -s $PWD/hermes-plugin/hub-work ~/.hermes/plugins/hub-work && hermes plugins enable hub-work` y reiniciar el gateway.

## Desarrollo

```
cargo test && cargo clippy --all-targets
cargo build --release   # target/release/hw
```

Licencia: MIT OR Apache-2.0.
