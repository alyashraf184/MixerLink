<#
.SYNOPSIS
    Feeds damaged messages to MixerLink's decoders for a while (fuzzing).
.DESCRIPTION
    Fuzzing means: throw a flood of broken input at the code and see whether it crashes.
.PARAMETER Seconds
    How long to run, 1 second to 24 hours.
.EXAMPLE
    .\run_fuzz.ps1 -Seconds 300
.NOTES
    Exit codes: 0 no problem found, 1 failed, 3 Rust is missing. Other codes come from the
    fuzz runner and mean it found something.
#>
[CmdletBinding()]
param([ValidateRange(1, 86400)][int]$Seconds = 60)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\lib\common.ps1"

try {
    $cargo = Get-Cargo
    Push-Location -LiteralPath $RepoRoot
    try {
        $code = Invoke-Native $cargo @('run', '--locked', '-p', 'mixerlink-sim', '--release', '--', 'fuzz', '--seconds', "$Seconds")
    } finally { Pop-Location }
    exit $code
} catch {
    Exit-WithError $_
}
