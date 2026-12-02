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

## Desarrollo

```
cargo test && cargo clippy --all-targets
cargo build --release   # target/release/hw
```

Licencia: MIT OR Apache-2.0.
