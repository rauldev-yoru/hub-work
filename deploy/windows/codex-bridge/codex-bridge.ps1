<#
.SYNOPSIS
  Supervisor for the shared Codex app-server (hub-work codex-bridge).

.DESCRIPTION
  Keeps ONE codex.exe app-server (the binary bundled with the Codex desktop app,
  package OpenAI.Codex) listening on ws://127.0.0.1:<Port>. The desktop app and
  hub-work both connect to it. Started by the scheduled task that install.ps1
  registers; runs forever. Windows PowerShell 5.1 compatible, ASCII only.

  - single instance per port (named mutex)
  - adopts a server already listening on the port with a matching command line
  - restarts the server on exit with capped backoff (2 s -> 60 s, reset after
    10 min healthy)
  - restarts the server with the new binary when the app version changes
  - never touches the Codex desktop app process
  - status.json (atomic) + logs\supervisor.log (1 MB x 3)

  Test-only: <InstallDir>\test-overrides.json may hold
  {"package_name": "...", "app_version": "..."}; re-read on every app poll.
#>
[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'codex-bridge'),
    [ValidateRange(1024, 65535)][int]$Port = 4500
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$SupervisorVersion = '1.0.0'
$DefaultPackageName = 'OpenAI.Codex'
$MonitorSeconds = 5
$AppPollSeconds = 60
$BackoffMinSeconds = 2
$BackoffMaxSeconds = 60
$HealthyResetSeconds = 600
$ReadyTimeoutSeconds = 30
$UnhealthyChecksBeforeKill = 24   # 24 x 5 s = 2 min without /readyz while alive
$LogMaxBytes = 1MB
$LogKeep = 3

$LogDir = Join-Path $InstallDir 'logs'
$SupervisorLog = Join-Path $LogDir 'supervisor.log'
$ServerOut = Join-Path $LogDir 'server.out.log'
$ServerErr = Join-Path $LogDir 'server.err.log'
$StatusPath = Join-Path $InstallDir 'status.json'
$FlagsPath = Join-Path $InstallDir 'flags.json'
$FlagsDefaultPath = Join-Path $InstallDir 'flags.default.json'
$OverridesPath = Join-Path $InstallDir 'test-overrides.json'
$ListenUrl = "ws://127.0.0.1:$Port"
$ListenRegex = '--listen\s+"?ws://127\.0\.0\.1:' + $Port + '(?![0-9])'
$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)

New-Item -ItemType Directory -Force -Path $LogDir | Out-Null

# ---------------------------------------------------------------- helpers

function Get-UtcStamp($t) {
    if ($null -eq $t) { return $null }
    return ([datetime]$t).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
}

function Invoke-Rotate([string]$path, [int]$keep) {
    # path -> path.1 -> ... -> path.(keep-1); oldest dropped
    for ($i = $keep - 1; $i -ge 1; $i--) {
        $dst = "$path.$i"
        if ($i -eq 1) { $src = $path } else { $src = "$path.$($i - 1)" }
        if (Test-Path -LiteralPath $src) {
            if (Test-Path -LiteralPath $dst) { Remove-Item -LiteralPath $dst -Force }
            Move-Item -LiteralPath $src -Destination $dst -Force
        }
    }
}

function Write-Log([string]$msg) {
    try {
        if ((Test-Path -LiteralPath $SupervisorLog) -and ((Get-Item -LiteralPath $SupervisorLog).Length -ge $LogMaxBytes)) {
            Invoke-Rotate $SupervisorLog $LogKeep
        }
        $line = (Get-UtcStamp (Get-Date)) + " [$PID] " + $msg + "`r`n"
        [System.IO.File]::AppendAllText($SupervisorLog, $line, $Utf8NoBom)
    } catch {
        # logging must never kill the supervisor
    }
}

function Get-Overrides {
    if (-not (Test-Path -LiteralPath $OverridesPath)) { return $null }
    try { return (Get-Content -LiteralPath $OverridesPath -Raw | ConvertFrom-Json) } catch { return $null }
}

