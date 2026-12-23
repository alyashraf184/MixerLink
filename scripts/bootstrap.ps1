<#
.SYNOPSIS
    Checks whether this PC has the tools to build MixerLink from source.
.DESCRIPTION
    For developers. It only looks and explains. It installs nothing and changes nothing.
.EXAMPLE
    .\bootstrap.ps1
.NOTES
    Exit codes: 0 everything required is here, 1 failed, 3 something required is missing.
#>
[CmdletBinding()]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\lib\common.ps1"

try {
    $missing = 0
    $cargoBin = Get-CargoBin

    Write-Host 'Required to build:'
    if (Find-Program 'rustup.exe' @($cargoBin)) {
        Write-Ok 'Rust installer (rustup). It fetches the exact Rust version named in rust-toolchain.toml.'
    } else {
        Write-Bad 'Rust, the language MixerLink is written in. Install: winget install Rustlang.Rustup'
        $missing++
    }

    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $buildTools = @()
    if (Test-Path -LiteralPath $vswhere) {
        $buildTools = @(Get-NativeOutput $vswhere @('-latest', '-products', '*', '-requires',
                'Microsoft.VisualStudio.Component.VC.Tools.x86.x64', '-property', 'installationPath'))
    }
    if ($buildTools.Count -gt 0) {
        Write-Ok 'Microsoft C++ build tools (Rust uses their linker, the tool that joins code into an .exe)'
    } else {
        Write-Bad 'Microsoft C++ build tools. Install "Build Tools for Visual Studio" from visualstudio.microsoft.com and tick "Desktop development with C++".'
        $missing++
    }

    Write-Host 'Required for all checks (run_checks.ps1):'
    $python = Find-Python
    if ($python) {
        Write-Ok "Python 3.9 or newer: $(Hide-Personal $python)"
    } else {
        Write-Bad 'Python 3.9 or newer. FL Studio brings its own; otherwise get it from python.org.'
        $missing++
    }
    $tools = [ordered]@{
        'cargo-deny'      = 'checks licences and known problems of the libraries we use'
        'cargo-audit'     = 'checks our libraries against the RustSec list of security problems'
        'cargo-cyclonedx' = 'writes the list of all libraries inside a release (SBOM)'
    }
    foreach ($tool in $tools.Keys) {
        if (Find-Program "$tool.exe" @($cargoBin)) {
            Write-Ok "$tool ($($tools[$tool]))"
        } else {
            Write-Bad "$tool, which $($tools[$tool]). Install: cargo install --locked $tool"
            $missing++
        }
    }

    Write-Host 'Optional:'
    foreach ($entry in @(@('git.exe', 'Git, to get the source and save changes'),
            @('makensis.exe', 'NSIS, to build the installer in build_release.ps1'))) {
        if (Find-Program $entry[0] @((Join-Path ${env:ProgramFiles(x86)} 'NSIS'))) { Write-Ok $entry[1] } else { Write-Note "not found: $($entry[1])" }
    }

    Write-Host ''
    if ($missing -gt 0) {
        Write-Host "$missing item(s) missing. This script installs nothing: use the commands above, open a new PowerShell window, and run it again."
        exit $ExitMissing
    }
    Write-Host 'Ready. Next: .\scripts\run_checks.ps1'
    exit 0
} catch {
    Exit-WithError $_
}
