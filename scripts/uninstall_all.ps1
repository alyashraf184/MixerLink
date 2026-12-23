<#
.SYNOPSIS
    Removes what MixerLink added to this PC: the FL Studio script, the firewall rule and,
    if you ask for it, MixerLink's settings.
.DESCRIPTION
    Project files and samples you received (by default in Documents\MixerLink) are NEVER
    deleted. loopMIDI is a separate program: remove it in Windows Settings > Apps.
.PARAMETER UserDataDir
    FL Studio's user data folder. Found automatically when left out.
.PARAMETER RemoveData
    Also deletes %LOCALAPPDATA%\MixerLink: settings, remembered devices, this PC's device
    key, logs and backups. You must type DELETE to confirm. This cannot be undone.
.PARAMETER DataDir
    Another location of that data folder. Its name must be "MixerLink".
.EXAMPLE
    .\uninstall_all.ps1 -RemoveData -WhatIf
.NOTES
    Exit codes: 0 done, 1 failed, 2 refused, 4 done but something is left for you to do.
#>
[CmdletBinding(SupportsShouldProcess)]
param([string]$UserDataDir, [switch]$RemoveData, [string]$DataDir)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\lib\common.ps1"

try {
    $unfinished = $false

    # Check the data folder first, so a refusal happens before anything is removed.
    if (-not $DataDir) { $DataDir = Join-Path $env:LOCALAPPDATA 'MixerLink' }
    $deleteData = $RemoveData -and (Test-Path -LiteralPath $DataDir -PathType Container)
    if ($deleteData) {
        $folder = Get-Item -LiteralPath $DataDir -Force
        if ($folder.PSProvider.Name -ne 'FileSystem' -or $folder.Name -ne 'MixerLink') {
            Stop-WithCode $ExitRefused 'The data folder must be a folder named "MixerLink".'
        }
        Assert-NoReparsePoint @($folder.FullName)
        $links = @(Get-ChildItem -LiteralPath $folder.FullName -Recurse -Force -Attributes ReparsePoint)
        if ($links.Count -gt 0) {
            Stop-WithCode $ExitRefused 'The data folder contains links to other places, which MixerLink never creates. Delete it by hand after checking them.'
        }
        # Only a folder that holds nothing but MixerLink's own items may be deleted.
        $own = '^(config\.toml|config\.broken-[^\\/]+\.toml|mixerlink\.redb|mixerlink\.broken-[^\\/]+\.redb|device\.key|backups|logs|\.mixerlink-.*\.tmp)$'
        $foreign = @(Get-ChildItem -LiteralPath $folder.FullName -Force | Where-Object { $_.Name -notmatch $own })
        if ($foreign.Count -gt 0) {
            Stop-WithCode $ExitRefused "The data folder holds something that is not from MixerLink ('$($foreign[0].Name)'). Move it away first."
        }
        if (@(Get-Process -Name 'mixerlink-ui', 'mixerlink-cli' -ErrorAction SilentlyContinue).Count -gt 0) {
            Stop-WithCode $ExitRefused 'MixerLink is running. Close it first.'
        }
    }

    Write-Host '1. FL Studio script'
    $scriptArgs = @{ WhatIf = [bool]$WhatIfPreference }
    if ($UserDataDir) { $scriptArgs.UserDataDir = $UserDataDir }
    & "$PSScriptRoot\uninstall_fl_script.ps1" @scriptArgs
    if ($LASTEXITCODE -ne 0) { $unfinished = $true }

    Write-Host '2. Firewall rule'
    if (@(Get-MixerLinkRule).Count -eq 0) {
        Write-Host 'There is no MixerLink firewall rule.'
    } elseif (-not $WhatIfPreference -and -not (Test-Administrator)) {
        Write-Note 'The rule needs administrator rights. Run remove_firewall.ps1 "as administrator".'
        $unfinished = $true
    } else {
        & "$PSScriptRoot\remove_firewall.ps1" -WhatIf:([bool]$WhatIfPreference)
        if ($LASTEXITCODE -ne 0) { $unfinished = $true }
    }

    Write-Host '3. MixerLink data'
    if (-not $RemoveData) {
        Write-Host 'Kept. Use -RemoveData to delete settings, remembered devices and backups too.'
    } elseif (-not $deleteData) {
        Write-Host 'There is no data folder.'
    } elseif ($PSCmdlet.ShouldProcess((Hide-Personal $folder.FullName), 'Delete settings, device key, logs and backups')) {
        Write-Host "This deletes $(Hide-Personal $folder.FullName) for good, including backups."
        $answer = Read-Host 'Type DELETE to go on'
        if ($answer -ceq 'DELETE') {
            Remove-Item -LiteralPath $folder.FullName -Recurse -Force
            Write-Ok 'Data removed.'
        } else {
            Write-Note 'Not confirmed, so the data was kept.'
            $unfinished = $true
        }
    }

    if ($unfinished) {
        Write-Host 'Finished, but read the notes above.'
        exit $ExitPartial
    }
    Write-Host 'Finished.'
    exit 0
} catch {
    Exit-WithError $_
}
