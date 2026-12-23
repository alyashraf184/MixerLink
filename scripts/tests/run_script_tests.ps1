<#
.SYNOPSIS
    Tests the MixerLink PowerShell scripts without touching the real system.
.DESCRIPTION
    Everything happens in a temporary folder that looks like FL Studio's user data folder.
    The firewall scripts are only run with -WhatIf, or where they must refuse to work.
.EXAMPLE
    .\scripts\tests\run_script_tests.ps1
.NOTES
    Exit codes: 0 all passed, 1 at least one test failed.
#>
[CmdletBinding()]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\..\lib\common.ps1"

$scripts = Split-Path -Parent $PSScriptRoot
$shell = (Get-Process -Id $PID).Path
# The brackets and the space catch code that treats a path as a search pattern.
$work = Join-Path ([IO.Path]::GetTempPath()) "mixerlink tests [$([guid]::NewGuid().ToString('N').Substring(0, 8))]"
$script:passed = 0
$script:failures = @()
$script:lastOutput = ''

function Assert-True($Condition, [string]$Message) {
    if (-not $Condition) { throw "$Message`n--- script output ---`n$script:lastOutput" }
}
function Assert-Equal($Actual, $Expected, [string]$Message) {
    Assert-True ($Actual -eq $Expected) "$Message (expected '$Expected', got '$Actual')"
}

function Invoke-Script([string]$Name, [string[]]$Arguments = @(), [string]$Typed = '') {
    # Runs a script in its own process, like a user would, and returns the exit code.
    $ErrorActionPreference = 'Continue'
    $all = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $scripts $Name)) + $Arguments
    $script:lastOutput = ($Typed | & $shell @all 2>&1 | ForEach-Object { "$_" }) -join "`n"
    return $LASTEXITCODE
}

function Test-Case([string]$Name, [scriptblock]$Body) {
    [void][IO.Directory]::CreateDirectory($work)
    try {
        & $Body
        $script:passed++
        Write-Ok $Name
    } catch {
        $script:failures += $Name
        Write-Host "  [FAIL] $Name" -ForegroundColor Red
        Write-Host "         $($_.Exception.Message)"
    } finally {
        # Remove links first, so cleaning up can never follow one out of the test folder.
        Get-ChildItem -LiteralPath $work -Recurse -Force -Attributes ReparsePoint |
            ForEach-Object { [IO.Directory]::Delete($_.FullName) }
        [IO.Directory]::Delete($work, $true)
    }
}

function New-FakeSetup {
    # A pretend FL Studio user data folder and pretend script files.
    $fake = @{ User = Join-Path $work 'FL Studio'; Source = Join-Path $work 'source'; Backup = Join-Path $work 'backup' }
    $fake.Target = Join-Path $fake.User 'Settings\Hardware\MixerLink'
    [void][IO.Directory]::CreateDirectory((Join-Path $fake.User 'Settings\Hardware'))
    [void][IO.Directory]::CreateDirectory($fake.Source)
    foreach ($name in $FlScriptFiles) { Write-Utf8File (Join-Path $fake.Source $name) "# test copy of $name`n" }
    $fake.Install = @('-UserDataDir', $fake.User, '-SourceDir', $fake.Source, '-BackupDir', $fake.Backup)
    $fake.Uninstall = @('-UserDataDir', $fake.User, '-SourceDir', $fake.Source)
    return $fake
}

function Assert-Installed($Fake) {
    foreach ($name in $FlScriptFiles) {
        $path = Join-Path $Fake.Target $name
        Assert-True (Test-Path -LiteralPath $path) "$name was not installed"
        Assert-Equal (Get-Sha256 $path) (Get-Sha256 (Join-Path $Fake.Source $name)) "$name has other content"
    }
    Assert-Equal @(Get-ChildItem -LiteralPath $Fake.Target -Filter '*.tmp').Count 0 'temporary files were left behind'
}

Write-Host "Script tests with PowerShell $($PSVersionTable.PSVersion)"

