<#
.SYNOPSIS
    Starts a pretend room with simulated FL Studio peers on this PC.
.DESCRIPTION
    Runs the mixerlink-sim program. It needs no FL Studio, no loopMIDI and no second PC.
.PARAMETER Peers
    How many simulated people take part (2 to 8, the largest room size).
.PARAMETER Chaos
    Also simulates a bad network.
.EXAMPLE
    .\run_sim_lan.ps1 -Peers 4 -Chaos
.NOTES
    Exit codes: 0 done, 1 failed, 3 Rust is missing. Other codes come from the simulator.
#>
[CmdletBinding()]
param([ValidateRange(2, 8)][int]$Peers = 3, [switch]$Chaos)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\lib\common.ps1"

try {
    $cargo = Get-Cargo
    $arguments = @('run', '--locked', '-p', 'mixerlink-sim', '--release', '--', 'lan', '--peers', "$Peers")
    if ($Chaos) { $arguments += '--chaos' }
    Push-Location -LiteralPath $RepoRoot
    try { $code = Invoke-Native $cargo $arguments } finally { Pop-Location }
    exit $code
} catch {
    Exit-WithError $_
}
