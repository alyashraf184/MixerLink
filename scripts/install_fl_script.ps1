<#
.SYNOPSIS
    Copies the MixerLink script into FL Studio's user data folder.
.DESCRIPTION
    FL Studio looks for controller scripts in "<user data>\Settings\Hardware". This script
    puts four Python files into the "MixerLink" folder there. A different file with the same
    name is backed up first. Every copied file is checked by hash (a fingerprint of the
    content). Running it twice is safe: the second run changes nothing.
.PARAMETER UserDataDir
    FL Studio's user data folder. Found automatically when left out.
.PARAMETER SourceDir
    Folder with the script files. Default: fl_bridge\MixerLink next to the scripts folder.
.PARAMETER BackupDir
    Where replaced files are kept. Default: %LOCALAPPDATA%\MixerLink\backups\fl-script
.EXAMPLE
    .\install_fl_script.ps1 -WhatIf
    Shows what would happen and changes nothing.
.NOTES
    Exit codes: 0 done, 1 failed, 2 refused (nothing changed), 3 script files missing.
#>
[CmdletBinding(SupportsShouldProcess)]
param([string]$UserDataDir, [string]$SourceDir, [string]$BackupDir)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\lib\common.ps1"

try {
    if (-not $SourceDir) { $SourceDir = Join-Path $RepoRoot 'fl_bridge\MixerLink' }
    if (-not $BackupDir) { $BackupDir = Join-Path $env:LOCALAPPDATA 'MixerLink\backups\fl-script' }
    $BackupDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($BackupDir)

    $sources = [ordered]@{}
    foreach ($name in $FlScriptFiles) {
        $path = Join-Path $SourceDir $name
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            Stop-WithCode $ExitMissing "The file '$name' is missing from '$(Hide-Personal $SourceDir)'. Download MixerLink again."
        }
        $sources[$name] = (Resolve-Path -LiteralPath $path).ProviderPath
    }

    $userData = Resolve-FlUserData $UserDataDir
    $target = Get-FlTargetDir $userData
    Assert-NoReparsePoint @($target)
    if (Test-Path -LiteralPath $target -PathType Leaf) {
        Stop-WithCode $ExitRefused "A file named 'MixerLink' is in the way in Settings\Hardware. Rename it and try again."
    }
    # Look at every target before touching the first one.
    foreach ($name in @($FlScriptFiles) + $FlManifestName) {
        $path = Join-Path $target $name
        Assert-NoReparsePoint @($path)
        if (Test-Path -LiteralPath $path -PathType Container) {
            Stop-WithCode $ExitRefused "A folder named '$name' is in the way in the MixerLink folder. Rename it and try again."
        }
    }

    Write-Host "Target: $(Hide-Personal $target)"
    if (-not (Test-Path -LiteralPath $target)) {
        if ($PSCmdlet.ShouldProcess((Hide-Personal $target), 'Create folder')) {
            [void][IO.Directory]::CreateDirectory($target)
        }
    }

    $backupRun = $null
    $hashes = [ordered]@{}
    $changed = 0
    foreach ($name in $FlScriptFiles) {
        $destination = Join-Path $target $name
        $wanted = Get-Sha256 $sources[$name]
        $hashes[$name] = $wanted
        if (Test-Path -LiteralPath $destination -PathType Leaf) {
            $current = Get-Sha256 $destination
            if ($current -eq $wanted) {
                Write-Ok "$name is already up to date"
                continue
            }
            if ($PSCmdlet.ShouldProcess($name, 'Back up the existing file')) {
                if (-not $backupRun) {
                    $stamp = '{0}-{1}' -f (Get-Date -Format 'yyyyMMdd-HHmmss'), [guid]::NewGuid().ToString('N').Substring(0, 6)
                    $backupRun = Join-Path $BackupDir $stamp
                    [void][IO.Directory]::CreateDirectory($backupRun)
                }
                $copy = Join-Path $backupRun $name
                [IO.File]::Copy($destination, $copy, $false)
                if ((Get-Sha256 $copy) -ne $current) {
                    Stop-WithCode $ExitFailed "The backup of '$name' is not identical to the original. The original was left alone."
                }
            }
        }
        if ($PSCmdlet.ShouldProcess($name, 'Install')) {
            # Write next to the target, check, then rename: FL Studio never sees half a file.
            $temporary = Join-Path $target "$name.$([guid]::NewGuid().ToString('N')).tmp"
            try {
                [IO.File]::Copy($sources[$name], $temporary, $false)
                if ((Get-Sha256 $temporary) -ne $wanted) {
                    Stop-WithCode $ExitFailed "The copy of '$name' was damaged while writing. Check the disk and try again."
                }
                Move-Item -LiteralPath $temporary -Destination $destination -Force
            } finally {
                if (Test-Path -LiteralPath $temporary) { Remove-Item -LiteralPath $temporary -Force }
            }
            if ((Get-Sha256 $destination) -ne $wanted) {
                Stop-WithCode $ExitFailed "'$name' does not have the expected content after installing."
            }
            Write-Ok "$name installed and checked"
            $changed++
        }
    }

    if ($PSCmdlet.ShouldProcess($FlManifestName, 'Write the list of installed files')) {
        $manifest = [ordered]@{ schema = 1; files = $hashes } | ConvertTo-Json
        Write-Utf8File (Join-Path $target $FlManifestName) $manifest
    }

    if ($backupRun) { Write-Note "Replaced files were kept in $(Hide-Personal $backupRun)" }
    if ($WhatIfPreference) {
        Write-Host 'Nothing was changed (-WhatIf).'
    } elseif ($changed -gt 0) {
        Write-Host 'Done. If FL Studio is open, close it and start it again. Only then does it load the new script.'
    } else {
        Write-Host 'Done. Everything was already in place.'
    }
    exit 0
} catch {
    Exit-WithError $_
}
