<#
.SYNOPSIS
    Shows whether this PC is ready to use MixerLink.
.DESCRIPTION
    Read-only: it changes nothing. Your user name, computer name and network name are left
    out, so you can paste the result into a bug report. Look it over before you do.
.PARAMETER UserDataDir
    FL Studio's user data folder. Found automatically when left out.
.EXAMPLE
    .\check_env.ps1
.NOTES
    Exit codes: 0 ready, 1 failed, 4 something still needs setting up.
#>
[CmdletBinding()]
param([string]$UserDataDir)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\lib\common.ps1"

try {
    $todo = 0
    Write-Host "MixerLink $(if (Test-Path -LiteralPath (Join-Path $RepoRoot 'Cargo.toml')) { Get-ProjectVersion } else { '(installed copy)' })"
    Write-Host "Windows $([Environment]::OSVersion.Version), PowerShell $($PSVersionTable.PSVersion)"

    Write-Host 'FL Studio:'
    $installs = @()
    $imageLine = Join-Path $env:ProgramFiles 'Image-Line'
    if (Test-Path -LiteralPath $imageLine) {
        $installs = @(Get-ChildItem -LiteralPath $imageLine -Directory -Filter 'FL Studio*' |
            ForEach-Object { Join-Path $_.FullName 'FL64.exe' } |
            Where-Object { Test-Path -LiteralPath $_ -PathType Leaf })
    }
    foreach ($exe in $installs) { Write-Ok "$(Split-Path -Leaf (Split-Path -Parent $exe)), version $((Get-Item -LiteralPath $exe).VersionInfo.FileVersion)" }
    if ($installs.Count -eq 0) { Write-Bad 'FL Studio was not found in its usual folder.'; $todo++ }

    Write-Host 'MixerLink script in FL Studio:'
    $userData = $null
    try { $userData = Resolve-FlUserData $UserDataDir } catch { Write-Bad $_.Exception.Message; $todo++ }
    if ($userData) {
        $target = Get-FlTargetDir $userData
        $states = foreach ($name in $FlScriptFiles) {
            $installed = Join-Path $target $name
            $source = Join-Path $RepoRoot "fl_bridge\MixerLink\$name"
            if (-not (Test-Path -LiteralPath $installed -PathType Leaf)) { 'missing' }
            elseif (-not (Test-Path -LiteralPath $source -PathType Leaf)) { 'unknown' }
            elseif ((Get-Sha256 $installed) -eq (Get-Sha256 $source)) { 'ok' }
            else { 'different' }
        }
        if (@($states | Where-Object { $_ -ne 'ok' }).Count -eq 0) {
            Write-Ok 'installed and up to date'
        } elseif ($states -contains 'missing') {
            Write-Bad 'not installed. Run install_fl_script.ps1, or use the button in the app.'; $todo++
        } else {
            Write-Note 'installed, but not the version that belongs to this MixerLink. Run install_fl_script.ps1.'; $todo++
        }
    }

    Write-Host 'Virtual MIDI ports (loopMIDI):'
    $portsKey = 'HKCU:\Software\Tobias Erichsen\loopMIDI\Ports'
    $portNames = @()
    if (Test-Path -LiteralPath $portsKey) { $portNames = @((Get-Item -LiteralPath $portsKey).GetValueNames()) }
    foreach ($port in 'MixerLink-ToFL', 'MixerLink-FromFL') {
        if ($portNames -ccontains $port) { Write-Ok "$port is set up" }
        else { Write-Bad "$port is missing. Create it in loopMIDI with exactly this name."; $todo++ }
    }
    if (@(Get-Process -Name 'loopMIDI' -ErrorAction SilentlyContinue).Count -gt 0) { Write-Ok 'loopMIDI is running' }
    else { Write-Bad 'loopMIDI is not running, so its ports do not exist right now.'; $todo++ }

    Write-Host 'Network:'
    $profiles = @(Get-NetConnectionProfile -ErrorAction SilentlyContinue)
    if ($profiles.Count -eq 0) { Write-Bad 'not connected to a network'; $todo++ }
    foreach ($connection in $profiles) {
        if ("$($connection.NetworkCategory)" -eq 'Public') {
            Write-Note 'a connected network is marked Public. Hosting works only on a Private network.'; $todo++
        } else { Write-Ok "a connected network is marked $($connection.NetworkCategory)" }
    }
    $rules = @(Get-MixerLinkRule)
    if ($rules.Count -gt 0) {
        Write-Ok "firewall rule present, UDP port $(@(($rules[0] | Get-NetFirewallPortFilter).LocalPort) -join ' and ')"
    } else {
        Write-Note 'no MixerLink firewall rule. Only the computer that hosts a room needs one (setup_firewall.ps1).'
    }

    Write-Host ''
    if ($todo -gt 0) { Write-Host "$todo thing(s) to look at. Help: docs\SETUP_WINDOWS.md"; exit $ExitPartial }
    Write-Host 'Ready.'
    exit 0
} catch {
    Exit-WithError $_
}
