<#
.SYNOPSIS
    Removes the MixerLink script from FL Studio's user data folder.
.DESCRIPTION
    Removes a file only when its content is exactly what MixerLink installed. Files you
    changed, and files that are not ours, stay where they are.
.PARAMETER UserDataDir
    FL Studio's user data folder. Found automatically when left out.
.PARAMETER SourceDir
    Folder with the original script files, used to recognise our own files.
.EXAMPLE
    .\uninstall_fl_script.ps1 -WhatIf
.NOTES
    Exit codes: 0 removed or nothing to remove, 1 failed, 2 refused (nothing changed),
    4 done, but changed files were kept.
#>
[CmdletBinding(SupportsShouldProcess)]
param([string]$UserDataDir, [string]$SourceDir)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\lib\common.ps1"

try {
    if (-not $SourceDir) { $SourceDir = Join-Path $RepoRoot 'fl_bridge\MixerLink' }
    $userData = Resolve-FlUserData $UserDataDir
    $target = Get-FlTargetDir $userData
    if (-not (Test-Path -LiteralPath $target -PathType Container)) {
        Write-Host 'The MixerLink script is not installed. Nothing to do.'
        exit 0
    }
    Assert-NoReparsePoint @($target)

    $listed = Read-FlManifest $target
    $kept = 0
    foreach ($name in $FlScriptFiles) {
        $path = Join-Path $target $name
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { continue }
        Assert-NoReparsePoint @($path)
        $current = Get-Sha256 $path
        $source = Join-Path $SourceDir $name
        $isOurs = $listed.ContainsKey($name) -and $listed[$name] -eq $current
        if (-not $isOurs -and (Test-Path -LiteralPath $source -PathType Leaf)) {
            $isOurs = (Get-Sha256 $source) -eq $current
        }
        if (-not $isOurs) {
            Write-Note "$name was changed after installing, so it was kept"
            $kept++
        } elseif ($PSCmdlet.ShouldProcess($name, 'Remove')) {
            Remove-Item -LiteralPath $path -Force
            Write-Ok "$name removed"
        }
    }

    # Python leaves compiled copies of our files behind; only those are cleaned up.
    $cache = Join-Path $target '__pycache__'
    if ((Test-Path -LiteralPath $cache -PathType Container) -and -not (Test-ReparsePoint $cache)) {
        $modules = $FlScriptFiles | ForEach-Object { [regex]::Escape([IO.Path]::GetFileNameWithoutExtension($_)) }
        $pattern = '^(' + ($modules -join '|') + ')\.cpython-\d+(\.opt-[12])?\.pyc$'
        foreach ($file in @(Get-ChildItem -LiteralPath $cache -File -Force | Where-Object { $_.Name -match $pattern })) {
            if ($PSCmdlet.ShouldProcess($file.Name, 'Remove compiled copy')) {
                Remove-Item -LiteralPath $file.FullName -Force
            }
        }
    }

    # The list stays as long as one of the files it describes stays.
    $manifest = Join-Path $target $FlManifestName
    if ($kept -eq 0 -and (Test-Path -LiteralPath $manifest -PathType Leaf)) {
        if ($PSCmdlet.ShouldProcess($FlManifestName, 'Remove')) { Remove-Item -LiteralPath $manifest -Force }
    }
    foreach ($folder in $cache, $target) {
        if (-not (Test-Path -LiteralPath $folder -PathType Container)) { continue }
        if (Test-ReparsePoint $folder) { continue }
        if (@(Get-ChildItem -LiteralPath $folder -Force).Count -eq 0) {
            if ($PSCmdlet.ShouldProcess((Hide-Personal $folder), 'Remove empty folder')) {
                [IO.Directory]::Delete($folder)
            }
        }
    }

    if ($WhatIfPreference) {
        Write-Host 'Nothing was changed (-WhatIf).'
    } elseif (Test-Path -LiteralPath $target) {
        Write-Note "The folder still holds files that are not ours: $(Hide-Personal $target)"
    }
    if ($kept -gt 0) { exit $ExitPartial }
    Write-Host 'Done.'
    exit 0
} catch {
    Exit-WithError $_
}
