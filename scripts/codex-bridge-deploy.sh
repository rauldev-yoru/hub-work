#!/usr/bin/env bash
# Deploy deploy/windows/codex-bridge to the Windows PC through enishi and run
# install.ps1 (default) or uninstall.ps1 (--uninstall) there.
#
#   scripts/codex-bridge-deploy.sh [--device NAME] [--uninstall] [-- <script args>]
#
# Script args are PowerShell syntax, passed verbatim (single-quote them in bash):
#   scripts/codex-bridge-deploy.sh
#   scripts/codex-bridge-deploy.sh -- -Port 4510 -TaskName CodexBridge-test \
#       -InstallDir '"$env:LOCALAPPDATA\codex-bridge-test"' -NoEnvVar
#   scripts/codex-bridge-deploy.sh --uninstall -- -Port 4510 -TaskName CodexBridge-test \
#       -InstallDir '"$env:LOCALAPPDATA\codex-bridge-test"' -Purge
#
# Env: ENISHI (default: enishi on PATH), ENISHI_DEVICE (default windows-home).
# Needs an enishi identity allowed to exec on the device (same as `enishi -d <device> exec`).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
src="$here/deploy/windows/codex-bridge"
enishi="${ENISHI:-enishi}"
device="${ENISHI_DEVICE:-windows-home}"
mode=install
while [ $# -gt 0 ]; do
  case "$1" in
    --device) device="$2"; shift 2 ;;
    --uninstall) mode=uninstall; shift ;;
    --) shift; break ;;
    -h|--help) sed -n '2,16p' "$0"; exit 0 ;;
    *) echo "unknown option: $1 (script args go after --)" >&2; exit 2 ;;
  esac
done
pass="$*"

ps() { # run a PowerShell snippet on the PC (EncodedCommand = no quoting layers)
  local b64
  b64=$(printf '%s' "\$ProgressPreference = 'SilentlyContinue'; $1" | iconv -f UTF-8 -t UTF-16LE | base64 -w0)
  "$enishi" -d "$device" exec --raw --timeout "${2:-180}" -- \
    powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand "$b64"
}

# staging dir on the PC (fresh copy every run)
stage=$(ps '$d = Join-Path $env:TEMP "hub-work-codex-bridge"; if (Test-Path $d) { Remove-Item $d -Recurse -Force }; New-Item -ItemType Directory -Path $d | Out-Null; [Console]::Out.Write($d)' 60 | tr -d '\r\n')
[ -n "$stage" ] || { echo "could not create the staging dir on the PC" >&2; exit 1; }
echo "staging: $stage"

tar czf - -C "$src" . | "$enishi" -d "$device" exec --raw --timeout 60 --cwd "$stage" -- \
  'C:\Windows\System32\tar.exe' -xzf -

script=install.ps1
[ "$mode" = uninstall ] && script=uninstall.ps1
# run it, then drop the staging copy (install.ps1 copies what it needs)
ps "\$ErrorActionPreference = 'Stop'; & (Join-Path '$stage' '$script') $pass; \$rc = \$LASTEXITCODE; Set-Location \$env:TEMP; Remove-Item -LiteralPath '$stage' -Recurse -Force -ErrorAction SilentlyContinue; exit \$rc" 240
