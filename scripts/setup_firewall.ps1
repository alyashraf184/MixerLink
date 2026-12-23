<#
.SYNOPSIS
    Lets other computers on your home network reach a MixerLink room on this PC.
.DESCRIPTION
    Windows blocks incoming connections by default. This adds ONE rule that is as narrow as
    possible: only MixerLink's own exe, only UDP, only the port you choose, only on networks
    marked "Private", and only from computers on the same local network.
    You need it only on the computer that hosts the room (see -AllowDiscovery).
    An existing MixerLink rule with other settings is replaced.
.PARAMETER ExePath
    Full path of mixerlink-ui.exe. Default: the exe next to the scripts folder.
.PARAMETER Port
    The UDP port set in MixerLink. Default: 47820.
.PARAMETER AllowDiscovery
    Also opens UDP 5353 in the same rule, so rooms can appear in the list by themselves.
    Without it, typing the host's address or using an invite still works.
.EXAMPLE
    .\setup_firewall.ps1 -WhatIf
    Shows the rule. Needs no administrator rights.
.NOTES
    Exit codes: 0 done, 1 failed, 2 refused, 3 exe not found, 5 needs administrator rights.
#>
[CmdletBinding(SupportsShouldProcess)]
param(
    [string]$ExePath,
    [ValidateRange(1024, 65535)][int]$Port = 47820,
    [switch]$AllowDiscovery
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\lib\common.ps1"

try {
    if (-not $ExePath) { $ExePath = Join-Path $RepoRoot 'mixerlink-ui.exe' }
    if (-not (Test-Path -LiteralPath $ExePath -PathType Leaf)) {
        Stop-WithCode $ExitMissing "'$(Hide-Personal $ExePath)' was not found. Pass the full path of mixerlink-ui.exe with -ExePath."
    }
    $exe = Get-Item -LiteralPath $ExePath -Force
    if ($exe.PSProvider.Name -ne 'FileSystem' -or $exe.Extension -ne '.exe') {
        Stop-WithCode $ExitRefused 'ExePath must point to an .exe file.'
    }
    if ($exe.FullName.StartsWith('\\')) {
        Stop-WithCode $ExitRefused 'The exe is on a network share. Copy MixerLink to this PC first.'
    }
    Assert-NoReparsePoint @($exe.FullName)

    $ports = @("$Port")
    if ($AllowDiscovery) { $ports += '5353' }

    Write-Host 'Firewall rule:'
    Write-Host "  program   $(Hide-Personal $exe.FullName)"
    Write-Host "  allows    incoming UDP, port $($ports -join ' and ')"
    Write-Host '  networks  Private only'
    Write-Host '  from      this local network only'

    $existing = @(Get-MixerLinkRule)
    if ($existing.Count -eq 1) {
        $rule = $existing[0]
        $portFilter = $rule | Get-NetFirewallPortFilter
        $same = "$($rule.Enabled)" -eq 'True' -and "$($rule.Direction)" -eq 'Inbound' -and
            "$($rule.Action)" -eq 'Allow' -and "$($rule.Profile)" -eq 'Private' -and
            ($rule | Get-NetFirewallApplicationFilter).Program -eq $exe.FullName -and
            $portFilter.Protocol -eq 'UDP' -and
            (@($portFilter.LocalPort) -join ',') -eq ($ports -join ',') -and
            (@(($rule | Get-NetFirewallAddressFilter).RemoteAddress) -join ',') -eq 'LocalSubnet'
        if ($same) {
            Write-Ok 'This rule already exists. Nothing to do.'
            exit 0
        }
    }

    if (-not $WhatIfPreference) { Assert-Administrator }
    foreach ($rule in $existing) {
        if ($PSCmdlet.ShouldProcess($FirewallRuleName, 'Remove the old MixerLink rule')) {
            $rule | Remove-NetFirewallRule
        }
    }
    if ($PSCmdlet.ShouldProcess($FirewallRuleName, 'Add firewall rule')) {
        $settings = @{
            Name = $FirewallRuleName; DisplayName = 'MixerLink'; Group = $FirewallGroup
            Description = 'Lets people on the same private network join a MixerLink room on this PC.'
            Direction = 'Inbound'; Action = 'Allow'; Enabled = 'True'; Profile = 'Private'
            Program = $exe.FullName; Protocol = 'UDP'; LocalPort = $ports
            RemoteAddress = 'LocalSubnet'; EdgeTraversalPolicy = 'Block'
        }
        [void](New-NetFirewallRule @settings)
        Write-Ok 'Rule added. Remove it any time with remove_firewall.ps1.'
    }

    # A "block" rule always wins over an "allow" rule. Windows creates one when somebody
    # presses Cancel in its "Allow access?" window.
    $blocking = @(Get-NetFirewallApplicationFilter -Program $exe.FullName -ErrorAction SilentlyContinue |
        Get-NetFirewallRule -ErrorAction SilentlyContinue |
        Where-Object { "$($_.Action)" -eq 'Block' -and "$($_.Direction)" -eq 'Inbound' -and "$($_.Enabled)" -eq 'True' })
    if ($blocking.Count -gt 0) {
        Write-Note 'Windows also has a rule that BLOCKS this program, and blocking wins. Open "Windows Defender Firewall with Advanced Security", Inbound Rules, and delete the blocking mixerlink-ui entries.'
    }
    if (@(Get-NetConnectionProfile -ErrorAction SilentlyContinue | Where-Object { "$($_.NetworkCategory)" -eq 'Private' }).Count -eq 0) {
        Write-Note 'No connected network is marked Private, so the rule has no effect right now. See docs\SETUP_WINDOWS.md, "Set your network to Private".'
    }
    exit 0
} catch {
    Exit-WithError $_
}
