# Install switchboard on Windows from a directory that holds the built binaries.
#
#   .\install.ps1                      install from this directory or target\release
#   .\install.ps1 -From DIR            install the binaries in DIR
#   .\install.ps1 -Hooks claude        also add the Claude Code hooks
#   .\install.ps1 -Uninstall           remove the task, the binaries and the hooks
#
# It copies switchboard.exe and switchboard-hook.exe to PREFIX\bin (default
# %USERPROFILE%\.local\bin), puts that directory on the user's PATH, and registers
# a scheduled task that starts the daemon when this user logs on. Nothing here
# needs an administrator.
#
# -Prefix DIR      install under DIR instead of %USERPROFILE%\.local
# -Settings FILE   the Claude Code settings file to edit (default %USERPROFILE%\.claude\settings.json)
# -TaskName NAME   the scheduled task's name (default Switchboard)
# -NoTask          leave the logon task alone: do not register, start, stop or remove it
# -NoStart         register the task but do not start the daemon now
# -NoPath          do not change the user's PATH
# -NoKeys          do not start `switchboard keys`, which registers the global hotkeys
# -DryRun          print what would be done and change nothing
[CmdletBinding()]
param(
    [string]$From = '',
    [string]$Prefix = '',
    [ValidateSet('', 'claude')]
    [string]$Hooks = '',
    [string]$Settings = '',
    [string]$TaskName = 'Switchboard',
    [switch]$NoTask,
    [switch]$NoStart,
    [switch]$NoPath,
    [switch]$NoKeys,
    [switch]$Uninstall,
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2

$Binaries = @('switchboard.exe', 'switchboard-hook.exe')
$HookMarker = 'switchboard-hook'
$HookEvents = [ordered]@{
    SessionStart       = 'SessionStart'
    UserPromptSubmit   = 'RunStart'
    PreToolUse         = 'ToolStart'
    PermissionRequest  = 'AttentionRaise'
    PostToolUse        = 'ToolEnd'
    PostToolUseFailure = 'ToolFailed'
    PermissionDenied   = 'ApprovalDenied'
    Stop               = 'RunEnd'
    StopFailure        = 'RunFailed'
    SubagentStart      = 'ChildSpawn'
    SubagentStop       = 'ChildStop'
}

function Note([string]$Text) {
    Write-Host "install.ps1: $Text"
}

function Fail([string]$Text) {
    Write-Error "install.ps1: $Text"
    exit 1
}

# Runs $Action unless this is a dry run; prints $Text either way.
function Step([string]$Text, [scriptblock]$Action) {
    if ($DryRun) {
        Note "would $Text"
        return
    }
    Note $Text
    & $Action
}

if (-not $env:USERPROFILE) {
    Fail 'USERPROFILE is not set'
}
if (-not $Prefix) {
    $Prefix = Join-Path $env:USERPROFILE '.local'
}
if (-not $Settings) {
    $Settings = Join-Path $env:USERPROFILE '.claude\settings.json'
}
$Bin = Join-Path $Prefix 'bin'
$Daemon = Join-Path $Bin 'switchboard.exe'
$HookBin = Join-Path $Bin 'switchboard-hook.exe'

function Find-Source {
    if ($From) {
        return $From
    }
    $here = Split-Path -Parent $PSCommandPath
    foreach ($dir in @($here, (Join-Path $here 'target\release'))) {
        if (Test-Path (Join-Path $dir 'switchboard.exe')) {
            return $dir
        }
    }
    Fail 'no switchboard.exe here or in target\release; pass -From DIR'
}

# This user's processes that run the installed binaries.
function Get-Installed-Processes {
    $paths = @($Daemon, $HookBin)
    @(Get-Process -Name 'switchboard', 'switchboard-hook' -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -and ($paths -contains $_.Path) })
}