Test-Case 'every script parses, is plain ASCII, has help and never runs text as code' {
    $files = @(Get-ChildItem -LiteralPath $scripts -Recurse -File -Filter '*.ps1')
    Assert-True ($files.Count -ge 14) 'scripts are missing'
    foreach ($file in $files) {
        $tokens = $null; $problems = $null
        $tree = [Management.Automation.Language.Parser]::ParseFile($file.FullName, [ref]$tokens, [ref]$problems)
        Assert-Equal $problems.Count 0 "$($file.Name) has syntax errors: $($problems -join '; ')"
        $bytes = [IO.File]::ReadAllBytes($file.FullName)
        Assert-Equal @($bytes | Where-Object { $_ -gt 126 }).Count 0 "$($file.Name) is not plain ASCII"
        $commands = $tree.FindAll({ param($node) $node -is [Management.Automation.Language.CommandAst] }, $true)
        $risky = @($commands | Where-Object { $_.GetCommandName() -in 'Invoke-Expression', 'iex' })
        Assert-Equal $risky.Count 0 "$($file.Name) uses Invoke-Expression"
        if ($file.Directory.Name -ne 'lib') {
            $help = $tree.GetHelpContent()
            Assert-True ($help -and $help.Synopsis -and $help.Examples.Count -gt 0) "$($file.Name) has no help"
        }
    }
}

Test-Case 'install -WhatIf changes nothing' {
    $fake = New-FakeSetup
    Assert-Equal (Invoke-Script 'install_fl_script.ps1' ($fake.Install + '-WhatIf')) 0 'exit code'
    Assert-True (-not (Test-Path -LiteralPath $fake.Target)) 'the folder was created'
    Assert-True (-not (Test-Path -LiteralPath $fake.Backup)) 'a backup was made'
}

Test-Case 'install copies the files, and a second run changes nothing' {
    $fake = New-FakeSetup
    Assert-Equal (Invoke-Script 'install_fl_script.ps1' $fake.Install) 0 'exit code'
    Assert-Installed $fake
    $before = (Get-Item -LiteralPath (Join-Path $fake.Target $FlScriptFiles[0])).LastWriteTimeUtc
    Assert-Equal (Invoke-Script 'install_fl_script.ps1' $fake.Install) 0 'exit code of the second run'
    Assert-Equal (Get-Item -LiteralPath (Join-Path $fake.Target $FlScriptFiles[0])).LastWriteTimeUtc $before 'the file was written again'
    Assert-True (-not (Test-Path -LiteralPath $fake.Backup)) 'an unneeded backup was made'
}

Test-Case 'install backs up a different file and leaves other files alone' {
    $fake = New-FakeSetup
    [void][IO.Directory]::CreateDirectory($fake.Target)
    Write-Utf8File (Join-Path $fake.Target 'device_MixerLink.py') 'old version'
    Write-Utf8File (Join-Path $fake.Target 'my_notes.txt') 'mine'
    Assert-Equal (Invoke-Script 'install_fl_script.ps1' $fake.Install) 0 'exit code'
    Assert-Installed $fake
    $saved = @(Get-ChildItem -LiteralPath $fake.Backup -Recurse -File)
    Assert-Equal $saved.Count 1 'number of backups'
    Assert-Equal ([IO.File]::ReadAllText($saved[0].FullName)) 'old version' 'backup content'
    Assert-Equal ([IO.File]::ReadAllText((Join-Path $fake.Target 'my_notes.txt'))) 'mine' 'other file'
}

Test-Case 'install refuses a folder that is not FL Studio user data' {
    $fake = New-FakeSetup
    $other = Join-Path $work 'something else'
    [void][IO.Directory]::CreateDirectory($other)
    Assert-Equal (Invoke-Script 'install_fl_script.ps1' @('-UserDataDir', $other, '-SourceDir', $fake.Source)) 2 'exit code'
    Assert-Equal @(Get-ChildItem -LiteralPath $other -Force).Count 0 'something was written'
    Assert-Equal (Invoke-Script 'install_fl_script.ps1' @('-UserDataDir', (Join-Path $work 'nowhere'), '-SourceDir', $fake.Source)) 2 'exit code for a missing folder'
}

Test-Case 'install and uninstall refuse a linked folder' {
    $fake = New-FakeSetup
    $outside = Join-Path $work 'outside'
    [void][IO.Directory]::CreateDirectory($outside)
    Copy-Item -LiteralPath (Join-Path $fake.Source 'ml_codec.py') -Destination $outside
    # New-Item reads brackets in -Path as a pattern, so the link is made from inside.
    Push-Location -LiteralPath (Split-Path -Parent $fake.Target)
    try { [void](New-Item -ItemType Junction -Name 'MixerLink' -Value ([Management.Automation.WildcardPattern]::Escape($outside))) } finally { Pop-Location }
    Assert-True (Test-ReparsePoint $fake.Target) 'the test link was not made'
    Assert-Equal (Invoke-Script 'install_fl_script.ps1' $fake.Install) 2 'install exit code'
    Assert-Equal (Invoke-Script 'uninstall_fl_script.ps1' $fake.Uninstall) 2 'uninstall exit code'
    Assert-Equal @(Get-ChildItem -LiteralPath $outside -Force).Count 1 'files behind the link changed'
}

