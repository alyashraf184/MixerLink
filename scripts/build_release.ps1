<#
.SYNOPSIS
    Builds the files people download: a portable zip, checksums and maybe an installer.
.DESCRIPTION
    Everything is written to the dist folder. Steps: build the programs, collect the files,
    sign them (only if you have a certificate), zip them, build the installer (only if NSIS
    is installed) and write SHA256SUMS.txt.
    Signing: set the environment variable MIXERLINK_SIGN_THUMBPRINT to the thumbprint (the
    40-character id) of a code-signing certificate in your Windows certificate store. The
    private key stays in the store. This script never asks for or accepts a password.
    MIXERLINK_TIMESTAMP_URL can name another timestamp server.
.PARAMETER SkipSbom
    Do not refresh the SBOM and licence files. Those already in dist are used.
.EXAMPLE
    .\build_release.ps1
.NOTES
    Exit codes: 0 done, 1 failed, 2 refused, 3 a tool or file is missing.
#>
[CmdletBinding(SupportsShouldProcess)]
param([switch]$SkipSbom)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\lib\common.ps1"

$platform = 'x86_64-pc-windows-msvc'

function Find-SignTool {
    $found = Find-Program 'signtool.exe'
    if ($found) { return $found }
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    if (-not (Test-Path -LiteralPath $kits)) { return $null }
    return Get-ChildItem -LiteralPath $kits -Directory -Filter '10.*' | Sort-Object { [version]$_.Name } -Descending |
        ForEach-Object { Join-Path $_.FullName 'x64\signtool.exe' } |
        Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
}

function Add-Signature([string[]]$Path) {
    if (-not $thumbprint) { return }
    $code = Invoke-Native $signTool (@('sign', '/sha1', $thumbprint, '/fd', 'SHA256', '/tr', $timestampUrl, '/td', 'SHA256') + $Path)
    if ($code -ne 0) { Stop-WithCode $ExitFailed "Signing failed with exit code $code." }
}