function Stop-Daemon {
    $task = $null
    if (-not $NoTask) {
        $task = Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
    }
    if ($task) {
        Step "stop the task $TaskName" { Stop-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue }
    }
    foreach ($process in (Get-Installed-Processes)) {
        Step "stop $($process.ProcessName) (pid $($process.Id))" {
            Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
            $null = $process.WaitForExit(5000)
        }
    }
}

function Install-Binaries([string]$Source) {
    foreach ($name in $Binaries) {
        if (-not (Test-Path (Join-Path $Source $name))) {
            Fail "$Source has no $name"
        }
    }
    Step "create $Bin" { $null = New-Item -ItemType Directory -Force -Path $Bin }
    foreach ($name in $Binaries) {
        Step "copy $name to $Bin" { Copy-Item -Force (Join-Path $Source $name) (Join-Path $Bin $name) }
    }
}

function Get-User-Path {
    $path = [Environment]::GetEnvironmentVariable('Path', 'User')
    if ($null -eq $path) {
        return ''
    }
    return $path
}

function Add-To-Path {
    $entries = @((Get-User-Path) -split ';' | Where-Object { $_ })
    foreach ($entry in $entries) {
        if ($entry.TrimEnd('\') -ieq $Bin.TrimEnd('\')) {
            return
        }
    }
    Step "add $Bin to the user PATH (new terminals see it)" {
        [Environment]::SetEnvironmentVariable('Path', (@($entries) + $Bin) -join ';', 'User')
    }
}

function Remove-From-Path {
    $entries = @((Get-User-Path) -split ';' | Where-Object { $_ })
    $kept = @($entries | Where-Object { $_.TrimEnd('\') -ine $Bin.TrimEnd('\') })
    if ($kept.Count -eq $entries.Count) {
        return
    }
    Step "remove $Bin from the user PATH" {
        [Environment]::SetEnvironmentVariable('Path', $kept -join ';', 'User')
    }
}

# The daemon is a console program. PowerShell starts it with no window and
# appends what it prints to a log, as the systemd journal keeps it on Linux.
# `switchboard keys` runs beside it and sends each hotkey press to the daemon.
function Get-Task-Arguments {
    $state = Join-Path $env:USERPROFILE '.local\state\switchboard'
    $log = Join-Path $state 'daemon.log'
    $keys = ''
    if (-not $NoKeys) {
        $keys = "Start-Process -WindowStyle Hidden -FilePath '$Daemon' -ArgumentList 'keys'; "
    }
    $script = "`$null = New-Item -ItemType Directory -Force -Path '$state'; $keys& '$Daemon' *>> '$log'"
    return "-NoProfile -NonInteractive -WindowStyle Hidden -Command `"$script`""
}

function Register-Task {
    $user = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
    Step "register the task $TaskName to start the daemon when $user logs on" {
        $action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument (Get-Task-Arguments)
        $trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
        # Interactive: focus and window events need this user's desktop.
        $principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
        $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
            -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1)
        $null = Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger `
            -Principal $principal -Settings $settings -Force `
            -Description 'Starts the switchboard daemon for this user.'
    }
}

function Remove-Task {
    if (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue) {
        Step "remove the task $TaskName" { Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false }
    }
}

function Read-Settings {
    if (-not (Test-Path $Settings)) {
        return New-Object PSObject
    }
    $text = [System.IO.File]::ReadAllText($Settings)
    if (-not $text.Trim()) {
        return New-Object PSObject
    }
    try {
        $parsed = $text | ConvertFrom-Json
    }
    catch {
        Fail "$Settings is not valid JSON; it was left alone"
    }
    if ($parsed -isnot [System.Management.Automation.PSCustomObject]) {
        Fail "$Settings is not a JSON object; it was left alone"
    }
    return $parsed
}

function Write-Settings($Value) {
    $dir = Split-Path -Parent $Settings
    if ($dir) {
        $null = New-Item -ItemType Directory -Force -Path $dir
    }
    if (Test-Path $Settings) {
        Copy-Item -Force $Settings "$Settings.pre-switchboard-hooks"
    }
    $text = ($Value | ConvertTo-Json -Depth 64) + "`n"
    # No byte-order mark: Claude Code reads the file as plain UTF-8.
    [System.IO.File]::WriteAllText($Settings, $text, (New-Object System.Text.UTF8Encoding $false))
}

# The groups of one event without the ones that call switchboard-hook.
function Get-Other-Groups($Groups) {
    $kept = New-Object System.Collections.ArrayList
    foreach ($group in @($Groups)) {
        if ($null -eq $group) {
            continue
        }
        $text = $group | ConvertTo-Json -Depth 64 -Compress
        if (-not $text.Contains($HookMarker)) {
            $null = $kept.Add($group)
        }
    }
    return , $kept
}

function Get-Hooks-Object($Value) {
    $present = $Value.PSObject.Properties['hooks']
    if ($present -and ($present.Value -is [System.Management.Automation.PSCustomObject])) {
        return $present.Value
    }
    $hooks = New-Object PSObject
    $Value | Add-Member -NotePropertyName 'hooks' -NotePropertyValue $hooks -Force
    return $hooks
}

# Forward slashes work in Git Bash, cmd and PowerShell; quotes only when the path has a space.
function Get-Hook-Command([string]$Name) {
    $path = $HookBin -replace '\\', '/'
    if ($path.Contains(' ')) {
        $path = "`"$path`""
    }
    return "$path claude $Name"
}

function Install-Hooks {
    $value = Read-Settings
    $hooks = Get-Hooks-Object $value
    foreach ($name in $HookEvents.Keys) {
        $present = $hooks.PSObject.Properties[$name]
        $existing = @()
        if ($present) {
            $existing = $present.Value
        }
        $groups = Get-Other-Groups $existing
        $command = [ordered]@{ type = 'command'; command = (Get-Hook-Command $HookEvents[$name]); timeout = 2 }
        $null = $groups.Add([ordered]@{ hooks = @($command) })
        $hooks | Add-Member -NotePropertyName $name -NotePropertyValue $groups.ToArray() -Force
    }
    Step "add the Claude Code hooks to $Settings (backup beside it)" { Write-Settings $value }
}

function Remove-Hooks {
    if (-not (Test-Path $Settings)) {
        return
    }
    $value = Read-Settings
    $present = $value.PSObject.Properties['hooks']
    if (-not $present -or ($present.Value -isnot [System.Management.Automation.PSCustomObject])) {
        return
    }
    $hooks = $present.Value
    $changed = $false
    foreach ($property in @($hooks.PSObject.Properties)) {
        $before = @($property.Value).Count
        $groups = Get-Other-Groups $property.Value
        if ($groups.Count -eq $before) {
            continue
        }
        $changed = $true
        if ($groups.Count -eq 0) {
            $hooks.PSObject.Properties.Remove($property.Name)
        }
        else {
            $hooks | Add-Member -NotePropertyName $property.Name -NotePropertyValue $groups.ToArray() -Force
        }
    }
    if ($changed) {
        Step "remove the switchboard hooks from $Settings (backup beside it)" { Write-Settings $value }
    }
}

if ($Uninstall) {
    Stop-Daemon
    if (-not $NoTask) {
        Remove-Task
    }
    Remove-Hooks
    foreach ($name in $Binaries) {
        $path = Join-Path $Bin $name
        if (Test-Path $path) {
            Step "remove $path" { Remove-Item -Force $path }
        }
    }
    if (-not $NoPath) {
        Remove-From-Path
    }
    Note 'uninstalled; the history in .local\state\switchboard was kept'
    exit 0
}

$source = Find-Source
Stop-Daemon
Install-Binaries $source
if (-not $NoPath) {
    Add-To-Path
}
if ($Hooks -eq 'claude') {
    Install-Hooks
}
if (-not $NoTask) {
    Register-Task
    if (-not $NoStart) {
        Step "start the task $TaskName" { Start-ScheduledTask -TaskName $TaskName }
    }
}
Note "installed; check it with: `"$Daemon`" setup --check"
