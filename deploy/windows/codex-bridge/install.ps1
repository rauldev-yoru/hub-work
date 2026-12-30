<#
.SYNOPSIS
  Install (or update) the hub-work codex-bridge supervisor. Idempotent.

.DESCRIPTION
  Copies the scripts to -InstallDir, writes flags.json (kept unless -Force),
  registers a scheduled task for the CURRENT user (interactive, least privilege,
  no UAC) and starts it. Unless -NoEnvVar, sets the user env var
  CODEX_APP_SERVER_WS_URL=ws://127.0.0.1:<Port> so the Codex desktop app uses the
  shared server the next time it starts. Never touches the Codex app process.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1

.EXAMPLE
  # isolated test install: other port, other dir, other task, no env var
  .\install.ps1 -TaskName CodexBridge-test -Port 4510 -InstallDir "$env:LOCALAPPDATA\codex-bridge-test" -NoEnvVar
#>
[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'codex-bridge'),
    [ValidateRange(1024, 65535)][int]$Port = 4500,
    [string]$TaskName = 'CodexBridge',
    [string]$TaskPath = '\HubWork\',
    [switch]$NoEnvVar,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$EnvVarName = 'CODEX_APP_SERVER_WS_URL'
$Url = "ws://127.0.0.1:$Port"
$Src = $PSScriptRoot
$InstallDir = [System.IO.Path]::GetFullPath($InstallDir)
if (-not $TaskPath.StartsWith('\')) { $TaskPath = '\' + $TaskPath }
if (-not $TaskPath.EndsWith('\')) { $TaskPath = $TaskPath + '\' }

function Say([string]$m) { Write-Output "[codex-bridge] $m" }

# ---- files
New-Item -ItemType Directory -Force -Path (Join-Path $InstallDir 'logs') | Out-Null
$files = @('codex-bridge.ps1', 'uninstall.ps1', 'flags.default.json', 'README.md')
if ([System.IO.Path]::GetFullPath($Src).TrimEnd('\') -ne $InstallDir.TrimEnd('\')) {
    foreach ($f in $files) {
        $p = Join-Path $Src $f
        if (Test-Path -LiteralPath $p) { Copy-Item -LiteralPath $p -Destination (Join-Path $InstallDir $f) -Force }
        elseif ($f -ne 'README.md') { throw "missing $f next to install.ps1" }
    }
}
$flags = Join-Path $InstallDir 'flags.json'
if ($Force -or -not (Test-Path -LiteralPath $flags)) {
    Copy-Item -LiteralPath (Join-Path $InstallDir 'flags.default.json') -Destination $flags -Force
    Say "wrote $flags"
} else {
    Say "kept existing $flags (use -Force to reset it)"
}
$null = Get-Content -LiteralPath $flags -Raw | ConvertFrom-Json   # fail early on bad JSON

$pkg = Get-AppxPackage -Name OpenAI.Codex -ErrorAction SilentlyContinue | Sort-Object -Property @{ Expression = { [version]$_.Version } } -Descending | Select-Object -First 1
if ($pkg) { Say "Codex app $($pkg.Version) found" } else { Say 'WARNING: Codex app (OpenAI.Codex) not installed; the supervisor will wait for it (state app_missing)' }

# ---- scheduled task
$user = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
$existing = Get-ScheduledTask -TaskName $TaskName -TaskPath $TaskPath -ErrorAction SilentlyContinue
if ($existing) {
    if ($existing.State -eq 'Running') {
        Stop-ScheduledTask -TaskName $TaskName -TaskPath $TaskPath
    }
}
# Ending the task only kills its conhost host; the supervisor (powershell.exe) lives
# on and would keep the per-port mutex. Stop it by command line so the new version
# takes over. The app-server is a separate process and keeps running (adopted).
$scriptPath = Join-Path $InstallDir 'codex-bridge.ps1'
$sups = @(Get-CimInstance -ClassName Win32_Process -Filter "Name='powershell.exe' OR Name='pwsh.exe'" -ErrorAction SilentlyContinue | Where-Object {
        $cl = [string]$_.CommandLine
        ($cl.IndexOf($scriptPath, [StringComparison]::OrdinalIgnoreCase) -ge 0) -and ($cl -match ('-Port\s+' + $Port + '(?![0-9])'))
    })
foreach ($s in $sups) {
    Stop-Process -Id $s.ProcessId -Force -ErrorAction SilentlyContinue
    Say "stopped previous supervisor pid $($s.ProcessId) (the server keeps running and is adopted)"
}
if ($sups.Count -gt 0) { Start-Sleep -Milliseconds 500 }

$script = Join-Path $InstallDir 'codex-bridge.ps1'
$psArgs = '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "' + $script + '" -InstallDir "' + $InstallDir + '" -Port ' + $Port
# conhost --headless: the console host never creates a window, so nothing flashes at logon
$action = New-ScheduledTaskAction -Execute (Join-Path $env:windir 'System32\conhost.exe') `
    -Argument ('--headless powershell.exe ' + $psArgs) -WorkingDirectory $InstallDir
$atLogon = New-ScheduledTaskTrigger -AtLogOn -User $user
$watchdog = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) -RepetitionInterval (New-TimeSpan -Minutes 5)
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
$settings = New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew -ExecutionTimeLimit ([TimeSpan]::Zero) `
    -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) -AllowStartIfOnBatteries `
    -DontStopIfGoingOnBatteries -StartWhenAvailable -Hidden -DontStopOnIdleEnd
$desc = "hub-work codex-bridge: keeps the shared Codex app-server on $Url running (see README.md in $InstallDir)"
$null = Register-ScheduledTask -TaskName $TaskName -TaskPath $TaskPath -Action $action `
    -Trigger @($atLogon, $watchdog) -Principal $principal -Settings $settings -Description $desc -Force
Say "task $TaskPath$TaskName registered for $user (at logon + watchdog every 5 min)"

# ---- user env var for the desktop app
if ($NoEnvVar) {
    Say "-NoEnvVar: $EnvVarName left untouched"
} else {
    $cur = [Environment]::GetEnvironmentVariable($EnvVarName, 'User')
    if ($cur -ne $Url) {
        [Environment]::SetEnvironmentVariable($EnvVarName, $Url, 'User')
        Say "set user env var $EnvVarName=$Url (was: '$cur')"
    } else {
        Say "user env var $EnvVarName already $Url"
    }
    Say 'the Codex app picks the variable up the next time it starts normally; this script never restarts it'
}

# ---- start + verify
Start-ScheduledTask -TaskName $TaskName -TaskPath $TaskPath
$statusPath = Join-Path $InstallDir 'status.json'
$t0 = Get-Date
$st = $null
while (((Get-Date) - $t0).TotalSeconds -lt 60) {
    Start-Sleep -Seconds 1
    try { $st = Get-Content -LiteralPath $statusPath -Raw -ErrorAction Stop | ConvertFrom-Json } catch { $st = $null }
    if ($st -and $st.state -eq 'running' -and $st.updated_at -and ([datetime]$st.updated_at).ToUniversalTime() -gt $t0.ToUniversalTime()) { break }
}

$task = Get-ScheduledTask -TaskName $TaskName -TaskPath $TaskPath
$info = $task | Get-ScheduledTaskInfo
$listen = Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1
Say '---- verification'
Say "task state      : $($task.State) (last result $($info.LastTaskResult))"
if ($st) {
    Say "status.state    : $($st.state)"
    Say "server_pid      : $($st.server_pid)  adopted=$($st.adopted)"
    Say "app_version     : $($st.app_version)"
    Say "supervisor_pid  : $($st.supervisor_pid)"
    if ($st.last_error) { Say "last_error      : $($st.last_error)" }
} else {
    Say "status.json     : missing or unreadable ($statusPath)"
}
if ($listen) { Say "listening       : 127.0.0.1:$Port pid $($listen.OwningProcess)" } else { Say "listening       : nothing on port $Port" }
if ($st -and $st.state -eq 'running') { Say 'OK'; exit 0 }
Say "NOT RUNNING yet - see $InstallDir\logs\supervisor.log"
exit 1
