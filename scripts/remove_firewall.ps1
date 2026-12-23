<#
.SYNOPSIS
    Removes the firewall rule made by setup_firewall.ps1.
.DESCRIPTION
    Only a rule with MixerLink's own name AND group is removed. Rules made by Windows or by
    other programs are not touched.
.EXAMPLE
    .\remove_firewall.ps1 -WhatIf
.NOTES
    Exit codes: 0 removed or not present, 1 failed, 5 needs administrator rights.
#>
[CmdletBinding(SupportsShouldProcess)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\lib\common.ps1"

try {
    $rules = @(Get-MixerLinkRule)
    if ($rules.Count -eq 0) {
        Write-Host 'There is no MixerLink firewall rule. Nothing to do.'
        exit 0
    }
    if (-not $WhatIfPreference) { Assert-Administrator }
    foreach ($rule in $rules) {
        if ($PSCmdlet.ShouldProcess($FirewallRuleName, 'Remove firewall rule')) {
            $rule | Remove-NetFirewallRule
            Write-Ok 'Firewall rule removed.'
        }
    }
    exit 0
} catch {
    Exit-WithError $_
}
