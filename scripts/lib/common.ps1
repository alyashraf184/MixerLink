# Shared helpers for the MixerLink scripts. Loaded with: . "$PSScriptRoot\lib\common.ps1"
# Works in Windows PowerShell 5.1 and PowerShell 7. Keep this file ASCII-only.

Set-StrictMode -Version Latest

# Exit codes used by every script.
$script:ExitFailed = 1       # something went wrong
$script:ExitRefused = 2      # the input is not acceptable; nothing was changed
$script:ExitMissing = 3      # a needed program or file is missing
$script:ExitPartial = 4      # finished, but something was left for you to do
$script:ExitNeedsAdmin = 5   # must run "as administrator"

$script:FlScriptFiles = @('device_MixerLink.py', 'ml_codec.py', 'ml_capabilities.py', 'ml_state.py')
$script:FlManifestName = 'mixerlink-manifest.json'
$script:FirewallRuleName = 'MixerLink-UDP-In'
$script:FirewallGroup = 'MixerLink'
$script:DefaultPort = 47820
$script:RepoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)

function Stop-WithCode {
    # Ends the script with a clear message and a chosen exit code (see Exit-WithError).
    param([Parameter(Mandatory)][int]$Code, [Parameter(Mandatory)][string]$Message)
    $problem = New-Object System.InvalidOperationException $Message
    $problem.Data['MixerLinkExitCode'] = $Code
    throw $problem
}

function Exit-WithError {
    param([Parameter(Mandatory)][System.Management.Automation.ErrorRecord]$ErrorRecord)
    $code = $script:ExitFailed
    if ($ErrorRecord.Exception.Data.Contains('MixerLinkExitCode')) {
        $code = $ErrorRecord.Exception.Data['MixerLinkExitCode']
    }
    Write-Host "ERROR: $($ErrorRecord.Exception.Message)" -ForegroundColor Red
    exit $code
}

function Write-Ok([string]$Text) { Write-Host "  [ok]   $Text" -ForegroundColor Green }
function Write-Note([string]$Text) { Write-Host "  [note] $Text" -ForegroundColor Yellow }
function Write-Bad([string]$Text) { Write-Host "  [miss] $Text" -ForegroundColor Red }

function Invoke-Native {
    # Runs a program, shows its output and returns its exit code. Arguments are passed as a
    # list, never as one command string, so nothing in them can be run as a command.
    param([Parameter(Mandatory)][string]$FilePath, [string[]]$ArgumentList = @())
    # In 5.1 a program writing to stderr can look like a fatal error; only the exit code counts.
    $ErrorActionPreference = 'Continue'
    $PSNativeCommandUseErrorActionPreference = $false
    $global:LASTEXITCODE = 0
    & $FilePath @ArgumentList | Out-Host
    return $global:LASTEXITCODE
}

function Get-NativeOutput {
    # Runs a program and returns its standard output as lines; stops when it fails.
    param([Parameter(Mandatory)][string]$FilePath, [string[]]$ArgumentList = @())
    $ErrorActionPreference = 'Continue'
    $PSNativeCommandUseErrorActionPreference = $false
    $global:LASTEXITCODE = 0
    $lines = @(& $FilePath @ArgumentList)
    if ($global:LASTEXITCODE -ne 0) {
        Stop-WithCode $script:ExitFailed "$(Split-Path -Leaf $FilePath) failed with exit code $global:LASTEXITCODE."
    }
    return $lines
}

function Find-Program {
    # Full path of a program, or $null. Skips the Microsoft Store placeholder for python.
    param([Parameter(Mandatory)][string]$Name, [string[]]$ExtraFolders = @())
    $found = Get-Command -Name $Name -CommandType Application -ErrorAction SilentlyContinue |
        Where-Object { $_.Source -notlike '*\Microsoft\WindowsApps\*' } | Select-Object -First 1
    if ($found) { return $found.Source }
    foreach ($folder in $ExtraFolders) {
        $candidate = Join-Path $folder $Name
        if (Test-Path -LiteralPath $candidate -PathType Leaf) { return $candidate }
    }
    return $null
}

