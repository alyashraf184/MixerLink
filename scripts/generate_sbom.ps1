<#
.SYNOPSIS
    Writes the list of every library inside MixerLink into the dist folder.
.DESCRIPTION
    An SBOM ("software bill of materials") is an ingredients list for a program. When a
    library turns out to have a security hole, it tells people whether they are affected.
    Files written to dist:
      mixerlink-ui.cdx.json, mixerlink-cli.cdx.json   SBOM in the CycloneDX format
      LICENSES-summary.txt                            every library with its licence
      THIRD_PARTY_LICENSES.txt                        the licence texts themselves
.EXAMPLE
    .\generate_sbom.ps1
.NOTES
    Exit codes: 0 done, 1 failed, 3 a tool is missing.
#>
[CmdletBinding(SupportsShouldProcess)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\lib\common.ps1"

$platform = 'x86_64-pc-windows-msvc'
$programs = @('mixerlink-ui', 'mixerlink-cli')

try {
    $cargo = Get-Cargo
    if (-not (Find-Program 'cargo-cyclonedx.exe' @(Get-CargoBin))) {
        Stop-WithCode $ExitMissing 'cargo-cyclonedx is missing. Install: cargo install --locked cargo-cyclonedx'
    }
    $dist = Join-Path $RepoRoot 'dist'
    if (-not $PSCmdlet.ShouldProcess('dist', 'Write SBOM and licence files')) { exit 0 }
    [void][IO.Directory]::CreateDirectory($dist)

    Push-Location -LiteralPath $RepoRoot
    # cargo-cyclonedx can only write next to each Cargo.toml, so use a unique name,
    # move the two files we want and always clean up the rest.
    $mark = 'sbom-' + [guid]::NewGuid().ToString('N')
    try {
        $code = Invoke-Native $cargo @('cyclonedx', '--format', 'json', '--spec-version', '1.5',
            '--target', $platform, '--override-filename', $mark)
        if ($code -ne 0) { Stop-WithCode $ExitFailed "cargo cyclonedx failed with exit code $code." }

        # The tool writes this PC's folder names (with the user name) into the file.
        $rootUri = ([Uri]$RepoRoot).AbsoluteUri
        foreach ($program in $programs) {
            $text = [IO.File]::ReadAllText((Join-Path $RepoRoot "crates\$program\$mark.json"))
            $text = $text.Replace($rootUri, 'file:///mixerlink').Replace($RepoRoot.Replace('\', '\\'), 'mixerlink').Replace($RepoRoot.Replace('\', '/'), 'mixerlink')
            [void]($text | ConvertFrom-Json)
            $plain = $text.Replace('\\', '/')
            if ($env:USERPROFILE -and $plain.IndexOf($env:USERPROFILE.Replace('\', '/'), [StringComparison]::OrdinalIgnoreCase) -ge 0) {
                Stop-WithCode $ExitFailed 'The SBOM still contains a personal folder name. It was not written.'
            }
            Write-Utf8File (Join-Path $dist "$program.cdx.json") $text
            Write-Ok "dist\$program.cdx.json"
        }

        $lines = Get-NativeOutput $cargo @('tree', '--locked', '-p', 'mixerlink-ui', '-p', 'mixerlink-cli',
            '--edges', 'normal,build', '--target', $platform, '--prefix', 'none', '--no-dedupe', '--format', '{p}|{l}')
    } finally {
        Get-ChildItem -LiteralPath (Join-Path $RepoRoot 'crates') -Directory |
            ForEach-Object { Join-Path $_.FullName "$mark.json" } |
            Where-Object { Test-Path -LiteralPath $_ } | Remove-Item -Force
        Pop-Location
    }

    $libraries = @{}
    foreach ($line in $lines) {
        if ($line -match '^(?<name>[A-Za-z0-9_-]+) v(?<version>[^ |]+)[^|]*\|(?<licence>.*)$' -and $Matches.name -notlike 'mixerlink-*') {
            $libraries["$($Matches.name) $($Matches.version)"] = $Matches.licence.Trim()
        }
    }
    if ($libraries.Count -eq 0) { Stop-WithCode $ExitFailed 'No libraries were found; the output of cargo tree was not understood.' }

    $registry = Join-Path (Split-Path -Parent (Get-CargoBin)) 'registry\src'
    $sources = @(Get-ChildItem -LiteralPath $registry -Directory | ForEach-Object { $_.FullName })
    $summary = New-Object System.Text.StringBuilder
    $texts = New-Object System.Text.StringBuilder
    $withoutText = @()
    $commonUsed = @{}
    [void]$summary.AppendLine("Libraries inside MixerLink $(Get-ProjectVersion) and their licences`r`n")
    [void]$texts.AppendLine("MixerLink contains the libraries below. Their licence texts follow.`r`n")
    foreach ($key in ($libraries.Keys | Sort-Object)) {
        $licence = if ($libraries[$key]) { $libraries[$key] } else { 'no licence stated' }
        [void]$summary.AppendLine("$key`t$licence")
        $files = @()
        foreach ($source in $sources) {
            $folder = Join-Path $source $key.Replace(' ', '-')
            if (Test-Path -LiteralPath $folder) {
                $files = @(Get-ChildItem -LiteralPath $folder -File | Where-Object { $_.Name -match '^(LICEN[SC]E|COPYING|NOTICE|UNLICENSE)' -and $_.Length -lt 1MB } | Sort-Object Name)
                # Fonts carry their licences beside them, and some libraries use a folder.
                foreach ($part in @('LICENSES', 'fonts')) {
                    $inside = Join-Path $folder $part
                    if (Test-Path -LiteralPath $inside) {
                        $files += @(Get-ChildItem -LiteralPath $inside -File -Filter '*.txt' | Where-Object { $_.Length -lt 1MB } | Sort-Object Name)
                    }
                }
                break
            }
        }
        [void]$texts.AppendLine(('=' * 78)).AppendLine("$key ($licence)").AppendLine(('=' * 78))
        # These two licences read the same for everybody, so the common text is the right one.
        # Where a library offers a choice, MixerLink uses it under the Apache licence.
        $common = if ($licence -match 'Apache-2\.0') { 'Apache-2.0' } elseif ($licence -match 'BSL-1\.0') { 'BSL-1.0' }
        if (-not ($files | Where-Object { $_.Directory.Name -ne 'fonts' })) {
            if ($common) {
                [void]$texts.AppendLine("Used under the licence $common. Its text is at the end of this file.`r`n")
                $commonUsed[$common] = $true
            } else {
                $withoutText += $key
                [void]$texts.AppendLine("The library ships no licence file. Stated licence: $licence`r`n")
            }
        }
        foreach ($file in $files) { [void]$texts.AppendLine([IO.File]::ReadAllText($file.FullName)).AppendLine() }
    }
    foreach ($name in ($commonUsed.Keys | Sort-Object)) {
        [void]$texts.AppendLine(('=' * 78)).AppendLine("Text of the licence $name").AppendLine(('=' * 78))
        [void]$texts.AppendLine([IO.File]::ReadAllText((Join-Path $PSScriptRoot "licences\$name.txt")))
    }
    Write-Utf8File (Join-Path $dist 'LICENSES-summary.txt') $summary.ToString()
    Write-Utf8File (Join-Path $dist 'THIRD_PARTY_LICENSES.txt') $texts.ToString()
    Write-Ok "dist\LICENSES-summary.txt ($($libraries.Count) libraries)"
    Write-Ok 'dist\THIRD_PARTY_LICENSES.txt'
    if ($withoutText.Count -gt 0) {
        Write-Note "$($withoutText.Count) libraries ship no licence text. Look them up before a public release: $($withoutText -join ', ')"
    }
    exit 0
} catch {
    Exit-WithError $_
}
