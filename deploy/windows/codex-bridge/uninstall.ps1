<#
.SYNOPSIS
  Uninstall the hub-work codex-bridge supervisor.

.DESCRIPTION
  Ends and unregisters the scheduled task, stops the supervisor and ONLY the
  app-server it manages (re-checked: codex.exe whose command line contains
  --listen ws://127.0.0.1:<Port>), removes CODEX_APP_SERVER_WS_URL only if it
  still points at this port, and deletes the install dir (logs and flags.json are
  kept unless -Purge). Never touches the Codex desktop app process.
#>
[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'codex-bridge'),
    [ValidateRange(1024, 65535)][int]$Port = 4500,
    [string]$TaskName = 'CodexBridge',
    [string]$TaskPath = '\HubWork\',
    [switch]$Purge
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$EnvVarName = 'CODEX_APP_SERVER_WS_URL'
$Url = "ws://127.0.0.1:$Port"
$ListenRegex = '--listen\s+"?ws://127\.0\.0\.1:' + $Port + '(?![0-9])'
$InstallDir = [System.IO.Path]::GetFullPath($InstallDir)
if (-not $TaskPath.StartsWith('\')) { $TaskPath = '\' + $TaskPath }
if (-not $TaskPath.EndsWith('\')) { $TaskPath = $TaskPath + '\' }
$statusPath = Join-Path $InstallDir 'status.json'

function Say([string]$m) { Write-Output "[codex-bridge] $m" }

$st = $null
if (Test-Path -LiteralPath $statusPath) {
    try { $st = Get-Content -LiteralPath $statusPath -Raw | ConvertFrom-Json } catch { $st = $null }
}

# ---- 1. task (first, so nothing restarts the server we are about to stop)
$task = Get-ScheduledTask -TaskName $TaskName -TaskPath $TaskPath -ErrorAction SilentlyContinue
if ($task) {
    if ($task.State -eq 'Running') { Stop-ScheduledTask -TaskName $TaskName -TaskPath $TaskPath }
    Unregister-ScheduledTask -TaskName $TaskName -TaskPath $TaskPath -Confirm:$false
    Say "task $TaskPath$TaskName removed"
} else {
    Say "task $TaskPath$TaskName not found"
}
# drop the task folder once it is empty (never the root)
if ($TaskPath -ne '\' -and -not (Get-ScheduledTask -TaskPath $TaskPath -ErrorAction SilentlyContinue)) {
    try {
        $sched = New-Object -ComObject Schedule.Service
        $sched.Connect()
        $sched.GetFolder('\').DeleteFolder($TaskPath.Trim('\'), 0)
        Say "removed empty task folder $TaskPath"
    } catch { }
}

# ---- 2. supervisor(s) for this dir + port still alive (task ended, or started by hand)
$scriptPath = Join-Path $InstallDir 'codex-bridge.ps1'
$sups = @(Get-CimInstance -ClassName Win32_Process -Filter "Name='powershell.exe' OR Name='pwsh.exe'" -ErrorAction SilentlyContinue | Where-Object {
        $cl = [string]$_.CommandLine
        ($cl.IndexOf($scriptPath, [StringComparison]::OrdinalIgnoreCase) -ge 0) -and ($cl -match ('-Port\s+' + $Port + '(?![0-9])'))
    })
foreach ($s in $sups) {
    Stop-Process -Id $s.ProcessId -Force -ErrorAction SilentlyContinue
    Say "stopped supervisor pid $($s.ProcessId)"
}
if ($sups.Count -gt 0) { Start-Sleep -Milliseconds 500 }

# ---- 3. the server (only after re-checking its command line)
function Test-OurServer($ci) {
    return ($ci -and $ci.Name -eq 'codex.exe' -and ([string]$ci.CommandLine -match $ListenRegex))
}
$candidates = @()
if ($st -and $st.server_pid) { $candidates += [int]$st.server_pid }
$l = Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1
if ($l) { $candidates += [int]$l.OwningProcess }
$stopped = $false
foreach ($procId in ($candidates | Select-Object -Unique)) {
    $ci = Get-CimInstance -ClassName Win32_Process -Filter "ProcessId=$procId" -ErrorAction SilentlyContinue
    if (Test-OurServer $ci) {
        Stop-Process -Id $procId -Force
        Say "stopped app-server pid $procId ($Url)"
        $stopped = $true
    } elseif ($ci) {
        Say "left pid $procId ($($ci.Name)) alone: not the $Url app-server"
    }
}
if (-not $stopped) { Say "no app-server for $Url was running" }

# ---- 4. env var (only if it still points here)
$cur = [Environment]::GetEnvironmentVariable($EnvVarName, 'User')
if ($cur -eq $Url) {
    [Environment]::SetEnvironmentVariable($EnvVarName, $null, 'User')
    Say "removed user env var $EnvVarName (the Codex app uses its private server from its next start)"
} elseif ($cur) {
    Say "kept user env var $EnvVarName=$cur (points elsewhere)"
} else {
    Say "user env var $EnvVarName not set"
}

# ---- 5. files
Set-Location -LiteralPath $env:TEMP
if (Test-Path -LiteralPath $InstallDir) {
    if ($Purge) {
        Remove-Item -LiteralPath $InstallDir -Recurse -Force
        Say "removed $InstallDir"
    } else {
        Get-ChildItem -LiteralPath $InstallDir -Force | Where-Object { $_.Name -ne 'logs' -and $_.Name -ne 'flags.json' } |
            Remove-Item -Recurse -Force
        Say "removed scripts from $InstallDir (kept logs\ and flags.json; -Purge deletes everything)"
    }
}

$left = Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1
if ($left) { Say "port $Port still in use by pid $($left.OwningProcess)" } else { Say "port $Port free" }
exit 0