function Get-CargoBin {
    if ($env:CARGO_HOME) { return (Join-Path $env:CARGO_HOME 'bin') }
    return (Join-Path $env:USERPROFILE '.cargo\bin')
}

function Get-Cargo {
    $cargo = Find-Program 'cargo.exe' @(Get-CargoBin)
    if (-not $cargo) {
        Stop-WithCode $script:ExitMissing 'Rust (cargo) was not found. Run scripts\bootstrap.ps1 to see what to install.'
    }
    return $cargo
}

function Get-TargetDir {
    if ($env:CARGO_TARGET_DIR) {
        if ([IO.Path]::IsPathRooted($env:CARGO_TARGET_DIR)) { return $env:CARGO_TARGET_DIR }
        return (Join-Path $script:RepoRoot $env:CARGO_TARGET_DIR)
    }
    return (Join-Path $script:RepoRoot 'target')
}

function Find-Python {
    # Prefers the Python that ships inside FL Studio, because that is what runs our script.
    param([string]$Preferred)
    $candidates = @()
    if ($Preferred) {
        $candidates += $Preferred
    } else {
        $imageLine = Join-Path $env:ProgramFiles 'Image-Line'
        if (Test-Path -LiteralPath $imageLine) {
            $candidates += @(Get-ChildItem -LiteralPath $imageLine -Directory -Filter 'FL Studio*' |
                Sort-Object Name -Descending |
                ForEach-Object { Join-Path $_.FullName 'Shared\Python\python.exe' })
        }
        foreach ($name in 'python.exe', 'python3.exe') {
            $found = Find-Program $name
            if ($found) { $candidates += $found }
        }
    }
    foreach ($candidate in $candidates) {
        if (-not (Test-Path -LiteralPath $candidate -PathType Leaf)) { continue }
        $code = Invoke-Native $candidate @('-I', '-c', 'import sys; sys.exit(0 if sys.version_info >= (3, 9) else 1)')
        if ($code -eq 0) { return $candidate }
    }
    return $null
}

