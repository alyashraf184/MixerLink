<#
.SYNOPSIS
    Removes leftover firewall rules of MixerLink programs that no longer exist.
.DESCRIPTION
    When a program first waits for connections, Windows asks "Allow access?" and remembers the
    answer as a firewall rule for that exact file. Deleting the file does not delete the rule.
    This script cleans up such leftovers. A rule is removed only if ALL of this is true:
      * it ALLOWS INCOMING connections, so removing it can only make the firewall stricter
      * it belongs to one program, on a drive of this PC, with "mixerlink" in its path
      * that program file does not exist any more
      * it is not the rule made by setup_firewall.ps1 (remove_firewall.ps1 is for that one)
    It shows the list first and asks you to type REMOVE.
.EXAMPLE
    .\remove_old_firewall_rules.ps1 -WhatIf
    Shows what would be removed. Needs no administrator rights and changes nothing.
.EXAMPLE
    .\remove_old_firewall_rules.ps1
    Removes the rules. Needs administrator rights.
.NOTES
    Exit codes: 0 done or nothing to do, 1 failed, 4 not confirmed or rules are left,
    5 needs administrator rights.
#>
[CmdletBinding(SupportsShouldProcess)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\lib\common.ps1"

function Test-MissingMixerLinkProgram([string]$Program) {
    # Rules can also say "Any" or "System", or point to a network share. Those never count.
    if ($Program -notlike '*mixerlink*') { return $false }
    $path = [Environment]::ExpandEnvironmentVariables($Program)
    if ($path -notmatch '^[A-Za-z]:\\') { return $false }
    # On an unplugged drive the program may still exist, so leave its rule alone.
    if (-not (Test-Path -LiteralPath $path.Substring(0, 3))) { return $false }
    return -not (Test-Path -LiteralPath $path)
}

function Get-OldRule {
    foreach ($filter in @(Get-NetFirewallApplicationFilter)) {
        if (-not (Test-MissingMixerLinkProgram $filter.Program)) { continue }
        foreach ($rule in @($filter | Get-NetFirewallRule)) {
            if ("$($rule.Direction)" -ne 'Inbound' -or "$($rule.Action)" -ne 'Allow') { continue }
            if ($rule.Name -eq $FirewallRuleName -or $rule.Group -eq $FirewallGroup) { continue }
            [pscustomobject]@{ Rule = $rule; Program = $filter.Program; Networks = "$($rule.Profile)" }
        }
    }
}

try {
    if (-not $WhatIfPreference) { Assert-Administrator }

    Write-Host 'Looking for old MixerLink firewall rules...'
    $old = @(Get-OldRule)
    if ($old.Count -eq 0) {
        Write-Ok 'There are no old rules. Nothing to do.'
        exit 0
    }

    Write-Host "Found $($old.Count) rule(s) for programs that no longer exist:"
    foreach ($group in @($old | Group-Object Program, Networks)) {
        $first = $group.Group[0]
        Write-Host "  $($group.Count) x  $(Hide-Personal $first.Program)  (networks: $($first.Networks))"
    }

    if (-not $WhatIfPreference) {
        $answer = Read-Host 'Type REMOVE to delete these rules'
        if ($answer -cne 'REMOVE') {
            Write-Note 'Not confirmed. Nothing was changed.'
            exit $ExitPartial
        }
    }
    foreach ($entry in $old) {
        if ($PSCmdlet.ShouldProcess((Hide-Personal $entry.Program), 'Remove firewall rule')) {
            $entry.Rule | Remove-NetFirewallRule
        }
    }
    if ($WhatIfPreference) {
        Write-Host 'This was only a preview. Nothing was changed.'
        exit 0
    }

    # Look again instead of trusting that every removal worked.
    $left = @(Get-OldRule).Count
    if ($left -gt 0) {
        Write-Note "$left old rule(s) are still there. Run this script again."
        exit $ExitPartial
    }
    Write-Ok "$($old.Count) old rule(s) removed."
    exit 0
} catch {
    Exit-WithError $_
}
