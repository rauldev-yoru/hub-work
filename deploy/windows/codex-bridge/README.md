# codex-bridge (Windows PC side)

Keeps **one shared Codex app-server** running on the PC, so the Codex desktop app
(Store package `OpenAI.Codex`) and hub-work talk to the same server: same threads,
live events and approvals.

- PowerShell 5.1 + Task Scheduler only (no Python/Node on the PC).
- The server is the `codex.exe` bundled with the app, started with the app's own
  flags plus `--listen ws://127.0.0.1:<port>` (loopback only, no ws auth: the app
  cannot send a token).
- The app is pointed at it by the user env var
  `CODEX_APP_SERVER_WS_URL=ws://127.0.0.1:<port>`.
- Nothing here ever stops or restarts the Codex app.

## Install / update

From the repo, on the server (ships the folder through enishi):

```bash
scripts/codex-bridge-deploy.sh                     # real install, port 4500
scripts/codex-bridge-deploy.sh --uninstall          # remove it again
```

Or on the PC, from this folder:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

| Parameter | Default | |
|---|---|---|
| `-InstallDir` | `%LOCALAPPDATA%\codex-bridge` | scripts, `flags.json`, `status.json`, `logs\` |
| `-Port` | `4500` | `ws://127.0.0.1:<Port>` |
| `-TaskName` / `-TaskPath` | `CodexBridge` / `\HubWork\` | scheduled task |
| `-NoEnvVar` | off | don't set `CODEX_APP_SERVER_WS_URL` (tests) |
| `-Force` | off | rewrite `flags.json` from `flags.default.json` |

`install.ps1` is idempotent. Re-running it stops the old supervisor (the server
keeps running and the new supervisor adopts it), re-registers the task and starts it.

The app reads `CODEX_APP_SERVER_WS_URL` only when it starts. Close it normally
(tray, Quit) and open it again whenever it suits you. If the server is down the
app waits on its splash screen and reconnects by itself about 5 s after the server
is back.

Isolated test install (does not touch the real one):

```powershell
.\install.ps1 -TaskName CodexBridge-test -Port 4510 -InstallDir "$env:LOCALAPPDATA\codex-bridge-test" -NoEnvVar
.\uninstall.ps1 -TaskName CodexBridge-test -Port 4510 -InstallDir "$env:LOCALAPPDATA\codex-bridge-test" -Purge
```

## Uninstall

`uninstall.ps1` (same parameters, plus `-Purge`) ends and removes the task. It stops
the supervisor, and then stops the server, but only after checking that the
server's command line contains `--listen ws://127.0.0.1:<Port>`. It removes the env
var only when the var still points at this port. It keeps `logs\` and `flags.json`
unless you pass `-Purge`.

## Scheduled task

- Runs as the current user, interactive, least privilege (no UAC prompt).
- Triggers: at logon, plus a watchdog every 5 min. `MultipleInstances=IgnoreNew`,
  and the supervisor also holds a per-port mutex, so there is never a second
  supervisor.
- No time limit, runs on battery, `StartWhenAvailable`, hidden. Restart on
  failure is set to 999 tries, 1 min apart.
- Action: `conhost.exe --headless powershell.exe ... -File codex-bridge.ps1`.
  Headless conhost never creates a console window, so nothing flashes at logon.
  The server is started through WMI with `ShowWindow=0`, so it has no window
  either.
- Stopping the task kills only the `conhost` host. The supervisor goes on running.
  `install.ps1` and `uninstall.ps1` stop it by matching its command line.
- `conhost` exits with 0 even when the supervisor is killed, so restart on
  failure does not fire. The 5-minute watchdog is what brings the supervisor back.

## Files

| File | |
|---|---|
| `codex-bridge.ps1` | the supervisor |
| `flags.default.json` | default server argument template |
| `flags.json` | live template. Placeholders: `{APPX}` (app install dir, changes on every app update), `{CODEX_HOME}` (`%USERPROFILE%\.codex`), `{PORT}`. The supervisor always appends `--listen ws://127.0.0.1:<Port>` itself |
| `status.json` | current state (below), rewritten atomically every 5 s |
| `logs\supervisor.log` | timestamped events; rotated at 1 MB, 3 kept |
| `logs\server.out.log`, `server.err.log` | server stdout/stderr; rotated at each server start, 3 kept |
| `test-overrides.json` | **test only**, see below |