Test-Case 'install reports missing script files' {
    $fake = New-FakeSetup
    Remove-Item -LiteralPath (Join-Path $fake.Source 'ml_state.py')
    Assert-Equal (Invoke-Script 'install_fl_script.ps1' $fake.Install) 3 'exit code'
    Assert-True (-not (Test-Path -LiteralPath $fake.Target)) 'a partial install was made'
}

Test-Case 'uninstall removes our files, also when -WhatIf was tried first' {
    $fake = New-FakeSetup
    [void](Invoke-Script 'install_fl_script.ps1' $fake.Install)
    Assert-Equal (Invoke-Script 'uninstall_fl_script.ps1' ($fake.Uninstall + '-WhatIf')) 0 'exit code with -WhatIf'
    Assert-Installed $fake
    $cache = Join-Path $fake.Target '__pycache__'
    [void][IO.Directory]::CreateDirectory($cache)
    Write-Utf8File (Join-Path $cache 'ml_codec.cpython-312.pyc') 'compiled'
    Assert-Equal (Invoke-Script 'uninstall_fl_script.ps1' $fake.Uninstall) 0 'exit code'
    Assert-True (-not (Test-Path -LiteralPath $fake.Target)) 'the folder is still there'
    Assert-Equal (Invoke-Script 'uninstall_fl_script.ps1' $fake.Uninstall) 0 'exit code when nothing is installed'
}

Test-Case 'uninstall keeps changed files and files that are not ours' {
    $fake = New-FakeSetup
    [void](Invoke-Script 'install_fl_script.ps1' $fake.Install)
    Write-Utf8File (Join-Path $fake.Target 'ml_state.py') 'edited by the user'
    Write-Utf8File (Join-Path $fake.Target 'my_notes.txt') 'mine'
    Assert-Equal (Invoke-Script 'uninstall_fl_script.ps1' $fake.Uninstall) 4 'exit code'
    Assert-True (Test-Path -LiteralPath (Join-Path $fake.Target 'ml_state.py')) 'the edited file is gone'
    Assert-True (Test-Path -LiteralPath (Join-Path $fake.Target 'my_notes.txt')) 'the foreign file is gone'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $fake.Target 'ml_codec.py'))) 'our file is still there'
}

Test-Case 'uninstall recognises an older version by the list of installed files' {
    $fake = New-FakeSetup
    [void](Invoke-Script 'install_fl_script.ps1' $fake.Install)
    foreach ($name in $FlScriptFiles) { Write-Utf8File (Join-Path $fake.Source $name) 'newer release' }
    Assert-Equal (Invoke-Script 'uninstall_fl_script.ps1' $fake.Uninstall) 0 'exit code'
    Assert-True (-not (Test-Path -LiteralPath $fake.Target)) 'the folder is still there'
}

Test-Case 'an edited or damaged list cannot make uninstall delete other files' {
    $fake = New-FakeSetup
    [void](Invoke-Script 'install_fl_script.ps1' $fake.Install)
    $victim = Join-Path $work 'victim.txt'
    Write-Utf8File $victim 'keep me'
    $hash = Get-Sha256 $victim
    $list = @{ schema = 1; files = @{ '..\..\..\..\victim.txt' = $hash; 'victim.txt' = $hash } } | ConvertTo-Json
    Write-Utf8File (Join-Path $fake.Target $FlManifestName) $list
    Assert-Equal (Invoke-Script 'uninstall_fl_script.ps1' $fake.Uninstall) 0 'exit code'
    Assert-True (Test-Path -LiteralPath $victim) 'the other file was deleted'
    [void](Invoke-Script 'install_fl_script.ps1' $fake.Install)
    Write-Utf8File (Join-Path $fake.Target $FlManifestName) '{ broken'
    Assert-Equal (Invoke-Script 'uninstall_fl_script.ps1' $fake.Uninstall) 0 'exit code with a damaged list'
}