function Resolve-App {
    # newest installed package that really ships codex.exe, or $null
    $ov = Get-Overrides
    $name = $DefaultPackageName
    if ($ov -and $ov.package_name) { $name = [string]$ov.package_name }
    $pkgs = @(Get-AppxPackage -Name $name -ErrorAction SilentlyContinue |
        Sort-Object -Property @{ Expression = { [version]$_.Version } } -Descending)
    foreach ($p in $pkgs) {
        if (-not $p.InstallLocation) { continue }
        $exe = Join-Path $p.InstallLocation 'app\resources\codex.exe'
        if (Test-Path -LiteralPath $exe) {
            $ver = [string]$p.Version
            $fake = $false
            if ($ov -and $ov.app_version) { $ver = [string]$ov.app_version; $fake = $true }
            return [pscustomobject]@{ Name = $name; Version = $ver; Appx = $p.InstallLocation; Exe = $exe; Fake = $fake }
        }
    }
    return [pscustomobject]@{ Name = $name; Version = $null; Appx = $null; Exe = $null; Fake = $false }
}

function ConvertTo-ArgString([string[]]$items) {
    $out = @()
    foreach ($a in $items) {
        if ($a -eq '' -or $a -match '[\s"]') { $out += '"' + ($a -replace '"', '\"') + '"' } else { $out += $a }
    }
    return ($out -join ' ')
}

function Get-ServerArgs($app) {
    $src = $FlagsPath
    if (-not (Test-Path -LiteralPath $src)) { $src = $FlagsDefaultPath }
    if (-not (Test-Path -LiteralPath $src)) { throw "no flags.json or flags.default.json in $InstallDir" }
    try { $parsed = ConvertFrom-Json -InputObject (Get-Content -LiteralPath $src -Raw) } catch { throw "invalid JSON in ${src}: $($_.Exception.Message)" }
    # PS 5.1 emits a JSON array as ONE pipeline object: unroll it explicitly
    $tpl = @($parsed | ForEach-Object { $_ })
    if ($tpl.Count -lt 2) { throw "argument template in $src must be a JSON array of strings" }
    foreach ($t in $tpl) { if ($t -isnot [string]) { throw "argument template in $src must contain only strings" } }
    $codexHome = Join-Path $env:USERPROFILE '.codex'
    $list = New-Object System.Collections.Generic.List[string]
    $skip = $false
    foreach ($t in $tpl) {
        if ($skip) { $skip = $false; continue }
        $s = ([string]$t).Replace('{APPX}', $app.Appx).Replace('{CODEX_HOME}', $codexHome).Replace('{PORT}', [string]$Port)
        if ($s -eq '--listen') { $skip = $true; continue }   # the supervisor owns --listen
        $list.Add($s)
    }
    $list.Add('--listen'); $list.Add($ListenUrl)
    return (ConvertTo-ArgString $list.ToArray())
}

function Get-ProcInfo([int]$procId) {
    return (Get-CimInstance -ClassName Win32_Process -Filter "ProcessId=$procId" -ErrorAction SilentlyContinue)
}

function Test-OurServer($ci) {
    if ($null -eq $ci) { return $false }
    return (($ci.Name -eq 'codex.exe') -and ([string]$ci.CommandLine -match $ListenRegex))
}

function Get-PortOwner {
    $c = Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($c) { return [int]$c.OwningProcess }
    return $null
}

function Test-Ready {
    try {
        $req = [System.Net.HttpWebRequest]::Create("http://127.0.0.1:$Port/readyz")
        $req.Proxy = $null
        $req.Timeout = 3000
        $req.ReadWriteTimeout = 3000
        $req.KeepAlive = $false
        $resp = $req.GetResponse()
        $code = [int]$resp.StatusCode
        $resp.Close()
        return ($code -eq 200)
    } catch {
        return $false
    }
}

function Get-VersionFromPath([string]$path) {
    $m = [regex]::Match([string]$path, 'OpenAI\.Codex_([0-9][0-9.]*)_')
    if ($m.Success) { return $m.Groups[1].Value }
    return $null
}

function Open-Proc([int]$procId) {
    $p = [System.Diagnostics.Process]::GetProcessById($procId)
    try { $null = $p.Handle } catch { }   # keep a handle so ExitCode survives the exit
    return $p
}

function Get-ExitCodeSafe($p) {
    try { return $p.ExitCode } catch { return $null }
}

function Get-ErrTail {
    try {
        if (-not (Test-Path -LiteralPath $ServerErr)) { return '' }
        $t = @(Get-Content -LiteralPath $ServerErr -Tail 1 -ErrorAction SilentlyContinue)
        if ($t.Count -eq 0) { return '' }
        $s = [string]$t[0]
        if ($s.Length -gt 200) { $s = $s.Substring(0, 200) }
        return $s
    } catch { return '' }
}