## status.json

| Field | Meaning |
|---|---|
| `schema` | `1` |
| `state` | `starting`, `running`, `backoff` (waiting to restart after an exit or failed start), `port_in_use` (another process owns the port), `app_missing` (no `OpenAI.Codex` package / `codex.exe`), or `stopped` (supervisor exited cleanly) |
| `server_pid` | pid of the `codex.exe` app-server |
| `port` | listen port |
| `started_at` | server start time (UTC, ISO 8601) |
| `restarts` | server restarts done by this supervisor process |
| `last_exit_code` | exit code of the last server exit (`-1` = killed) |
| `last_error` | last problem, `null` once healthy again |
| `app_version` | newest installed Codex app version |
| `codex_exe` | binary used for new starts |
| `supervisor_pid`, `supervisor_version` | the supervisor |
| `updated_at` | last write (UTC). If it is older than about 15 s, the supervisor is not running |
| `adopted` | `true` = the server was already running and was taken over |
| `server_app_version` | app version of the running server binary |
| `last_restart_reason` | `initial`, `exit code N`, `app update A -> B`, `unhealthy`, `adopted` |

## Behaviour

- Checks every 5 s. A server exit is seen at once. The server is healthy when
  `GET http://127.0.0.1:<Port>/readyz` returns 200. A server that stays alive but
  not ready for 2 min is killed and restarted.
- Restart backoff after an exit: 2, 4, 8 ... 60 s. It goes back to 2 s after
  10 min healthy. `port_in_use` and `app_missing` retries use their own 2 to 60 s
  backoff, which resets once the condition clears.
- Checks the app version every 60 s. When the app updates, the server is restarted
  on the new binary and the reason is logged. The app reconnects within seconds.
- If a `codex.exe` whose command line contains `--listen ws://127.0.0.1:<Port>` is
  already listening, the supervisor adopts it instead of starting a second one.
- If the supervisor dies, the server keeps running.

## Troubleshooting

| You see | It means / do this |
|---|---|
| App stuck on its splash screen | Nothing is serving the port. Check `status.json` `state` and `logs\supervisor.log`. The app reconnects by itself once the server is back. |
| `state: port_in_use` | Another program owns the port (`last_error` names the pid). Stop it, or run `uninstall.ps1` and then `install.ps1 -Port <other>` (this also moves the env var). |
| `state: app_missing` | The Codex app is not installed, or is being updated. The supervisor starts the server as soon as the app is back. |
| `state: backoff` with `restarts` going up | The server keeps crashing. Read `logs\server.err.log` (`.1` and `.2` hold the earlier runs). A bad `flags.json` is a common cause; reset it with `install.ps1 -Force`. |
| `updated_at` older than about 15 s | The supervisor is not running. The watchdog restarts it within 5 min, or run `Start-ScheduledTask -TaskPath \HubWork\ -TaskName CodexBridge`. |
| App still uses its private server | The env var is missing, or the app was not restarted since it was set. Check `[Environment]::GetEnvironmentVariable('CODEX_APP_SERVER_WS_URL','User')`. |
| Codex's own "create thread / send to thread" tools are gone | Expected, see below. |

## Known limitation: `codex_app` MCP

The app gives its private server a tools pipe and token for the `codex_app` MCP
(Codex's own `create_thread` / `send_message_to_thread` tools). A server the app did
not spawn cannot get them, so the shared server runs with
`plugins.codex-app-tools@openai-bundled.mcp_servers.codex_app.enabled=false`.
Leaving it enabled only adds a startup error to every thread. User MCPs,
`node_repl`, `cua_repl` and `codex_apps` keep working.

## Test-only overrides

`<InstallDir>\test-overrides.json` is read again on every app poll (every 60 s):

```json
{ "app_version": "99.0.0.0" }                 // fake an app update -> server restart
{ "package_name": "OpenAI.CodexMissingTest" } // fake a missing app -> app_missing
```

Delete the file to go back to normal; a faked version causes one more restart.
Never leave it in a real install.
