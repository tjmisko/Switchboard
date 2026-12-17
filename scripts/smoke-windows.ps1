# End-to-end check on Windows: the daemon starts, a hook event from a process
# named claude reaches it, and the client, the feed and the dashboard answer.
# Run from the repository root after `cargo build --bins`:
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\smoke-windows.ps1
# Everything lives in a scratch directory; no installed switchboard is touched.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2

$root = Split-Path -Parent (Split-Path -Parent $PSCommandPath)
$daemon = Join-Path $root 'target\debug\switchboard.exe'
$hook = Join-Path $root 'target\debug\switchboard-hook.exe'
$tmp = Join-Path $env:TEMP ("switchboard smoke " + [guid]::NewGuid().ToString('N').Substring(0, 8))
$null = New-Item -ItemType Directory -Force -Path $tmp

$probe = New-Object System.Net.Sockets.TcpListener ([System.Net.IPAddress]::Loopback, 0)
$probe.Start()
$port = $probe.LocalEndpoint.Port
$probe.Stop()

$env:SWITCHBOARD_RUNTIME_DIR = Join-Path $tmp 'run'
$env:SWITCHBOARD_STATE_DIR = Join-Path $tmp 'state'
$env:SWITCHBOARD_LISTEN = "127.0.0.1:$port"
$env:SWITCHBOARD_CLAUDE_PROJECTS = Join-Path $tmp 'projects'
$env:SWITCHBOARD_CONFIG = Join-Path $tmp 'config'
Set-Content -Path $env:SWITCHBOARD_CONFIG -Value '' -NoNewline

$started = New-Object System.Collections.ArrayList

function Say([string]$Text) {
    Write-Host "smoke: $Text"
}

function Wait-For([string]$What, [scriptblock]$Check) {
    $end = (Get-Date).AddSeconds(20)
    while ((Get-Date) -lt $end) {
        $result = & $Check
        if ($result) {
            return $result
        }
        Start-Sleep -Milliseconds 50
    }
    throw "timed out waiting for $What"
}

# Runs the client and returns its output, or $null when it fails.
function Client([string[]]$Words) {
    # With 'Stop', Windows PowerShell turns a program's stderr into an error.
    $ErrorActionPreference = 'Continue'
    $output = & $daemon @Words 2>$null
    if ($LASTEXITCODE -ne 0) {
        return $null
    }
    return ($output -join "`n")
}

function Start-Daemon {
    $log = Join-Path $tmp ("daemon-" + $started.Count + ".log")
    $process = Start-Process -FilePath $daemon -PassThru -WindowStyle Hidden -RedirectStandardError $log
    $null = $started.Add($process)
    $null = Wait-For 'the daemon to answer' { Client @('list') }
    return $process
}

function Row([int]$ProcessId) {
    $listing = Client @('list')
    if (-not $listing) {
        return $null
    }
    foreach ($target in @(($listing | ConvertFrom-Json).targets)) {
        if ($target.pid -eq $ProcessId) {
            return $target
        }
    }
    return $null
}