function New-Zip([string]$Folder, [string]$ZipPath) {
    # Written by hand so names use "/" and order and dates do not depend on this PC.
    Add-Type -AssemblyName System.IO.Compression
    $stream = [IO.File]::Open($ZipPath, [IO.FileMode]::Create)
    try {
        $archive = New-Object IO.Compression.ZipArchive $stream, ([IO.Compression.ZipArchiveMode]::Create)
        try {
            $base = Split-Path -Parent $Folder
            foreach ($file in (Get-ChildItem -LiteralPath $Folder -Recurse -File -Force | Sort-Object FullName)) {
                $entry = $archive.CreateEntry($file.FullName.Substring($base.Length + 1).Replace('\', '/'), [IO.Compression.CompressionLevel]::Optimal)
                $entry.LastWriteTime = [DateTimeOffset]::new(2020, 1, 1, 0, 0, 0, [TimeSpan]::Zero)
                $target = $entry.Open()
                try {
                    $source = [IO.File]::OpenRead($file.FullName)
                    try { $source.CopyTo($target) } finally { $source.Dispose() }
                } finally { $target.Dispose() }
            }
        } finally { $archive.Dispose() }
    } finally { $stream.Dispose() }
}

try {
    $cargo = Get-Cargo
    $version = Get-ProjectVersion
    $name = "MixerLink-$version-windows-x64"
    $dist = Join-Path $RepoRoot 'dist'
    $stage = Join-Path $dist "stage\$name"

    # These would replace the security settings in .cargo\config.toml without a word.
    foreach ($variable in 'RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS') {
        if ([Environment]::GetEnvironmentVariable($variable)) {
            Stop-WithCode $ExitRefused "The environment variable $variable is set. Remove it: it would switch off security settings of the build."
        }
    }

    # Check the signing setup before the long build.
    $thumbprint = $env:MIXERLINK_SIGN_THUMBPRINT
    $timestampUrl = if ($env:MIXERLINK_TIMESTAMP_URL) { $env:MIXERLINK_TIMESTAMP_URL } else { 'http://timestamp.digicert.com' }
    $signTool = $null
    if ($thumbprint) {
        if ($thumbprint -notmatch '^[0-9A-Fa-f]{40}$') { Stop-WithCode $ExitRefused 'MIXERLINK_SIGN_THUMBPRINT must be 40 hexadecimal characters.' }
        if ($timestampUrl -notmatch '^https?://[A-Za-z0-9./_-]+$') { Stop-WithCode $ExitRefused 'MIXERLINK_TIMESTAMP_URL is not a plain web address.' }
        $signTool = Find-SignTool
        if (-not $signTool) { Stop-WithCode $ExitMissing 'signtool.exe is missing. It is part of the Windows SDK.' }
    }

    # Everything that goes into the download. A missing file stops the release.
    $files = @('README.md', 'SECURITY.md', 'docs\SETUP_WINDOWS.md', 'docs\USER_GUIDE.md', 'docs\THREAT_MODEL.md',
        'scripts\lib\common.ps1', 'scripts\check_env.ps1', 'scripts\install_fl_script.ps1',
        'scripts\uninstall_fl_script.ps1', 'scripts\setup_firewall.ps1', 'scripts\remove_firewall.ps1',
        'scripts\uninstall_all.ps1') + @($FlScriptFiles | ForEach-Object { "fl_bridge\MixerLink\$_" })
    $absent = @($files | Where-Object { -not (Test-Path -LiteralPath (Join-Path $RepoRoot $_) -PathType Leaf) })
    if ($absent.Count -gt 0) { Stop-WithCode $ExitMissing "Missing files: $($absent -join ', ')" }

    if (-not $PSCmdlet.ShouldProcess("dist\$name", 'Build release')) { exit 0 }

    if (-not $SkipSbom) {
        & "$PSScriptRoot\generate_sbom.ps1"
        if ($LASTEXITCODE -ne 0) { Stop-WithCode $LASTEXITCODE 'The SBOM could not be made (see above).' }
    }
    $licences = Join-Path $dist 'THIRD_PARTY_LICENSES.txt'
    if (-not (Test-Path -LiteralPath $licences)) { Stop-WithCode $ExitMissing 'dist\THIRD_PARTY_LICENSES.txt is missing. Run without -SkipSbom.' }

    # Without this the .exe would contain this PC's folder names, including the user name.
    $flags = "['--remap-path-prefix=$(Split-Path -Parent (Get-CargoBin))=cargo', '--remap-path-prefix=$RepoRoot=mixerlink']"
    Push-Location -LiteralPath $RepoRoot
    try {
        $code = Invoke-Native $cargo @('build', '--release', '--locked', '--target', $platform, '-p', 'mixerlink-ui', '-p', 'mixerlink-cli',
            '--config', "target.$platform.rustflags=$flags")
    } finally { Pop-Location }
    if ($code -ne 0) { Stop-WithCode $ExitFailed "The build failed with exit code $code." }

    $stageRoot = Join-Path $dist 'stage'
    if (Test-Path -LiteralPath $stageRoot) {
        Assert-NoReparsePoint @($dist, $stageRoot)
        Remove-Item -LiteralPath $stageRoot -Recurse -Force
    }
    [void][IO.Directory]::CreateDirectory($stage)
    foreach ($file in $files) {
        $destination = Join-Path $stage $file
        [void][IO.Directory]::CreateDirectory((Split-Path -Parent $destination))
        [IO.File]::Copy((Join-Path $RepoRoot $file), $destination)
    }
    [IO.File]::Copy($licences, (Join-Path $stage 'THIRD_PARTY_LICENSES.txt'))
    $programs = foreach ($program in 'mixerlink-ui.exe', 'mixerlink-cli.exe') {
        [IO.File]::Copy((Join-Path (Get-TargetDir) "$platform\release\$program"), (Join-Path $stage $program))
        Join-Path $stage $program
    }
    foreach ($program in $programs) {
        $content = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($program))
        if ($env:USERPROFILE -and $content.IndexOf($env:USERPROFILE, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            Stop-WithCode $ExitFailed "$(Split-Path -Leaf $program) contains the name of your user folder. Do not publish it."
        }
    }
    Add-Signature $programs

    $outputs = @("$name.zip")
    New-Zip $stage (Join-Path $dist "$name.zip")
    Write-Ok "dist\$name.zip"

    $makensis = Find-Program 'makensis.exe' @((Join-Path ${env:ProgramFiles(x86)} 'NSIS'))
    if ($makensis) {
        $setup = "$name-setup.exe"
        $code = Invoke-Native $makensis @('/V2', "/DVERSION=$version", "/DSTAGE=$stage", "/DOUTFILE=$(Join-Path $dist $setup)", (Join-Path $PSScriptRoot 'installer.nsi'))
        if ($code -ne 0) { Stop-WithCode $ExitFailed "makensis failed with exit code $code." }
        Add-Signature @(Join-Path $dist $setup)
        $outputs += $setup
        Write-Ok "dist\$setup"
    } else {
        Write-Note 'NSIS (makensis) is not installed, so no installer was made. The zip is complete without it.'
    }

    $outputs += @('mixerlink-ui.cdx.json', 'mixerlink-cli.cdx.json') | Where-Object { Test-Path -LiteralPath (Join-Path $dist $_) }
    $sums = $outputs | ForEach-Object { "$(Get-Sha256 (Join-Path $dist $_))  $_" }
    Write-Utf8File (Join-Path $dist 'SHA256SUMS.txt') (($sums -join "`n") + "`n")
    Write-Ok 'dist\SHA256SUMS.txt'
    if (-not $thumbprint) { Write-Note 'The programs are not signed. Windows will warn people who download them.' }
    exit 0
} catch {
    Exit-WithError $_
}