Test-Case 'firewall setup: -WhatIf only shows the rule, bad input is refused' {
    $exe = Join-Path $work 'mixerlink-ui.exe'
    Write-Utf8File $exe 'not a real program'
    $before = @(Get-MixerLinkRule).Count
    Assert-Equal (Invoke-Script 'setup_firewall.ps1' @('-ExePath', $exe, '-WhatIf')) 0 'exit code'
    Assert-True ($script:lastOutput -match 'Private only') 'the rule was not shown'
    Assert-Equal @(Get-MixerLinkRule).Count $before 'the number of rules changed'
    Assert-Equal (Invoke-Script 'setup_firewall.ps1' @('-ExePath', "$exe.missing", '-WhatIf')) 3 'exit code for a missing exe'
    $text = Join-Path $work 'notes.txt'
    Write-Utf8File $text 'x'
    Assert-Equal (Invoke-Script 'setup_firewall.ps1' @('-ExePath', $text, '-WhatIf')) 2 'exit code for a file that is no exe'
    Assert-True ((Invoke-Script 'setup_firewall.ps1' @('-ExePath', $exe, '-Port', '80', '-WhatIf')) -ne 0) 'port 80 was accepted'
    Assert-Equal (Invoke-Script 'remove_firewall.ps1' @('-WhatIf')) 0 'exit code of remove'
}

# Without -WhatIf this could change the real firewall, so it runs only where it cannot.
if (-not (Test-Administrator)) {
    Test-Case 'firewall setup asks for administrator rights' {
        $exe = Join-Path $work 'mixerlink-ui.exe'
        Write-Utf8File $exe 'not a real program'
        Assert-Equal (Invoke-Script 'setup_firewall.ps1' @('-ExePath', $exe)) 5 'exit code'
    }
}

function New-FakeData {
    $data = Join-Path $work 'MixerLink'
    [void][IO.Directory]::CreateDirectory((Join-Path $data 'logs'))
    Write-Utf8File (Join-Path $data 'config.toml') 'version = 1'
    Write-Utf8File (Join-Path $data 'config.broken-20260101-101112.toml') 'version = 1'
    Write-Utf8File (Join-Path $data 'mixerlink.broken-20260101-101112.redb') 'x'
    return $data
}

Test-Case 'uninstall_all -WhatIf changes nothing and foreign folders are refused' {
    $fake = New-FakeSetup
    [void](Invoke-Script 'install_fl_script.ps1' $fake.Install)
    $data = New-FakeData
    Assert-Equal (Invoke-Script 'uninstall_all.ps1' @('-UserDataDir', $fake.User, '-RemoveData', '-DataDir', $fake.Source, '-WhatIf')) 2 'exit code for a wrong folder name'
    Write-Utf8File (Join-Path $data 'holiday.jpg') 'x'
    Assert-Equal (Invoke-Script 'uninstall_all.ps1' @('-UserDataDir', $fake.User, '-RemoveData', '-DataDir', $data, '-WhatIf')) 2 'exit code for foreign content'
    Remove-Item -LiteralPath (Join-Path $data 'holiday.jpg')
    [void](Invoke-Script 'uninstall_all.ps1' @('-UserDataDir', $fake.User, '-RemoveData', '-DataDir', $data, '-WhatIf'))
    Assert-True (Test-Path -LiteralPath (Join-Path $data 'config.toml')) 'data was deleted'
    Assert-Installed $fake
}

# The real run would also remove a real firewall rule, so it is skipped if there is one.
$running = @(Get-Process -Name 'mixerlink-ui', 'mixerlink-cli' -ErrorAction SilentlyContinue).Count
if (@(Get-MixerLinkRule).Count -eq 0 -and $running -eq 0) {
    Test-Case 'uninstall_all deletes data only after DELETE was typed' {
        $fake = New-FakeSetup
        $data = New-FakeData
        $arguments = @('-UserDataDir', $fake.User, '-RemoveData', '-DataDir', $data)
        Assert-Equal (Invoke-Script 'uninstall_all.ps1' $arguments -Typed 'yes') 4 'exit code without confirmation'
        Assert-True (Test-Path -LiteralPath (Join-Path $data 'config.toml')) 'data was deleted without confirmation'
        Assert-Equal (Invoke-Script 'uninstall_all.ps1' $arguments -Typed 'DELETE') 0 'exit code'
        Assert-True (-not (Test-Path -LiteralPath $data)) 'data is still there'
    }
} else {
    Write-Note 'skipped: uninstall_all for real (MixerLink is running or has a firewall rule here)'
}

Test-Case 'personal names are removed from diagnostics' {
    Assert-Equal (Hide-Personal (Join-Path $env:USERPROFILE 'x.flp')) '%USERPROFILE%\x.flp' 'user folder'
    $code = Invoke-Script 'check_env.ps1'
    Assert-True ($code -in 0, 4) "unexpected exit code $code"
    Assert-True ($script:lastOutput -notmatch [regex]::Escape($env:USERPROFILE)) 'the user folder is in the output'
}

Write-Host ''
Write-Host "$script:passed passed, $($script:failures.Count) failed"
if ($script:failures.Count -gt 0) { exit 1 }
exit 0
