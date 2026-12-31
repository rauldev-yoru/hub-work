---
name: codex-bridge
description: Use when delegating work to Raul's Codex app via cx_*.
version: 0.1.0
license: MIT
metadata:
  hermes:
    tags: [codex, delegation, hub-work, personal]
---

# Codex bridge (cx_* tools)

Raul's Codex desktop app (Windows) and this agent share ONE Codex app-server through hub-work.
Threads you start appear live in his app; approvals reach both the app and the hub. You drive it
only through the `cx_*` tools (listed in the injected tools line; call them with `tool_call`).

The old bridge (`codexctl`, `codex-watchd`, `codex-ws`, the `codex-delegation` skill, quota cron
scripts) is retired: never call those scripts or suggest them.

## When to delegate
- Raul asks for it ("pásalo a Codex", "que lo haga Codex"), or a coding task in one of his
  personal projects is long enough to run on its own while you keep talking with him.
- Not for quick questions, reading a file, or anything you can answer directly.
- Send WHAT to do + context + "run the tests, do not commit". Show Raul the brief first unless
  he already told you exactly what to send.

## Starting a thread — `cx_new`
- Target: prefer `project=<alias>` (aliases live in the hub config; an unknown alias returns an
  error — ask Raul instead of guessing). Use `cwd` (absolute Windows path, `C:\...`) only when he
  gives one.
- Always pass a short `name` (≤ 40 chars is shown whole in your context line and in the app's
  sidebar). Without it the hub derives one from the prompt.
- `sandbox`: default `workspace-write`; `read-only` for analysis. Nothing else is accepted.
- `wait=true` (+ `timeout` ≤ 600 s) for short tasks; otherwise start async, tell Raul it is
  running, and collect later with `cx_wait`. Running turns also show in the injected
  `[hub-work] Codex:` line.

## Follow-ups
- `cx_prompt(thread, text)` starts a new turn when the thread is idle.
- 409 `turn_active` = a turn is still running: `steer=true` adds your text to THAT turn (course
  correction); otherwise `cx_wait` for it to finish, or `cx_interrupt` if Raul wants it stopped.
- `cx_threads(project?|cwd?)` finds existing threads (ids, names, status, pending approvals).

## Approvals (the rule)
- Raul answers approvals in the Codex app or on the hub tablet. The `[hub-work] Codex:` line lists
  pending ones (kind, thread, request id, age); `cx_approvals` shows the details (command, files,
  reason) — summarize them for Raul.
- You may `cx_reply(request, "accept", raul_approved=true)` ONLY after Raul explicitly OKs that
  specific request in chat. Never accept on your own, never reuse an earlier OK for a new request,
  and there is no "accept for session".
- He says no → `cx_reply(request, "decline")`. `cancel` aborts the turn's action.
- A 404 on reply = already answered (by Raul in the app, or expired): re-check, don't retry.

## Showing Raul a thread — `cx_focus`
Opens the thread in the app on his PC. Use it when he wants to see it or must answer an approval
in the app: the app receives everything live but only re-renders its sidebar and approval badge
when its window gains focus, so an unfocused app looks unchanged.

## Reading results
- `cx_wait` returns the turn status and the last agent message.
- `cx_messages(thread, n)` is NEWEST FIRST (turn outcome, then agent text, commands, file
  changes). Read from the top.
- `cx_diff(thread)` = the latest turn's diff (secret files redacted; long diffs are cut).
- Report to Raul what changed and what Codex ran (tests and their result), not the raw dump.

## Quota
`cx_usage` = rate limits (used %, window, reset time). Check it before a large task or when Raul
asks; if a limit is near, tell him before starting.

## Failure states (`cx_status`, or the error text of any cx_* call)
| State / error | Meaning | Tell Raul / do |
|---|---|---|
| `pc_offline` | His PC is asleep/off or unreachable | "Tu PC está apagada o dormida; Codex no está disponible." Don't retry in a loop. |
| `bridge_down` | PC is on but the Codex app-server is down | The PC supervisor restarts it (usually seconds, at most ~5 min). Say so; check `cx_status` once later. |
| `connecting` | Reconnecting | Retry once after a few seconds. |
| `not_configured` | The hub has no Codex section | Raul's hub config; nothing you can fix. |
| `hub-server unreachable` | hub-work itself is down | Tell Raul; don't fall back to other tools. |