try {
    $first = Start-Daemon
    Say "daemon pid $($first.Id), runtime $env:SWITCHBOARD_RUNTIME_DIR"

    $second = Start-Process -FilePath $daemon -PassThru -Wait -WindowStyle Hidden `
        -RedirectStandardError (Join-Path $tmp 'second.log')
    $refusal = Get-Content -Raw (Join-Path $tmp 'second.log')
    if ($second.ExitCode -eq 0 -or $refusal -notmatch 'already running') {
        throw "a second daemon was not refused: exit $($second.ExitCode): $refusal"
    }
    Say 'a second daemon is refused'

    # A process named claude: a copy of cmd.exe that sends two hook events, then waits.
    $claude = Join-Path $tmp 'claude.exe'
    Copy-Item (Join-Path $env:SystemRoot 'System32\cmd.exe') $claude
    $session = '12345678-1234-1234-1234-123456789abc'
    $payload = Join-Path $tmp 'payload.json'
    $text = '{"session_id":"' + $session + '","cwd":"' + ($tmp -replace '\\', '\\') + '"}'
    [System.IO.File]::WriteAllText($payload, $text)
    $script = "`"$hook`" claude SessionStart < `"$payload`" & `"$hook`" claude RunStart < `"$payload`" & ping -n 120 127.0.0.1 > NUL"
    $agent = Start-Process -FilePath $claude -ArgumentList "/S /C `"$script`"" -PassThru -WindowStyle Hidden
    $null = $started.Add($agent)
    Say "agent pid $($agent.Id)"

    $row = Wait-For 'the session to show as working' {
        $found = Row $agent.Id
        if ($found -and $found.session -and $found.status -eq 1) { $found }
    }
    Say "list shows pid $($row.pid), session $($row.session), status $($row.status)"

    $feed = Get-Content -Raw (Join-Path $env:SWITCHBOARD_RUNTIME_DIR 'live.json') | ConvertFrom-Json
    if (-not (@($feed.targets) | Where-Object { $_.pid -eq $agent.Id })) {
        throw 'the feed file does not list the agent'
    }
    Say 'the feed file lists the agent'

    $bar = (Client @('bar')) | ConvertFrom-Json
    if ($bar.text -notmatch 'agents') {
        throw "bar answered $($bar.text)"
    }
    Say "bar answers: $($bar.text)"

    $live = Invoke-WebRequest -UseBasicParsing -Uri "http://127.0.0.1:$port/api/live" -TimeoutSec 5
    $page = Invoke-WebRequest -UseBasicParsing -Uri "http://127.0.0.1:$port/" -TimeoutSec 5
    if ($live.StatusCode -ne 200 -or $page.StatusCode -ne 200) {
        throw "the dashboard answered $($live.StatusCode) and $($page.StatusCode)"
    }
    if ($live.Content -notmatch $session) {
        throw 'the dashboard does not list the session'
    }
    Say "dashboard answers on port ${port}: /api/live lists the session, / is $($page.Content.Length) bytes"

    Say 'setup --check:'
    $ErrorActionPreference = 'Continue'
    & $daemon setup --check 2>&1 | ForEach-Object { Write-Host "  $_" }
    $ErrorActionPreference = 'Stop'

    # A killed daemon leaves its journal; the next one replays it. The history
    # thread writes about a second behind, and a kill gives it no time to finish.
    Start-Sleep -Seconds 3
    Stop-Process -Id $first.Id -Force
    $null = $first.WaitForExit(5000)
    $next = Start-Daemon
    $row = Wait-For 'the replayed session' {
        $found = Row $agent.Id
        if ($found -and $found.session -eq $session) { $found }
    }
    Say "daemon pid $($next.Id) replayed the session after a restart"

    Stop-Process -Id $agent.Id -Force
    $null = Wait-For 'the session to end' { -not (Row $agent.Id) }
    Say 'the session ends when the agent exits'
    Say 'PASS: start, lock, hook, discovery, client, feed, bar, dashboard, setup, replay, death'
}
catch {
    Say "FAIL: $_"
    foreach ($log in @(Get-ChildItem -Path $tmp -Filter '*.log' -ErrorAction SilentlyContinue)) {
        Say "$($log.Name):"
        Get-Content $log.FullName | ForEach-Object { Write-Host "  $_" }
    }
    $feedFile = Join-Path $env:SWITCHBOARD_RUNTIME_DIR 'live.json'
    if (Test-Path $feedFile) {
        Say "feed: $(Get-Content -Raw $feedFile)"
    }
    exit 1
}
finally {
    $ErrorActionPreference = 'Continue'
    foreach ($process in $started) {
        if (-not $process.HasExited) {
            & taskkill /T /F /PID $process.Id 2>&1 | Out-Null
        }
    }
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