function Start-Server($app) {
    Invoke-Rotate $ServerOut $LogKeep
    Invoke-Rotate $ServerErr $LogKeep
    $argString = Get-ServerArgs $app
    # cmd only provides the file redirection; WMI makes the process independent of
    # this supervisor (survives a supervisor kill / task end) and ShowWindow=0 hides it.
    $inner = '"' + $app.Exe + '" ' + $argString + ' > "' + $ServerOut + '" 2> "' + $ServerErr + '"'
    $cmdLine = 'cmd.exe /d /s /c "' + $inner + '"'
    $si = New-CimInstance -ClassName Win32_ProcessStartup -ClientOnly -Property @{ ShowWindow = [uint16]0 }
    $r = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{
        CommandLine = $cmdLine; CurrentDirectory = $env:USERPROFILE; ProcessStartupInformation = $si
    }
    if ($r.ReturnValue -ne 0) { throw "Win32_Process.Create returned $($r.ReturnValue)" }
    $cmdPid = [int]$r.ProcessId
    for ($i = 0; $i -lt 50; $i++) {
        $child = Get-CimInstance -ClassName Win32_Process -Filter "ParentProcessId=$cmdPid AND Name='codex.exe'" -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($child) { return (Open-Proc ([int]$child.ProcessId)) }
        if (-not (Get-Process -Id $cmdPid -ErrorAction SilentlyContinue)) { break }
        Start-Sleep -Milliseconds 100
    }
    throw ("codex.exe did not start (wrapper pid $cmdPid). " + (Get-ErrTail))
}

function Stop-OurServer($p, [string]$why) {
    # returns $true when the process is gone afterwards
    if ($null -eq $p) { return $true }
    try {
        if ($p.HasExited) { return $true }
        $ci = Get-ProcInfo $p.Id
        if (-not (Test-OurServer $ci)) {
            Write-Log "refusing to stop pid $($p.Id): command line does not match $ListenUrl"
            return $false
        }
        Write-Log "stopping server pid $($p.Id) ($why)"
        $p.Kill()
        $null = $p.WaitForExit(10000)
        return $p.HasExited
    } catch {
        Write-Log "stop server failed: $($_.Exception.Message)"
        return $false
    }
}

# ---------------------------------------------------------------- state

$S = @{
    state = 'starting'; server = $null; server_started_at = $null; server_app_version = $null
    adopted = $false; restarts = 0; last_exit_code = $null; last_error = $null
    last_restart_reason = $null; app = $null; started_once = $false
}

function Write-Status {
    $srvPid = $null
    if ($S.server) { $srvPid = $S.server.Id }
    $appVer = $null; $exe = $null
    if ($S.app) { $appVer = $S.app.Version; $exe = $S.app.Exe }
    $o = [ordered]@{
        schema              = 1
        state               = $S.state
        server_pid          = $srvPid
        port                = $Port
        started_at          = (Get-UtcStamp $S.server_started_at)
        restarts            = $S.restarts
        last_exit_code      = $S.last_exit_code
        last_error          = $S.last_error
        app_version         = $appVer
        codex_exe           = $exe
        supervisor_pid      = $PID
        supervisor_version  = $SupervisorVersion
        updated_at          = (Get-UtcStamp (Get-Date))
        adopted             = $S.adopted
        server_app_version  = $S.server_app_version
        last_restart_reason = $S.last_restart_reason
    }
    try {
        $tmp = "$StatusPath.tmp"
        [System.IO.File]::WriteAllText($tmp, ($o | ConvertTo-Json -Depth 3), $Utf8NoBom)
        Move-Item -LiteralPath $tmp -Destination $StatusPath -Force
    } catch {
        Write-Log "status write failed: $($_.Exception.Message)"
    }
}

function Set-State([string]$st, [string]$err) {
    if ($S.state -ne $st) { Write-Log "state $($S.state) -> $st" }
    $S.state = $st
    if ($PSBoundParameters.ContainsKey('err')) {
        if ([string]::IsNullOrEmpty($err)) { $S.last_error = $null } else { $S.last_error = $err }
    }
}

# ---------------------------------------------------------------- single instance

$mutex = New-Object System.Threading.Mutex($false, "Global\HubWork-CodexBridge-$Port")
$owned = $false
try { $owned = $mutex.WaitOne(0) } catch [System.Threading.AbandonedMutexException] { $owned = $true }
if (-not $owned) {
    Write-Log "another supervisor for port $Port is running; exiting"
    exit 0
}

Write-Log "supervisor $SupervisorVersion start (port $Port, dir $InstallDir)"