function Test-ReparsePoint {
    # True for links and junctions: folders that silently lead somewhere else.
    param([Parameter(Mandatory)][string]$Path)
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if (-not $item) { return $false }
    # OneDrive folders carry the same attribute but are ordinary folders. PowerShell names a
    # link type only for real links, so a Documents folder kept in OneDrive still works.
    return [bool]($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -and [bool]$item.LinkType
}

function Assert-NoReparsePoint {
    param([Parameter(Mandatory)][string[]]$Path)
    foreach ($entry in $Path) {
        if (Test-ReparsePoint $entry) {
            Stop-WithCode $script:ExitRefused "Refused: '$(Hide-Personal $entry)' is a link to another place. Use the real folder instead."
        }
    }
}

function Hide-Personal {
    # Removes the user name and computer name from text that people may post in public.
    param([AllowEmptyString()][AllowNull()][string]$Text)
    if (-not $Text) { return '' }
    $swaps = @(
        @($env:LOCALAPPDATA, '%LOCALAPPDATA%'), @($env:APPDATA, '%APPDATA%'),
        @($env:USERPROFILE, '%USERPROFILE%'), @($env:COMPUTERNAME, '<computer>'),
        @($env:USERNAME, '<user>'))
    foreach ($swap in $swaps) {
        if ($swap[0]) {
            $Text = [regex]::Replace($Text, [regex]::Escape($swap[0]), $swap[1].Replace('$', '$$'), 'IgnoreCase')
        }
    }
    return $Text
}

function Get-Sha256 {
    param([Parameter(Mandatory)][string]$Path)
    # Get-FileHash returns nothing in Windows PowerShell 5.1 when -WhatIf is on.
    $full = (Get-Item -LiteralPath $Path -Force).FullName
    $algorithm = [Security.Cryptography.SHA256]::Create()
    try {
        $stream = [IO.File]::OpenRead($full)
        try { $bytes = $algorithm.ComputeHash($stream) } finally { $stream.Dispose() }
    } finally { $algorithm.Dispose() }
    return ([BitConverter]::ToString($bytes) -replace '-', '').ToLowerInvariant()
}

function Write-Utf8File {
    # UTF-8 without a byte order mark, the same in PowerShell 5.1 and 7.
    param([Parameter(Mandatory)][string]$Path, [Parameter(Mandatory)][AllowEmptyString()][string]$Text)
    [IO.File]::WriteAllText($Path, $Text, (New-Object System.Text.UTF8Encoding $false))
}

function Get-DefaultFlUserData {
    # FL Studio writes the location of its user data to the registry. We only read it.
    $key = 'HKCU:\Software\Image-Line\Shared\Paths'
    if (Test-Path -LiteralPath $key) {
        $value = (Get-Item -LiteralPath $key).GetValue('Shared data')
        if ($value) { return (Join-Path $value 'FL Studio') }
    }
    return (Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'Image-Line\FL Studio')
}

function Resolve-FlUserData {
    # Checks that a folder really is FL Studio's user data folder and returns its full path.
    param([string]$Path)
    if (-not $Path) { $Path = Get-DefaultFlUserData }
    $shown = Hide-Personal $Path
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) {
        Stop-WithCode $script:ExitRefused "The folder '$shown' does not exist. Start FL Studio once, or pass -UserDataDir. FL Studio shows the folder in Options > File settings."
    }
    $item = Get-Item -LiteralPath $Path -Force
    if ($item.PSProvider.Name -ne 'FileSystem') {
        Stop-WithCode $script:ExitRefused "'$shown' is not a folder on a disk."
    }
    $full = $item.FullName.TrimEnd('\')
    if (-not (Test-Path -LiteralPath (Join-Path $full 'Settings\Hardware') -PathType Container)) {
        Stop-WithCode $script:ExitRefused "'$shown' does not look like FL Studio's user data folder: it has no Settings\Hardware folder. Start FL Studio once, or pass the right folder with -UserDataDir."
    }
    Assert-NoReparsePoint @($full, (Join-Path $full 'Settings'), (Join-Path $full 'Settings\Hardware'))
    return $full
}

function Get-FlTargetDir {
    param([Parameter(Mandatory)][string]$UserData)
    return (Join-Path $UserData 'Settings\Hardware\MixerLink')
}

function Read-FlManifest {
    # Hashes noted by the installer. Only our four file names are ever read from it, so an
    # edited list cannot make the uninstaller delete anything else.
    param([Parameter(Mandatory)][string]$TargetDir)
    $known = @{}
    $path = Join-Path $TargetDir $script:FlManifestName
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return $known }
    if ((Get-Item -LiteralPath $path -Force).Length -gt 65536) { return $known }
    try {
        $data = [IO.File]::ReadAllText($path) | ConvertFrom-Json
        foreach ($name in $script:FlScriptFiles) {
            $entry = $data.files.PSObject.Properties[$name]
            if ($entry -and $entry.Value -match '^[0-9a-f]{64}$') { $known[$name] = $entry.Value }
        }
    } catch {
        Write-Note 'The list of installed files is damaged and was ignored.'
        $known = @{}
    }
    return $known
}

function Test-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal $identity
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Assert-Administrator {
    if (-not (Test-Administrator)) {
        Stop-WithCode $script:ExitNeedsAdmin 'Changing the firewall needs administrator rights. Right-click PowerShell, choose "Run as administrator", and run this script again. Add -WhatIf to only see what it would do.'
    }
}

function Get-MixerLinkRule {
    # Our firewall rule, or nothing. Both the name and the group must be ours.
    return @(Get-NetFirewallRule -Name $script:FirewallRuleName -ErrorAction SilentlyContinue |
        Where-Object { $_.Group -eq $script:FirewallGroup })
}

function Get-ProjectVersion {
    $text = [IO.File]::ReadAllText((Join-Path $script:RepoRoot 'Cargo.toml'))
    $match = [regex]::Match($text, '(?ms)^\[workspace\.package\].*?^version\s*=\s*"([0-9A-Za-z.+-]+)"')
    if (-not $match.Success) { Stop-WithCode $script:ExitFailed 'No version found in Cargo.toml.' }
    return $match.Groups[1].Value
}
