<#
.SYNOPSIS
    Runs every quality check on the source code and shows a summary.
.DESCRIPTION
    All steps run even when an earlier one fails, so you see every problem at once.
.PARAMETER Only
    Run just these steps: fmt, clippy, test, fuzz, python, scripts, deny, audit.
.PARAMETER SkipMissingTools
    A missing tool is reported as "skipped" instead of failing.
.PARAMETER Python
    Python program to use for the FL Studio script tests.
.EXAMPLE
    .\run_checks.ps1 -Only fmt,clippy
.NOTES
    Exit codes: 0 all passed, 1 at least one step failed or a tool is missing, 2 unknown step.
#>
[CmdletBinding()]
param(
    [string[]]$Only = @(),
    [switch]$SkipMissingTools,
    [string]$Python
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\lib\common.ps1"

try {
    # "powershell -File" hands over "fmt,clippy" as one piece of text, so split it here.
    $Only = @($Only | ForEach-Object { $_.Split(',').Trim() } | Where-Object { $_ })
    $known = @('fmt', 'clippy', 'test', 'fuzz', 'python', 'scripts', 'deny', 'audit')
    foreach ($name in $Only) {
        if ($known -notcontains $name) { Stop-WithCode $ExitRefused "Unknown step '$name'. Choose from: $($known -join ', ')." }
    }
    $cargoBin = Get-CargoBin
    $cargo = Find-Program 'cargo.exe' @($cargoBin)
    $pythonExe = $null
    if ($Only.Count -eq 0 -or $Only -contains 'python') { $pythonExe = Find-Python $Python }
    $shell = (Get-Process -Id $PID).Path
    $needRust = 'Rust is missing. Run scripts\bootstrap.ps1.'

    function Get-CargoTool([string]$Name) {
        if ($cargo -and (Find-Program "$Name.exe" @($cargoBin))) { return $cargo }
        return $null
    }

    $steps = @(
        @{ Name = 'fmt'; What = 'code formatting'; Tool = $cargo; Help = $needRust
            Arguments = @('fmt', '--all', '--', '--check') }
        @{ Name = 'clippy'; What = 'common mistakes'; Tool = $cargo; Help = $needRust
            Arguments = @('clippy', '--workspace', '--all-targets', '--locked', '--', '-D', 'warnings') }
        @{ Name = 'test'; What = 'Rust tests'; Tool = $cargo; Help = $needRust
            Arguments = @('test', '--workspace', '--locked') }
        @{ Name = 'fuzz'; What = 'the programs in fuzz/ still compile'; Tool = $cargo; Help = $needRust
            Arguments = @('check', '--locked', '--manifest-path', 'fuzz/Cargo.toml') }
        @{ Name = 'python'; What = 'FL Studio script tests'; Tool = $pythonExe
            Help = 'Python 3.9 or newer is missing. FL Studio brings its own; otherwise see python.org.'
            Arguments = @('-B', '-m', 'unittest', 'discover', '-s', 'fl_bridge/tests', '-p', 'test_*.py') }
        @{ Name = 'scripts'; What = 'tests of these PowerShell scripts'; Tool = $shell; Help = ''
            Arguments = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $PSScriptRoot 'tests\run_script_tests.ps1')) }
        @{ Name = 'deny'; What = 'licences and sources of libraries'; Tool = (Get-CargoTool 'cargo-deny')
            Help = 'cargo-deny is missing. Install: cargo install --locked cargo-deny'
            Arguments = @('deny', 'check') }
        @{ Name = 'audit'; What = 'known security problems in libraries'; Tool = (Get-CargoTool 'cargo-audit')
            Help = 'cargo-audit is missing. Install: cargo install --locked cargo-audit'
            Arguments = @('audit') }
    )

    $results = @()
    Push-Location -LiteralPath $RepoRoot
    try {
        foreach ($step in $steps) {
            if ($Only.Count -gt 0 -and $Only -notcontains $step.Name) { continue }
            Write-Host ''
            Write-Host "== $($step.Name): $($step.What)" -ForegroundColor Cyan
            $watch = [Diagnostics.Stopwatch]::StartNew()
            if ($step.Tool) {
                $code = Invoke-Native $step.Tool $step.Arguments
                $result = if ($code -eq 0) { 'passed' } else { "FAILED (exit code $code)" }
            } else {
                Write-Note $step.Help
                $result = if ($SkipMissingTools) { 'skipped, tool missing' } else { 'FAILED, tool missing' }
            }
            $results += [pscustomobject]@{ Step = $step.Name; Result = $result; Seconds = [math]::Round($watch.Elapsed.TotalSeconds, 1) }
        }
    } finally { Pop-Location }

    Write-Host ''
    Write-Host 'Summary' -ForegroundColor Cyan
    foreach ($row in $results) {
        $color = if ($row.Result -eq 'passed') { 'Green' } elseif ($row.Result -like 'skipped*') { 'Yellow' } else { 'Red' }
        Write-Host ('  {0,-8} {1,-26} {2,7} s' -f $row.Step, $row.Result, $row.Seconds) -ForegroundColor $color
    }
    if (@($results | Where-Object { $_.Result -like 'FAILED*' }).Count -gt 0) { exit $ExitFailed }
    exit 0
} catch {
    Exit-WithError $_
}