$backoff = $BackoffMinSeconds        # server exits / failed starts (crash-loop guard)
$condBackoff = $BackoffMinSeconds    # port_in_use / app_missing retries (reset once they clear)
$nextStartAt = [datetime]::MinValue
$lastAppPoll = [datetime]::MinValue
$healthySince = $null
$notReady = 0
$pendingReason = 'initial'
$lastLoggedErr = $null

try {
    while ($true) {
        try {
            $now = Get-Date

            # ---- app version poll
            if (($now - $lastAppPoll).TotalSeconds -ge $AppPollSeconds) {
                $lastAppPoll = $now
                $prev = $S.app
                try { $S.app = Resolve-App } catch { Write-Log "app resolve failed: $($_.Exception.Message)" }
                if ($S.app -and $S.app.Exe) {
                    if ($prev -and -not $prev.Exe -and -not $S.server) {
                        $nextStartAt = Get-Date   # app is back: start now, not after the retry delay
                        $condBackoff = $BackoffMinSeconds
                    }
                    if ($null -eq $prev -or $prev.Version -ne $S.app.Version) {
                        $tag = ''
                        if ($S.app.Fake) { $tag = ' (test override)' }
                        Write-Log "app $($S.app.Name) version $($S.app.Version)$tag exe $($S.app.Exe)"
                    }
                } elseif ($null -eq $prev -or $prev.Exe) {
                    Write-Log "app package $($S.app.Name) not found (or codex.exe missing)"
                }
            }
            $appOk = ($S.app -and $S.app.Exe)

            # ---- monitor the current server
            if ($S.server) {
                if ($S.server.HasExited) {
                    $code = Get-ExitCodeSafe $S.server
                    $up = [int]((Get-Date) - $S.server_started_at).TotalSeconds
                    $S.last_exit_code = $code
                    Write-Log "server pid $($S.server.Id) exited with code $code after ${up}s"
                    $S.server = $null; $S.adopted = $false; $healthySince = $null; $notReady = 0
                    if ($null -eq $pendingReason) { $pendingReason = "exit code $code" }
                    if ($pendingReason -like 'app update*') {
                        $nextStartAt = Get-Date
                    } else {
                        $nextStartAt = (Get-Date).AddSeconds($backoff)
                        Set-State 'backoff' "server exited with code $code"
                        Write-Log "restart in ${backoff}s"
                        $backoff = [Math]::Min($backoff * 2, $BackoffMaxSeconds)
                    }
                } else {
                    if (Test-Ready) {
                        $notReady = 0
                        if ($S.state -ne 'running') { Set-State 'running' $null; $healthySince = Get-Date }
                        if ($null -eq $healthySince) { $healthySince = Get-Date }
                        if ($backoff -ne $BackoffMinSeconds -and ((Get-Date) - $healthySince).TotalSeconds -ge $HealthyResetSeconds) {
                            $backoff = $BackoffMinSeconds
                            Write-Log "healthy for $HealthyResetSeconds s; backoff reset to ${backoff}s"
                        }
                    } else {
                        $notReady++
                        $healthySince = $null
                        if ($notReady -eq 1) { Write-Log "server pid $($S.server.Id) alive but /readyz failed" }
                        if ($notReady -ge $UnhealthyChecksBeforeKill) {
                            $pendingReason = 'unhealthy'
                            Set-State 'starting' "server alive but not ready for $($notReady * $MonitorSeconds)s"
                            $null = Stop-OurServer $S.server 'unhealthy'
                            $notReady = 0
                        }
                    }
                    if ($S.server -and -not $S.server.HasExited -and $appOk -and $S.server_app_version -and ($S.app.Version -ne $S.server_app_version)) {
                        $pendingReason = "app update $($S.server_app_version) -> $($S.app.Version)"
                        Write-Log "app version changed $($S.server_app_version) -> $($S.app.Version); restarting server with the new binary"
                        if (Stop-OurServer $S.server $pendingReason) {
                            continue   # the exit is handled (and logged) by the next iteration
                        }
                        Write-Log 'could not stop the old server; keeping it'
                        $S.server_app_version = $S.app.Version
                        $pendingReason = $null
                    }
                }
            }

            # ---- (re)start or adopt
            if (-not $S.server -and (Get-Date) -ge $nextStartAt) {
                $owner = Get-PortOwner
                if ($owner) {
                    $ci = Get-ProcInfo $owner
                    if (Test-OurServer $ci) {
                        $S.server = Open-Proc $owner
                        $S.adopted = $true
                        $S.started_once = $true
                        $S.server_started_at = $S.server.StartTime
                        $v = Get-VersionFromPath $ci.ExecutablePath
                        if (-not $v -and $appOk) { $v = $S.app.Version }
                        $S.server_app_version = $v
                        $S.last_restart_reason = 'adopted'
                        $pendingReason = $null
                        Write-Log "adopted running server pid $owner (version $v)"
                        $condBackoff = $BackoffMinSeconds
                        if (Test-Ready) { Set-State 'running' $null; $healthySince = Get-Date } else { Set-State 'starting' $null }
                    } else {
                        $name = 'unknown'
                        if ($ci) { $name = $ci.Name }
                        $err = "port $Port is owned by pid $owner ($name)"
                        Set-State 'port_in_use' $err
                        if ($lastLoggedErr -ne $err) { Write-Log $err; $lastLoggedErr = $err }
                        Write-Log "retry in ${condBackoff}s"
                        $nextStartAt = (Get-Date).AddSeconds($condBackoff)
                        $condBackoff = [Math]::Min($condBackoff * 2, $BackoffMaxSeconds)
                    }
                } elseif (-not $appOk) {
                    $err = "package $($S.app.Name) not installed or codex.exe missing"
                    Set-State 'app_missing' $err
                    $nextStartAt = (Get-Date).AddSeconds($condBackoff)
                    $condBackoff = [Math]::Min($condBackoff * 2, $BackoffMaxSeconds)
                    # the app may have been (re)installed meanwhile: poll it again before the next try
                    $lastAppPoll = [datetime]::MinValue
                } else {
                    Set-State 'starting'
                    if ($null -eq $pendingReason) { $pendingReason = 'no server' }
                    try {
                        Write-Log "starting server ($pendingReason): $($S.app.Exe)"
                        $t0 = Get-Date
                        $S.server = Start-Server $S.app
                        $condBackoff = $BackoffMinSeconds
                        $S.server_started_at = $S.server.StartTime
                        $S.server_app_version = $S.app.Version
                        $S.adopted = $false
                        if ($S.started_once) { $S.restarts++ }
                        $S.started_once = $true
                        $S.last_restart_reason = $pendingReason
                        $pendingReason = $null
                        $lastLoggedErr = $null
                        $ready = $false
                        while (((Get-Date) - $t0).TotalSeconds -lt $ReadyTimeoutSeconds) {
                            if ($S.server.HasExited) { break }
                            if (Test-Ready) { $ready = $true; break }
                            Start-Sleep -Milliseconds 250
                        }
                        if ($ready) {
                            $secs = [Math]::Round(((Get-Date) - $t0).TotalSeconds, 1)
                            Write-Log "server pid $($S.server.Id) ready on $ListenUrl after ${secs}s"
                            Set-State 'running' $null
                            $healthySince = Get-Date
                        } elseif (-not $S.server.HasExited) {
                            Write-Log "server pid $($S.server.Id) not ready after ${ReadyTimeoutSeconds}s"
                            $S.last_error = "not ready after ${ReadyTimeoutSeconds}s"
                        }
                    } catch {
                        $err = "start failed: $($_.Exception.Message)"
                        Write-Log $err
                        $S.server = $null
                        Set-State 'backoff' $err
                        $nextStartAt = (Get-Date).AddSeconds($backoff)
                        Write-Log "retry in ${backoff}s"
                        $backoff = [Math]::Min($backoff * 2, $BackoffMaxSeconds)
                    }
                }
            }

            Write-Status

            # ---- sleep until the next check (sooner when a start is due)
            $sleep = $MonitorSeconds
            if (-not $S.server) {
                $until = ($nextStartAt - (Get-Date)).TotalSeconds
                if ($until -lt $sleep) { $sleep = [Math]::Max(0.2, $until) }
            }
            if ($S.server) {
                # returns at once when the server exits, so a crash is seen immediately
                $null = $S.server.WaitForExit([int]($sleep * 1000))
            } else {
                Start-Sleep -Milliseconds ([int]($sleep * 1000))
            }
        } catch {
            # one bad cycle (WMI/CIM hiccup, file lock...) must never end supervision
            $S.last_error = "cycle error: $($_.Exception.Message)"
            Write-Log $S.last_error
            Start-Sleep -Seconds $MonitorSeconds
        }
    }
} catch {
    $S.last_error = "supervisor crashed: $($_.Exception.Message)"
    Write-Log $S.last_error
    throw
} finally {
    $S.state = 'stopped'
    Write-Status
    Write-Log 'supervisor exit (the server, if any, keeps running)'
    try { $mutex.ReleaseMutex() } catch { }
}
